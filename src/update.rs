//! Release version checker, 12-hour background update monitor, native OS system notifications,
//! and SHA-256 verified self-updater (`gemini-unbox update`).
//!
//! Default policy:
//! - `auto_update_enabled = false` (check-only by default; user can opt in via the `◆ Unbox`
//!   toggle switch or `gemini-unbox update --auto on`).
//! - Checks GitHub Releases at most once every 12 hours in a detached background worker.
//! - When `auto_update_enabled == false` and a newer release is found:
//!   1. Persists `latest_version` in `update.json` so the bottom-right `◆ Unbox` capsule
//!      lights up its reminder dot (`●`) and shows an in-capsule 1-click `[立即更新]` banner.
//!   2. Sends a one-time-per-version, non-intrusive native OS system notification.
//! - When `auto_update_enabled == true` and a newer release is found, automatically verifies
//!   `SHA256SUMS.txt`, atomically swaps the binary, reloads the runner/companion, and posts
//!   a quiet completion notification.

use crate::installer::{
    compare_versions, default_install_dir, install_binary_atomically, installed_binary_name,
    parse_semver, same_file_path, strip_v_prefix,
};
use crate::json::{self, JsonValue};
use crate::policy::{clean_canonical_path, default_config_dir, user_home_dir};
use crate::sha256::{parse_expected_sha256, sha256_file_hex};
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewMode {
    Show,
    Clear,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    pub check_only: bool,
    pub force: bool,
    pub from_ui: bool,
    pub no_notify: bool,
    pub target_tag: Option<String>,
    pub auto_cmd: Option<AutoUpdateCmd>,
    pub preview: Option<PreviewMode>,
}

/// Persistent update check & preference state stored in `~/.config/gemini-unbox/update.json`
/// (or `%APPDATA%\gemini-unbox\update.json` on Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateState {
    /// Off by default (`false`): only checks and notifies unless explicitly enabled by user.
    pub auto_update_enabled: bool,
    /// Periodic 12h check toggle (`true` by default).
    pub check_enabled: bool,
    /// Unix timestamp of the most recent completed background/manual version check.
    pub last_check_secs: u64,
    /// Whether the most recent check succeeded.
    pub last_check_ok: bool,
    /// Unix timestamp when a background tick worker last started (prevents spawn storms).
    pub last_attempt_secs: u64,
    /// Latest known SemVer string without leading `v` (e.g. `"0.1.2"`).
    pub latest_version: Option<String>,
    /// Version for which the native OS notification has already been sent (e.g. `"0.1.2"`).
    pub notified_version: Option<String>,
    /// Most recently installed version via self-update, if any.
    pub last_updated_version: Option<String>,
    /// Optional error message from the last check or UI-triggered update attempt.
    pub last_error: Option<String>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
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
    pub fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            ("version", JsonValue::Int(1)),
            (
                "auto_update_enabled",
                JsonValue::Bool(self.auto_update_enabled),
            ),
            ("check_enabled", JsonValue::Bool(self.check_enabled)),
            (
                "last_check_secs",
                JsonValue::Int(self.last_check_secs as i64),
            ),
            ("last_check_ok", JsonValue::Bool(self.last_check_ok)),
            (
                "last_attempt_secs",
                JsonValue::Int(self.last_attempt_secs as i64),
            ),
        ];
        if let Some(ref v) = self.latest_version {
            fields.push(("latest_version", JsonValue::str(v)));
        }
        if let Some(ref v) = self.notified_version {
            fields.push(("notified_version", JsonValue::str(v)));
        }
        if let Some(ref v) = self.last_updated_version {
            fields.push(("last_updated_version", JsonValue::str(v)));
        }
        if let Some(ref e) = self.last_error {
            fields.push(("last_error", JsonValue::str(e)));
        }
        JsonValue::obj(fields)
    }

    pub fn from_json(val: &JsonValue) -> Self {
        let mut st = Self::default();
        if let Some(JsonValue::Bool(b)) = val.get("auto_update_enabled") {
            st.auto_update_enabled = *b;
        }
        if let Some(JsonValue::Bool(b)) = val.get("check_enabled") {
            st.check_enabled = *b;
        }
        if let Some(n) = val.get("last_check_secs").and_then(|v| v.as_i64()) {
            st.last_check_secs = n.max(0) as u64;
        }
        if let Some(JsonValue::Bool(b)) = val.get("last_check_ok") {
            st.last_check_ok = *b;
        }
        if let Some(n) = val.get("last_attempt_secs").and_then(|v| v.as_i64()) {
            st.last_attempt_secs = n.max(0) as u64;
        }
        st.latest_version = val
            .get("latest_version")
            .and_then(|v| v.as_str())
            .map(|s| strip_v_prefix(s.trim()).to_string())
            .filter(|s| !s.is_empty());
        st.notified_version = val
            .get("notified_version")
            .and_then(|v| v.as_str())
            .map(|s| strip_v_prefix(s.trim()).to_string())
            .filter(|s| !s.is_empty());
        st.last_updated_version = val
            .get("last_updated_version")
            .and_then(|v| v.as_str())
            .map(|s| strip_v_prefix(s.trim()).to_string())
            .filter(|s| !s.is_empty());
        st.last_error = val
            .get("last_error")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        st
    }

    /// Returns `Some(latest_ver)` if `latest_version` is strictly newer than `current_ver`.
    pub fn available_upgrade<'a>(&'a self, current_ver: &str) -> Option<&'a str> {
        let latest = self.latest_version.as_deref()?;
        if compare_versions(latest, current_ver) == Some(Ordering::Greater) {
            Some(latest)
        } else {
            None
        }
    }

    /// Returns `true` when another periodic background check is due at `now_secs`.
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

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn update_state_path() -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_UPDATE_STATE_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    default_config_dir(&user_home_dir()).join("update.json")
}

