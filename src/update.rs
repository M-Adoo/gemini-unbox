//! Layer 2: Pure release version checker, `update.json` state store, and SHA-256 verified
//! binary self-updater.
//!
//! Strictly unidirectional (`L2`): depends ONLY on `paths`, `fs_store`, `policy`, `installer`,
//! and `exec`. Never imports `runner` or `ui` — instead returns pure `UpdateTickOutcome` and
//! `ManualUpdateOutcome` values so `cli` (`L4`) orchestrates daemon reloads and UI notifications.

use crate::exec::spawn_and_capture_bounded;
use crate::fs_store::{
    ProcessFileLock, now_unix_secs, parse_expected_sha256, read_json_or_default, sha256_file_hex,
    spawn_detached, update_json_locked,
};
use crate::installer::{compare_versions, install_binary_atomically, parse_semver, strip_v_prefix};
use crate::paths::{
    clean_canonical_path, config_dir, default_install_dir, installed_binary_name, paths_equal,
};
use crate::policy::PolicyConfig;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_GITHUB_REPO: &str = "M-Adoo/gemini-unbox";

/// Background check cadence: every 12 hours (`43_200` seconds).
pub const CHECK_INTERVAL_SECS: u64 = 12 * 60 * 60;
/// Backoff after a transient network failure (`3_600` seconds = 1 hour).
const ERROR_RETRY_INTERVAL_SECS: u64 = 60 * 60;
/// Minimum cooldown between background worker spawn attempts (`120` seconds).
const SPAWN_COOLDOWN_SECS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoUpdateCmd {
    Enable,
    Disable,
    Status,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub force: bool,
    pub from_ui: bool,
    pub target_tag: Option<String>,
    pub auto_cmd: Option<AutoUpdateCmd>,
}

/// Pure result of a detached `--update-tick` check, interpreted by `cli` (`L4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateTickOutcome {
    NoAction,
    UpdateAvailable {
        current_ver: String,
        latest_ver: String,
        should_notify_toast: bool,
    },
    AutoUpdated {
        previous_ver: String,
        installed_ver: String,
        binary_path: PathBuf,
        is_custom_dir: bool,
    },
}

/// Pure result of `gemini-unbox update ...`, interpreted by `cli` (`L4`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualUpdateOutcome {
    AutoModeChanged {
        cmd: AutoUpdateCmd,
        state: UpdateState,
    },
    CheckedOnly {
        current_ver: String,
        latest_ver: String,
        update_available: bool,
        auto_enabled: bool,
    },
    AlreadyUpToDate {
        current_ver: String,
        latest_ver: String,
    },
    Updated {
        previous_ver: String,
        installed_ver: String,
        binary_path: PathBuf,
        is_custom_dir: bool,
    },
}

fn default_version_one() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

/// Persistent update check & preference state stored in `config_dir()/update.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    #[serde(default = "default_version_one")]
    pub version: u32,
    /// Off by default (`false`): only checks and notifies unless explicitly enabled by user.
    #[serde(default)]
    pub auto_update_enabled: bool,
    /// Periodic 12h check toggle (`true` by default).
    #[serde(default = "default_true")]
    pub check_enabled: bool,
    #[serde(default)]
    pub last_check_secs: u64,
    #[serde(default = "default_true")]
    pub last_check_ok: bool,
    #[serde(default)]
    pub last_attempt_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notified_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            version: 1,
            auto_update_enabled: false,
            check_enabled: true,
            last_check_secs: 0,
            last_check_ok: true,
            last_attempt_secs: 0,
            latest_version: None,
            notified_version: None,
            last_updated_version: None,
            last_error: None,
        }
    }
}

