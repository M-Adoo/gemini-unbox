//! Layer 1: Secure host environment override store (`env.json`).
//!
//! Stored atomically with `0600` owner-only permissions inside `paths::config_dir()`.
//! Supports command-scoped variables (`--for <program>`) so tokens never leak across binaries.

use crate::fs_store::{read_json_strict, with_exclusive_lock, write_json_atomic};
use crate::paths::config_dir;
use crate::policy::normalize_program_name;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Environment variables that alter dynamic library loading, startup script hooks,
/// command wrappers, or `gemini-unbox`'s own security configuration.
const BLOCKED_ENV_KEYS: &[&str] = &[
    "PATH",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONHOME",
    "PYTHONEXECUTABLE",
    "NODE_OPTIONS",
    "NODE_PATH",
    "RUBYOPT",
    "RUBYLIB",
    "PERL5OPT",
    "PERL5LIB",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "PROMPT_COMMAND",
    "IFS",
    "CDPATH",
    "GLOBIGNORE",
    "SHELLOPTS",
    "BASHOPTS",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_EXEC_PATH",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
];

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EnvBridgeDoc {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    global_env: BTreeMap<String, String>,
    #[serde(default)]
    scoped_env: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default)]
pub struct EnvBridge {
    pub global_env: BTreeMap<String, String>,
    pub scoped_env: BTreeMap<String, BTreeMap<String, String>>,
}

pub fn default_env_bridge_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("GEMINI_UNBOX_ENV_PATH").filter(|s| !s.is_empty()) {
        return match custom.to_str() {
            Some(s) => crate::paths::expand_tilde(s),
            None => PathBuf::from(custom),
        };
    }
    config_dir().join("env.json")
}

pub fn env_bridge_path_for(policy: &crate::policy::PolicyConfig) -> PathBuf {
    if let Some(custom) = std::env::var_os("GEMINI_UNBOX_ENV_PATH").filter(|s| !s.is_empty()) {
        return match custom.to_str() {
            Some(s) => crate::paths::expand_tilde(s),
            None => PathBuf::from(custom),
        };
    }
    policy.state_dir().join("env.json")
}

impl EnvBridge {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw_doc: EnvBridgeDoc = read_json_strict(path)?;
        let mut global_env = BTreeMap::new();
        for (k, v) in raw_doc.global_env {
            if validate_env_key(&k).is_ok() && !v.contains('\0') {
                global_env.insert(k, v);
            }
        }
        let mut scoped_env: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (prog, vars) in raw_doc.scoped_env {
            let norm = normalize_program_name(&prog);
            if !norm.is_empty() {
                for (k, v) in vars {
                    if validate_env_key(&k).is_ok() && !v.contains('\0') {
                        scoped_env.entry(norm.clone()).or_default().insert(k, v);
                    }
                }
            }
        }
        Ok(Self {
            global_env,
            scoped_env,
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let clean_scoped: BTreeMap<String, BTreeMap<String, String>> = self
            .scoped_env
            .iter()
            .filter(|(_, m)| !m.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let doc = EnvBridgeDoc {
            version: 1,
            global_env: self.global_env.clone(),
            scoped_env: clean_scoped,
        };
        with_exclusive_lock(path, || write_json_atomic(path, &doc, true))
    }

    pub fn env_for_program(&self, raw_program: &str) -> Vec<(String, String)> {
        let mut merged = self.global_env.clone();
        let prog_norm = normalize_program_name(raw_program);
        if let Some(scoped) = self.scoped_env.get(&prog_norm) {
            for (k, v) in scoped {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged.into_iter().collect()
    }

    pub fn set_var(
        &mut self,
        key: &str,
        value: &str,
        scope_prog: Option<&str>,
    ) -> Result<(), String> {
        validate_env_key(key)?;
        if value.contains('\0') {
            return Err("environment variable value must not contain NUL bytes".to_string());
        }
        match scope_prog {
            Some(prog) => {
                let norm = normalize_program_name(prog);
                if norm.is_empty() {
                    return Err("program name for --for must not be empty".to_string());
                }
                self.scoped_env
                    .entry(norm)
                    .or_default()
                    .insert(key.trim().to_string(), value.to_string());
            }
            None => {
                self.global_env
                    .insert(key.trim().to_string(), value.to_string());
            }
        }
        Ok(())
    }

    pub fn unset_var(&mut self, key: &str, scope_prog: Option<&str>) -> bool {
        match scope_prog {
            Some(prog) => {
                let norm = normalize_program_name(prog);
                let removed = self
                    .scoped_env
                    .get_mut(&norm)
                    .and_then(|m| m.remove(key))
                    .is_some();
                if self.scoped_env.get(&norm).is_some_and(|m| m.is_empty()) {
                    self.scoped_env.remove(&norm);
                }
                removed
            }
            None => self.global_env.remove(key).is_some(),
        }
    }
}

fn validate_env_key(key: &str) -> Result<(), String> {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed.contains('=')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!("invalid environment variable name '{}'", key));
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("DYLD_")
        || upper.starts_with("LD_")
        || upper.starts_with("GEMINI_UNBOX_")
        || BLOCKED_ENV_KEYS.contains(&upper.as_str())
    {
        return Err(format!(
            "setting '{}' via env bridge is blocked for safety",
            trimmed
        ));
    }
    Ok(())
}

pub fn mask_secret(val: &str) -> String {
    let chars: Vec<char> = val.chars().collect();
    if chars.len() <= 8 {
        "********".to_string()
    } else {
        let prefix: String = chars[..4].iter().collect();
        format!("{}****({} chars)", prefix, chars.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_env_never_leaks_to_other_programs() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("env.json");

        let mut bridge = EnvBridge::default();
        bridge.set_var("AWS_PROFILE", "dev-account", None).unwrap();
        bridge
            .set_var("GH_TOKEN", "gho_super_secret_token_value", Some("gh"))
            .unwrap();
        bridge.save(&tmp).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = EnvBridge::load(&tmp).unwrap();
        let gh_vars = loaded.env_for_program("gh.exe");
        assert!(gh_vars.iter().any(|(k, _)| k == "GH_TOKEN"));
        assert!(gh_vars.iter().any(|(k, _)| k == "AWS_PROFILE"));

        let cargo_vars = loaded.env_for_program("cargo");
        assert!(!cargo_vars.iter().any(|(k, _)| k == "GH_TOKEN"));
        assert!(cargo_vars.iter().any(|(k, _)| k == "AWS_PROFILE"));

        for blocked in [
            "DYLD_INSERT_LIBRARIES",
            "DYLD_FRAMEWORK_PATH",
            "LD_LIBRARY_PATH",
            "BASH_ENV",
            "NODE_OPTIONS",
            "PYTHONSTARTUP",
            "RUSTC_WRAPPER",
            "GIT_SSH_COMMAND",
            "GEMINI_UNBOX_ALLOWLIST_PATH",
        ] {
            assert!(
                loaded.clone().set_var(blocked, "/tmp/x", None).is_err(),
                "expected '{}' to be blocked",
                blocked
            );
        }
    }
}
