//! Release version checker & SHA-256 verified self-updater (`gemini-unbox update`).

use crate::exec::run_command_direct;
use crate::installer::{
    compare_versions, default_install_dir, install_binary_atomically, installed_binary_name,
    parse_semver, strip_v_prefix,
};
use crate::json;
use crate::sha256::{parse_expected_sha256, sha256_file_hex};
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_GITHUB_REPO: &str = "M-Adoo/gemini-unbox";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub force: bool,
    pub target_tag: Option<String>,
}

pub fn platform_release_asset() -> Result<&'static str, String> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Ok("gemini-unbox-aarch64-apple-darwin")
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Ok("gemini-unbox-x86_64-pc-windows-msvc.exe")
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        Ok("gemini-unbox-aarch64-pc-windows-msvc.exe")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64")
    )))]
    {
        Err(
            "prebuilt binaries are only published for macOS Apple Silicon (aarch64-apple-darwin) and Windows (x86_64 / aarch64); update via 'cargo install gemini-unbox --locked'"
                .to_string(),
        )
    }
}

pub fn run_update(opts: &UpdateOptions) -> Result<(), String> {
    let current_ver = env!("CARGO_PKG_VERSION");
    let repo = resolve_github_repo()?;
    let custom_base = env::var("GEMINI_UNBOX_RELEASE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());

    let target_tag = match &opts.target_tag {
        Some(raw) => normalize_tag(raw)?,
        None => resolve_latest_release_tag(&repo, custom_base.as_deref())?,
    };
    let target_ver = strip_v_prefix(&target_tag);

    let cmp = compare_versions(target_ver, current_ver);
    if opts.check_only {
        match cmp {
            Some(Ordering::Greater) => {
                println!(
                    "Update available: gemini-unbox v{} -> v{}",
                    current_ver, target_ver
                );
                println!("Run 'gemini-unbox update' to verify SHA-256 and install.");
            }
            _ => {
                println!(
                    "gemini-unbox v{} is up to date (latest release: v{}).",
                    current_ver, target_ver
                );
            }
        }
        return Ok(());
    }

    if !opts.force && opts.target_tag.is_none() && cmp != Some(Ordering::Greater) {
        println!(
            "gemini-unbox v{} is already up to date (latest release: v{}).",
            current_ver, target_ver
        );
        #[cfg(target_os = "macos")]
        {
            if let Some((_, daemon_ver)) = crate::runner::ping_daemon()
                && daemon_ver != current_ver
                && let Some(session) = crate::runner::reload_running_daemon()
            {
                println!(
                    "Reloaded macOS Aqua LaunchAgent to match v{} (session: {}).",
                    current_ver, session
                );
            }
        }
        return Ok(());
    }

    let asset = platform_release_asset()?;
    let download_base = match &custom_base {
        Some(base) => format!("{}/{}", base, target_tag),
        None => format!(
            "https://github.com/{}/releases/download/{}",
            repo, target_tag
        ),
    };

    println!(
        "Updating gemini-unbox v{} -> v{} ({})...",
        current_ver, target_ver, asset
    );

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir = env::temp_dir().join(format!(
        "gemini-unbox-update-{}-{}",
        std::process::id(),
        nanos
    ));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("failed to create temp dir '{}': {}", tmp_dir.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_dir, fs::Permissions::from_mode(0o700));
    }

    let (install_dir, is_custom_dir) = default_install_dir();
    let dest = install_dir.join(installed_binary_name());
    let result = perform_staged_update(&tmp_dir, &download_base, &target_tag, asset, &dest);
    let _ = fs::remove_dir_all(&tmp_dir);
    let final_dest = result?;

    println!(
        "Updated gemini-unbox v{} -> v{} at {}",
        current_ver,
        target_ver,
        final_dest.display()
    );

    #[cfg(target_os = "macos")]
    if !is_custom_dir {
        match crate::runner::install_launch_agent(&final_dest) {
            Ok(session) => println!(
                "Reloaded macOS Aqua LaunchAgent ({}) -> session: {}",
                crate::runner::LAUNCH_AGENT_LABEL,
                session
            ),
            Err(e) => eprintln!("Warning: could not reload macOS LaunchAgent ({})", e),
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = is_custom_dir;

    println!("Note: Open a New Chat in Gemini Desktop App to use the updated MCP binary.");
    Ok(())
}

fn perform_staged_update(
    tmp_dir: &Path,
    download_base: &str,
    target_tag: &str,
    asset: &str,
    dest: &Path,
) -> Result<PathBuf, String> {
    let sums_url = format!("{}/SHA256SUMS.txt", download_base);
    let sums_path = tmp_dir.join("SHA256SUMS.txt");
    fetch_to_file(tmp_dir, &sums_url, &sums_path).map_err(|e| {
        format!(
            "failed to retrieve SHA256SUMS.txt for release {} ({}): {} — refusing unverified update",
            target_tag, sums_url, e
        )
    })?;

    let sums_text = fs::read_to_string(&sums_path)
        .map_err(|e| format!("failed to read SHA256SUMS.txt: {}", e))?;
    let expected_sha = parse_expected_sha256(&sums_text, asset)?;

    let bin_url = format!("{}/{}", download_base, asset);
    let staged_bin = tmp_dir.join(asset);
    fetch_to_file(tmp_dir, &bin_url, &staged_bin)
        .map_err(|e| format!("failed to retrieve '{}': {}", bin_url, e))?;

    let actual_sha = sha256_file_hex(&staged_bin)?;
    if actual_sha != expected_sha {
        return Err(format!(
            "SHA-256 checksum mismatch for '{}'!\n  expected: {}\n  actual  : {}\nRefusing to install corrupted or tampered binary.",
            asset, expected_sha, actual_sha
        ));
    }
    println!("Verified SHA-256 checksum: {}", actual_sha);

    install_binary_atomically(&staged_bin, dest)
}

fn resolve_github_repo() -> Result<String, String> {
    let repo = env::var("GEMINI_UNBOX_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_GITHUB_REPO.to_string());

    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err(format!(
            "invalid GEMINI_UNBOX_REPO '{}' (expected '<owner>/<repo>')",
            repo
        ));
    }
    Ok(repo)
}

fn normalize_tag(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("release tag must not be empty".to_string());
    }
    let with_v = if trimmed.starts_with('v') || trimmed.starts_with('V') {
        format!("v{}", &trimmed[1..])
    } else {
        format!("v{}", trimmed)
    };
    if parse_semver(strip_v_prefix(&with_v)).is_none() {
        return Err(format!(
            "invalid release version tag '{}' (expected SemVer like v0.1.1)",
            raw
        ));
    }
    Ok(with_v)
}

fn resolve_latest_release_tag(repo: &str, custom_base: Option<&str>) -> Result<String, String> {
    let cwd = env::temp_dir();
    if let Some(base) = custom_base {
        let latest_url = format!("{}/latest_tag", base);
        let body = fetch_text(&cwd, &["-fsSL", "--max-time", "15", &latest_url], 20)?;
        return normalize_tag(body.trim());
    }

    let latest_web_url = format!("https://github.com/{}/releases/latest", repo);

    if let Ok(headers) = fetch_text(
        &cwd,
        &[
            "-fsSI",
            "--connect-timeout",
            "10",
            "--max-time",
            "15",
            &latest_web_url,
        ],
        20,
    ) && let Some(tag) = extract_tag_from_headers_or_url(&headers)
    {
        return normalize_tag(&tag);
    }

    if let Ok(out) = fetch_text(
        &cwd,
        &[
            "-fsSLI",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-w",
            "\nEFFECTIVE_URL:%{url_effective}\n",
            &latest_web_url,
        ],
        25,
    ) && let Some(tag) = extract_tag_from_headers_or_url(&out)
    {
        return normalize_tag(&tag);
    }

    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let body = fetch_text(
        &cwd,
        &[
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "20",
            "-H",
            "Accept: application/vnd.github+json",
            &api_url,
        ],
        25,
    )
    .map_err(|e| {
        format!(
            "failed to query latest GitHub release for '{}': {}",
            repo, e
        )
    })?;

    let parsed =
        json::parse(&body).map_err(|e| format!("invalid JSON from GitHub Releases API: {}", e))?;
    let tag = parsed
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "GitHub Releases API response missing 'tag_name'".to_string())?;
    normalize_tag(tag)
}

