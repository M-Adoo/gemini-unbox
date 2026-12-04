//! Layer 0: Cross-platform path normalization, config directory resolution,
//! path equivalence/containment predicates, and display truncation helpers.
//!
//! Zero dependencies on any higher-level module (`L0` leaf).

use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

pub fn user_home_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(p) = env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
        if let Some(p) = env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(p) = env::var_os("HOME").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
        if let Some(p) = env::var_os("USERPROFILE").filter(|s| !s.is_empty()) {
            return PathBuf::from(p);
        }
    }
    dirs::home_dir().unwrap_or_else(env::temp_dir)
}

/// Unified configuration & runtime state directory:
/// - Respects `GEMINI_UNBOX_CONFIG_DIR` when set.
/// - Defaults to `%APPDATA%\gemini-unbox` on Windows and `~/.config/gemini-unbox` on macOS/Unix.
pub fn config_dir() -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_CONFIG_DIR").filter(|s| !s.is_empty()) {
        return match custom.to_str() {
            Some(s) => expand_tilde(s),
            None => PathBuf::from(custom),
        };
    }
    let home = user_home_dir();
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA").filter(|s| !s.is_empty()) {
            return PathBuf::from(appdata).join("gemini-unbox");
        }
    }
    home.join(".config").join("gemini-unbox")
}

/// Derive the state directory co-located with a specific `allowlist.json` path
/// (so isolated `PolicyConfig` instances automatically isolate sibling state files).
pub fn state_dir_for_allowlist(allowlist_path: &Path) -> PathBuf {
    match allowlist_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => config_dir(),
    }
}

pub fn default_install_dir() -> (PathBuf, bool) {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_INSTALL_DIR").filter(|s| !s.is_empty()) {
        (PathBuf::from(custom), true)
    } else {
        (user_home_dir().join(".local").join("bin"), false)
    }
}

pub const fn installed_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "gemini-unbox.exe"
    }
    #[cfg(not(windows))]
    {
        "gemini-unbox"
    }
}

/// Expand leading `~` (`~/...` or `~\...`) to the user's home directory.
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return user_home_dir();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return user_home_dir().join(rest);
    }
    PathBuf::from(trimmed)
}

/// Strip Windows extended-length path prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share` -> `\\server\share`) produced by `fs::canonicalize`.
pub fn clean_canonical_string(raw: &str) -> String {
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", unc_rest)
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

pub fn clean_canonical_path(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(s) if s.starts_with(r"\\?\") => PathBuf::from(clean_canonical_string(s)),
        _ => path,
    }
}

pub fn canonicalize_clean(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(clean_canonical_path)
}

/// Single cross-platform path equality check (resolving symlinks when both paths exist on disk,
/// with ASCII case-insensitive fallback on Windows).
pub fn paths_equal(a: &Path, b: &Path) -> bool {
    match (canonicalize_clean(a), canonicalize_clean(b)) {
        (Ok(ca), Ok(cb)) => raw_paths_equal(&ca, &cb),
        _ => raw_paths_equal(a, b),
    }
}

pub fn raw_paths_equal(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

pub fn path_starts_with_root(target: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut target_iter = target.components();
        for root_comp in root.components() {
            let Some(t_comp) = target_iter.next() else {
                return false;
            };
            let r_str = root_comp.as_os_str().to_string_lossy();
            let t_str = t_comp.as_os_str().to_string_lossy();
            if !r_str.eq_ignore_ascii_case(&t_str) {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        target.starts_with(root)
    }
}

pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn shorten_home_path(raw: &str) -> String {
    let home = user_home_dir().display().to_string();
    if !home.is_empty() {
        if raw == home {
            return "~".to_string();
        }
        if let Some(rest) = raw.strip_prefix(&home)
            && (rest.starts_with('/') || rest.starts_with('\\'))
        {
            return format!("~{}", rest);
        }
    }
    raw.to_string()
}

pub fn truncate_end(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", head)
    }
}

pub fn shorten_tail(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let tail: String = chars[chars.len() - max_chars.saturating_sub(1)..]
            .iter()
            .collect();
        format!("…{}", tail)
    }
}