impl UpdateState {
    fn normalized(mut self) -> Self {
        self.version = 1;
        self.latest_version = clean_opt_ver(self.latest_version);
        self.notified_version = clean_opt_ver(self.notified_version);
        self.last_updated_version = clean_opt_ver(self.last_updated_version);
        self.last_error = self
            .last_error
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn available_upgrade<'a>(&'a self, current_ver: &str) -> Option<&'a str> {
        let latest = self.latest_version.as_deref()?;
        if compare_versions(latest, current_ver) == Some(Ordering::Greater) {
            Some(latest)
        } else {
            None
        }
    }

    pub fn is_check_due(&self, now_secs: u64) -> bool {
        if !self.check_enabled {
            return false;
        }
        if self.last_attempt_secs > 0
            && now_secs.saturating_sub(self.last_attempt_secs) < SPAWN_COOLDOWN_SECS
        {
            return false;
        }
        if self.last_check_secs == 0 {
            return true;
        }
        let interval = if self.last_check_ok {
            CHECK_INTERVAL_SECS
        } else {
            ERROR_RETRY_INTERVAL_SECS
        };
        now_secs.saturating_sub(self.last_check_secs) >= interval
    }
}

fn clean_opt_ver(opt: Option<String>) -> Option<String> {
    opt.map(|s| strip_v_prefix(s.trim()).to_string())
        .filter(|s| !s.is_empty())
}

pub fn update_state_path() -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_UPDATE_STATE_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    config_dir().join("update.json")
}

pub fn update_state_path_for(policy: &PolicyConfig) -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_UPDATE_STATE_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    policy.state_dir().join("update.json")
}

fn update_worker_lock_path() -> PathBuf {
    match update_state_path().parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("update-worker.lock"),
        _ => PathBuf::from("update-worker.lock"),
    }
}

pub fn load_update_state_from(path: &Path) -> UpdateState {
    read_json_or_default::<UpdateState>(path).normalized()
}

pub fn load_update_state() -> UpdateState {
    load_update_state_from(&update_state_path())
}

pub fn load_update_state_for(policy: &PolicyConfig) -> UpdateState {
    load_update_state_from(&update_state_path_for(policy))
}

pub fn mutate_update_state_at<R>(
    path: &Path,
    mutate: impl FnOnce(&mut UpdateState) -> R,
) -> Result<R, String> {
    update_json_locked(path, true, |st: &mut UpdateState| {
        *st = st.clone().normalized();
        let out = mutate(st);
        *st = st.clone().normalized();
        Ok(out)
    })
}

pub fn mutate_update_state<R>(mutate: impl FnOnce(&mut UpdateState) -> R) -> Result<R, String> {
    mutate_update_state_at(&update_state_path(), mutate)
}

pub fn set_auto_update_enabled_at(path: &Path, enabled: bool) -> Result<UpdateState, String> {
    mutate_update_state_at(path, |st| {
        st.auto_update_enabled = enabled;
        if enabled {
            st.check_enabled = true;
        }
        st.clone()
    })
}

pub fn set_auto_update_enabled(enabled: bool) -> Result<UpdateState, String> {
    set_auto_update_enabled_at(&update_state_path(), enabled)
}

pub fn record_last_update_error(err: &str) {
    let _ = mutate_update_state(|st| {
        st.last_error = Some(err.to_string());
    });
}