fn extract_tag_from_headers_or_url(text: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let candidate_url = if let Some(rest) = lower.strip_prefix("location:") {
            let offset = trimmed.len() - rest.len();
            Some(trimmed[offset..].trim())
        } else {
            trimmed.strip_prefix("EFFECTIVE_URL:").map(|s| s.trim())
        };

        if let Some(url) = candidate_url
            && let Some(idx) = url.find("/releases/tag/")
        {
            let after = &url[idx + "/releases/tag/".len()..];
            let clean = after.split(['?', '#', '/']).next().unwrap_or("").trim();
            if !clean.is_empty() {
                found = Some(clean.to_string());
            }
        }
    }
    found
}

fn fetch_text(cwd: &Path, flags: &[&str], timeout_secs: u64) -> Result<String, String> {
    let mut argv = Vec::with_capacity(flags.len() + 1);
    argv.push("curl".to_string());
    for f in flags {
        argv.push((*f).to_string());
    }
    let res = run_command_direct(&argv, cwd, Some(timeout_secs))?;
    if res.timed_out {
        return Err("request timed out".to_string());
    }
    if res.exit_code != Some(0) {
        return Err(if res.stderr.trim().is_empty() {
            format!("exit code {:?}", res.exit_code)
        } else {
            res.stderr.trim().to_string()
        });
    }
    Ok(res.stdout)
}

