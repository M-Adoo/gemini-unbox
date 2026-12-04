//! Layer 1: Structural workspace directory safety checks and external path / symlink escape detection.

use crate::paths::{
    canonicalize_clean, expand_tilde, lexical_normalize, path_starts_with_root, raw_paths_equal,
    user_home_dir,
};
use std::path::{Path, PathBuf};

/// Canonicalize `raw_cwd` and verify it is NOT an overly broad root (`/`, `$HOME`, `/Users`)
/// or a sensitive OS/credential directory (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config`, `~/Library`, `/System`, `/etc`).
pub fn resolve_and_check_safe_dir(raw_cwd: &str) -> Result<PathBuf, String> {
    if raw_cwd.trim().is_empty() {
        return Err("cwd must not be empty".to_string());
    }
    let expanded = expand_tilde(raw_cwd);
    let target = canonicalize_clean(&expanded)
        .map_err(|e| format!("failed to resolve directory '{}': {}", raw_cwd, e))?;
    if !target.is_dir() {
        return Err(format!("'{}' is not a directory", target.display()));
    }
    validate_safe_workspace_dir(&target)?;
    Ok(target)
}

pub fn validate_safe_workspace_dir(canon: &Path) -> Result<(), String> {
    if canon.parent().is_none() {
        return Err(format!(
            "filesystem root '{}' is too broad to use as a workspace",
            canon.display()
        ));
    }

    let home = user_home_dir();
    let home_canon = canonicalize_clean(&home).unwrap_or(home);

    if raw_paths_equal(canon, &home_canon) {
        return Err(format!(
            "home directory '{}' itself is too broad to use as a workspace; specify a project directory instead",
            canon.display()
        ));
    }
    if let Some(users_parent) = home_canon.parent()
        && raw_paths_equal(canon, users_parent)
    {
        return Err(format!(
            "top-level users directory '{}' cannot be used as a workspace",
            canon.display()
        ));
    }

    for rel in [
        ".ssh", ".gnupg", ".aws", ".kube", ".config", ".docker", "Library",
    ] {
        let sensitive = home_canon.join(rel);
        let sens_canon = canonicalize_clean(&sensitive).unwrap_or(sensitive);
        if path_starts_with_root(canon, &sens_canon) {
            return Err(format!(
                "directory '{}' is inside protected credential/config path '{}' and cannot be used as a workspace",
                canon.display(),
                sens_canon.display()
            ));
        }
    }

    #[cfg(not(windows))]
    for sys in ["/System", "/etc", "/private/etc", "/bin", "/sbin", "/usr"] {
        if path_starts_with_root(canon, Path::new(sys)) {
            return Err(format!(
                "system directory '{}' cannot be used as a workspace",
                canon.display()
            ));
        }
    }

    #[cfg(windows)]
    {
        let temp_raw = std::env::temp_dir();
        let temp_canon = canonicalize_clean(&temp_raw).unwrap_or(temp_raw);
        let is_temp_subdir =
            path_starts_with_root(canon, &temp_canon) && !raw_paths_equal(canon, &temp_canon);

        if !is_temp_subdir {
            for env_key in ["APPDATA", "LOCALAPPDATA", "SystemRoot"] {
                if let Some(val) = std::env::var_os(env_key).filter(|s| !s.is_empty()) {
                    let p = PathBuf::from(val);
                    let p_canon = canonicalize_clean(&p).unwrap_or(p);
                    if path_starts_with_root(canon, &p_canon) {
                        return Err(format!(
                            "protected Windows directory '{}' cannot be used as a workspace",
                            canon.display()
                        ));
                    }
                }
            }
        }
    }

    Ok(())
}

pub fn is_path_inside_roots(target: &Path, roots: &[PathBuf]) -> bool {
    for root in roots {
        let canon_root = canonicalize_clean(root).unwrap_or_else(|_| root.clone());
        if path_starts_with_root(target, &canon_root) {
            return true;
        }
    }
    false
}

/// Generic workspace confinement check for prefix-matched commands:
/// If any argument (`--flag=value`, attached short flag `-C../other`, external path, or in-workspace
/// symlink escaping outside `authorized_roots`) resolves outside `authorized_roots`, require approval.
pub fn find_external_path_arg(
    args: &[String],
    cwd: &Path,
    authorized_roots: &[PathBuf],
) -> Option<String> {
    for arg in args {
        if let Some(val) = extract_candidate_path_str(arg)
            && is_external_filesystem_ref(val, cwd, authorized_roots)
        {
            return Some(arg.clone());
        }
    }
    None
}

fn extract_candidate_path_str(arg: &str) -> Option<&str> {
    if arg.is_empty() || arg == "-" || arg == "--" {
        return None;
    }
    if let Some(rest) = arg.strip_prefix("--") {
        let (_, val) = rest.split_once('=')?;
        return (!val.is_empty()).then_some(val);
    }
    if let Some(rest) = arg.strip_prefix('-') {
        if let Some((_, val)) = rest.split_once('=') {
            return (!val.is_empty()).then_some(val);
        }
        let mut chars = rest.chars();
        let first = chars.next()?;
        if first.is_ascii_alphabetic() {
            let attached = chars.as_str();
            if !attached.is_empty() {
                return Some(attached);
            }
        }
        return None;
    }
    Some(arg)
}

fn is_external_filesystem_ref(raw: &str, cwd: &Path, authorized_roots: &[PathBuf]) -> bool {
    if raw.contains("://") || (raw.contains('@') && raw.contains(':') && !raw.starts_with('/')) {
        return false;
    }
    if raw == "/dev/null" || raw.eq_ignore_ascii_case("NUL") {
        return false;
    }

    let bytes = raw.as_bytes();
    let is_win_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    let is_tilde = raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\");
    let is_abs = raw.starts_with('/') || raw.starts_with('\\') || is_win_drive;
    let has_parent_traversal = raw.split(['/', '\\']).any(|seg| seg == "..");

    if !is_tilde && !is_abs && !has_parent_traversal {
        let joined = cwd.join(raw);
        if let Ok(canon) = canonicalize_clean(&joined) {
            return !is_path_inside_roots(&canon, authorized_roots);
        }
        return false;
    }

    let candidate = if is_tilde {
        expand_tilde(raw)
    } else if is_abs {
        PathBuf::from(raw)
    } else {
        cwd.join(raw)
    };

    let resolved = resolve_existing_or_lexical(&candidate);
    !is_path_inside_roots(&resolved, authorized_roots)
}

fn resolve_existing_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = canonicalize_clean(path) {
        return canon;
    }
    let mut cur = path;
    let mut tail = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if let Ok(canon_parent) = canonicalize_clean(parent) {
            let mut out = canon_parent;
            for comp in tail.into_iter().rev() {
                if comp == ".." {
                    let _ = out.pop();
                } else if comp != "." {
                    out.push(comp);
                }
            }
            return out;
        }
        cur = parent;
    }
    lexical_normalize(path)
}
