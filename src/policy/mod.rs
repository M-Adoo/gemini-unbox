//! Layer 1: Zero-assumption workspace & command policy store (`allowlist.json`).
//!
//! Organized into focused submodules:
//! - `rules`: Unified `CommandRule` / `ScopeRule`, executable normalization, interpreter guardrails.
//! - `workspace`: Protected OS/credential directory blocking and external path / symlink escape checks.

pub mod rules;
pub mod workspace;

pub use rules::{
    CommandRule, RuleKind, ScopeRule, is_path_qualified, is_script_or_shell_argv,
    normalize_program_name, primary_scope_rule, validate_argv_basic,
};
pub use workspace::resolve_and_check_safe_dir;

use crate::fs_store::{
    read_json_strict, update_json_locked, with_exclusive_lock, write_json_atomic,
};
use crate::paths::{
    canonicalize_clean, config_dir, expand_tilde, paths_equal, state_dir_for_allowlist,
};
use rules::{
    canonicalize_rule_tokens, rules_equal_normalized, tokens_match_exact, tokens_match_prefix,
};
use serde::{Deserialize, Serialize};
use std::env;
use std::path::{Path, PathBuf};
use workspace::{find_external_path_arg, is_path_inside_roots};

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone)]
pub enum PolicyDecision {
    FastPass(CommandRule),
    NeedsApproval {
        cwd_authorized: bool,
        cmd_already_covered: bool,
        external_path_arg: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedConfig {
    #[serde(default = "default_version")]
    pub version: u32,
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
            allowed_roots: Vec::new(),
            allowed_prefixes: Vec::new(),
            allowed_exact: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PolicyConfig {
    /// Optional static CLI / env root overrides (`--root` or `GEMINI_UNBOX_ALLOWED_ROOTS`).
    /// Empty by default — zero directories or commands are ever pre-assumed.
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
        cfg.allowed_roots.retain(|s| !s.trim().is_empty());
        cfg.allowed_prefixes.retain(|row| !row.is_empty());
        cfg.allowed_exact.retain(|row| !row.is_empty());
        Ok(cfg)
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
        let script_or_shell = is_script_or_shell_argv(argv);

        let exact_match = if script_or_shell {
            None
        } else {
            cfg.allowed_exact
                .iter()
                .find(|rule| tokens_match_exact(argv, rule))
                .cloned()
        };

        let prefix_match = if script_or_shell {
            None
        } else {
            cfg.allowed_prefixes
                .iter()
                .find(|prefix| tokens_match_prefix(argv, prefix))
                .cloned()
        };

        let mut check_roots = roots.clone();
        if !cwd_authorized {
            check_roots.push(cwd.to_path_buf());
        }
        let external_path_arg = find_external_path_arg(&argv[1..], cwd, &check_roots);

        if cwd_authorized && !script_or_shell {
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
        }

        let cmd_already_covered = !script_or_shell
            && (exact_match.is_some() || (prefix_match.is_some() && external_path_arg.is_none()));

        Ok(PolicyDecision::NeedsApproval {
            cwd_authorized,
            cmd_already_covered,
            external_path_arg,
        })
    }

    pub fn apply_scope_rule(
        &self,
        cwd: &Path,
        authorize_cwd: bool,
        rule: &ScopeRule,
    ) -> Result<(), String> {
        if authorize_cwd {
            let _ = self.add_allowed_root(&cwd.display().to_string())?;
        }
        match rule {
            ScopeRule::FolderOnly => Ok(()),
            ScopeRule::Prefix(prefix) => {
                let _ = self.add_allowlist_rule(RuleKind::Prefix, prefix)?;
                Ok(())
            }
            ScopeRule::Exact(exact) => {
                let _ = self.add_allowlist_rule(RuleKind::Exact, exact)?;
                Ok(())
            }
        }
    }

    pub fn add_allowlist_rule(
        &self,
        kind: RuleKind,
        tokens: &[String],
    ) -> Result<(bool, Vec<String>), String> {
        let canonical = canonicalize_rule_tokens(tokens)?;
        if is_script_or_shell_argv(&canonical) {
            return Err(
                "shells, script interpreters, and dynamic script runners cannot be permanently allowlisted; approve per run with Allow Once"
                    .to_string(),
            );
        }
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let list = match kind {
                RuleKind::Prefix => &mut cfg.allowed_prefixes,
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
        let target = canonicalize_rule_tokens(tokens)?;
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
        let target = canonicalize_rule_tokens(tokens)?;
        update_json_locked(&self.allowlist_path, true, |cfg: &mut SavedConfig| {
            cfg.version = 1;
            let list = match kind {
                RuleKind::Prefix => &mut cfg.allowed_prefixes,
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
            } => Ok(primary_scope_rule(
                argv,
                cwd_authorized,
                cmd_already_covered,
                external_path_arg.is_some(),
            )
            .map(|rule| (rule, !cwd_authorized))),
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
    fn zero_assumption_policy_and_escape_detection_work() {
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

        assert!(matches!(
            policy
                .evaluate_command(&s(&["git", "status"]), &repo_a)
                .unwrap(),
            PolicyDecision::NeedsApproval {
                cwd_authorized: false,
                cmd_already_covered: false,
                ..
            }
        ));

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
    fn scope_rule_serde_and_syntactic_derivation_work() {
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
                false,
                false,
                false
            ),
            Some(ScopeRule::Prefix(s(&["cargo", "check"])))
        );
        assert_eq!(
            primary_scope_rule(&s(&["ls", "-la"]), true, false, false),
            Some(ScopeRule::Prefix(s(&["ls"])))
        );
        assert_eq!(
            primary_scope_rule(&s(&["rustc", "--version"]), true, false, false),
            Some(ScopeRule::Exact(s(&["rustc", "--version"])))
        );
    }

    #[test]
    fn shells_and_script_interpreters_never_offer_or_save_always_allow() {
        for blocked in [
            &["sh", "build.sh"][..],
            &["/bin/zsh", "-c", "echo hi"][..],
            &["python3", "-m", "http.server"][..],
            &["node", "index.js"][..],
            &["npx", "create-vite"][..],
            &["uv", "run", "main.py"][..],
            &["./deploy.sh"][..],
            &["cmd.exe", "/c", "dir"][..],
            &["pwsh", "-File", "setup.ps1"][..],
            &["env", "FOO=1", "cargo", "test"][..],
        ] {
            let argv = s(blocked);
            assert!(is_script_or_shell_argv(&argv));
            assert!(primary_scope_rule(&argv, true, false, false).is_none());
        }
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