fn fetch_to_file(cwd: &Path, url: &str, dest: &Path) -> Result<(), String> {
    let dest_str = dest.display().to_string();
    let argv = vec![
        "curl".to_string(),
        "-fsSL".to_string(),
        "--connect-timeout".to_string(),
        "15".to_string(),
        "--max-time".to_string(),
        "180".to_string(),
        "-o".to_string(),
        dest_str,
        url.to_string(),
    ];
    let res = run_command_direct(&argv, cwd, Some(190))?;
    if res.timed_out {
        return Err("download timed out".to_string());
    }
    if res.exit_code != Some(0) {
        return Err(if res.stderr.trim().is_empty() {
            format!("exit code {:?}", res.exit_code)
        } else {
            res.stderr.trim().to_string()
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_header_extractor_parses_release_tag() {
        let headers = "HTTP/2 302 \r\nlocation: https://github.com/M-Adoo/gemini-unbox/releases/tag/v0.2.3\r\n";
        assert_eq!(
            extract_tag_from_headers_or_url(headers).as_deref(),
            Some("v0.2.3")
        );
    }

    #[test]
    fn staged_update_verifies_checksum_and_rejects_tampered_binary() {
        let asset = "gemini-unbox-test-bin";
        let base = env::temp_dir().join(format!("gemini_unbox_upd_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let rel_dir = base.join("releases").join("v9.9.9");
        let work_dir = base.join("work");
        let dest_bin = base.join("installed").join("gemini-unbox");
        fs::create_dir_all(&rel_dir).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let fake_bin = rel_dir.join(asset);
        fs::write(&fake_bin, b"verified-release-payload-v9.9.9").unwrap();
        let real_hash = sha256_file_hex(&fake_bin).unwrap();

        let wrong_hash = "0000000000000000000000000000000000000000000000000000000000000000";
        fs::write(
            rel_dir.join("SHA256SUMS.txt"),
            format!("{}  {}\n", wrong_hash, asset),
        )
        .unwrap();

        let file_url = file_url_for_path(&rel_dir);
        let err = perform_staged_update(&work_dir, &file_url, "v9.9.9", asset, &dest_bin)
            .expect_err("must reject mismatched SHA-256");
        assert!(err.contains("SHA-256 checksum mismatch"), "got: {}", err);
        assert!(!dest_bin.exists());

        fs::write(
            rel_dir.join("SHA256SUMS.txt"),
            format!("{}  {}\n", real_hash, asset),
        )
        .unwrap();
        perform_staged_update(&work_dir, &file_url, "v9.9.9", asset, &dest_bin).unwrap();
        assert_eq!(
            fs::read(&dest_bin).unwrap(),
            b"verified-release-payload-v9.9.9"
        );

        let _ = fs::remove_dir_all(&base);
    }

    fn file_url_for_path(p: &Path) -> String {
        let s = p.display().to_string().replace('\\', "/");
        if s.starts_with('/') {
            format!("file://{}", s)
        } else {
            format!("file:///{}", s)
        }
    }
}
