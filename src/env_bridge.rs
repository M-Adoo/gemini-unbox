//! Secure host environment & OS Keychain credential bridge (`env.json`).
//!
//! Why this exists:
//! On macOS, GUI apps like Gemini Desktop spawn Local MCP servers inside an isolated
//! background SecuritySession where `login.keychain-db` is locked (`errSecInteractionNotAllowed`),
//! breaking Keychain-backed CLIs such as `gh` (`HTTP 401`) and omitting shell-profile env vars
//! such as `KUBECONFIG`, `AWS_PROFILE`, or proxy settings.
//!
//! Security model:
//! 1. Stored at `~/.config/gemini-unbox/env.json` (created atomically with `0600` owner-only
//!    permissions on Unix, outside workspace `allowed_roots`).
//! 2. Supports **command-scoped secrets** (`scoped_env`): e.g. `GH_TOKEN` bridged via
//!    `gemini-unbox auth sync` is injected **only** when `argv[0]` is `gh`, never leaking to
//!    `cargo`, `npm`, `python`, `curl`, or build scripts.
//! 3. Secret values are never printed by `env list`, `doctor`, or any MCP tool response.

use crate::json::{self, JsonValue};
use crate::policy::{normalize_program_name, user_home_dir};
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct EnvBridge {
    pub global_env: BTreeMap<String, String>,
    pub scoped_env: BTreeMap<String, BTreeMap<String, String>>,
}

pub fn default_env_bridge_path() -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_ENV_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    let home = user_home_dir();
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(appdata).join("gemini-unbox").join("env.json");
        }
    }
    home.join(".config").join("gemini-unbox").join("env.json")
}

impl EnvBridge {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read env bridge '{}': {}", path.display(), e))?;
        let parsed = json::parse(&raw)
            .map_err(|e| format!("invalid JSON in '{}': {}", path.display(), e))?;

        let mut bridge = Self::default();

        if let Some(JsonValue::Object(entries)) = parsed.get("global_env") {
            for (k, v) in entries {
                if let Some(s) = v.as_str() {
                    bridge.global_env.insert(k.clone(), s.to_string());
                }
            }
        }

        if let Some(JsonValue::Object(programs)) = parsed.get("scoped_env") {
            for (prog, vars_val) in programs {
                if let JsonValue::Object(vars) = vars_val {
                    let norm = normalize_program_name(prog);
                    let map = bridge.scoped_env.entry(norm).or_default();
                    for (k, v) in vars {
                        if let Some(s) = v.as_str() {
                            map.insert(k.clone(), s.to_string());
                        }
                    }
                }
            }
        }

        Ok(bridge)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create config directory '{}': {}",
                    parent.display(),
                    e
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }

        let global_obj = JsonValue::Object(
            self.global_env
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::str(v)))
                .collect(),
        );

        let scoped_obj = JsonValue::Object(
            self.scoped_env
                .iter()
                .filter(|(_, m)| !m.is_empty())
                .map(|(prog, vars)| {
                    let inner = JsonValue::Object(
                        vars.iter()
                            .map(|(k, v)| (k.clone(), JsonValue::str(v)))
                            .collect(),
                    );
                    (prog.clone(), inner)
                })
                .collect(),
        );

        let doc = JsonValue::obj(vec![
            ("version", JsonValue::Int(1)),
            ("global_env", global_obj),
            ("scoped_env", scoped_obj),
        ]);
        let serialized = doc.to_json_pretty();

        let tmp_path = path.with_extension("json.tmp");
        write_owner_only_file(&tmp_path, serialized.as_bytes())?;

        #[cfg(windows)]
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("failed to finalize '{}': {}", path.display(), e))?;
        Ok(())
    }

    /// Compute the exact `(key, value)` environment pairs to inject for a given `argv[0]`.
    pub fn env_for_program(&self, raw_program: &str) -> Vec<(String, String)> {
        let mut merged: BTreeMap<String, String> = self.global_env.clone();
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
        match scope_prog {
            Some(prog) => {
                let norm = normalize_program_name(prog);
                if norm.is_empty() {
                    return Err("program name for --for must not be empty".to_string());
                }
                self.scoped_env
                    .entry(norm)
                    .or_default()
                    .insert(key.to_string(), value.to_string());
            }
            None => {
                self.global_env.insert(key.to_string(), value.to_string());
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
    if trimmed.is_empty() || trimmed.contains('=') || trimmed.contains('\0') {
        return Err(format!("invalid environment variable name '{}'", key));
    }
    if matches!(
        trimmed.to_ascii_uppercase().as_str(),
        "PATH" | "LD_PRELOAD" | "DYLD_INSERT_LIBRARIES" | "DYLD_LIBRARY_PATH"
    ) {
        return Err(format!(
            "setting '{}' via env bridge is blocked for safety",
            trimmed
        ));
    }
    Ok(())
}

fn write_owner_only_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("failed to open '{}' for writing: {}", path.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    file.write_all(bytes)
        .and_then(|_| file.flush())
        .map_err(|e| format!("failed writing '{}': {}", path.display(), e))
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
        let tmp = env::temp_dir().join(format!("gemini_unbox_env_{}.json", std::process::id()));
        let _ = fs::remove_file(&tmp);

        let mut bridge = EnvBridge::default();
        bridge.set_var("AWS_PROFILE", "dev-account", None).unwrap();
        bridge
            .set_var("GH_TOKEN", "gho_super_secret_token_value", Some("gh"))
            .unwrap();
        bridge.save(&tmp).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&tmp).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = EnvBridge::load(&tmp).unwrap();

        // 'gh' (and 'gh.exe') receives both global_env and GH_TOKEN:
        let gh_vars = loaded.env_for_program("gh.exe");
        assert!(gh_vars.iter().any(|(k, _)| k == "GH_TOKEN"));
        assert!(gh_vars.iter().any(|(k, _)| k == "AWS_PROFILE"));

        // 'cargo' / 'npm' / 'python3' only see global_env, NEVER GH_TOKEN!
        let cargo_vars = loaded.env_for_program("cargo");
        assert!(!cargo_vars.iter().any(|(k, _)| k == "GH_TOKEN"));
        assert!(cargo_vars.iter().any(|(k, _)| k == "AWS_PROFILE"));

        // Dangerous loader variables are blocked:
        assert!(
            loaded
                .clone()
                .set_var("DYLD_INSERT_LIBRARIES", "/tmp/x.dylib", None)
                .is_err()
        );

        let _ = fs::remove_file(&tmp);
    }
}
