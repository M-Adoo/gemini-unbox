//! Cross-platform atomic binary installation & Windows running-image hot-swap helpers.

use crate::policy::{clean_canonical_path, user_home_dir};
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

pub fn default_install_dir() -> (PathBuf, bool) {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_INSTALL_DIR").filter(|s| !s.is_empty()) {
        (PathBuf::from(custom), true)
    } else {
        (user_home_dir().join(".local").join("bin"), false)
    }
}

pub fn installed_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "gemini-unbox.exe"
    }
    #[cfg(not(windows))]
    {
        "gemini-unbox"
    }
}

/// Best-effort cleanup of unlocked `gemini-unbox.old*.exe` files left behind by a previous
/// Windows live hot-swap while an older MCP server or CLI process was still running.
pub fn cleanup_stale_old_binaries(install_dir: &Path) {
    #[cfg(windows)]
    {
        let Ok(entries) = fs::read_dir(install_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if s.starts_with("gemini-unbox.old") && s.ends_with(".exe") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = install_dir;
    }
}

pub fn same_file_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Atomically installs `src` to `dest`, safely handling live running executables on both
/// macOS (POSIX rename) and Windows (rename active image to `.old.exe` before placing new image).
pub fn install_binary_atomically(src: &Path, dest: &Path) -> Result<PathBuf, String> {
    let install_dir = dest
        .parent()
        .ok_or_else(|| format!("invalid destination path '{}'", dest.display()))?;

    fs::create_dir_all(install_dir).map_err(|e| {
        format!(
            "failed to create install directory '{}': {}",
            install_dir.display(),
            e
        )
    })?;

    cleanup_stale_old_binaries(install_dir);

    if !same_file_path(src, dest) {
        let bin_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(installed_binary_name());
        let tmp_dest = install_dir.join(format!("{}.tmp.{}", bin_name, std::process::id()));

        fs::copy(src, &tmp_dest).map_err(|e| {
            format!(
                "failed to copy binary from '{}' to '{}': {}",
                src.display(),
                dest.display(),
                e
            )
        })?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_dest, fs::Permissions::from_mode(0o755));
        }

        #[cfg(windows)]
        {
            if dest.exists() {
                let primary_old = install_dir.join("gemini-unbox.old.exe");
                let _ = fs::remove_file(&primary_old);
                let backup_dest = if !primary_old.exists() {
                    primary_old
                } else {
                    install_dir.join(format!("gemini-unbox.old.{}.exe", std::process::id()))
                };

                fs::rename(dest, &backup_dest).map_err(|e| {
                    let _ = fs::remove_file(&tmp_dest);
                    format!(
                        "failed to move existing binary '{}' aside: {}",
                        dest.display(),
                        e
                    )
                })?;

                if let Err(e) = fs::rename(&tmp_dest, dest) {
                    let _ = fs::rename(&backup_dest, dest);
                    let _ = fs::remove_file(&tmp_dest);
                    return Err(format!(
                        "failed to finalize installed binary '{}': {}",
                        dest.display(),
                        e
                    ));
                }

                let _ = fs::remove_file(&backup_dest);
            } else if let Err(e) = fs::rename(&tmp_dest, dest) {
                let _ = fs::remove_file(&tmp_dest);
                return Err(format!(
                    "failed to finalize installed binary '{}': {}",
                    dest.display(),
                    e
                ));
            }
        }

        #[cfg(not(windows))]
        {
            if let Err(e) = fs::rename(&tmp_dest, dest) {
                let _ = fs::remove_file(&tmp_dest);
                return Err(format!(
                    "failed to finalize installed binary '{}': {}",
                    dest.display(),
                    e
                ));
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("/usr/bin/xattr")
            .args(["-d", "com.apple.quarantine"])
            .arg(dest)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    Ok(fs::canonicalize(dest)
        .map(clean_canonical_path)
        .unwrap_or_else(|_| dest.to_path_buf()))
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
struct SemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

#[allow(dead_code)]
pub fn strip_v_prefix(tag: &str) -> &str {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
}

#[allow(dead_code)]
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, Option<&str>)> {
    let s = strip_v_prefix(raw.trim());
    let without_build = s.split('+').next().unwrap_or(s);
    let (core, pre) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next()?.parse::<u64>().ok()?;
    let patch = nums.next()?.parse::<u64>().ok()?;
    if nums.next().is_some() {
        return None;
    }
    let sv = SemVer {
        major,
        minor,
        patch,
        pre,
    };
    Some((sv.major, sv.minor, sv.patch, sv.pre))
}

#[allow(dead_code)]
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (ma, na, pa, prea) = parse_semver(a)?;
    let (mb, nb, pb, preb) = parse_semver(b)?;
    let core_cmp = (ma, na, pa).cmp(&(mb, nb, pb));
    if core_cmp != Ordering::Equal {
        return Some(core_cmp);
    }
    Some(match (prea, preb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(xa), Some(xb)) => xa.cmp(xb),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_numeric_and_prerelease_order() {
        assert_eq!(compare_versions("0.1.1", "0.1.0"), Some(Ordering::Greater));
        assert_eq!(compare_versions("0.1.10", "0.1.2"), Some(Ordering::Greater));
        assert_eq!(compare_versions("v0.1.0", "0.1.0"), Some(Ordering::Equal));
        assert_eq!(
            compare_versions("0.2.0-rc.1", "0.2.0"),
            Some(Ordering::Less)
        );
    }

    #[test]
    fn atomic_install_overwrites_existing_binary_cleanly() {
        let base = env::temp_dir().join(format!("gemini_unbox_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dst_dir = base.join("bin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let src_bin = src_dir.join(installed_binary_name());
        let dst_bin = dst_dir.join(installed_binary_name());
        fs::write(&dst_bin, b"old-version-bytes").unwrap();
        fs::write(&src_bin, b"new-version-bytes").unwrap();

        install_binary_atomically(&src_bin, &dst_bin).unwrap();
        assert_eq!(fs::read(&dst_bin).unwrap(), b"new-version-bytes");
        assert!(!dst_dir.join("gemini-unbox.old.exe").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