pub fn is_env_check_disabled() -> bool {
    env::var("GEMINI_UNBOX_NO_UPDATE_CHECK")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub fn effective_auto_update_enabled(state: &UpdateState) -> bool {
    if env::var("GEMINI_UNBOX_NO_AUTO_UPDATE")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
    {
        return false;
    }
    state.auto_update_enabled
}

/// Build a structured JSON summary of current version & auto-update state for MCP `host_allowlist`.
pub fn build_mcp_update_summary(policy: &PolicyConfig) -> Value {
    let current_ver = env!("CARGO_PKG_VERSION");
    let st = load_update_state_for(policy);
    let auto_on = effective_auto_update_enabled(&st);
    let upgrade_to = st.available_upgrade(current_ver).map(str::to_string);

    let mut obj = serde_json::Map::new();
    obj.insert("current_version".into(), json!(current_ver));
    obj.insert("auto_update_enabled".into(), json!(auto_on));
    obj.insert(
        "check_enabled".into(),
        json!(st.check_enabled && !is_env_check_disabled()),
    );
    obj.insert(
        "check_interval_hours".into(),
        json!(CHECK_INTERVAL_SECS / 3600),
    );
    obj.insert("last_check_secs".into(), json!(st.last_check_secs));
    obj.insert("update_available".into(), json!(upgrade_to.is_some()));
    if let Some(ref latest) = st.latest_version {
        obj.insert("latest_version".into(), json!(latest));
    }
    if let Some(ref upg) = upgrade_to {
        obj.insert("available_version".into(), json!(upg));
        obj.insert("upgrade_argv".into(), json!(["gemini-unbox", "update"]));
    }
    Value::Object(obj)
}

/// Fast local metadata check: returns `true` iff background checks are enabled, the running
/// binary is the installed binary in `default_install_dir()`, and 12 hours have elapsed.
pub fn is_installed_binary_check_due() -> bool {
    if is_env_check_disabled() {
        return false;
    }
    let Ok(cur_exe) = env::current_exe() else {
        return false;
    };
    let (install_dir, _) = default_install_dir();
    let installed_bin = install_dir.join(installed_binary_name());
    if !paths_equal(&cur_exe, &installed_bin) {
        return false;
    }
    load_update_state().is_check_due(now_unix_secs())
}

/// Spawn detached `gemini-unbox --update-tick` directly when due (safe inside GUI/runner/Windows).
pub fn maybe_spawn_update_tick_direct() {
    if is_installed_binary_check_due() {
        spawn_update_tick_now();
    }
}

pub fn spawn_update_tick_now() {
    if let Ok(exe) = env::current_exe() {
        let _ = spawn_detached(&exe, &["--update-tick"]);
    }
}

pub fn spawn_ui_update_now() -> bool {
    let Ok(exe) = env::current_exe() else {
        return false;
    };
    spawn_detached(&exe, &["update", "--from-ui"])
}

/// Execute the detached 12-hour background check and return a pure `UpdateTickOutcome`.
pub fn run_background_update_tick() -> Result<UpdateTickOutcome, String> {
    if is_env_check_disabled() {
        return Ok(UpdateTickOutcome::NoAction);
    }
    let Some(worker_guard) = ProcessFileLock::try_acquire(&update_worker_lock_path()) else {
        return Ok(UpdateTickOutcome::NoAction);
    };

    let now = now_unix_secs();
    let proceed = mutate_update_state(|st| {
        if !st.is_check_due(now) {
            return false;
        }
        st.last_attempt_secs = now;
        true
    })
    .unwrap_or(false);
    if !proceed {
        return Ok(UpdateTickOutcome::NoAction);
    }

    let current_ver = env!("CARGO_PKG_VERSION").to_string();
    let repo = resolve_github_repo()?;
    let custom_base = custom_release_base_url()?;

    let latest_tag = match resolve_latest_release_tag(&repo, custom_base.as_deref()) {
        Ok(tag) => tag,
        Err(err) => {
            let _ = mutate_update_state(|st| {
                st.last_check_secs = now_unix_secs();
                st.last_check_ok = false;
                st.last_error = Some(err);
            });
            return Ok(UpdateTickOutcome::NoAction);
        }
    };

    let latest_ver = strip_v_prefix(&latest_tag).to_string();
    let fresh_state = mutate_update_state(|st| {
        st.last_check_secs = now_unix_secs();
        st.last_check_ok = true;
        st.last_error = None;
        st.latest_version = Some(latest_ver.clone());
        st.clone()
    })
    .unwrap_or_else(|_| load_update_state());

    if compare_versions(&latest_ver, &current_ver) != Some(Ordering::Greater) {
        return Ok(UpdateTickOutcome::NoAction);
    }

    if effective_auto_update_enabled(&fresh_state) {
        drop(worker_guard);
        let opts = UpdateOptions {
            target_tag: Some(latest_tag),
            ..UpdateOptions::default()
        };
        return match execute_release_update(&opts, true)? {
            ManualUpdateOutcome::Updated {
                previous_ver,
                installed_ver,
                binary_path,
                is_custom_dir,
            } => Ok(UpdateTickOutcome::AutoUpdated {
                previous_ver,
                installed_ver,
                binary_path,
                is_custom_dir,
            }),
            _ => Ok(UpdateTickOutcome::NoAction),
        };
    }

    let should_notify_toast = fresh_state.notified_version.as_deref() != Some(latest_ver.as_str());
    if should_notify_toast {
        let _ = mutate_update_state(|st| {
            st.notified_version = Some(latest_ver.clone());
        });
    }

    Ok(UpdateTickOutcome::UpdateAvailable {
        current_ver,
        latest_ver,
        should_notify_toast,
    })
}

/// Execute `gemini-unbox update ...` and return a pure `ManualUpdateOutcome`.
pub fn run_manual_update(opts: &UpdateOptions) -> Result<ManualUpdateOutcome, String> {
    if let Some(cmd) = opts.auto_cmd {
        let state = match cmd {
            AutoUpdateCmd::Enable => set_auto_update_enabled(true)?,
            AutoUpdateCmd::Disable => set_auto_update_enabled(false)?,
            AutoUpdateCmd::Status => load_update_state(),
        };
        return Ok(ManualUpdateOutcome::AutoModeChanged { cmd, state });
    }
    execute_release_update(opts, opts.from_ui)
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

fn execute_release_update(
    opts: &UpdateOptions,
    quiet: bool,
) -> Result<ManualUpdateOutcome, String> {
    let _guard = ProcessFileLock::try_acquire(&update_worker_lock_path());
    let current_ver = env!("CARGO_PKG_VERSION").to_string();
    let repo = resolve_github_repo()?;
    let custom_base = custom_release_base_url()?;

    let target_tag = match &opts.target_tag {
        Some(raw) => normalize_tag(raw)?,
        None => resolve_latest_release_tag(&repo, custom_base.as_deref())?,
    };
    let target_ver = strip_v_prefix(&target_tag).to_string();

    if opts.target_tag.is_none() {
        let _ = mutate_update_state(|st| {
            st.last_check_secs = now_unix_secs();
            st.last_check_ok = true;
            st.last_error = None;
            st.latest_version = Some(target_ver.clone());
        });
    }

    let cmp = compare_versions(&target_ver, &current_ver);
    if opts.check_only {
        let st = load_update_state();
        return Ok(ManualUpdateOutcome::CheckedOnly {
            current_ver,
            latest_ver: target_ver,
            update_available: cmp == Some(Ordering::Greater),
            auto_enabled: effective_auto_update_enabled(&st),
        });
    }

    if !opts.force && opts.target_tag.is_none() && cmp != Some(Ordering::Greater) {
        return Ok(ManualUpdateOutcome::AlreadyUpToDate {
            current_ver,
            latest_ver: target_ver,
        });
    }

    let asset = platform_release_asset()?;
    let download_base = match &custom_base {
        Some(base) => format!("{}/{}", base, target_tag),
        None => format!(
            "https://github.com/{}/releases/download/{}",
            repo, target_tag
        ),
    };

    if !quiet {
        println!(
            "Updating gemini-unbox v{} -> v{} ({})...",
            current_ver, target_ver, asset
        );
    }

    let tmp_dir = tempfile::Builder::new()
        .prefix("gemini-unbox-update-")
        .tempdir()
        .map_err(|e| format!("failed to create staging temp dir: {}", e))?;

    let (install_dir, is_custom_dir) = default_install_dir();
    let dest = install_dir.join(installed_binary_name());
    let final_dest = perform_staged_update(
        tmp_dir.path(),
        &download_base,
        &target_tag,
        asset,
        &dest,
        quiet,
    )?;

    let _ = mutate_update_state(|st| {
        st.last_check_secs = now_unix_secs();
        st.last_check_ok = true;
        st.last_error = None;
        if match &st.latest_version {
            Some(existing) => compare_versions(&target_ver, existing) != Some(Ordering::Less),
            None => true,
        } {
            st.latest_version = Some(target_ver.clone());
        }
        st.notified_version = Some(target_ver.clone());
        st.last_updated_version = Some(target_ver.clone());
    });

    Ok(ManualUpdateOutcome::Updated {
        previous_ver: current_ver,
        installed_ver: target_ver,
        binary_path: final_dest,
        is_custom_dir,
    })
}

fn custom_release_base_url() -> Result<Option<String>, String> {
    let Some(val) = env::var("GEMINI_UNBOX_RELEASE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let lower = val.to_ascii_lowercase();
    if !lower.starts_with("https://") && !lower.starts_with("file://") {
        return Err(format!(
            "refusing insecure GEMINI_UNBOX_RELEASE_BASE_URL '{}' (only https:// or local file:// is permitted)",
            val
        ));
    }
    Ok(Some(val))
}

fn perform_staged_update(
    tmp_dir: &Path,
    download_base: &str,
    target_tag: &str,
    asset: &str,
    dest: &Path,
    quiet: bool,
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
    if !quiet {
        println!("Verified SHA-256 checksum: {}", actual_sha);
    }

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
            "invalid release version tag '{}' (expected SemVer like v0.1.2)",
            raw
        ));
    }
    Ok(with_v)
}