pub fn update_state_path_for_policy(policy: &crate::policy::PolicyConfig) -> PathBuf {
    if let Some(custom) = env::var_os("GEMINI_UNBOX_UPDATE_STATE_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    match policy.allowlist_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("update.json"),
        _ => update_state_path(),
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn update_lock_path() -> PathBuf {
    let state_path = update_state_path();
    match state_path.parent() {
        Some(dir) => dir.join("update.lock"),
        None => PathBuf::from("update.lock"),
    }
}

pub fn load_update_state_from(path: &Path) -> UpdateState {
    let Ok(raw) = fs::read_to_string(path) else {
        return UpdateState::default();
    };
    let Ok(parsed) = json::parse(&raw) else {
        return UpdateState::default();
    };
    UpdateState::from_json(&parsed)
}

pub fn load_update_state() -> UpdateState {
    load_update_state_from(&update_state_path())
}

pub fn load_update_state_for_policy(policy: &crate::policy::PolicyConfig) -> UpdateState {
    load_update_state_from(&update_state_path_for_policy(policy))
}

pub fn save_update_state_to(path: &Path, state: &UpdateState) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, state.to_json().to_json_pretty())
        .map_err(|e| format!("failed to write '{}': {}", tmp.display(), e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| format!("failed to save '{}': {}", path.display(), e))
}

pub fn save_update_state(state: &UpdateState) -> Result<(), String> {
    save_update_state_to(&update_state_path(), state)
}

pub fn set_auto_update_enabled_at(path: &Path, enabled: bool) -> Result<UpdateState, String> {
    let mut st = load_update_state_from(path);
    st.auto_update_enabled = enabled;
    if enabled {
        st.check_enabled = true;
    }
    save_update_state_to(path, &st)?;
    Ok(st)
}

pub fn set_auto_update_enabled(enabled: bool) -> Result<UpdateState, String> {
    set_auto_update_enabled_at(&update_state_path(), enabled)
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
pub fn build_mcp_update_summary_for_policy(policy: &crate::policy::PolicyConfig) -> JsonValue {
    let current_ver = env!("CARGO_PKG_VERSION");
    let st = load_update_state_for_policy(policy);
    let auto_on = effective_auto_update_enabled(&st);
    let upgrade_to = st.available_upgrade(current_ver).map(|s| s.to_string());

    let mut fields = vec![
        ("current_version", JsonValue::str(current_ver)),
        ("auto_update_enabled", JsonValue::Bool(auto_on)),
        (
            "check_enabled",
            JsonValue::Bool(st.check_enabled && !is_env_check_disabled()),
        ),
        (
            "check_interval_hours",
            JsonValue::Int((CHECK_INTERVAL_SECS / 3600) as i64),
        ),
        ("last_check_secs", JsonValue::Int(st.last_check_secs as i64)),
        ("update_available", JsonValue::Bool(upgrade_to.is_some())),
    ];
    if let Some(ref latest) = st.latest_version {
        fields.push(("latest_version", JsonValue::str(latest)));
    }
    if let Some(ref upg) = upgrade_to {
        fields.push(("available_version", JsonValue::str(upg)));
        fields.push((
            "upgrade_argv",
            JsonValue::Array(vec![
                JsonValue::str("gemini-unbox"),
                JsonValue::str("update"),
            ]),
        ));
    }
    JsonValue::obj(fields)
}

/// Fast, non-blocking check invoked from MCP server startup, runner daemon, or companion UI.
/// Reads only local metadata; spawns a detached `--update-tick` worker if 12 hours have elapsed
/// and the running executable is the installed binary in `default_install_dir()`.
pub fn maybe_spawn_background_update_check() {
    if is_env_check_disabled() {
        return;
    }
    let Ok(cur_exe) = env::current_exe() else {
        return;
    };
    let (install_dir, _) = default_install_dir();
    let installed_bin = install_dir.join(installed_binary_name());
    if !same_file_path(&cur_exe, &installed_bin) {
        return;
    }

    let st = load_update_state();
    let now = now_unix_secs();
    if !st.is_check_due(now) {
        return;
    }

    #[cfg(target_os = "macos")]
    {
        if !is_macos_aqua_session() && crate::runner::try_trigger_update_tick_via_daemon() {
            return;
        }
    }

    spawn_update_tick_process_now();
}

/// Spawn detached `gemini-unbox --update-tick` immediately without blocking caller.
pub fn spawn_update_tick_process_now() {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("--update-tick")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let _ = cmd.spawn();
}

/// Spawn detached `gemini-unbox update --from-ui` when the user clicks `[立即更新]` inside the capsule.
pub fn spawn_ui_triggered_update_now() -> bool {
    let Ok(exe) = env::current_exe() else {
        return false;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["update", "--from-ui"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.spawn().is_ok()
}

/// Entry point for detached `gemini-unbox --update-tick` worker.
pub fn run_background_update_tick() -> Result<(), String> {
    if is_env_check_disabled() {
        return Ok(());
    }
    let Some(_lock_guard) = UpdateProcessLock::try_acquire() else {
        return Ok(());
    };

    let now = now_unix_secs();
    let mut st = load_update_state();
    if !st.is_check_due(now) {
        return Ok(());
    }

    st.last_attempt_secs = now;
    let _ = save_update_state(&st);

    let current_ver = env!("CARGO_PKG_VERSION");
    let repo = resolve_github_repo()?;
    let custom_base = custom_release_base_url();

    let latest_tag = match resolve_latest_release_tag(&repo, custom_base.as_deref()) {
        Ok(tag) => tag,
        Err(err) => {
            st.last_check_secs = now_unix_secs();
            st.last_check_ok = false;
            st.last_error = Some(err);
            let _ = save_update_state(&st);
            return Ok(());
        }
    };

    let latest_ver = strip_v_prefix(&latest_tag).to_string();
    st.last_check_secs = now_unix_secs();
    st.last_check_ok = true;
    st.last_error = None;
    st.latest_version = Some(latest_ver.clone());
    let _ = save_update_state(&st);

    if compare_versions(&latest_ver, current_ver) != Some(Ordering::Greater) {
        return Ok(());
    }

    if effective_auto_update_enabled(&st) {
        let opts = UpdateOptions {
            target_tag: Some(latest_tag),
            ..UpdateOptions::default()
        };
        drop(_lock_guard);
        let res = run_update_internal(&opts, true);
        if res.is_ok() {
            send_os_notification(
                &format!("gemini-unbox 已自动更新至 v{}", latest_ver),
                Some(&format!("原版本 v{}", current_ver)),
                "SHA-256 校验通过，守护进程与伴随胶囊已自动重载。",
            );
        }
        return res;
    }

    // Default (`auto_update_enabled == false`):
    // 1. Ensure the companion capsule is running so its reminder dot (`●`) & banner are visible.
    crate::dialog::ensure_companion_running_now();

    // 2. Send a one-time-per-version, non-intrusive native OS notification.
    if st.notified_version.as_deref() != Some(latest_ver.as_str()) && can_send_os_notification() {
        st.notified_version = Some(latest_ver.clone());
        let _ = save_update_state(&st);
        send_update_available_notification(current_ver, &latest_ver);
    }

    Ok(())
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
    if let Some(preview_mode) = opts.preview {
        return handle_preview_cmd(preview_mode, opts.target_tag.as_deref(), opts.no_notify);
    }
    if let Some(auto_cmd) = opts.auto_cmd {
        return handle_auto_update_cmd(auto_cmd);
    }
    run_update_non_preview(opts)
}

fn resolve_preview_version(current_ver: &str, custom_tag: Option<&str>) -> Result<String, String> {
    if let Some(raw) = custom_tag {
        let tag = normalize_tag(raw)?;
        return Ok(strip_v_prefix(&tag).to_string());
    }
    Ok(match parse_semver(current_ver) {
        Some((maj, min, _, _)) => format!("{}.{}.0", maj, min + 1),
        None => "0.2.0".to_string(),
    })
}

fn handle_preview_cmd(
    mode: PreviewMode,
    custom_tag: Option<&str>,
    no_notify: bool,
) -> Result<(), String> {
    let current_ver = env!("CARGO_PKG_VERSION");
    match mode {
        PreviewMode::Clear => {
            let mut st = load_update_state();
            st.latest_version = Some(current_ver.to_string());
            st.notified_version = None;
            st.last_error = None;
            save_update_state(&st)?;
            println!(
                "Cleared update preview state in {} (restored to current v{}).",
                update_state_path().display(),
                current_ver
            );
            Ok(())
        }
        PreviewMode::Show => {
            let preview_ver = resolve_preview_version(current_ver, custom_tag)?;
            let mut st = load_update_state();
            st.last_check_secs = now_unix_secs();
            st.last_check_ok = true;
            st.last_error = None;
            st.latest_version = Some(preview_ver.clone());
            st.notified_version = Some(preview_ver.clone());
            save_update_state(&st)?;

            crate::dialog::ensure_companion_running_now();
            if !no_notify {
                send_update_available_notification(current_ver, &preview_ver);
            }

            println!(
                "Previewing update notification v{} -> v{} (saved to {}):",
                current_ver,
                preview_ver,
                update_state_path().display()
            );
            println!(
                "  1. Bottom-right ◆ Unbox capsule now shows the coral reminder dot (●) and 1-click [立即更新] banner."
            );
            if !no_notify {
                println!(
                    "  2. Non-intrusive native OS notification sent (clear anytime with 'gemini-unbox update --preview off')."
                );
            }
            Ok(())
        }
    }
}

fn run_update_non_preview(opts: &UpdateOptions) -> Result<(), String> {
    let res = run_update_internal(opts, opts.from_ui);
    if opts.from_ui
        && let Err(ref err) = res
    {
        let mut st = load_update_state();
        st.last_error = Some(err.clone());
        let _ = save_update_state(&st);
        send_os_notification(
            "gemini-unbox 更新失败",
            None,
            &format!("{}（可在终端运行 gemini-unbox update 查看详情）", err),
        );
    }
    res
}

fn handle_auto_update_cmd(cmd: AutoUpdateCmd) -> Result<(), String> {
    let current_ver = env!("CARGO_PKG_VERSION");
    match cmd {
        AutoUpdateCmd::Enable => {
            let st = set_auto_update_enabled(true)?;
            println!(
                "Auto-update: ENABLED (saved to {})",
                update_state_path().display()
            );
            println!(
                "gemini-unbox will check GitHub Releases every 12 hours and automatically install SHA-256 verified updates."
            );
            if let Some(upg) = st.available_upgrade(current_ver) {
                println!(
                    "Tip: Release v{} is already available — run 'gemini-unbox update' to install immediately.",
                    upg
                );
            }
            Ok(())
        }
        AutoUpdateCmd::Disable => {
            let _ = set_auto_update_enabled(false)?;
            println!(
                "Auto-update: DISABLED / check-only (default, saved to {})",
                update_state_path().display()
            );
            println!(
                "gemini-unbox will check every 12 hours and notify you via the ◆ Unbox capsule dot and a non-intrusive OS notification without replacing the binary automatically."
            );
            Ok(())
        }
        AutoUpdateCmd::Status => {
            print_update_status_summary();
            Ok(())
        }
    }
}

pub fn print_update_status_summary() {
    let current_ver = env!("CARGO_PKG_VERSION");
    let st = load_update_state();
    let auto_on = effective_auto_update_enabled(&st);
    println!("Current version : v{}", current_ver);
    println!(
        "Auto-update     : {}",
        if auto_on {
            "ON (checks every 12h & installs SHA-256 verified updates automatically)"
        } else if st.check_enabled && !is_env_check_disabled() {
            "OFF (default — checks every 12h, notifies via ◆ Unbox capsule dot & OS notification)"
        } else {
            "DISABLED (background checks turned off)"
        }
    );
    println!("State file      : {}", update_state_path().display());
    if st.last_check_secs == 0 {
        println!("Last check      : never");
    } else {
        let ago_mins = now_unix_secs().saturating_sub(st.last_check_secs) / 60;
        println!(
            "Last check      : {} min(s) ago ({})",
            ago_mins,
            if st.last_check_ok { "OK" } else { "failed" }
        );
    }
    match st.latest_version.as_deref() {
        Some(latest) => match st.available_upgrade(current_ver) {
            Some(upg) => println!(
                "Latest release  : v{} (UPDATE AVAILABLE — run 'gemini-unbox update')",
                upg
            ),
            None => println!("Latest release  : v{} (up to date)", latest),
        },
        None => println!("Latest release  : unknown (run 'gemini-unbox update --check')"),
    }
}

fn run_update_internal(opts: &UpdateOptions, quiet: bool) -> Result<(), String> {
    let _guard = UpdateProcessLock::try_acquire();
    let current_ver = env!("CARGO_PKG_VERSION");
    let repo = resolve_github_repo()?;
    let custom_base = custom_release_base_url();

    let target_tag = match &opts.target_tag {
        Some(raw) => normalize_tag(raw)?,
        None => resolve_latest_release_tag(&repo, custom_base.as_deref())?,
    };
    let target_ver = strip_v_prefix(&target_tag);

    if opts.target_tag.is_none() {
        let mut st = load_update_state();
        st.last_check_secs = now_unix_secs();
        st.last_check_ok = true;
        st.last_error = None;
        st.latest_version = Some(target_ver.to_string());
        let _ = save_update_state(&st);
    }

    let cmp = compare_versions(target_ver, current_ver);
    if opts.check_only {
        let st = load_update_state();
        let mode_note = if effective_auto_update_enabled(&st) {
            "auto-update: ON"
        } else {
            "auto-update: OFF (check & notify every 12h)"
        };
        match cmp {
            Some(Ordering::Greater) => {
                if !quiet {
                    println!(
                        "Update available: gemini-unbox v{} -> v{} ({})",
                        current_ver, target_ver, mode_note
                    );
                    println!("Run 'gemini-unbox update' to verify SHA-256 and install.");
                }
            }
            _ => {
                if !quiet {
                    println!(
                        "gemini-unbox v{} is up to date (latest release: v{}, {}).",
                        current_ver, target_ver, mode_note
                    );
                }
            }
        }
        return Ok(());
    }

    if !opts.force && opts.target_tag.is_none() && cmp != Some(Ordering::Greater) {
        if !quiet {
            println!(
                "gemini-unbox v{} is already up to date (latest release: v{}).",
                current_ver, target_ver
            );
        }
        #[cfg(target_os = "macos")]
        {
            if let Some((_, daemon_ver)) = crate::runner::ping_daemon()
                && daemon_ver != current_ver
                && let Some(session) = crate::runner::reload_running_daemon()
                && !quiet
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

    if !quiet {
        println!(
            "Updating gemini-unbox v{} -> v{} ({})...",
            current_ver, target_ver, asset
        );
    }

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
    let result = perform_staged_update(&tmp_dir, &download_base, &target_tag, asset, &dest, quiet);
    let _ = fs::remove_dir_all(&tmp_dir);
    let final_dest = result?;

    {
        let mut st = load_update_state();
        st.last_check_secs = now_unix_secs();
        st.last_check_ok = true;
        st.last_error = None;
        if match &st.latest_version {
            Some(existing) => compare_versions(target_ver, existing) != Some(Ordering::Less),
            None => true,
        } {
            st.latest_version = Some(target_ver.to_string());
        }
        st.notified_version = Some(target_ver.to_string());
        st.last_updated_version = Some(target_ver.to_string());
        let _ = save_update_state(&st);
    }

    if !quiet {
        println!(
            "Updated gemini-unbox v{} -> v{} at {}",
            current_ver,
            target_ver,
            final_dest.display()
        );
    }

    #[cfg(target_os = "macos")]
    if !is_custom_dir {
        match crate::runner::install_launch_agent(&final_dest) {
            Ok(session) => {
                if !quiet {
                    println!(
                        "Reloaded macOS Aqua LaunchAgent ({}) -> session: {}",
                        crate::runner::LAUNCH_AGENT_LABEL,
                        session
                    );
                }
            }
            Err(e) => {
                if !quiet {
                    eprintln!("Warning: could not reload macOS LaunchAgent ({})", e);
                }
            }
        }
    }
    #[cfg(windows)]
    if !is_custom_dir {
        crate::dialog::stop_companion_process();
        crate::dialog::spawn_companion_from_path(&final_dest);
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = is_custom_dir;

    if opts.from_ui {
        send_os_notification(
            &format!("gemini-unbox 已更新至 v{}", target_ver),
            Some(&format!("原版本 v{}", current_ver)),
            "SHA-256 校验通过，守护进程与伴随胶囊已自动重载。",
        );
    }
    if !quiet {
        println!(
            "Note: Updated binary takes effect immediately on the next MCP tool call (open a New Chat only if MCP tool definitions changed)."
        );
    }
    Ok(())
}

fn custom_release_base_url() -> Option<String> {
    env::var("GEMINI_UNBOX_RELEASE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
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

/// Run `curl` silently without flashing a console window on Windows, honoring host proxy overrides.
fn run_curl_silent(cwd: &Path, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let host_path = crate::exec::build_host_path();
    let curl_bin = crate::exec::resolve_executable("curl", &host_path);

    let mut cmd = Command::new(&curl_bin);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", &host_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if let Ok(bridge) =
        crate::env_bridge::EnvBridge::load(&crate::env_bridge::default_env_bridge_path())
    {
        for (k, v) in bridge.env_for_program("curl") {
            cmd.env(k, v);
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn curl: {}", e))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.take(256 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Duration::from_secs(timeout_secs.max(1));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if start.elapsed() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("failed waiting for curl: {}", e));
            }
        }
    };

    let out_bytes = out_handle.join().unwrap_or_default();
    let err_bytes = err_handle.join().unwrap_or_default();
    let Some(st) = status else {
        return Err("request timed out".to_string());
    };
    if !st.success() {
        let err_str = String::from_utf8_lossy(&err_bytes).trim().to_string();
        return Err(if err_str.is_empty() {
            format!("exit code {:?}", st.code())
        } else {
            err_str
        });
    }
    Ok(String::from_utf8_lossy(&out_bytes).into_owned())
}

fn fetch_text(cwd: &Path, flags: &[&str], timeout_secs: u64) -> Result<String, String> {
    run_curl_silent(cwd, flags, timeout_secs)
}

fn fetch_to_file(cwd: &Path, url: &str, dest: &Path) -> Result<(), String> {
    let dest_str = clean_canonical_path(dest.to_path_buf())
        .display()
        .to_string();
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

struct UpdateProcessLock {
    #[cfg(unix)]
    _file: fs::File,
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

impl UpdateProcessLock {
    fn try_acquire() -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe extern "C" {
                fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
            }
            const LOCK_EX: std::ffi::c_int = 2;
            const LOCK_NB: std::ffi::c_int = 4;

            let lock_path = update_lock_path();
            if let Some(parent) = lock_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let file = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&lock_path)
                .ok()?;
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc != 0 {
                return None;
            }
            Some(Self { _file: file })
        }

        #[cfg(windows)]
        {
            use std::ffi::c_void;
            use std::ptr::null_mut;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CreateMutexW(
                    attrs: *mut c_void,
                    initial_owner: i32,
                    name: *const u16,
                ) -> *mut c_void;
                fn GetLastError() -> u32;
                fn CloseHandle(h: *mut c_void) -> i32;
            }
            const ERROR_ALREADY_EXISTS: u32 = 183;
            let name: Vec<u16> = "Local\\GeminiUnboxUpdateTickMutexV1"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let h = CreateMutexW(null_mut(), 1, name.as_ptr());
                if h.is_null() {
                    return None;
                }
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    CloseHandle(h);
                    return None;
                }
                Some(Self { handle: h })
            }
        }

        #[cfg(not(any(unix, windows)))]
        {
            Some(Self {})
        }
    }
}

#[cfg(windows)]
impl Drop for UpdateProcessLock {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CloseHandle(h: *mut std::ffi::c_void) -> i32;
        }
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn is_macos_aqua_session() -> bool {
    Command::new("/bin/launchctl")
        .arg("managername")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .is_some_and(|s| s == "Aqua")
}

fn can_send_os_notification() -> bool {
    for var in ["GEMINI_UNBOX_NO_OS_NOTIFY", "GEMINI_UNBOX_NO_OS_DIALOG"] {
        if env::var(var)
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        {
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    {
        is_macos_aqua_session()
    }
    #[cfg(windows)]
    {
        true
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        false
    }
}

fn send_update_available_notification(current_ver: &str, latest_ver: &str) {
    if !can_send_os_notification() {
        return;
    }
    let title = format!("gemini-unbox 发现新版本 v{}", latest_ver);
    let body = format!(
        "当前 v{} — 点右侧「更新」或右下角 ◆ Unbox 胶囊升级",
        current_ver
    );
    crate::toast::spawn_toast_notification(&title, &body, true);
}

/// Post a non-intrusive, focus-preserving native desktop notification banner
/// (`NSPanel` top-right banner on macOS; `WS_EX_NOACTIVATE` toast on Windows).
fn send_os_notification(title: &str, subtitle: Option<&str>, body: &str) {
    if !can_send_os_notification() {
        return;
    }
    let full_body = match subtitle.filter(|s| !s.is_empty()) {
        Some(sub) => format!("{} · {}", sub, body),
        None => body.to_string(),
    };
    crate::toast::spawn_toast_notification(title, &full_body, false);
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
    fn default_update_state_is_check_only_with_12h_cadence() {
        let mut st = UpdateState::default();
        assert!(
            !st.auto_update_enabled,
            "auto-update MUST be off by default"
        );
        assert!(st.check_enabled, "12h check MUST be enabled by default");
        assert!(st.is_check_due(1_700_000_000));

        st.last_check_secs = 1_700_000_000;
        st.last_check_ok = true;
        assert!(!st.is_check_due(1_700_000_000 + 43_199));
        assert!(st.is_check_due(1_700_000_000 + 43_200));

        st.last_check_ok = false;
        assert!(!st.is_check_due(1_700_000_000 + 3_599));
        assert!(st.is_check_due(1_700_000_000 + 3_600));

        st.latest_version = Some("0.2.0".to_string());
        assert_eq!(st.available_upgrade("0.1.1"), Some("0.2.0"));
        assert_eq!(st.available_upgrade("0.2.0"), None);
        assert_eq!(st.available_upgrade("0.3.0"), None);

        let tmp = env::temp_dir().join(format!("gemini_unbox_upstate_{}.json", std::process::id()));
        save_update_state_to(&tmp, &st).unwrap();
        let loaded = load_update_state_from(&tmp);
        assert_eq!(loaded, st);
        let _ = fs::remove_file(&tmp);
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
