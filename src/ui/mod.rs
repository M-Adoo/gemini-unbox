//! Layer 3: Unified cross-platform UI facade (`◆ Unbox` companion capsule + focus-safe toast).
//!
//! Strictly unidirectional (`L3a`): depends ONLY on `L0`–`L2` (`i18n`, `paths`, `fs_store`,
//! `policy`, `history`, `exec`, `update`). Never imports `runner` (`L3b`) or `mcp`/`cli` (`L4`).

pub mod companion;
pub mod geometry;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod win32;

pub use companion::{
    DEFAULT_BOTTOM_OFFSET, DEFAULT_RIGHT_INSET, SavedUiState, load_saved_ui_state, ui_state_path,
};

#[cfg(target_os = "macos")]
use crate::fs_store::is_gemini_unbox_process;
use crate::fs_store::{spawn_detached, update_json_locked, write_private_bytes_atomic};
use crate::i18n::{UiLang, system_ui_lang};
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
    let title = system_ui_lang().pick(
        "选择要授权给 gemini-unbox 的工作区目录",
        "Authorize Workspace Folder — gemini-unbox",
    );
    rfd::FileDialog::new()
        .set_title(title)
        .pick_folder()
        .map(|p| p.display().to_string())
}

/// Persist `hidden` in `ui.json` without starting or calling higher-level `runner` daemons.
pub fn set_ui_hidden_state(hidden: bool) -> Result<(), String> {
    update_json_locked(&ui_state_path(), true, |cur: &mut SavedUiState| {
        *cur = cur.clone().normalized();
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

/// Persist UI language override in `ui.json` (`None` = follow OS, `Some(UiLang::Zh)`, `Some(UiLang::En)`).
pub fn set_ui_lang_override(lang_opt: Option<UiLang>) -> Result<(), String> {
    update_json_locked(&ui_state_path(), true, |cur: &mut SavedUiState| {
        *cur = cur.clone().normalized();
        cur.lang = lang_opt.map(|l| l.code().to_string());
        Ok(())
    })
}

/// Reset saved capsule anchor offsets back to default bottom-right (`right=20pt, bottom=116pt`)
/// while preserving any user-selected `lang` preference in `ui.json`.
pub fn reset_saved_position_state() -> Result<bool, String> {
    let path = ui_state_path();
    let existed = path.exists();
    update_json_locked(&path, true, |cur: &mut SavedUiState| {
        let kept_lang = cur
            .lang
            .as_deref()
            .and_then(crate::i18n::parse_lang_tag)
            .map(|l| l.code().to_string());
        *cur = SavedUiState {
            lang: kept_lang,
            ..SavedUiState::default()
        };
        Ok(())
    })?;
    let _ = fs::remove_file(companion_stop_path());
    Ok(existed)
}

#[cfg(target_os = "macos")]
fn is_companion_pid_alive_at(pid_path: &Path) -> bool {
    fs::read_to_string(pid_path)
        .ok()
        .and_then(|raw| raw.trim().parse::<i32>().ok())
        .is_some_and(is_gemini_unbox_process)
}

/// Spawn detached `--companion` from `exe` if not hidden in `ui.json`.
pub fn spawn_companion_from_path(exe: &Path) {
    #[cfg(target_os = "macos")]
    if !crate::exec::can_host_macos_gui() {
        return;
    }
    if load_saved_ui_state().hidden {
        return;
    }
    let had_stop_marker = companion_stop_path().exists();
    if had_stop_marker {
        let _ = fs::remove_file(companion_stop_path());
    }
    #[cfg(target_os = "macos")]
    if !had_stop_marker && is_companion_pid_alive_at(&companion_pid_path()) {
        return;
    }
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
    let _ = write_private_bytes_atomic(&stop_file, b"stop\n");

    #[cfg(target_os = "macos")]
    {
        if let Ok(raw) = fs::read_to_string(companion_pid_path())
            && let Ok(pid) = raw.trim().parse::<i32>()
            && is_gemini_unbox_process(pid)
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
    let _ = write_private_bytes_atomic(&slot, token.as_bytes());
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
        crate::exec::can_host_macos_gui()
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

pub fn format_update_available_toast(
    lang: UiLang,
    current_ver: &str,
    latest_ver: &str,
) -> (String, String) {
    match lang {
        UiLang::Zh => (
            format!("gemini-unbox 发现新版本 v{}", latest_ver),
            format!(
                "当前 v{} — 点右侧「更新」或右下角 ◆ Unbox 胶囊升级",
                current_ver
            ),
        ),
        UiLang::En => (
            format!("gemini-unbox v{} Available", latest_ver),
            format!(
                "Current: v{} · Click Update or open ◆ Unbox to upgrade",
                current_ver
            ),
        ),
    }
}

pub fn format_update_installed_toast(
    lang: UiLang,
    previous_ver: &str,
    installed_ver: &str,
    auto: bool,
) -> (String, String) {
    match lang {
        UiLang::Zh => {
            let title = if auto {
                format!("gemini-unbox 已自动更新至 v{}", installed_ver)
            } else {
                format!("gemini-unbox 已更新至 v{}", installed_ver)
            };
            let body = format!(
                "原版本 v{} · SHA-256 校验通过，守护进程与伴随胶囊已自动重载。",
                previous_ver
            );
            (title, body)
        }
        UiLang::En => {
            let title = if auto {
                format!("gemini-unbox Auto-Updated to v{}", installed_ver)
            } else {
                format!("gemini-unbox Updated to v{}", installed_ver)
            };
            let body = format!(
                "Upgraded from v{} · SHA-256 verified, background services reloaded.",
                previous_ver
            );
            (title, body)
        }
    }
}

pub fn format_update_failed_toast(lang: UiLang, err: &str) -> (&'static str, String) {
    match lang {
        UiLang::Zh => (
            "gemini-unbox 更新失败",
            format!("{}（可在终端运行 gemini-unbox update 查看详情）", err),
        ),
        UiLang::En => (
            "gemini-unbox Update Failed",
            format!(
                "{} (Run 'gemini-unbox update' in Terminal for details)",
                err
            ),
        ),
    }
}

pub fn notify_update_available(current_ver: &str, latest_ver: &str) {
    let (title, body) = format_update_available_toast(system_ui_lang(), current_ver, latest_ver);
    spawn_toast_notification(&title, &body, true);
}

pub fn notify_update_installed(previous_ver: &str, installed_ver: &str, auto: bool) {
    let (title, body) =
        format_update_installed_toast(system_ui_lang(), previous_ver, installed_ver, auto);
    spawn_toast_notification(&title, &body, false);
}

pub fn notify_update_failed(err: &str) {
    let (title, body) = format_update_failed_toast(system_ui_lang(), err);
    spawn_toast_notification(title, &body, false);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_toast_notifications_in_both_chinese_and_english() {
        let (t_zh, b_zh) = format_update_available_toast(UiLang::Zh, "0.1.4", "0.2.0");
        assert!(t_zh.contains("发现新版本 v0.2.0"));
        assert!(b_zh.contains("当前 v0.1.4"));

        let (t_en, b_en) = format_update_available_toast(UiLang::En, "0.1.4", "0.2.0");
        assert_eq!(t_en, "gemini-unbox v0.2.0 Available");
        assert!(b_en.contains("Current: v0.1.4"));

        let (ti_en, bi_en) = format_update_installed_toast(UiLang::En, "0.1.4", "0.2.0", true);
        assert_eq!(ti_en, "gemini-unbox Auto-Updated to v0.2.0");
        assert!(bi_en.contains("Upgraded from v0.1.4"));

        let (tf_en, bf_en) = format_update_failed_toast(UiLang::En, "checksum mismatch");
        assert_eq!(tf_en, "gemini-unbox Update Failed");
        assert!(bf_en.contains("checksum mismatch"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn companion_pid_liveness_probe_detects_running_process_and_ignores_stale_pids() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("companion.pid");
        assert!(!is_companion_pid_alive_at(&pid_file));

        fs::write(&pid_file, "not-a-pid\n").unwrap();
        assert!(!is_companion_pid_alive_at(&pid_file));

        fs::write(&pid_file, "-1\n").unwrap();
        assert!(!is_companion_pid_alive_at(&pid_file));

        fs::write(&pid_file, format!("{}\n", std::process::id())).unwrap();
        assert!(is_companion_pid_alive_at(&pid_file));
    }
}
