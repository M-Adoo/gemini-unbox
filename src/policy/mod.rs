//! Layer 1: Workspace & command policy store (`allowlist.json`) + built-in safe read-only layer.
//!
//! Organized into focused submodules:
//! - `rules`: Unified `CommandRule` / `ScopeRule`, executable normalization, workspace-pinned
//!   script allowlisting, and interpreter guardrails.
//! - `builtin`: Cross-platform built-in safe read-only command table, `FlagGuard` dangerous-flag
//!   clustering filter, and workspace sensitive credential filename guard.
//! - `workspace`: Protected OS/credential directory blocking and external path / symlink escape checks.

pub mod builtin;
pub mod rules;
pub mod workspace;

pub use builtin::{
    BUILTIN_READONLY_SPECS, BuiltinEval, active_builtin_command_names, matching_builtin_rule_tokens,
};
pub use rules::{
    ArgvClassification, CommandRule, RuleKind, ScopeRule, classify_argv, is_path_qualified,
    normalize_program_name, primary_scope_rule, validate_argv_basic,
};
pub use workspace::{
    is_path_inside_roots, resolve_and_check_safe_dir, suggest_workspace_root,
    validate_safe_workspace_dir,
};

use crate::fs_store::{
    read_json_strict, update_json_locked, with_exclusive_lock, write_json_atomic,
};
use crate::paths::{
    canonicalize_clean, config_dir, expand_tilde, paths_equal, state_dir_for_allowlist,
};
use builtin::evaluate_builtin_readonly;
use rules::{
    canonicalize_and_validate_rule, normalize_tokens_for_revoke, rules_equal_normalized,
    tokens_match_exact, tokens_match_prefix,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::path::{Path, PathBuf};
use workspace::find_external_path_arg;

fn default_version() -> u32 {
    1
}

const fn default_true() -> bool {
    true
}

const fn is_true(v: &bool) -> bool {
    *v
}

#[derive(Debug, Clone)]
pub enum PolicyDecision {
    FastPass(CommandRule),
    NeedsApproval {
        cwd_authorized: bool,
        cmd_already_covered: bool,
        external_path_arg: Option<String>,
        blocked_by_builtin_guard: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub builtin_readonly: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_builtins: Vec<Vec<String>>,
    #[serde(default)]
    pub allowed_roots: Vec<String>,
    #[serde(default)]
    pub allowed_prefixes: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_exact: Vec<Vec<String>>,
}

impl Default for SavedConfig {
    fn default() -> Self {
        Self {
            version: 1,
            builtin_readonly: true,
            disabled_builtins: Vec::new(),
            allowed_roots: Vec::new(),
            allowed_prefixes: Vec::new(),
            allowed_exact: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PolicyConfig {
    /// Optional static CLI / env root overrides (`--root` or `GEMINI_UNBOX_ALLOWED_ROOTS`).
    /// Empty by default — zero directories are ever pre-assumed.
    pub allowed_roots: Vec<PathBuf>,
    pub allowlist_path: PathBuf,
}

impl PolicyConfig {
    pub fn from_env_and_overrides(
        cli_roots: &[PathBuf],
        cli_allowlist_path: Option<PathBuf>,
    ) -> Self {
        let allowed_roots = if !cli_roots.is_empty() {
            cli_roots.to_vec()
        } else if let Some(raw) =
            env::var_os("GEMINI_UNBOX_ALLOWED_ROOTS").filter(|s| !s.is_empty())
        {
            env::split_paths(&raw)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| match p.to_str() {
                    Some(s) => expand_tilde(s),
                    None => p,
                })
                .collect()
        } else {
            Vec::new()
        };

        let allowlist_path = if let Some(custom) = cli_allowlist_path {
            custom
        } else if let Some(raw) =
            env::var_os("GEMINI_UNBOX_ALLOWLIST_PATH").filter(|s| !s.is_empty())
        {
            match raw.to_str() {
                Some(s) => expand_tilde(s),
                None => PathBuf::from(raw),
            }
        } else {
            config_dir().join("allowlist.json")
        };

        Self {
            allowed_roots,
            allowlist_path,
        }
    }

    /// Directory holding co-located runtime state files (`history.json`, `tickets.json`, `update.json`, `ui.json`).
    pub fn state_dir(&self) -> PathBuf {
        state_dir_for_allowlist(&self.allowlist_path)
    }

    pub fn effective_roots(&self) -> Vec<PathBuf> {
        let mut combined = self.allowed_roots.clone();
        if let Ok(cfg) = self.load_saved_config() {
            for r in cfg.allowed_roots {
                let expanded = expand_tilde(&r);
                let canon_or_raw = canonicalize_clean(&expanded).unwrap_or(expanded);
                if !combined
                    .iter()
                    .any(|existing| paths_equal(existing, &canon_or_raw))
                {
                    combined.push(canon_or_raw);
                }
            }
        }
        combined
    }

    pub fn display_roots(&self) -> Vec<String> {
        self.effective_roots()
            .iter()
            .map(|r| {
                canonicalize_clean(r)
                    .unwrap_or_else(|_| r.clone())
                    .display()
                    .to_string()
            })
            .collect()
    }

    pub fn load_saved_config(&self) -> Result<SavedConfig, String> {
        if !self.allowlist_path.exists() {
            return Ok(SavedConfig::default());
        }
        let mut cfg: SavedConfig = read_json_strict(&self.allowlist_path)?;
        cfg.disabled_builtins.retain(|row| !row.is_empty());
        cfg.allowed_roots.retain(|s| !s.trim().is_empty());
        cfg.allowed_prefixes.retain(|row| !row.is_empty());
        cfg.allowed_exact.retain(|row| !row.is_empty());
        Ok(cfg)
    }

    pub fn builtin_readonly_status(&self) -> (bool, Vec<Vec<String>>) {
        match self.load_saved_config() {
            Ok(cfg) => (cfg.builtin_readonly, cfg.disabled_builtins),
            Err(_) => (true, Vec::new()),
        }
    }

    pub fn set_builtin_readonly(&self, enabled: bool) -> Result<bool, String> {
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let changed = cfg.builtin_readonly != enabled;
            cfg.builtin_readonly = enabled;
            Ok(changed)
        })
    }

    pub fn reset_builtin_readonly(&self) -> Result<bool, String> {
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let changed = !cfg.builtin_readonly || !cfg.disabled_builtins.is_empty();
            cfg.builtin_readonly = true;
            cfg.disabled_builtins.clear();
            Ok(changed)
        })
    }

    /// Add a built-in command rule (e.g. `["cat"]` or `["git", "diff"]`) to `disabled_builtins`
    /// if `tokens` matches a built-in read-only command.
    pub fn disable_builtin_rule(
        &self,
        tokens: &[String],
    ) -> Result<Option<(bool, Vec<String>)>, String> {
        let Some(canon_builtin) = matching_builtin_rule_tokens(tokens) else {
            return Ok(None);
        };
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            if cfg
                .disabled_builtins
                .iter()
                .any(|existing| rules_equal_normalized(existing, &canon_builtin))
            {
                return Ok(Some((false, canon_builtin.clone())));
            }
            cfg.disabled_builtins.push(canon_builtin.clone());
            cfg.disabled_builtins.sort();
            Ok(Some((true, canon_builtin.clone())))
        })
    }

    pub fn saved_rules(&self) -> Vec<CommandRule> {
        let cfg = self.load_saved_config().unwrap_or_default();
        let mut out = Vec::with_capacity(cfg.allowed_prefixes.len() + cfg.allowed_exact.len());
        for tokens in cfg.allowed_prefixes {
            out.push(CommandRule {
                kind: RuleKind::Prefix,
                tokens,
            });
        }
        for tokens in cfg.allowed_exact {
            out.push(CommandRule {
                kind: RuleKind::Exact,
                tokens,
            });
        }
        out
    }

    pub fn ensure_allowlist_initialized(&self) -> Result<bool, String> {
        with_exclusive_lock(&self.allowlist_path, || {
            if self.allowlist_path.exists() {
                let _: SavedConfig = read_json_strict(&self.allowlist_path)?;
                return Ok(false);
            }
            write_json_atomic(&self.allowlist_path, &SavedConfig::default(), true)?;
            Ok(true)
        })
    }

    pub fn evaluate_command(&self, argv: &[String], cwd: &Path) -> Result<PolicyDecision, String> {
        validate_argv_basic(argv)?;
        let cfg = self.load_saved_config()?;
        let roots = self.effective_roots();
        let cwd_authorized = is_path_inside_roots(cwd, &roots);

        let mut check_roots = roots.clone();
        if !cwd_authorized {
            check_roots.push(cwd.to_path_buf());
        }

        let class = classify_argv(argv, cwd, &check_roots);

        let (exact_match, prefix_match, arg_check_slice): (
            Option<Vec<String>>,
            Option<Vec<String>>,
            &[String],
        ) = match &class {
            ArgvClassification::DynamicBlocked => (None, None, &argv[1..]),
            ArgvClassification::FixedRunnerTask { exact_tokens } => {
                let ex = cfg
                    .allowed_exact
                    .iter()
                    .find(|rule| tokens_match_exact(exact_tokens, rule))
                    .cloned();
                (ex, None, &exact_tokens[1..])
            }
            ArgvClassification::WorkspaceScript {
                normalized_argv, ..
            } => {
                let ex = cfg
                    .allowed_exact
                    .iter()
                    .find(|rule| tokens_match_exact(normalized_argv, rule))
                    .cloned();
                let pr = cfg
                    .allowed_prefixes
                    .iter()
                    .find(|prefix| tokens_match_prefix(normalized_argv, prefix))
                    .cloned();
                (ex, pr, &normalized_argv[1..])
            }
            ArgvClassification::StandardCli => {
                let ex = cfg
                    .allowed_exact
                    .iter()
                    .find(|rule| tokens_match_exact(argv, rule))
                    .cloned();
                let pr = cfg
                    .allowed_prefixes
                    .iter()
                    .find(|prefix| tokens_match_prefix(argv, prefix))
                    .cloned();
                (ex, pr, &argv[1..])
            }
        };

        let external_path_arg = find_external_path_arg(arg_check_slice, cwd, &check_roots);
        let allow_fast = !matches!(class, ArgvClassification::DynamicBlocked);

        let builtin_eval = if matches!(class, ArgvClassification::StandardCli) {
            evaluate_builtin_readonly(argv, cwd, cfg.builtin_readonly, &cfg.disabled_builtins)
        } else {
            BuiltinEval::NotApplicable
        };

        if cwd_authorized && allow_fast {
            if let Some(tokens) = exact_match {
                return Ok(PolicyDecision::FastPass(CommandRule {
                    kind: RuleKind::Exact,
                    tokens,
                }));
            }
            if let Some(ref tokens) = prefix_match
                && external_path_arg.is_none()
            {
                return Ok(PolicyDecision::FastPass(CommandRule {
                    kind: RuleKind::Prefix,
                    tokens: tokens.clone(),
                }));
            }
            if let BuiltinEval::Allowed(ref tokens) = builtin_eval
                && external_path_arg.is_none()
            {
                return Ok(PolicyDecision::FastPass(CommandRule {
                    kind: RuleKind::Builtin,
                    tokens: tokens.clone(),
                }));
            }
        }

        let builtin_allowed = matches!(builtin_eval, BuiltinEval::Allowed(_));
        let blocked_by_builtin_guard = matches!(builtin_eval, BuiltinEval::BlockedByGuard);
        let cmd_already_covered = allow_fast
            && (exact_match.is_some()
                || ((prefix_match.is_some() || builtin_allowed) && external_path_arg.is_none()));

        Ok(PolicyDecision::NeedsApproval {
            cwd_authorized,
            cmd_already_covered,
            external_path_arg,
            blocked_by_builtin_guard,
        })
    }

    pub fn apply_scope_rule(
        &self,
        cwd: &Path,
        authorize_cwd: bool,
        rule: &ScopeRule,
    ) -> Result<(), String> {
        if authorize_cwd {
            let root = suggest_workspace_root(cwd);
            let _ = self.add_allowed_root(&root.display().to_string())?;
        }
        match rule {
            ScopeRule::FolderOnly => Ok(()),
            ScopeRule::Prefix(prefix) => {
                let _ = self.add_allowlist_rule_in_dir(RuleKind::Prefix, prefix, Some(cwd))?;
                Ok(())
            }
            ScopeRule::Exact(exact) => {
                let _ = self.add_allowlist_rule_in_dir(RuleKind::Exact, exact, Some(cwd))?;
                Ok(())
            }
        }
    }

    pub fn add_allowlist_rule(
        &self,
        kind: RuleKind,
        tokens: &[String],
    ) -> Result<(bool, Vec<String>), String> {
        let cwd = env::current_dir().ok();
        self.add_allowlist_rule_in_dir(kind, tokens, cwd.as_deref())
    }

    pub fn add_allowlist_rule_in_dir(
        &self,
        kind: RuleKind,
        tokens: &[String],
        base_cwd: Option<&Path>,
    ) -> Result<(bool, Vec<String>), String> {
        if kind == RuleKind::Builtin {
            return Err("built-in rules are managed via set_builtin_readonly".to_string());
        }
        let canonical = canonicalize_and_validate_rule(kind, tokens, base_cwd)?;
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            if kind == RuleKind::Prefix {
                cfg.disabled_builtins
                    .retain(|dis| !rules_equal_normalized(dis, &canonical));
            }
            let list = match kind {
                RuleKind::Prefix | RuleKind::Builtin => &mut cfg.allowed_prefixes,
                RuleKind::Exact => &mut cfg.allowed_exact,
            };
            if list
                .iter()
                .any(|existing| rules_equal_normalized(existing, &canonical))
            {
                return Ok((false, canonical.clone()));
            }
            list.push(canonical.clone());
            list.sort();
            Ok((true, canonical.clone()))
        })
    }

    pub fn remove_allowlist_any(&self, tokens: &[String]) -> Result<bool, String> {
        let cwd = env::current_dir().ok();
        let target = normalize_tokens_for_revoke(tokens, cwd.as_deref())?;
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let before_p = cfg.allowed_prefixes.len();
            let before_e = cfg.allowed_exact.len();
            cfg.allowed_prefixes
                .retain(|existing| !rules_equal_normalized(existing, &target));
            cfg.allowed_exact
                .retain(|existing| !rules_equal_normalized(existing, &target));
            Ok(cfg.allowed_prefixes.len() != before_p || cfg.allowed_exact.len() != before_e)
        })
    }

    pub fn remove_allowlist_rule(&self, kind: RuleKind, tokens: &[String]) -> Result<bool, String> {
        if kind == RuleKind::Builtin {
            return Ok(self
                .disable_builtin_rule(tokens)?
                .map(|(added, _)| added)
                .unwrap_or(false));
        }
        let cwd = env::current_dir().ok();
        let target = normalize_tokens_for_revoke(tokens, cwd.as_deref())?;
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let list = match kind {
                RuleKind::Prefix | RuleKind::Builtin => &mut cfg.allowed_prefixes,
                RuleKind::Exact => &mut cfg.allowed_exact,
            };
            let before = list.len();
            list.retain(|existing| !rules_equal_normalized(existing, &target));
            Ok(list.len() != before)
        })
    }

    pub fn primary_promotion_rule(
        &self,
        argv: &[String],
        cwd: &Path,
    ) -> Result<Option<(ScopeRule, bool)>, String> {
        match self.evaluate_command(argv, cwd)? {
            PolicyDecision::FastPass(_) => Ok(None),
            PolicyDecision::NeedsApproval {
                cwd_authorized,
                cmd_already_covered,
                external_path_arg,
                blocked_by_builtin_guard,
            } => {
                let mut check_roots = self.effective_roots();
                if !cwd_authorized {
                    check_roots.push(cwd.to_path_buf());
                }
                let force_exact_scope = external_path_arg.is_some() || blocked_by_builtin_guard;
                Ok(primary_scope_rule(
                    argv,
                    cwd,
                    &check_roots,
                    cwd_authorized,
                    cmd_already_covered,
                    force_exact_scope,
                )
                .map(|rule| (rule, !cwd_authorized)))
            }
        }
    }

    pub fn add_allowed_root(&self, raw_dir: &str) -> Result<(bool, String), String> {
        let canon = resolve_and_check_safe_dir(raw_dir)?;
        let canon_str = canon.display().to_string();
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            if cfg
                .allowed_roots
                .iter()
                .any(|existing| paths_equal(&expand_tilde(existing), &canon))
            {
                return Ok((false, canon_str.clone()));
            }
            cfg.allowed_roots.push(canon_str.clone());
            cfg.allowed_roots.sort();
            Ok((true, canon_str.clone()))
        })
    }

    pub fn remove_allowed_root(&self, raw_dir: &str) -> Result<bool, String> {
        let expanded = expand_tilde(raw_dir);
        let target_canon = canonicalize_clean(&expanded).unwrap_or(expanded);
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let before = cfg.allowed_roots.len();
            cfg.allowed_roots.retain(|existing| {
                !paths_equal(&expand_tilde(existing), &target_canon) && existing != raw_dir.trim()
            });
            Ok(cfg.allowed_roots.len() != before)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::clean_canonical_string;
    use std::fs;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn workspace_confinement_and_escape_detection_work() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo_a");
        let repo_b = tmp.path().join("repo_b");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();
        let repo_a = canonicalize_clean(&repo_a).unwrap();
        let repo_b = canonicalize_clean(&repo_b).unwrap();
        let allowlist = tmp.path().join("allowlist.json");

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist,
        };

        // Non-builtin commands in untrusted repo: neither cwd_authorized nor cmd_already_covered
        assert!(matches!(
            policy
                .evaluate_command(&s(&["cargo", "test"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: false,
                ..
            }
        ));

        // Built-in read-only commands in untrusted repo: still blocked on cwd_authorized == false,
        // while recognizing cmd_already_covered == true so promotion only needs FolderOnly!
        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: true,
                ..
            }
        ));
        assert_eq!(
            policy
                .primary_promotion_rule(&s(&["ls", "-la"]), &repo_a)
                .unwrap(),
            Some((ScopeRule::FolderOnly, true))
        );

        policy
            .apply_scope_rule(&repo_a, true, &ScopeRule::Prefix(s(&["git"])))
            .unwrap();
        policy
            .apply_scope_rule(&repo_a, false, &ScopeRule::Prefix(s(&["rg"])))
            .unwrap();

        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status", "-sb"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(CommandRule {
                kind: RuleKind::Prefix,
                ..
            })
        ));

        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status"]), &repo_b)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: true,
                ..
            }
        ));

        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "-C../repo_b", "status"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                external_path_arg: Some(_),
                ..
            }
        ));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&repo_b, repo_a.join("escape_link")).unwrap();
            assert!(matches!(
                policy
                    .evaluate_command(&s(&["rg", "secret", "escape_link"]), &repo_a)
                    .unwrap(),
                PolicyDecision::NeedsApproval {
                    external_path_arg: Some(_),
                    ..
                }
            ));
        }
    }

    #[test]
    fn builtin_readonly_layer_flag_guards_and_sensitive_file_guards_work() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join("packages/worker")).unwrap();
        fs::create_dir_all(repo.join("certs")).unwrap();
        let repo = canonicalize_clean(&repo).unwrap();
        fs::write(repo.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
        fs::write(repo.join("packages/worker/.dev.vars"), "CF_TOKEN=xyz\n").unwrap();
        fs::write(repo.join("certs/prod.key"), "PRIVATE KEY\n").unwrap();

        let allowlist = tmp.path().join("allowlist.json");
        // Verify backward compatibility with legacy allowlist.json missing `builtin_readonly`
        fs::write(
            &allowlist,
            serde_json::to_string(&serde_json::json!({
                "version": 1,
                "allowed_roots": [repo.display().to_string()],
                "allowed_prefixes": []
            }))
            .unwrap(),
        )
        .unwrap();

        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: allowlist,
        };

        // 1. Safe invocations across all 4 built-in groups fast-pass with RuleKind::Builtin
        for safe_cmd in [
            &["ls"][..],
            &["ls", "-la", "packages"][..],
            &["eza", "--tree", "-L", "2"][..],
            &["tree"][..],
            &["tree.com"][..],
            &["tree", "-L", "2", "-a", "-I*.out"][..],
            &["pwd"][..],
            &["stat", "Cargo.toml"][..],
            &["file", "-ecdf", "Cargo.toml"][..],
            &["du", "-sh", "packages"][..],
            &["df", "-h"][..],
            &["which", "cargo"][..],
            &["WHERE.EXE", "git"][..],
            &["uname", "-a"][..],
            &["sw_vers"][..],
            &["cat", "Cargo.toml"][..],
            &["nl", "Cargo.toml"][..],
            &["head", "-n", "20", "Cargo.toml"][..],
            &["tail", "-n20", "Cargo.toml"][..],
            &["wc", "-l", "Cargo.toml"][..],
            &["diff", "-u", "Cargo.toml", "Cargo.toml"][..],
            &["cmp", "Cargo.toml", "Cargo.toml"][..],
            &["fc.exe", "Cargo.toml", "Cargo.toml"][..],
            &["shasum", "-a", "256", "Cargo.toml"][..],
            &["sha256sum", "Cargo.toml"][..],
            &["md5", "Cargo.toml"][..],
            &["rg", "--pretty", "demo", "Cargo.toml"][..],
            &["fd", "-tx", "-exml", "-Efixtures"][..],
            &["grep", "-rn", "demo", "Cargo.toml"][..],
            &["egrep", "demo", "Cargo.toml"][..],
            &["fgrep", "demo", "Cargo.toml"][..],
            &["findstr.exe", "demo", "Cargo.toml"][..],
            &["git", "status", "-sb"][..],
            &["git", "diff", "--stat"][..],
            &["git", "log", "-n", "5", "--oneline"][..],
            &["git", "show", "HEAD:Cargo.toml"][..],
            &["git", "grep", "-n", "-eTODO"][..],
            &["git", "ls-files"][..],
            &["git", "ls-tree", "HEAD"][..],
            &["git", "rev-parse", "--show-toplevel"][..],
            &["git", "describe", "--tags"][..],
            &["git", "blame", "Cargo.toml"][..],
            &["git", "branch"][..],
            &["git", "branch", "--show-current"][..],
            &["git", "branch", "-vv", "-a"][..],
        ] {
            let dec = policy.evaluate_command(&s(safe_cmd), &repo).unwrap();
            assert!(
                matches!(
                    dec,
                    PolicyDecision::FastPass(CommandRule {
                        kind: RuleKind::Builtin,
                        ..
                    })
                ),
                "expected builtin FastPass for {:?}, got {:?}",
                safe_cmd,
                dec
            );
        }

        // 2. Dangerous flags, clustered short flags, path-qualified binaries, and excluded tools MUST NOT fast-pass
        for blocked_cmd in [
            // Path-qualified binary impersonation
            &["./ls"][..],
            &["/tmp/fake/rg", "demo"][..],
            // FlagGuard blocks (standalone, attached, long, abbreviated long, and short-flag clusters)
            &["tree", "-o", "out.txt"][..],
            &["tree", "-ao", "out.txt"][..],
            &["tree", "--output=out.txt"][..],
            &["file", "-C"][..],
            &["file", "-bC"][..],
            &["file", "--comp"][..],
            &["file", "-f", "Cargo.toml"][..],
            &["du", "--files0-from=Cargo.toml"][..],
            &["du", "--files0=Cargo.toml"][..],
            &["where", "/R", ".", "cargo"][..],
            &["tail", "-f", "Cargo.toml"][..],
            &["tail", "-qf", "Cargo.toml"][..],
            &["tail", "--foll", "Cargo.toml"][..],
            &["wc", "--files0-from=Cargo.toml"][..],
            &["rg", "--pre", "sh", "Cargo.toml"][..],
            &["rg", "--pre=sh", "Cargo.toml"][..],
            &["rg", "--pre-glob=*.rs", "Cargo.toml"][..],
            &["rg", "-z", "demo"][..],
            &["fd", "-x", "rm"][..],
            &["fd", "-Hx", "rm"][..],
            &["fd", "-HIx", "sh"][..],
            &["fd", "--exec", "rm"][..],
            &["fd", "-X", "rm"][..],
            &["fd", "--exec-batch=rm"][..],
            &["findstr", "/F:Cargo.toml", "demo"][..],
            &["findstr", "/g:Cargo.toml", "Cargo.toml"][..],
            &["git", "diff", "--output=patch.diff"][..],
            &["git", "log", "--ext-diff"][..],
            &["git", "show", "--textconv"][..],
            &["git", "grep", "-O", "demo"][..],
            &["git", "grep", "-nO", "demo"][..],
            &["git", "branch", "feat/new"][..],
            &["git", "branch", "-D", "old"][..],
            // Sensitive workspace credential files
            &["cat", ".env"][..],
            &["head", "-n", "5", ".env.local"][..],
            &["cat", "packages/worker/.dev.vars"][..],
            &["rg", "TOKEN", ".npmrc"][..],
            &["cat", "certs/prod.key"][..],
            &["cat", "certs/ca.pem"][..],
            &["git", "show", "HEAD:.env"][..],
            &["git", "show", "origin/main:certs/prod.key"][..],
            // Intentionally excluded commands
            &["printenv"][..],
            &["uniq", "Cargo.toml", "out.toml"][..],
            &["find", ".", "-maxdepth", "1"][..],
            &["sed", "-n", "1p", "Cargo.toml"][..],
            &["sort", "Cargo.toml"][..],
            &["certutil", "-hashfile", "Cargo.toml"][..],
        ] {
            let dec = policy.evaluate_command(&s(blocked_cmd), &repo).unwrap();
            assert!(
                matches!(dec, PolicyDecision::NeedsApproval { .. }),
                "expected NeedsApproval for {:?}, got {:?}",
                blocked_cmd,
                dec
            );
        }

        // Symlink inside repo pointing to `.dev.vars` is also caught by canonical filename check!
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                repo.join("packages/worker/.dev.vars"),
                repo.join("harmless_notes.txt"),
            )
            .unwrap();
            assert!(matches!(
                policy
                    .evaluate_command(&s(&["cat", "harmless_notes.txt"]), &repo)
                    .unwrap(),
                PolicyDecision::NeedsApproval {
                    blocked_by_builtin_guard: true,
                    ..
                }
            ));
        }

        // 3. Guard-blocked commands ONLY derive Exact scope on promotion (never Prefix(["cat"]) / Prefix(["tree"]))
        for exact_only_cmd in [
            &["cat", ".env"][..],
            &["tree", "-o", "out.txt"][..],
            &["git", "branch", "feat/new"][..],
        ] {
            let (promo, _) = policy
                .primary_promotion_rule(&s(exact_only_cmd), &repo)
                .unwrap()
                .expect("should derive Exact promotion scope");
            assert_eq!(promo, ScopeRule::Exact(s(exact_only_cmd)));
        }

        // 4. Per-command disable (`disable_builtin_rule`), global toggle, and reset work cleanly
        assert_eq!(
            policy.disable_builtin_rule(&s(&["cat"])).unwrap(),
            Some((true, s(&["cat"])))
        );
        assert!(matches!(
            policy
                .evaluate_command(&s(&["cat", "Cargo.toml"]), &repo)
                .unwrap(),
            PolicyDecision::NeedsApproval { .. }
        ));
        assert!(matches!(
            policy.evaluate_command(&s(&["ls", "-la"]), &repo).unwrap(),
            PolicyDecision::FastPass(_)
        ));

        assert!(policy.set_builtin_readonly(false).unwrap());
        assert!(matches!(
            policy.evaluate_command(&s(&["ls", "-la"]), &repo).unwrap(),
            PolicyDecision::NeedsApproval { .. }
        ));

        assert!(policy.reset_builtin_readonly().unwrap());
        assert!(matches!(
            policy
                .evaluate_command(&s(&["cat", "Cargo.toml"]), &repo)
                .unwrap(),
            PolicyDecision::FastPass(CommandRule {
                kind: RuleKind::Builtin,
                ..
            })
        ));
    }

    #[test]
    fn scope_rule_serde_and_syntactic_derivation_work() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = canonicalize_clean(tmp.path()).unwrap();
        let roots = vec![repo.clone()];

        for rule in [
            ScopeRule::FolderOnly,
            ScopeRule::Prefix(s(&["cargo", "check"])),
            ScopeRule::Exact(s(&["rustc", "--version"])),
        ] {
            let json = serde_json::to_string(&rule).unwrap();
            let back: ScopeRule = serde_json::from_str(&json).unwrap();
            assert_eq!(back, rule);
        }

        assert_eq!(
            primary_scope_rule(
                &s(&["cargo", "check", "--all-targets"]),
                &repo,
                &roots,
                false,
                false,
                false
            ),
            Some(ScopeRule::Prefix(s(&["cargo", "check"])))
        );
        assert_eq!(
            primary_scope_rule(&s(&["ls", "-la"]), &repo, &roots, true, false, false),
            Some(ScopeRule::Prefix(s(&["ls"])))
        );
        assert_eq!(
            primary_scope_rule(
                &s(&["rustc", "--version"]),
                &repo,
                &roots,
                true,
                false,
                false
            ),
            Some(ScopeRule::Exact(s(&["rustc", "--version"])))
        );
    }

    #[test]
    fn inline_shells_and_bare_interpreters_blocked_while_workspace_scripts_and_runners_work() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo_a");
        let repo_b = tmp.path().join("repo_b");
        fs::create_dir_all(repo_a.join("scripts")).unwrap();
        fs::create_dir_all(repo_b.join("scripts")).unwrap();
        let repo_a = canonicalize_clean(&repo_a).unwrap();
        let repo_b = canonicalize_clean(&repo_b).unwrap();

        let script_sh_a = repo_a.join("scripts").join("deploy.sh");
        let script_py_a = repo_a.join("scripts").join("gen.py");
        let script_py_b = repo_b.join("scripts").join("gen.py");
        fs::write(&script_sh_a, "#!/bin/sh\necho ok\n").unwrap();
        fs::write(&script_py_a, "print('a')\n").unwrap();
        fs::write(&script_py_b, "print('b')\n").unwrap();

        let policy = PolicyConfig {
            allowed_roots: vec![repo_a.clone(), repo_b.clone()],
            allowlist_path: tmp.path().join("allowlist.json"),
        };

        // 1. Bare shells, inline code (-c / -e / -m), nonexistent scripts, and wrappers NEVER allowlist
        for blocked in [
            &["sh"][..],
            &["python3"][..],
            &["/bin/zsh", "-c", "echo hi"][..],
            &["python3", "-c", "import os"][..],
            &["python3", "-m", "http.server"][..],
            &["node", "-e", "process.exit(0)"][..],
            &["sh", "missing_file.sh"][..],
            &["./missing_deploy.sh"][..],
            &["cmd.exe", "/c", "dir"][..],
            &["pwsh", "-Command", "Get-ChildItem"][..],
            &["env", "FOO=1", "cargo", "test"][..],
            &["sudo", "ls"][..],
        ] {
            let argv = s(blocked);
            assert!(
                policy
                    .primary_promotion_rule(&argv, &repo_a)
                    .unwrap()
                    .is_none(),
                "expected blocked: {:?}",
                argv
            );
            assert!(policy.add_allowlist_rule(RuleKind::Prefix, &argv).is_err());
        }

        // 2. Concrete workspace Python & Shell script files pin to canonical path & isolate across repos
        let (py_rule, _) = policy
            .primary_promotion_rule(&s(&["python3", "scripts/gen.py", "--fast"]), &repo_a)
            .unwrap()
            .expect("workspace python script should derive rule");
        assert_eq!(
            py_rule,
            ScopeRule::Prefix(vec![
                "python3".to_string(),
                script_py_a.display().to_string()
            ])
        );
        policy.apply_scope_rule(&repo_a, false, &py_rule).unwrap();

        // Fast-passes in repo_a with any internal flags/args, whether relative or `./`
        assert!(matches!(
            policy
                .evaluate_command(&s(&["python3", "./scripts/gen.py", "--check"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(_)
        ));
        // NEVER cross-matches same-named `scripts/gen.py` inside repo_b!
        assert!(matches!(
            policy
                .evaluate_command(&s(&["python3", "scripts/gen.py", "--check"]), &repo_b)
                .unwrap(),
            PolicyDecision::NeedsApproval { .. }
        ));

        // Direct `./scripts/deploy.sh` also pins cleanly
        let (sh_rule, _) = policy
            .primary_promotion_rule(&s(&["./scripts/deploy.sh", "--prod"]), &repo_a)
            .unwrap()
            .expect("workspace shell script should derive rule");
        policy.apply_scope_rule(&repo_a, false, &sh_rule).unwrap();
        assert!(matches!(
            policy
                .evaluate_command(&s(&["scripts/deploy.sh", "--dry-run"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(_)
        ));

        // 3. Task / package runners (`uv run pytest`, `npx tsc --noEmit`) allow Exact rules ONLY
        let (uv_rule, _) = policy
            .primary_promotion_rule(&s(&["uv", "run", "pytest"]), &repo_a)
            .unwrap()
            .expect("fixed uv run task should derive Exact rule");
        assert_eq!(uv_rule, ScopeRule::Exact(s(&["uv", "run", "pytest"])));
        assert!(
            policy
                .add_allowlist_rule(RuleKind::Prefix, &s(&["uv", "run", "pytest"]))
                .is_err()
        );
        policy.apply_scope_rule(&repo_a, false, &uv_rule).unwrap();
        assert!(matches!(
            policy
                .evaluate_command(&s(&["uv", "run", "pytest"]), &repo_a)
                .unwrap(),
            PolicyDecision::FastPass(CommandRule {
                kind: RuleKind::Exact,
                ..
            })
        ));
        assert!(matches!(
            policy
                .evaluate_command(&s(&["uv", "run", "pytest", "-k", "other"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval { .. }
        ));
    }

    #[test]
    fn windows_unc_and_suffix_normalization_works() {
        assert_eq!(normalize_program_name("Git.EXE"), "git");
        assert_eq!(normalize_program_name("npm.CMD"), "npm");
        assert_eq!(
            clean_canonical_string(r"\\?\C:\Users\alice\projects\repo"),
            r"C:\Users\alice\projects\repo"
        );
        assert_eq!(
            clean_canonical_string(r"\\?\UNC\server\share\repo"),
            r"\\server\share\repo"
        );
        assert!(validate_argv_basic(&s(&["git status"])).is_err());
    }
}