/// 2-step GitHub release tag lookup:
/// 1. Zero-rate-limit `HEAD` redirect (`Location: .../releases/tag/vX.Y.Z`).
/// 2. Fallback to GitHub Releases JSON API (`tag_name`).
fn resolve_latest_release_tag(repo: &str, custom_base: Option<&str>) -> Result<String, String> {
    let cwd = env::temp_dir();
    if let Some(base) = custom_base {
        let latest_url = format!("{}/latest_tag", base);
        let body = if latest_url.to_ascii_lowercase().starts_with("https://") {
            run_curl_silent(
                &cwd,
                &[
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--tlsv1.2",
                    "--max-time",
                    "15",
                    &latest_url,
                ],
                20,
            )?
        } else {
            run_curl_silent(&cwd, &["-fsSL", "--max-time", "15", &latest_url], 20)?
        };
        return normalize_tag(body.trim());
    }

    let latest_web_url = format!("https://github.com/{}/releases/latest", repo);
    if let Ok(headers) = run_curl_silent(
        &cwd,
        &[
            "-fsSI",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "10",
            "--max-time",
            "15",
            &latest_web_url,
        ],
        20,
    ) && let Some(tag) = extract_tag_from_redirect_headers(&headers)
    {
        return normalize_tag(&tag);
    }

    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    let body = run_curl_silent(
        &cwd,
        &[
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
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

    let parsed: Value = serde_json::from_str(&body)
        .map_err(|e| format!("invalid JSON from GitHub Releases API: {}", e))?;
    let tag = parsed
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "GitHub Releases API response missing 'tag_name'".to_string())?;
    normalize_tag(tag)
}

fn extract_tag_from_redirect_headers(text: &str) -> Option<String> {
    let mut found = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("location:") {
            let offset = trimmed.len() - rest.len();
            let url = trimmed[offset..].trim();
            if let Some(idx) = url.find("/releases/tag/") {
                let after = &url[idx + "/releases/tag/".len()..];
                let clean = after.split(['?', '#', '/']).next().unwrap_or("").trim();
                if !clean.is_empty() {
                    found = Some(clean.to_string());
                }
            }
        }
    }
    found
}

