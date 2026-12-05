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

    for extra_rel in [
        ".cargo",
        ".npm",
        ".azure",
        ".gcloud",
        ".helm",
        ".terraform.d",
    ] {
        let sensitive = home_canon.join(extra_rel);
        let sens_canon = canonicalize_clean(&sensitive).unwrap_or(sensitive);
        if path_starts_with_root(canon, &sens_canon) {
            return Err(format!(
                "directory '{}' is inside protected toolchain path '{}' and cannot be used as a workspace",
                canon.display(),
                sens_canon.display()
            ));
        }
    }

    #[cfg(not(windows))]
    {
        for shared_tmp in ["/tmp", "/private/tmp", "/var/tmp", "/private/var/tmp"] {
            if raw_paths_equal(canon, Path::new(shared_tmp)) {
                return Err(format!(
                    "shared temp root '{}' itself is too broad to use as a workspace; use a subdirectory instead",
                    canon.display()
                ));
            }
        }
        for sys in [
            "/System",
            "/Library",
            "/etc",
            "/private/etc",
            "/bin",
            "/sbin",
            "/usr",
            "/var/root",
            "/private/var/root",
            "/var/db",
            "/private/var/db",
            "/cores",
        ] {
            if path_starts_with_root(canon, Path::new(sys)) {
                return Err(format!(
                    "system directory '{}' cannot be used as a workspace",
                    canon.display()
                ));
            }
        }
    }

    #[cfg(windows)]
    {
        let temp_raw = std::env::temp_dir();
        let temp_canon = canonicalize_clean(&temp_raw).unwrap_or(temp_raw);
        if raw_paths_equal(canon, &temp_canon) {
            return Err(format!(
                "shared temp root '{}' itself is too broad to use as a workspace; use a subdirectory instead",
                canon.display()
            ));
        }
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

/// Suggest the natural project root for an observed working directory `cwd`:
/// walks upward to the nearest `.git` repository or worktree root while remaining strictly
/// inside `validate_safe_workspace_dir` boundaries (never climbing into `$HOME`, `/`, `/tmp`,
/// or protected credential/system paths), falling back to canonical `cwd` when non-Git.
pub fn suggest_workspace_root(cwd: &Path) -> PathBuf {
    let start = canonicalize_clean(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    if validate_safe_workspace_dir(&start).is_err() {
        return start;
    }

    let mut cur: Option<&Path> = Some(start.as_path());
    while let Some(dir) = cur {
        if validate_safe_workspace_dir(dir).is_err() {
            break;
        }
        let git_marker = dir.join(".git");
        if git_marker.is_dir() || git_marker.is_file() {
            return dir.to_path_buf();
        }
        cur = dir.parent();
    }
    start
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

pub(super) fn extract_candidate_path_str(arg: &str) -> Option<&str> {
    if arg.is_empty() || arg == "-" || arg == "--" {
        return None;
    }
    let candidate = if let Some(rest) = arg.strip_prefix("--") {
        let (_, val) = rest.split_once('=')?;
        (!val.is_empty()).then_some(val)?
    } else if let Some(rest) = arg.strip_prefix('-') {
        if let Some((_, val)) = rest.split_once('=') {
            (!val.is_empty()).then_some(val)?
        } else {
            let mut chars = rest.chars();
            let first = chars.next()?;
            if !first.is_ascii_alphabetic() {
                return None;
            }
            let attached = chars.as_str();
            (!attached.is_empty()).then_some(attached)?
        }
    } else {
        arg
    };

    Some(
        candidate
            .strip_prefix('@')
            .filter(|s| !s.is_empty())
            .unwrap_or(candidate),
    )
}

fn extract_file_uri_path(raw: &str) -> Option<Result<&str, ()>> {
    if raw.len() < 7 || !raw[..7].eq_ignore_ascii_case("file://") {
        return None;
    }
    let mut rest = &raw[7..];
    if rest.len() >= 10
        && rest[..9].eq_ignore_ascii_case("localhost")
        && matches!(rest.as_bytes()[9], b'/' | b'\\')
    {
        rest = &rest[9..];
    }
    if rest.is_empty() {
        return Some(Err(()));
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        return Some(Ok(&rest[1..]));
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some(Ok(rest));
    }
    if !rest.starts_with('/') && !rest.starts_with('\\') {
        return Some(Err(()));
    }
    Some(Ok(rest))
}

fn is_external_filesystem_ref(raw: &str, cwd: &Path, authorized_roots: &[PathBuf]) -> bool {
    let raw = match extract_file_uri_path(raw) {
        Some(Ok(local_path)) => local_path,
        Some(Err(())) => return true,
        None => {
            if raw.contains("://")
                || (raw.contains('@') && raw.contains(':') && !raw.starts_with('/'))
            {
                return false;
            }
            raw
        }
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn file_uri_for(p: &Path) -> String {
        let s = p.display().to_string().replace('\\', "/");
        if s.starts_with('/') {
            format!("file://{}", s)
        } else {
            format!("file:///{}", s)
        }
    }

    #[test]
    fn catches_file_uris_response_file_at_syntax_and_toolchain_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("repo_a");
        let repo_b = tmp.path().join("repo_b");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        let repo_a = canonicalize_clean(&repo_a).unwrap();
        let repo_b = canonicalize_clean(&repo_b).unwrap();
        let roots = vec![repo_a.clone()];

        let ext_uri = file_uri_for(&repo_b.join("data.txt"));
        assert!(find_external_path_arg(std::slice::from_ref(&ext_uri), &repo_a, &roots).is_some());

        let inside_uri = file_uri_for(&repo_a.join("README.md"));
        assert!(find_external_path_arg(&[inside_uri], &repo_a, &roots).is_none());

        let at_arg = format!("@{}", repo_b.join("config.toml").display());
        assert!(find_external_path_arg(&[at_arg], &repo_a, &roots).is_some());

        let cargo_dir = user_home_dir().join(".cargo");
        assert!(validate_safe_workspace_dir(&cargo_dir).is_err());
    }

    #[test]
    fn suggest_workspace_root_aligns_to_git_repo_and_stops_at_unsafe_ancestors() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp_canon = canonicalize_clean(tmp.path()).unwrap();

        // 1. Nested subdirectory inside a standard `.git/` repository aligns to repo root
        let repo = tmp_canon.join("token-helper");
        let deep_sub = repo.join("packages").join("api").join("src");
        std::fs::create_dir_all(&deep_sub).unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        assert_eq!(suggest_workspace_root(&deep_sub), repo);
        assert_eq!(suggest_workspace_root(&repo), repo);

        // 2. Git worktree / submodule where `.git` is a regular file also aligns cleanly
        let wt = tmp_canon.join("worktree-feat");
        let wt_sub = wt.join("crates").join("core");
        std::fs::create_dir_all(&wt_sub).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: /tmp/fake/.git/worktrees/feat\n").unwrap();
        assert_eq!(suggest_workspace_root(&wt_sub), wt);

        // 3. Non-Git directory stays on `cwd` without climbing into arbitrary parent folders
        let plain = tmp_canon.join("plain-folder").join("nested");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(suggest_workspace_root(&plain), plain);
    }
}
