//! Layer 2: Cross-platform atomic binary installation, SemVer helpers,
//! and Windows running-image hot-swap.
//!
//! Depends only on `L0` (`crate::paths`).

use crate::paths::{canonicalize_clean, default_install_dir, installed_binary_name, paths_equal};
use semver::Version;
use std::cmp::Ordering;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use tempfile::Builder;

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

pub fn cleanup_default_install_dir() {
    let (install_dir, _) = default_install_dir();
    cleanup_stale_old_binaries(&install_dir);
}

/// Atomically installs `src` to `dest` using a unique sibling `tempfile`, safely handling live
/// running executables on both macOS (POSIX rename) and Windows (`.old.exe` hot-swap).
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

    if !paths_equal(src, dest) {
        let bin_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(installed_binary_name());

        let mut src_file = fs::File::open(src)
            .map_err(|e| format!("failed to open source binary '{}': {}", src.display(), e))?;
        let mut staged = Builder::new()
            .prefix(&format!(".{}.stage.", bin_name))
            .tempfile_in(install_dir)
            .map_err(|e| {
                format!(
                    "failed to create staging file in '{}': {}",
                    install_dir.display(),
                    e
                )
            })?;

        io::copy(&mut src_file, staged.as_file_mut()).map_err(|e| {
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
            let _ = staged
                .as_file()
                .set_permissions(fs::Permissions::from_mode(0o755));
        }

        #[cfg(windows)]
        {
            let tmp_path = staged.into_temp_path();
            if dest.exists() {
                let primary_old = install_dir.join("gemini-unbox.old.exe");
                let _ = fs::remove_file(&primary_old);
                let backup_dest = if !primary_old.exists() {
                    primary_old
                } else {
                    install_dir.join(format!("gemini-unbox.old.{}.exe", std::process::id()))
                };

                fs::rename(dest, &backup_dest).map_err(|e| {
                    format!(
                        "failed to move existing binary '{}' aside: {}",
                        dest.display(),
                        e
                    )
                })?;

                if let Err(err) = tmp_path.persist(dest) {
                    let _ = fs::rename(&backup_dest, dest);
                    return Err(format!(
                        "failed to finalize installed binary '{}': {}",
                        dest.display(),
                        err.error
                    ));
                }

                let _ = fs::remove_file(&backup_dest);
            } else {
                tmp_path.persist(dest).map_err(|err| {
                    format!(
                        "failed to finalize installed binary '{}': {}",
                        dest.display(),
                        err.error
                    )
                })?;
            }
        }

        #[cfg(not(windows))]
        {
            #[cfg(target_os = "macos")]
            prepare_macos_staged_binary(staged.path());

            staged.persist(dest).map_err(|err| {
                format!(
                    "failed to finalize installed binary '{}': {}",
                    dest.display(),
                    err.error
                )
            })?;
        }
    } else {
        #[cfg(target_os = "macos")]
        strip_macos_quarantine(dest);
    }

    Ok(canonicalize_clean(dest).unwrap_or_else(|_| dest.to_path_buf()))
}

#[cfg(target_os = "macos")]
fn strip_macos_quarantine(path: &Path) {
    let _ = Command::new("/usr/bin/xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "macos")]
fn is_macho_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    matches!(
        u32::from_be_bytes(magic),
        0xFEED_FACF | 0xCFFA_EDFE | 0xFEED_FACE | 0xCEFA_EDFE | 0xCAFE_BABE | 0xBEBA_FECA
    )
}

#[cfg(target_os = "macos")]
fn prepare_macos_staged_binary(staged_path: &Path) {
    strip_macos_quarantine(staged_path);
    if !is_macho_binary(staged_path) {
        return;
    }
    let sig_valid = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(staged_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !sig_valid {
        let _ = Command::new("/usr/bin/codesign")
            .args([
                "--force",
                "--sign",
                "-",
                "--identifier",
                "io.gemini-unbox.bin",
            ])
            .arg(staged_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn strip_v_prefix(tag: &str) -> &str {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
}

pub fn parse_semver(raw: &str) -> Option<Version> {
    Version::parse(strip_v_prefix(raw.trim())).ok()
}

pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    Some(parse_semver(a)?.cmp(&parse_semver(b)?))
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
        assert_eq!(
            compare_versions("0.2.0-alpha.10", "0.2.0-alpha.2"),
            Some(Ordering::Greater)
        );
    }

    #[test]
    fn atomic_install_overwrites_existing_binary_cleanly() {
        let base = tempfile::tempdir().unwrap();
        let src_dir = base.path().join("src");
        let dst_dir = base.path().join("bin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let src_bin = src_dir.join(installed_binary_name());
        let dst_bin = dst_dir.join(installed_binary_name());
        fs::write(&dst_bin, b"old-version-bytes").unwrap();
        fs::write(&src_bin, b"new-version-bytes").unwrap();

        install_binary_atomically(&src_bin, &dst_bin).unwrap();
        assert_eq!(fs::read(&dst_bin).unwrap(), b"new-version-bytes");
        assert!(!dst_dir.join("gemini-unbox.old.exe").exists());
    }
}