fn run_curl_silent(cwd: &Path, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let cap = spawn_and_capture_bounded(
        "curl",
        args,
        cwd,
        Duration::from_secs(timeout_secs.max(1)),
        256 * 1024,
        64 * 1024,
        true,
    )
    .map_err(|e| format!("failed to spawn curl: {}", e))?;

    if cap.timed_out {
        return Err("request timed out".to_string());
    }
    if cap.exit_code != Some(0) {
        let err_str = cap.stderr.trim().to_string();
        return Err(if err_str.is_empty() {
            format!("exit code {:?}", cap.exit_code)
        } else {
            err_str
        });
    }
    Ok(cap.stdout)
}

fn fetch_to_file(cwd: &Path, url: &str, dest: &Path) -> Result<(), String> {
    let dest_str = clean_canonical_path(dest.to_path_buf())
        .display()
        .to_string();
    if url.to_ascii_lowercase().starts_with("https://") {
        let args = [
            "-fsSL",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "15",
            "--max-time",
            "180",
            "-o",
            &dest_str,
            url,
        ];
        run_curl_silent(cwd, &args, 190).map(|_| ())
    } else {
        let args = [
            "-fsSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "180",
            "-o",
            &dest_str,
            url,
        ];
        run_curl_silent(cwd, &args, 190).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_header_extractor_parses_release_tag() {
        let headers = "HTTP/2 302 \r\nlocation: https://github.com/M-Adoo/gemini-unbox/releases/tag/v0.2.3\r\n";
        assert_eq!(
            extract_tag_from_redirect_headers(headers).as_deref(),
            Some("v0.2.3")
        );
    }

    #[test]
    fn default_update_state_is_check_only_and_preserves_concurrent_auto_toggle() {
        let mut st = UpdateState::default();
        assert!(!st.auto_update_enabled);
        assert!(st.check_enabled);
        assert!(st.is_check_due(1_700_000_000));

        st.last_check_secs = 1_700_000_000;
        st.last_check_ok = true;
        assert!(!st.is_check_due(1_700_000_000 + 43_199));
        assert!(st.is_check_due(1_700_000_000 + 43_200));

        st.last_check_ok = false;
        assert!(!st.is_check_due(1_700_000_000 + 3_599));
        assert!(st.is_check_due(1_700_000_000 + 3_600));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update.json");
        mutate_update_state_at(&path, |cur| *cur = st.clone()).unwrap();

        set_auto_update_enabled_at(&path, true).unwrap();
        mutate_update_state_at(&path, |s| {
            s.latest_version = Some("0.2.0".to_string());
        })
        .unwrap();

        let loaded = load_update_state_from(&path);
        assert!(loaded.auto_update_enabled);
        assert_eq!(loaded.available_upgrade("0.1.1"), Some("0.2.0"));
    }

    #[test]
    fn staged_update_verifies_checksum_and_rejects_tampered_binary() {
        let asset = "gemini-unbox-test-bin";
        let dir = tempfile::tempdir().unwrap();
        let rel_dir = dir.path().join("releases").join("v9.9.9");
        let work_dir = dir.path().join("work");
        let dest_bin = dir.path().join("installed").join("gemini-unbox");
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
        let err = perform_staged_update(&work_dir, &file_url, "v9.9.9", asset, &dest_bin, true)
            .expect_err("must reject mismatched SHA-256");
        assert!(err.contains("SHA-256 checksum mismatch"), "got: {}", err);
        assert!(!dest_bin.exists());

        fs::write(
            rel_dir.join("SHA256SUMS.txt"),
            format!("{}  {}\n", real_hash, asset),
        )
        .unwrap();
        perform_staged_update(&work_dir, &file_url, "v9.9.9", asset, &dest_bin, true).unwrap();
        assert_eq!(
            fs::read(&dest_bin).unwrap(),
            b"verified-release-payload-v9.9.9"
        );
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
