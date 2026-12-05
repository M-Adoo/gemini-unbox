//! Layer 1: Built-in cross-platform safe read-only command layer, dangerous flag clustering
//! guard (`FlagGuard`), and workspace sensitive credential filename guard.
//!
//! Security model (all 5 gates required for a built-in `FastPass`):
//! 1. `SavedConfig.builtin_readonly` is `true` (default) and the rule is not in `disabled_builtins`.
//! 2. `argv[0]` is a bare program name (`!is_path_qualified`), never `./ls` or `/tmp/fake/rg`.
//! 3. `cwd` is inside an authorized workspace root (`cwd_authorized == true`).
//! 4. Zero external path or symlink escape arguments (`find_external_path_arg == None`).
//! 5. Passes both the command's `FlagGuard` (blocking write/exec/hang switches including bundled
//!    short flags like `tree -ao` or `fd -Hx`) and `has_sensitive_credential_arg` (requiring manual
//!    confirmation before reading `.env`, `.env.*`, `.dev.vars`, `*.pem`, `*.key`, etc.).

use super::rules::{is_path_qualified, normalize_program_name, tokens_match_prefix};
use super::workspace::extract_candidate_path_str;
use crate::paths::canonicalize_clean;
use std::path::Path;

/// Per-command parameter filter blocking write, code-execution, external file-list, or hang flags.
#[derive(Debug, Clone, Copy)]
pub struct FlagGuard {
    /// Long flags blocked on exact match (`--pre`) or `=`-attached value (`--pre=sh`).
    pub blocked_long: &'static [&'static str],
    /// Long flag prefixes blocked including unambiguous GNU `getopt_long` abbreviations (`--files0`).
    pub blocked_long_prefixes: &'static [&'static str],
    /// Short option characters blocked standalone (`-x`), attached (`-oout`), or in boolean clusters (`-Hx`).
    pub blocked_short: &'static [char],
    /// Safe short options that consume the rest of the token as their argument value (e.g. `fd -tx`, `fd -exml`).
    pub value_taking_short: &'static [char],
    /// Case-insensitive Windows `/` option prefixes blocked (e.g. `where /r`, `findstr /f:`).
    pub blocked_slash_ci: &'static [&'static str],
    /// Optional strict allowlist for every trailing argument after the matched prefix (e.g. `git branch`).
    pub allowed_args_only: Option<&'static [&'static str]>,
}

impl FlagGuard {
    pub const NONE: Self = Self {
        blocked_long: &[],
        blocked_long_prefixes: &[],
        blocked_short: &[],
        value_taking_short: &[],
        blocked_slash_ci: &[],
        allowed_args_only: None,
    };

    pub fn allows(&self, tail_args: &[String]) -> bool {
        if let Some(allowed) = self.allowed_args_only {
            return tail_args.iter().all(|arg| allowed.contains(&arg.as_str()));
        }

        for raw in tail_args {
            let arg = raw.trim();
            if arg.is_empty() {
                continue;
            }

            if !self.blocked_slash_ci.is_empty() && arg.starts_with('/') {
                let lower = arg.to_ascii_lowercase();
                for pat in self.blocked_slash_ci {
                    if let Some(stem) = pat.strip_suffix(':') {
                        if lower == stem || lower.starts_with(pat) {
                            return false;
                        }
                    } else if lower == *pat || lower.starts_with(&format!("{}:", pat)) {
                        return false;
                    }
                }
            }

            if arg.starts_with("--") && arg.len() > 2 {
                for bl in self.blocked_long {
                    if arg == *bl
                        || (arg.starts_with(bl) && arg.as_bytes().get(bl.len()) == Some(&b'='))
                    {
                        return false;
                    }
                }
                for pref in self.blocked_long_prefixes {
                    if arg.starts_with(pref) {
                        return false;
                    }
                }
                continue;
            }

            if !self.blocked_short.is_empty()
                && let Some(cluster) = arg.strip_prefix('-')
                && !cluster.is_empty()
                && !cluster.starts_with('-')
            {
                for ch in cluster.chars() {
                    if self.blocked_short.contains(&ch) {
                        return false;
                    }
                    if self.value_taking_short.contains(&ch) {
                        // Remaining characters in this token belong to this option's value
                        // (e.g. `fd -tx`, `fd -exml`, `tree -I*.out`, `git grep -eTODO`).
                        break;
                    }
                }
            }
        }

        true
    }
}

/// Static specification of one built-in safe read-only command or subcommand.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinReadonlySpec {
    /// Normalized leading tokens (`&["ls"]` or `&["git", "status"]`).
    pub tokens: &'static [&'static str],
    pub guard: FlagGuard,
}

