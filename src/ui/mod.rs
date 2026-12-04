//! Layer 3: Unified cross-platform UI facade (`◆ Unbox` companion capsule + focus-safe toast).
//!
//! Strictly unidirectional (`L3a`): depends ONLY on `L0`–`L2` (`paths`, `fs_store`, `policy`,
//! `history`, `exec`, `update`). Never imports `runner` (`L3b`) or `mcp`/`cli` (`L4`).

pub mod companion;
pub mod geometry;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win32;

pub use companion::{
    DEFAULT_BOTTOM_OFFSET, DEFAULT_RIGHT_INSET, SavedUiState, load_saved_ui_state, ui_state_path,
};

use crate::fs_store::{spawn_detached, update_json_locked};
use crate::paths::config_dir;
use crate::policy::PolicyConfig;
#[cfg(target_os = "macos")]
use companion::companion_pid_path;
use companion::companion_stop_path;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Open a native OS directory picker dialog (`NSOpenPanel` on macOS, `IFileOpenDialog` on Windows).
#[cfg(any(target_os = "macos", windows))]
pub fn pick_workspace_folder() -> Option<String> {
    rfd::FileDialog::new()
        .set_title("选择要授权给 gemini-unbox 的工作区目录")
        .pick_folder()
        .map(|p| p.display().to_string())
}

/// Persist `hidden` in `ui.json` without starting or calling higher-level `runner` daemons.
pub fn set_ui_hidden_state(hidden: bool) -> Result<(), String> {
    update_json_locked(&ui_state_path(), true, |cur: &mut SavedUiState| {
        *cur = cur.normalized();
        cur.hidden = hidden;
        Ok(())
    })?;
    if hidden {
        stop_companion_process();
    } else {
        let _ = fs::remove_file(companion_stop_path());
    }
    Ok(())
}

/// Remove `ui.json` to restore default bottom-right offsets (`right=20pt, bottom=116pt`).
pub fn reset_saved_position_state() -> Result<bool, String> {
    let path = ui_state_path();
    let existed = path.exists();
    if existed {
        fs::remove_file(&path)
            .map_err(|e| format!("failed to remove '{}': {}", path.display(), e))?;
    }
    let _ = fs::remove_file(companion_stop_path());
    Ok(existed)
}

/// Spawn detached `--companion` from `exe` if not hidden in `ui.json`.
pub fn spawn_companion_from_path(exe: &Path) {
    if load_saved_ui_state().hidden {
        return;
    }
    let _ = fs::remove_file(companion_stop_path());
    let _ = spawn_detached(exe, &["--companion"]);
}

/// Spawn detached `--companion` using `env::current_exe()` directly in the current session.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn spawn_companion_local() {
    if let Ok(exe) = env::current_exe() {
        spawn_companion_from_path(&exe);
    }
}

/// Gracefully stop any running `--companion` instance across macOS and Windows.
pub fn stop_companion_process() {
    let stop_file = companion_stop_path();
    if let Some(parent) = stop_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&stop_file, b"stop\n");

    #[cfg(target_os = "macos")]
    {
        if let Ok(raw) = fs::read_to_string(companion_pid_path())
            && let Ok(pid) = raw.trim().parse::<i32>()
            && pid > 1
        {
            unsafe {
                let _ = libc::kill(pid, libc::SIGTERM);
            }
        }
        thread::sleep(Duration::from_millis(60));
        let _ = fs::remove_file(companion_pid_path());
    }

    #[cfg(windows)]
    {
        thread::sleep(Duration::from_millis(80));
    }
}

/// Entry point for detached `gemini-unbox --companion`.
pub fn run_companion_process(policy: &PolicyConfig) -> Result<(), String> {
    if load_saved_ui_state().hidden {
        return Ok(());
    }
    let _ = fs::remove_file(companion_stop_path());

    #[cfg(target_os = "macos")]
    {
        macos::run_macos_companion(policy.clone())
    }
    #[cfg(windows)]
    {
        win32::run_win32_companion(policy.clone())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = policy;
        Ok(())
    }
}

/// Inspect live companion process, matched Gemini host window, and occlusion state.
pub fn diagnose_companion_runtime(policy: &PolicyConfig) -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        macos::diagnose_macos_companion(policy)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = policy;
        Vec::new()
    }
}

#[cfg(any(target_os = "macos", windows))]
fn toast_slot_path() -> PathBuf {
    config_dir().join("toast.active")
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) fn claim_active_toast_slot() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let token = format!("{}:{}", std::process::id(), nanos);
    let slot = toast_slot_path();
    if let Some(parent) = slot.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&slot, &token);
    token
}

#[cfg(any(target_os = "macos", windows))]
pub(crate) fn is_active_toast_slot(expected_token: &str) -> bool {
    fs::read_to_string(toast_slot_path())
        .map(|s| s.trim() == expected_token)
        .unwrap_or(true)
}

pub fn can_send_os_notification() -> bool {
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
        crate::exec::is_macos_aqua_session()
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

pub fn spawn_toast_notification(title: &str, body: &str, action_update: bool) {
    if !can_send_os_notification() {
        return;
    }
    let Ok(exe) = env::current_exe() else {
        return;
    };
    if action_update {
        let _ = spawn_detached(&exe, &["--toast-notify", title, body, "--action-update"]);
    } else {
        let _ = spawn_detached(&exe, &["--toast-notify", title, body]);
    }
}

pub fn notify_update_available(current_ver: &str, latest_ver: &str) {
    let title = format!("gemini-unbox 发现新版本 v{}", latest_ver);
    let body = format!(
        "当前 v{} — 点右侧「更新」或右下角 ◆ Unbox 胶囊升级",
        current_ver
    );
    spawn_toast_notification(&title, &body, true);
}

pub fn notify_update_installed(previous_ver: &str, installed_ver: &str, auto: bool) {
    let title = if auto {
        format!("gemini-unbox 已自动更新至 v{}", installed_ver)
    } else {
        format!("gemini-unbox 已更新至 v{}", installed_ver)
    };
    let body = format!(
        "原版本 v{} · SHA-256 校验通过，守护进程与伴随胶囊已自动重载。",
        previous_ver
    );
    spawn_toast_notification(&title, &body, false);
}

pub fn notify_update_failed(err: &str) {
    spawn_toast_notification(
        "gemini-unbox 更新失败",
        &format!("{}（可在终端运行 gemini-unbox update 查看详情）", err),
        false,
    );
}

/// Entry point for detached `gemini-unbox --toast-notify <title> <body> [--action-update]`.
pub fn run_toast_process(title: &str, body: &str, action_update: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos::run_macos_toast(title, body, action_update)
    }
    #[cfg(windows)]
    {
        win32::run_win32_toast(title, body, action_update)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (title, body, action_update);
        Ok(())
    }
}