const GIT_DIFF_LOG_SHOW_GUARD: FlagGuard = FlagGuard {
    blocked_long: &["--output", "--ext-diff", "--textconv"],
    blocked_long_prefixes: &["--output="],
    blocked_short: &[],
    value_taking_short: &[],
    blocked_slash_ci: &[],
    allowed_args_only: None,
};

const GIT_BRANCH_READONLY_ARGS: &[&str] = &[
    "--show-current",
    "-a",
    "--all",
    "-r",
    "--remotes",
    "-v",
    "-vv",
    "--verbose",
    "--list",
    "-l",
    "--color",
    "--no-color",
    "--color=always",
    "--color=never",
    "--color=auto",
    "--abbrev",
    "--no-abbrev",
];

/// Complete cross-platform table of built-in read-only commands across 4 groups.
pub const BUILTIN_READONLY_SPECS: &[BuiltinReadonlySpec] = &[
    // Group 1: Directory browsing & file metadata
    BuiltinReadonlySpec {
        tokens: &["ls"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["eza"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["tree"],
        guard: FlagGuard {
            blocked_long: &["--output"],
            blocked_long_prefixes: &["--output="],
            blocked_short: &['o'],
            value_taking_short: &['L', 'I', 'P', 'H', 'T'],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["pwd"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["stat"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["file"],
        guard: FlagGuard {
            blocked_long: &["--compile", "--files-from", "--magic-file"],
            blocked_long_prefixes: &["--comp", "--files-f", "--magic-f"],
            blocked_short: &['C', 'f', 'm'],
            value_taking_short: &['F', 'e', 'P'],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["du"],
        guard: FlagGuard {
            blocked_long: &["--files0-from"],
            blocked_long_prefixes: &["--files0"],
            blocked_short: &[],
            value_taking_short: &[],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["df"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["which"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["where"],
        guard: FlagGuard {
            blocked_long: &[],
            blocked_long_prefixes: &[],
            blocked_short: &[],
            value_taking_short: &[],
            blocked_slash_ci: &["/r"],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["uname"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["sw_vers"],
        guard: FlagGuard::NONE,
    },
    // Group 2: Text viewing, line/byte counting, diffs & checksums
    BuiltinReadonlySpec {
        tokens: &["cat"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["nl"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["head"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["tail"],
        guard: FlagGuard {
            blocked_long: &["--follow"],
            blocked_long_prefixes: &["--foll"],
            blocked_short: &['f', 'F'],
            value_taking_short: &['n', 'c', 'b', 's'],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["wc"],
        guard: FlagGuard {
            blocked_long: &["--files0-from"],
            blocked_long_prefixes: &["--files0"],
            blocked_short: &[],
            value_taking_short: &[],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["diff"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["cmp"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["fc"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["shasum"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["sha256sum"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["md5"],
        guard: FlagGuard::NONE,
    },
    // Group 3: High-speed code & text search
    BuiltinReadonlySpec {
        tokens: &["rg"],
        guard: FlagGuard {
            blocked_long: &["--pre", "--pre-glob", "--search-zip"],
            blocked_long_prefixes: &[],
            blocked_short: &['z'],
            value_taking_short: &[
                'e', 'f', 'g', 't', 'T', 'A', 'B', 'C', 'm', 'M', 'j', 'E', 'd',
            ],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["fd"],
        guard: FlagGuard {
            blocked_long: &["--exec", "--exec-batch"],
            blocked_long_prefixes: &[],
            blocked_short: &['x', 'X'],
            value_taking_short: &['d', 't', 'e', 'E', 'c', 'j', 'S', 'o'],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["grep"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["egrep"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["fgrep"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["findstr"],
        guard: FlagGuard {
            blocked_long: &[],
            blocked_long_prefixes: &[],
            blocked_short: &[],
            value_taking_short: &[],
            blocked_slash_ci: &["/f:", "/g:"],
            allowed_args_only: None,
        },
    },
    // Group 4: Git read-only status, history & object queries
    BuiltinReadonlySpec {
        tokens: &["git", "status"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "diff"],
        guard: GIT_DIFF_LOG_SHOW_GUARD,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "log"],
        guard: GIT_DIFF_LOG_SHOW_GUARD,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "show"],
        guard: GIT_DIFF_LOG_SHOW_GUARD,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "grep"],
        guard: FlagGuard {
            blocked_long: &["--open-files-in-pager"],
            blocked_long_prefixes: &["--open-files-in-pager="],
            blocked_short: &['O'],
            value_taking_short: &['e', 'f', 'A', 'B', 'C', 'm', 'G'],
            blocked_slash_ci: &[],
            allowed_args_only: None,
        },
    },
    BuiltinReadonlySpec {
        tokens: &["git", "ls-files"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "ls-tree"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "rev-parse"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "describe"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "blame"],
        guard: FlagGuard::NONE,
    },
    BuiltinReadonlySpec {
        tokens: &["git", "branch"],
        guard: FlagGuard {
            blocked_long: &[],
            blocked_long_prefixes: &[],
            blocked_short: &[],
            value_taking_short: &[],
            blocked_slash_ci: &[],
            allowed_args_only: Some(GIT_BRANCH_READONLY_ARGS),
        },
    },
];

/// Outcome of evaluating `argv` against the built-in read-only table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuiltinEval {
    /// Matched an enabled built-in rule and passed both `FlagGuard` and sensitive-file guard.
    Allowed(Vec<String>),
    /// Matched a built-in command prefix, but blocked by `FlagGuard` or sensitive-file guard
    /// (must require manual approval and only ever derive `ScopeRule::Exact` on promotion).
    BlockedByGuard,
    /// Not covered by the built-in layer (or built-in layer / specific rule disabled by user).
    NotApplicable,
}

fn find_matching_spec(argv: &[String]) -> Option<&'static BuiltinReadonlySpec> {
    if argv.is_empty() {
        return None;
    }
    let raw0 = argv[0].trim();
    if raw0.is_empty() || is_path_qualified(raw0) {
        return None;
    }
    let norm0 = normalize_program_name(raw0);

    BUILTIN_READONLY_SPECS.iter().find(|spec| {
        if argv.len() < spec.tokens.len() || norm0 != spec.tokens[0] {
            return false;
        }
        argv[1..spec.tokens.len()]
            .iter()
            .zip(&spec.tokens[1..])
            .all(|(a, b)| a == b)
    })
}

pub fn is_spec_disabled(spec: &BuiltinReadonlySpec, disabled_builtins: &[Vec<String>]) -> bool {
    let spec_vec: Vec<String> = spec.tokens.iter().map(|s| (*s).to_string()).collect();
    disabled_builtins
        .iter()
        .any(|dis| tokens_match_prefix(&spec_vec, dis))
}

/// Return the canonical built-in token list if `tokens` names a built-in rule (or `"git"` group).
pub fn matching_builtin_rule_tokens(tokens: &[String]) -> Option<Vec<String>> {
    if tokens.is_empty() || is_path_qualified(tokens[0].trim()) {
        return None;
    }
    let norm0 = normalize_program_name(&tokens[0]);
    if norm0 == "git" && tokens.len() == 1 {
        return Some(vec!["git".to_string()]);
    }
    for spec in BUILTIN_READONLY_SPECS {
        if tokens.len() >= spec.tokens.len()
            && norm0 == spec.tokens[0]
            && tokens[1..spec.tokens.len()]
                .iter()
                .zip(&spec.tokens[1..])
                .all(|(a, b)| a == b)
        {
            return Some(spec.tokens.iter().map(|s| (*s).to_string()).collect());
        }
    }
    None
}

/// Human-readable active built-in command names (excluding `disabled_builtins` when enabled).
pub fn active_builtin_command_names(
    builtin_enabled: bool,
    disabled_builtins: &[Vec<String>],
) -> Vec<String> {
    if !builtin_enabled {
        return Vec::new();
    }
    BUILTIN_READONLY_SPECS
        .iter()
        .filter(|spec| !is_spec_disabled(spec, disabled_builtins))
        .map(|spec| spec.tokens.join(" "))
        .collect()
}

/// Evaluate `argv` against the built-in read-only table, `FlagGuard`, and sensitive secret-file guard.
pub fn evaluate_builtin_readonly(
    argv: &[String],
    cwd: &Path,
    builtin_enabled: bool,
    disabled_builtins: &[Vec<String>],
) -> BuiltinEval {
    if !builtin_enabled {
        return BuiltinEval::NotApplicable;
    }
    let Some(spec) = find_matching_spec(argv) else {
        return BuiltinEval::NotApplicable;
    };
    if is_spec_disabled(spec, disabled_builtins) {
        return BuiltinEval::NotApplicable;
    }

    let tail_args = &argv[spec.tokens.len()..];
    if !spec.guard.allows(tail_args) || has_sensitive_credential_arg(&argv[1..], cwd) {
        return BuiltinEval::BlockedByGuard;
    }

    BuiltinEval::Allowed(spec.tokens.iter().map(|s| (*s).to_string()).collect())
}

/// Detect whether any CLI argument references a local secret/key file inside the workspace
/// (`.env`, `.env.*`, `.dev.vars`, `.npmrc`, `.pypirc`, `.netrc`, SSH private keys, `*.pem`, `*.key`, `*.p12`, `*.pfx`).
pub fn has_sensitive_credential_arg(args: &[String], cwd: &Path) -> bool {
    for raw_arg in args {
        let Some(candidate) = extract_candidate_path_str(raw_arg) else {
            continue;
        };
        if path_str_touches_sensitive_file(candidate) {
            return true;
        }
        // Also resolve relative symlinks inside `cwd` so `cat link_to_env` cannot bypass basename check
        if !candidate.starts_with('-')
            && let Ok(canon) = canonicalize_clean(&cwd.join(candidate))
            && let Some(file_name) = canon.file_name().and_then(|n| n.to_str())
            && is_sensitive_secret_filename(file_name)
        {
            return true;
        }
    }
    false
}

fn path_str_touches_sensitive_file(raw: &str) -> bool {
    // Include ':' to catch Git revision-path specs like `git show HEAD:.env` or `HEAD:certs/server.key`.
    for seg in raw.rsplit(['/', '\\', ':']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        if is_sensitive_secret_filename(seg) {
            return true;
        }
        break;
    }
    false
}

fn is_sensitive_secret_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        ".env"
            | ".dev.vars"
            | ".npmrc"
            | ".pypirc"
            | ".netrc"
            | ".pgpass"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    ) {
        return true;
    }
    if lower.starts_with(".env.") {
        return true;
    }
    for ext in [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".kdbx",
        ".jks",
        ".keystore",
        ".dev.vars",
    ] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn flag_guard_blocks_double_dash_smuggling_attached_values_and_git_group_mute() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();

        // Fail-closed even after `--` so options cannot be smuggled to tools that ignore `--`
        assert_eq!(
            evaluate_builtin_readonly(&s(&["tree", "--", "-o", "out.txt"]), cwd, true, &[]),
            BuiltinEval::BlockedByGuard
        );
        assert_eq!(
            evaluate_builtin_readonly(&s(&["tree", "-oout.txt"]), cwd, true, &[]),
            BuiltinEval::BlockedByGuard
        );
        assert_eq!(
            evaluate_builtin_readonly(&s(&["fd", "-xrm"]), cwd, true, &[]),
            BuiltinEval::BlockedByGuard
        );
        assert_eq!(
            evaluate_builtin_readonly(&s(&["rg", "--", "--pre=sh"]), cwd, true, &[]),
            BuiltinEval::BlockedByGuard
        );

        // `rg --pretty` must NOT collide with `--pre`
        assert_eq!(
            evaluate_builtin_readonly(&s(&["rg", "--pretty", "needle"]), cwd, true, &[]),
            BuiltinEval::Allowed(s(&["rg"]))
        );

        // Disabling `["git"]` mutes all Git built-in subcommands while keeping `ls` active
        let muted_git = vec![s(&["git"])];
        assert_eq!(
            evaluate_builtin_readonly(&s(&["git", "status"]), cwd, true, &muted_git),
            BuiltinEval::NotApplicable
        );
        assert_eq!(
            evaluate_builtin_readonly(&s(&["ls", "-la"]), cwd, true, &muted_git),
            BuiltinEval::Allowed(s(&["ls"]))
        );
    }

    #[test]
    fn sensitive_credential_guard_catches_all_secret_filenames_and_git_revs() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path();

        for secret_arg in [
            ".env",
            ".env.production",
            "apps/web/.env.staging",
            ".dev.vars",
            "workers/auth/.dev.vars",
            ".npmrc",
            ".pypirc",
            ".netrc",
            "id_ed25519",
            "certs/tls.pem",
            "certs/private.key",
            "bundle.p12",
            "cert.pfx",
            "HEAD:.env",
            "main:workers/api/.dev.vars",
            "--file=.env.local",
        ] {
            assert!(
                has_sensitive_credential_arg(&[secret_arg.to_string()], cwd),
                "expected sensitive guard match for '{}'",
                secret_arg
            );
        }

        for benign_arg in [
            "Cargo.toml",
            "src/env_bridge.rs",
            "README.md",
            "HEAD:src/main.rs",
            "--format=%H",
        ] {
            assert!(
                !has_sensitive_credential_arg(&[benign_arg.to_string()], cwd),
                "unexpected sensitive guard match for '{}'",
                benign_arg
            );
        }
    }
}
