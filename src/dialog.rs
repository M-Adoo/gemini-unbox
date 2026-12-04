//! Quiet, draggable bottom-right Companion Capsule (`◆ Unbox`) for Gemini Desktop App
//! on macOS Apple Silicon (`AppKit` + `CoreGraphics`) and Windows (`Win32`), with zero external crates.
//!
//! Stays quietly collapsed (`◆ Unbox · N`) above Gemini's input bar with drag-to-move position
//! memory (`ui.json`) and automatic occlusion hiding. Click anytime to expand the settings console
//! to promote recent commands (`[+ 允许]`), revoke active allowlist rules (`[×]`), or manage
//! authorized workspace folders (`[+ 目录]`).

use crate::history::{
    HistoryStore, SuggestedRule, history_path_for_policy, promote_rule_to_allowlist,
};
use crate::json::{self, JsonValue};
use crate::policy::{PolicyConfig, PolicyDecision, default_config_dir, user_home_dir};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime};

/// Default inset from Gemini Desktop App's right window border (`20pt`).
pub const DEFAULT_RIGHT_INSET: i64 = 20;
/// Default offset above Gemini Desktop App's bottom window border (`116pt`, right above input bar).
pub const DEFAULT_BOTTOM_OFFSET: i64 = 116;

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
const MAX_RECENT_ROWS: usize = 3;
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
const RULES_PER_PAGE: usize = 4;
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
const ROOTS_PER_PAGE: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SavedUiState {
    pub right_inset: i64,
    pub bottom_offset: i64,
    pub window_x: Option<i64>,
    pub window_y: Option<i64>,
    pub hidden: bool,
}

impl Default for SavedUiState {
    fn default() -> Self {
        Self {
            right_inset: DEFAULT_RIGHT_INSET,
            bottom_offset: DEFAULT_BOTTOM_OFFSET,
            window_x: None,
            window_y: None,
            hidden: false,
        }
    }
}

pub fn ui_state_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("ui.json")
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub fn companion_stop_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("companion.stop")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn companion_pid_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("companion.pid")
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn companion_lock_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("companion.lock")
}

pub fn load_saved_ui_state() -> SavedUiState {
    let Ok(content) = fs::read_to_string(ui_state_path()) else {
        return SavedUiState::default();
    };
    let Ok(parsed) = json::parse(&content) else {
        return SavedUiState::default();
    };
    let right_inset = parsed
        .get("right_inset")
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_RIGHT_INSET)
        .max(8);
    let bottom_offset = parsed
        .get("bottom_offset")
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_BOTTOM_OFFSET)
        .max(8);
    let window_x = parsed.get("window_x").and_then(|v| v.as_i64());
    let window_y = parsed.get("window_y").and_then(|v| v.as_i64());
    let hidden = matches!(parsed.get("hidden"), Some(JsonValue::Bool(true)));
    SavedUiState {
        right_inset,
        bottom_offset,
        window_x,
        window_y,
        hidden,
    }
}

pub fn save_ui_state(state: &SavedUiState) {
    let path = ui_state_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut fields = vec![
        ("right_inset", JsonValue::Int(state.right_inset.max(8))),
        ("bottom_offset", JsonValue::Int(state.bottom_offset.max(8))),
        ("hidden", JsonValue::Bool(state.hidden)),
    ];
    if let Some(wx) = state.window_x {
        fields.push(("window_x", JsonValue::Int(wx)));
    }
    if let Some(wy) = state.window_y {
        fields.push(("window_y", JsonValue::Int(wy)));
    }
    let doc = JsonValue::obj(fields);
    let tmp = path.with_extension("json.tmp");
    if fs::write(&tmp, doc.to_json_pretty()).is_ok() {
        #[cfg(windows)]
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let _ = fs::rename(&tmp, &path);
    }
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub fn save_anchor_offsets(right_inset: i64, bottom_offset: i64, fallback_xy: Option<(i64, i64)>) {
    let mut cur = load_saved_ui_state();
    cur.right_inset = right_inset.max(8);
    cur.bottom_offset = bottom_offset.max(8);
    if let Some((wx, wy)) = fallback_xy {
        cur.window_x = Some(wx);
        cur.window_y = Some(wy);
    }
    save_ui_state(&cur);
}

pub fn set_ui_hidden(hidden: bool) -> Result<(), String> {
    let mut cur = load_saved_ui_state();
    cur.hidden = hidden;
    save_ui_state(&cur);
    if hidden {
        stop_companion_process();
    } else {
        let _ = fs::remove_file(companion_stop_path());
        ensure_companion_running_now();
    }
    Ok(())
}

pub fn reset_saved_position() -> Result<bool, String> {
    let path = ui_state_path();
    let existed = path.exists();
    if existed {
        fs::remove_file(&path)
            .map_err(|e| format!("failed to remove '{}': {}", path.display(), e))?;
    }
    let _ = fs::remove_file(companion_stop_path());
    ensure_companion_running_now();
    Ok(existed)
}

pub fn ensure_companion_running_now() {
    if load_saved_ui_state().hidden {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        if crate::runner::try_ensure_companion_via_daemon() {
            return;
        }
        spawn_companion_if_enabled();
    }
    #[cfg(windows)]
    {
        spawn_companion_if_enabled();
    }
}

pub fn spawn_companion_from_path(exe: &Path) {
    if load_saved_ui_state().hidden {
        return;
    }
    let _ = fs::remove_file(companion_stop_path());
    let mut cmd = Command::new(exe);
    cmd.arg("--companion")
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

pub fn spawn_companion_if_enabled() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    spawn_companion_from_path(&exe);
}

pub fn stop_companion_process() {
    let stop_file = companion_stop_path();
    if let Some(parent) = stop_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&stop_file, b"stop\n");

    #[cfg(target_os = "macos")]
    {
        if let Ok(raw) = fs::read_to_string(companion_pid_path())
            && let Ok(pid) = raw.trim().parse::<u32>()
            && pid > 1
        {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        thread::sleep(Duration::from_millis(60));
        let _ = fs::remove_file(companion_pid_path());
    }

    #[cfg(windows)]
    {
        // Give any active Win32 companion tick (~350ms) a moment to observe companion.stop.
        thread::sleep(Duration::from_millis(80));
    }
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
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

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn truncate_end(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", head)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum PanelMode {
    Collapsed,
    Expanded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct RecentRow {
    pub display: String,
    pub cwd: String,
    pub count: u32,
    pub suggested: Option<SuggestedRule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct RuleRow {
    pub is_exact: bool,
    pub tokens: Vec<String>,
    pub display: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct RootRow {
    pub full_path: String,
    pub short_display: String,
}

#[derive(Debug, Clone, Default)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct CompanionSnapshot {
    pub recent: Vec<RecentRow>,
    pub rules: Vec<RuleRow>,
    pub roots: Vec<RootRow>,
    pub auto_update_enabled: bool,
    pub available_update: Option<String>,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
impl CompanionSnapshot {
    pub fn capture(policy: &PolicyConfig) -> Self {
        let cfg = policy.load_saved_config().unwrap_or_default();
        let mut rules = Vec::new();
        for p in &cfg.allowed_prefixes {
            rules.push(RuleRow {
                is_exact: false,
                tokens: p.clone(),
                display: format!("{} *", p.join(" ")),
            });
        }
        for e in &cfg.allowed_exact {
            rules.push(RuleRow {
                is_exact: true,
                tokens: e.clone(),
                display: e.join(" "),
            });
        }

        let roots = policy
            .display_roots()
            .into_iter()
            .map(|r| RootRow {
                short_display: shorten_home_path(&r),
                full_path: r,
            })
            .collect::<Vec<_>>();

        let store = HistoryStore::load(&history_path_for_policy(policy));
        let mut recent = Vec::new();
        for entry in &store.recent {
            let cwd_path = PathBuf::from(&entry.cwd);
            if cwd_path.is_dir()
                && matches!(
                    policy.evaluate_command(&entry.argv, &cwd_path),
                    Ok(PolicyDecision::FastPass(_))
                )
            {
                continue;
            }
            let display = match &entry.suggested {
                Some(sug) => sug.display.clone(),
                None => entry.argv.join(" "),
            };
            recent.push(RecentRow {
                display: truncate_end(&display, 28),
                cwd: entry.cwd.clone(),
                count: entry.count,
                suggested: entry.suggested.clone(),
            });
            if recent.len() >= MAX_RECENT_ROWS {
                break;
            }
        }

        let up_state = crate::update::load_update_state_for_policy(policy);
        let auto_update_enabled = crate::update::effective_auto_update_enabled(&up_state);
        let available_update = up_state
            .available_upgrade(env!("CARGO_PKG_VERSION"))
            .map(|s| s.to_string());

        Self {
            recent,
            rules,
            roots,
            auto_update_enabled,
            available_update,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub enum UiAction {
    Expand,
    Collapse,
    ToggleAutoUpdate,
    TriggerUpdate,
    PromoteRecent(usize),
    RemoveRule(usize),
    RemoveRoot(usize),
    AddRootDialog,
    RulesPrev,
    RulesNext,
    RootsPrev,
    RootsNext,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub struct CompanionController {
    pub policy: PolicyConfig,
    pub mode: PanelMode,
    pub snapshot: CompanionSnapshot,
    pub updating_target: Option<String>,
    pub rules_page: usize,
    pub roots_page: usize,
    last_allowlist_mtime: Option<SystemTime>,
    last_history_mtime: Option<SystemTime>,
    last_update_mtime: Option<SystemTime>,
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
impl CompanionController {
    pub fn new(policy: PolicyConfig) -> Self {
        let hist_path = history_path_for_policy(&policy);
        let up_path = crate::update::update_state_path_for_policy(&policy);
        let allow_mtime = file_mtime(&policy.allowlist_path);
        let hist_mtime = file_mtime(&hist_path);
        let up_mtime = file_mtime(&up_path);
        let snapshot = CompanionSnapshot::capture(&policy);
        Self {
            policy,
            mode: PanelMode::Collapsed,
            snapshot,
            updating_target: None,
            rules_page: 0,
            roots_page: 0,
            last_allowlist_mtime: allow_mtime,
            last_history_mtime: hist_mtime,
            last_update_mtime: up_mtime,
        }
    }

    pub fn reload_now(&mut self) {
        let hist_path = history_path_for_policy(&self.policy);
        let up_path = crate::update::update_state_path_for_policy(&self.policy);
        self.last_allowlist_mtime = file_mtime(&self.policy.allowlist_path);
        self.last_history_mtime = file_mtime(&hist_path);
        self.last_update_mtime = file_mtime(&up_path);
        let up_st = crate::update::load_update_state_for_policy(&self.policy);
        self.snapshot = CompanionSnapshot::capture(&self.policy);
        if self.snapshot.available_update.is_none() || up_st.last_error.is_some() {
            self.updating_target = None;
        }
        self.clamp_pages();
    }

    /// Poll file mtimes; returns `true` if UI needs redraw/rebuild.
    pub fn poll_external_changes(&mut self) -> bool {
        let hist_path = history_path_for_policy(&self.policy);
        let up_path = crate::update::update_state_path_for_policy(&self.policy);
        let cur_allow = file_mtime(&self.policy.allowlist_path);
        let cur_hist = file_mtime(&hist_path);
        let cur_up = file_mtime(&up_path);
        if cur_allow != self.last_allowlist_mtime
            || cur_hist != self.last_history_mtime
            || cur_up != self.last_update_mtime
        {
            self.reload_now();
            return true;
        }
        false
    }

    pub fn handle_action(&mut self, action: UiAction, picked_folder: Option<String>) -> bool {
        match action {
            UiAction::Expand => {
                self.reload_now();
                self.mode = PanelMode::Expanded;
                true
            }
            UiAction::Collapse => {
                self.mode = PanelMode::Collapsed;
                true
            }
            UiAction::ToggleAutoUpdate => {
                let up_path = crate::update::update_state_path_for_policy(&self.policy);
                let next = !self.snapshot.auto_update_enabled;
                let _ = crate::update::set_auto_update_enabled_at(&up_path, next);
                self.reload_now();
                true
            }
            UiAction::TriggerUpdate => {
                if self.updating_target.is_none()
                    && let Some(ref upg_ver) = self.snapshot.available_update
                {
                    let target = upg_ver.clone();
                    let up_path = crate::update::update_state_path_for_policy(&self.policy);
                    let mut st = crate::update::load_update_state_from(&up_path);
                    st.last_error = None;
                    let _ = crate::update::save_update_state_to(&up_path, &st);
                    self.last_update_mtime = file_mtime(&up_path);
                    if crate::update::spawn_ui_triggered_update_now() {
                        self.updating_target = Some(target);
                        return true;
                    }
                }
                false
            }
            UiAction::PromoteRecent(idx) => {
                if let Some(row) = self.snapshot.recent.get(idx).cloned()
                    && let Some(rule) = &row.suggested
                {
                    let _ = promote_rule_to_allowlist(&self.policy, rule, &row.cwd);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RemoveRule(idx) => {
                if let Some(rule) = self.snapshot.rules.get(idx).cloned() {
                    let _ = self
                        .policy
                        .remove_specific_rule(rule.is_exact, &rule.tokens);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RemoveRoot(idx) => {
                if let Some(root) = self.snapshot.roots.get(idx).cloned() {
                    let _ = self.policy.remove_extra_root(&root.full_path);
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::AddRootDialog => {
                if let Some(dir) = picked_folder
                    && !dir.trim().is_empty()
                {
                    let _ = self.policy.add_extra_root(dir.trim());
                    self.reload_now();
                    return true;
                }
                false
            }
            UiAction::RulesPrev => {
                if self.rules_page > 0 {
                    self.rules_page -= 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RulesNext => {
                let max_page = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
                if self.rules_page + 1 < max_page {
                    self.rules_page += 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RootsPrev => {
                if self.roots_page > 0 {
                    self.roots_page -= 1;
                    true
                } else {
                    false
                }
            }
            UiAction::RootsNext => {
                let max_page = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
                if self.roots_page + 1 < max_page {
                    self.roots_page += 1;
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn rules_slice(&self) -> (usize, &[RuleRow], usize) {
        let total = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
        let start = (self.rules_page * RULES_PER_PAGE).min(self.snapshot.rules.len());
        let end = (start + RULES_PER_PAGE).min(self.snapshot.rules.len());
        (start, &self.snapshot.rules[start..end], total)
    }

    pub fn roots_slice(&self) -> (usize, &[RootRow], usize) {
        let total = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
        let start = (self.roots_page * ROOTS_PER_PAGE).min(self.snapshot.roots.len());
        let end = (start + ROOTS_PER_PAGE).min(self.snapshot.roots.len());
        (start, &self.snapshot.roots[start..end], total)
    }

    fn clamp_pages(&mut self) {
        let max_r = total_pages(self.snapshot.rules.len(), RULES_PER_PAGE);
        if self.rules_page >= max_r {
            self.rules_page = max_r.saturating_sub(1);
        }
        let max_w = total_pages(self.snapshot.roots.len(), ROOTS_PER_PAGE);
        if self.roots_page >= max_w {
            self.roots_page = max_w.saturating_sub(1);
        }
    }
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn total_pages(len: usize, per_page: usize) -> usize {
    if len == 0 { 1 } else { len.div_ceil(per_page) }
}

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

/// Entry point for hidden `gemini-unbox --companion` single-instance UI daemon.
pub fn run_companion_process(policy: &PolicyConfig) -> Result<(), String> {
    if load_saved_ui_state().hidden {
        return Ok(());
    }
    let _ = fs::remove_file(companion_stop_path());

    #[cfg(target_os = "macos")]
    {
        macos_ui::run_macos_companion(policy.clone())
    }
    #[cfg(windows)]
    {
        win32_ui::run_win32_companion(policy.clone())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = policy;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos_ui {
    use super::{
        CompanionController, PanelMode, UiAction, companion_lock_path, companion_pid_path,
        companion_stop_path, load_saved_ui_state, save_anchor_offsets, shorten_home_path,
        truncate_end,
    };
    use crate::policy::PolicyConfig;
    use std::ffi::{CStr, CString, c_char, c_int, c_short, c_void};
    use std::fs::{self, OpenOptions};
    use std::mem::transmute;
    use std::os::unix::io::AsRawFd;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type ObjcBool = bool;

    const YES: ObjcBool = true;
    const NO: ObjcBool = false;
    const ALIGN_LEFT: usize = 0;
    const ALIGN_CENTER: usize = 1;
    const ALIGN_RIGHT: usize = 2;

    const LOCK_EX: c_int = 2;
    const LOCK_NB: c_int = 4;

    const COLLAPSED_W: f64 = 112.0;
    const COLLAPSED_H: f64 = 30.0;
    const EXPANDED_W: f64 = 356.0;
    const EXPANDED_H: f64 = 398.0;

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    #[derive(Copy, Clone, Debug)]
    struct HostWindowInfo {
        window_number: isize,
        frame: NSRect,
    }

    struct MacCompanionGlobal {
        ctrl: CompanionController,
        right_inset: f64,
        bottom_offset: f64,
        locked_win_num: isize,
        last_gem: Option<HostWindowInfo>,
        hidden_by_tracker: bool,
        drag_start_mouse: NSPoint,
        drag_start_origin: NSPoint,
        dragging_active: bool,
        did_drag: bool,
        drag_click_expand: bool,
        tick_counter: u32,
        action_map: Vec<(usize, UiAction)>,
    }

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> Id;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    unsafe extern "C" {
        fn flock(fd: c_int, operation: c_int) -> c_int;
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
        fn objc_allocateClassPair(superclass: Id, name: *const c_char, extra_bytes: usize) -> Id;
        fn class_addMethod(
            cls: Id,
            name: Sel,
            imp: *const c_void,
            types: *const c_char,
        ) -> ObjcBool;
        fn objc_registerClassPair(cls: Id);
    }

    static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
    static PRESSED_PILL_PTR: AtomicUsize = AtomicUsize::new(0);
    static STATE: OnceLock<Mutex<MacCompanionGlobal>> = OnceLock::new();
    static CLASSES_ONCE: OnceLock<(usize, usize, usize, usize)> = OnceLock::new();

    fn cls(name: &str) -> Id {
        let c = CString::new(name).unwrap();
        unsafe { objc_getClass(c.as_ptr()) }
    }

    fn sel(name: &str) -> Sel {
        let c = CString::new(name).unwrap();
        unsafe { sel_registerName(c.as_ptr()) }
    }

    unsafe fn send_id(obj: Id, s: Sel) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn send_id_id(obj: Id, s: Sel, a: Id) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = transmute(objc_msgSend as *const ());
            f(obj, s, a)
        }
    }

    unsafe fn send_id_usize(obj: Id, s: Sel, a: usize) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, usize) -> Id =
                transmute(objc_msgSend as *const ());
            f(obj, s, a)
        }
    }

    unsafe fn send_void(obj: Id, s: Sel) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) = transmute(objc_msgSend as *const ());
            f(obj, s);
        }
    }

    unsafe fn send_void_id(obj: Id, s: Sel, a: Id) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = transmute(objc_msgSend as *const ());
            f(obj, s, a);
        }
    }

    unsafe fn send_void_bool(obj: Id, s: Sel, a: ObjcBool) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, ObjcBool) = transmute(objc_msgSend as *const ());
            f(obj, s, a);
        }
    }

    unsafe fn send_void_isize(obj: Id, s: Sel, a: isize) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, isize) = transmute(objc_msgSend as *const ());
            f(obj, s, a);
        }
    }

    unsafe fn send_void_usize(obj: Id, s: Sel, a: usize) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, usize) = transmute(objc_msgSend as *const ());
            f(obj, s, a);
        }
    }

    unsafe fn send_void_f64(obj: Id, s: Sel, a: f64) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, f64) = transmute(objc_msgSend as *const ());
            f(obj, s, a);
        }
    }

    unsafe fn send_void_point(obj: Id, s: Sel, pt: NSPoint) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSPoint) = transmute(objc_msgSend as *const ());
            f(obj, s, pt);
        }
    }

    unsafe fn send_set_frame(obj: Id, r: NSRect, display: ObjcBool) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSRect, ObjcBool) =
                transmute(objc_msgSend as *const ());
            f(obj, sel("setFrame:display:"), r, display);
        }
    }

    unsafe fn send_isize(obj: Id, s: Sel) -> isize {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> isize = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn send_usize(obj: Id, s: Sel) -> usize {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> usize = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn send_f64(obj: Id, s: Sel) -> f64 {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> f64 = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn send_point(obj: Id, s: Sel) -> NSPoint {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> NSPoint = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn send_rect(obj: Id, s: Sel) -> NSRect {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> NSRect = transmute(objc_msgSend as *const ());
            f(obj, s)
        }
    }

    unsafe fn init_with_frame(alloc_obj: Id, frame: NSRect) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSRect) -> Id =
                transmute(objc_msgSend as *const ());
            f(alloc_obj, sel("initWithFrame:"), frame)
        }
    }

    unsafe fn nsstring(text: &str) -> Id {
        unsafe {
            let alloc = send_id(cls("NSString"), sel("alloc"));
            let f: unsafe extern "C" fn(Id, Sel, *const c_void, usize, usize) -> Id =
                transmute(objc_msgSend as *const ());
            f(
                alloc,
                sel("initWithBytes:length:encoding:"),
                text.as_ptr() as *const c_void,
                text.len(),
                4,
            )
        }
    }

    unsafe fn nsstring_to_rust(ns: Id) -> Option<String> {
        if ns.is_null() {
            return None;
        }
        unsafe {
            let utf8_fn: unsafe extern "C" fn(Id, Sel) -> *const c_char =
                transmute(objc_msgSend as *const ());
            let ptr = utf8_fn(ns, sel("UTF8String"));
            if ptr.is_null() {
                None
            } else {
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        }
    }

    unsafe fn srgb(r: f64, g: f64, b: f64, a: f64) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, f64, f64, f64, f64) -> Id =
                transmute(objc_msgSend as *const ());
            f(
                cls("NSColor"),
                sel("colorWithSRGBRed:green:blue:alpha:"),
                r,
                g,
                b,
                a,
            )
        }
    }

    unsafe fn cgcolor(r: f64, g: f64, b: f64, a: f64) -> Id {
        unsafe { send_id(srgb(r, g, b, a), sel("CGColor")) }
    }

    unsafe fn sys_font(size: f64, weight: f64) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, f64, f64) -> Id =
                transmute(objc_msgSend as *const ());
            f(cls("NSFont"), sel("systemFontOfSize:weight:"), size, weight)
        }
    }

    unsafe fn mono_font(size: f64, weight: f64) -> Id {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, f64, f64) -> Id =
                transmute(objc_msgSend as *const ());
            f(
                cls("NSFont"),
                sel("monospacedSystemFontOfSize:weight:"),
                size,
                weight,
            )
        }
    }

    unsafe fn is_dark_mode(app: Id) -> bool {
        unsafe {
            let appearance = send_id(app, sel("effectiveAppearance"));
            if appearance.is_null() {
                return true;
            }
            nsstring_to_rust(send_id(appearance, sel("name"))).is_some_and(|n| n.contains("Dark"))
        }
    }

    fn mode_dimensions(mode: PanelMode, has_update: bool) -> (f64, f64) {
        match mode {
            PanelMode::Collapsed => (
                if has_update {
                    COLLAPSED_W + 14.0
                } else {
                    COLLAPSED_W
                },
                COLLAPSED_H,
            ),
            PanelMode::Expanded => (
                EXPANDED_W,
                if has_update {
                    EXPANDED_H + 38.0
                } else {
                    EXPANDED_H
                },
            ),
        }
    }

    fn intersection_area(a: NSRect, b: NSRect) -> f64 {
        let x1 = a.origin.x.max(b.origin.x);
        let y1 = a.origin.y.max(b.origin.y);
        let x2 = (a.origin.x + a.size.width).min(b.origin.x + b.size.width);
        let y2 = (a.origin.y + a.size.height).min(b.origin.y + b.size.height);
        if x2 > x1 && y2 > y1 {
            (x2 - x1) * (y2 - y1)
        } else {
            0.0
        }
    }

    fn is_occluded_by_front_windows(
        panel_rect: NSRect,
        gem_rect: NSRect,
        above_rects: &[NSRect],
    ) -> bool {
        let gem_area = (gem_rect.size.width * gem_rect.size.height).max(1.0);
        for r in above_rects {
            if intersection_area(*r, panel_rect) > 16.0
                || intersection_area(*r, gem_rect) > gem_area * 0.55
            {
                return true;
            }
        }
        false
    }

    fn compute_anchored_frame(
        mode: PanelMode,
        has_update: bool,
        right_inset: f64,
        bottom_offset: f64,
        gem: Option<HostWindowInfo>,
    ) -> NSRect {
        let (w, h) = mode_dimensions(mode, has_update);
        if let Some(g) = gem {
            let gem_right = g.frame.origin.x + g.frame.size.width;
            let raw_x = gem_right - right_inset - w;
            let raw_y = g.frame.origin.y + bottom_offset;
            let min_x = g.frame.origin.x + 12.0;
            let max_x = (gem_right - w - 12.0).max(min_x);
            let min_y = g.frame.origin.y + 12.0;
            let max_y = (g.frame.origin.y + g.frame.size.height - h - 12.0).max(min_y);
            return NSRect {
                origin: NSPoint {
                    x: raw_x.clamp(min_x, max_x).round(),
                    y: raw_y.clamp(min_y, max_y).round(),
                },
                size: NSSize {
                    width: w,
                    height: h,
                },
            };
        }

        let saved = load_saved_ui_state();
        NSRect {
            origin: NSPoint {
                x: saved.window_x.unwrap_or(960) as f64,
                y: saved.window_y.unwrap_or(160) as f64,
            },
            size: NSSize {
                width: w,
                height: h,
            },
        }
    }

    unsafe fn scan_onscreen_windows(
        locked_win_num: isize,
    ) -> (Option<HostWindowInfo>, Vec<NSRect>) {
        unsafe {
            let screens = send_id(cls("NSScreen"), sel("screens"));
            let primary_h = if !screens.is_null() && send_usize(screens, sel("count")) > 0 {
                let first = send_id_usize(screens, sel("objectAtIndex:"), 0);
                send_rect(first, sel("frame")).size.height
            } else {
                900.0
            };

            let info_arr = CGWindowListCopyWindowInfo(17, 0);
            if info_arr.is_null() {
                return (None, Vec::new());
            }

            let my_pid = std::process::id() as isize;
            let key_layer = nsstring("kCGWindowLayer");
            let key_pid = nsstring("kCGWindowOwnerPID");
            let key_owner = nsstring("kCGWindowOwnerName");
            let key_num = nsstring("kCGWindowNumber");
            let key_alpha = nsstring("kCGWindowAlpha");
            let key_bounds = nsstring("kCGWindowBounds");
            let key_x = nsstring("X");
            let key_y = nsstring("Y");
            let key_w = nsstring("Width");
            let key_h = nsstring("Height");

            let count = send_usize(info_arr, sel("count"));
            let mut above_rects = Vec::new();
            let mut found = None;

            for i in 0..count {
                let dict = send_id_usize(info_arr, sel("objectAtIndex:"), i);
                if dict.is_null() {
                    continue;
                }
                let pid_obj = send_id_id(dict, sel("objectForKey:"), key_pid);
                if !pid_obj.is_null() && send_isize(pid_obj, sel("integerValue")) == my_pid {
                    continue;
                }
                let layer_obj = send_id_id(dict, sel("objectForKey:"), key_layer);
                if layer_obj.is_null() || send_isize(layer_obj, sel("integerValue")) != 0 {
                    continue;
                }
                let alpha_obj = send_id_id(dict, sel("objectForKey:"), key_alpha);
                if !alpha_obj.is_null() && send_f64(alpha_obj, sel("doubleValue")) < 0.05 {
                    continue;
                }
                let bounds = send_id_id(dict, sel("objectForKey:"), key_bounds);
                if bounds.is_null() {
                    continue;
                }
                let cg_w = send_f64(
                    send_id_id(bounds, sel("objectForKey:"), key_w),
                    sel("doubleValue"),
                );
                let cg_h = send_f64(
                    send_id_id(bounds, sel("objectForKey:"), key_h),
                    sel("doubleValue"),
                );
                if cg_w < 200.0 || cg_h < 140.0 {
                    continue;
                }
                let cg_x = send_f64(
                    send_id_id(bounds, sel("objectForKey:"), key_x),
                    sel("doubleValue"),
                );
                let cg_y = send_f64(
                    send_id_id(bounds, sel("objectForKey:"), key_y),
                    sel("doubleValue"),
                );
                let ak_rect = NSRect {
                    origin: NSPoint {
                        x: cg_x,
                        y: primary_h - (cg_y + cg_h),
                    },
                    size: NSSize {
                        width: cg_w,
                        height: cg_h,
                    },
                };

                let num_obj = send_id_id(dict, sel("objectForKey:"), key_num);
                let win_num = if num_obj.is_null() {
                    0
                } else {
                    send_isize(num_obj, sel("integerValue"))
                };

                if locked_win_num > 0 && win_num == locked_win_num {
                    found = Some(HostWindowInfo {
                        window_number: win_num,
                        frame: ak_rect,
                    });
                    break;
                }

                let owner = nsstring_to_rust(send_id_id(dict, sel("objectForKey:"), key_owner))
                    .unwrap_or_default();
                let lower = owner.to_ascii_lowercase();
                if lower.contains("gemini") && !lower.contains("unbox") {
                    if locked_win_num <= 0 && cg_w >= 320.0 && cg_h >= 240.0 {
                        found = Some(HostWindowInfo {
                            window_number: win_num,
                            frame: ak_rect,
                        });
                        break;
                    }
                    continue;
                }
                above_rects.push(ak_rect);
            }

            CFRelease(info_arr as *const c_void);
            (found, above_rects)
        }
    }

    unsafe fn make_label(frame: NSRect, text: &str, font: Id, color: Id, alignment: usize) -> Id {
        unsafe {
            let tf = init_with_frame(send_id(cls("NSTextField"), sel("alloc")), frame);
            send_void_id(tf, sel("setStringValue:"), nsstring(text));
            send_void_bool(tf, sel("setBezeled:"), NO);
            send_void_bool(tf, sel("setDrawsBackground:"), NO);
            send_void_bool(tf, sel("setEditable:"), NO);
            send_void_bool(tf, sel("setSelectable:"), NO);
            send_void_id(tf, sel("setFont:"), font);
            send_void_id(tf, sel("setTextColor:"), color);
            send_void_usize(tf, sel("setAlignment:"), alignment);
            send_void_bool(tf, sel("setUsesSingleLineMode:"), YES);
            send_void_usize(tf, sel("setLineBreakMode:"), 5);
            tf
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn make_pill_button(
        pill_cls: Id,
        frame: NSRect,
        title: &str,
        bg_cg: Id,
        border_cg: Option<Id>,
        text_color: Id,
        font: Id,
        action: UiAction,
        action_map: &mut Vec<(usize, UiAction)>,
    ) -> Id {
        unsafe {
            let pill = init_with_frame(send_id(pill_cls, sel("alloc")), frame);
            send_void_bool(pill, sel("setWantsLayer:"), YES);
            let layer = send_id(pill, sel("layer"));
            if !layer.is_null() {
                send_void_f64(layer, sel("setCornerRadius:"), 7.0);
                send_void_id(layer, sel("setBackgroundColor:"), bg_cg);
                if let Some(bcg) = border_cg {
                    send_void_f64(layer, sel("setBorderWidth:"), 1.0);
                    send_void_id(layer, sel("setBorderColor:"), bcg);
                }
            }
            let lbl = make_label(
                NSRect {
                    origin: NSPoint {
                        x: 0.0,
                        y: ((frame.size.height - 16.0) / 2.0).floor(),
                    },
                    size: NSSize {
                        width: frame.size.width,
                        height: 16.0,
                    },
                },
                title,
                font,
                text_color,
                ALIGN_CENTER,
            );
            send_void_id(pill, sel("addSubview:"), lbl);
            action_map.push((pill as usize, action));
            pill
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn make_toggle_switch(
        pill_cls: Id,
        sub_cls: Id,
        frame: NSRect,
        label_text: &str,
        is_on: bool,
        dark: bool,
        label_color: Id,
        font: Id,
        tooltip: &str,
        action: UiAction,
        action_map: &mut Vec<(usize, UiAction)>,
    ) -> Id {
        unsafe {
            let toggle = init_with_frame(send_id(pill_cls, sel("alloc")), frame);
            send_void_bool(toggle, sel("setWantsLayer:"), YES);
            send_void_id(toggle, sel("setToolTip:"), nsstring(tooltip));

            let track_w = 34.0;
            let track_h = 18.0;
            let track_x = frame.size.width - track_w - 2.0;
            let track_y = ((frame.size.height - track_h) / 2.0).floor();

            let lbl = make_label(
                NSRect {
                    origin: NSPoint {
                        x: 0.0,
                        y: ((frame.size.height - 16.0) / 2.0).floor(),
                    },
                    size: NSSize {
                        width: (track_x - 5.0).max(10.0),
                        height: 16.0,
                    },
                },
                label_text,
                font,
                label_color,
                ALIGN_RIGHT,
            );
            send_void_id(toggle, sel("addSubview:"), lbl);

            let track = init_with_frame(
                send_id(sub_cls, sel("alloc")),
                NSRect {
                    origin: NSPoint {
                        x: track_x,
                        y: track_y,
                    },
                    size: NSSize {
                        width: track_w,
                        height: track_h,
                    },
                },
            );
            send_void_bool(track, sel("setWantsLayer:"), YES);
            let t_layer = send_id(track, sel("layer"));
            if !t_layer.is_null() {
                send_void_f64(t_layer, sel("setCornerRadius:"), track_h / 2.0);
                if is_on {
                    let on_cg = if dark {
                        cgcolor(0.188, 0.820, 0.345, 1.0)
                    } else {
                        cgcolor(0.204, 0.780, 0.349, 1.0)
                    };
                    send_void_id(t_layer, sel("setBackgroundColor:"), on_cg);
                } else {
                    let (off_bg, off_border) = if dark {
                        (
                            cgcolor(0.245, 0.260, 0.298, 1.0),
                            cgcolor(0.335, 0.355, 0.400, 0.90),
                        )
                    } else {
                        (
                            cgcolor(0.825, 0.840, 0.870, 1.0),
                            cgcolor(0.745, 0.765, 0.805, 0.95),
                        )
                    };
                    send_void_id(t_layer, sel("setBackgroundColor:"), off_bg);
                    send_void_f64(t_layer, sel("setBorderWidth:"), 1.0);
                    send_void_id(t_layer, sel("setBorderColor:"), off_border);
                }
            }

            let knob_d = 14.0;
            let knob_x = if is_on { track_w - knob_d - 2.0 } else { 2.0 };
            let knob = init_with_frame(
                send_id(sub_cls, sel("alloc")),
                NSRect {
                    origin: NSPoint { x: knob_x, y: 2.0 },
                    size: NSSize {
                        width: knob_d,
                        height: knob_d,
                    },
                },
            );
            send_void_bool(knob, sel("setWantsLayer:"), YES);
            let k_layer = send_id(knob, sel("layer"));
            if !k_layer.is_null() {
                send_void_f64(k_layer, sel("setCornerRadius:"), knob_d / 2.0);
                send_void_id(
                    k_layer,
                    sel("setBackgroundColor:"),
                    cgcolor(1.0, 1.0, 1.0, 1.0),
                );
                send_void_f64(k_layer, sel("setBorderWidth:"), 0.5);
                send_void_id(
                    k_layer,
                    sel("setBorderColor:"),
                    cgcolor(0.0, 0.0, 0.0, 0.12),
                );
            }
            send_void_id(track, sel("addSubview:"), knob);
            send_void_id(toggle, sel("addSubview:"), track);

            action_map.push((toggle as usize, action));
            toggle
        }
    }

    unsafe fn rebuild_panel_ui(panel: Id, g: &mut MacCompanionGlobal) {
        unsafe {
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
            let dark = is_dark_mode(app);
            let (_, pill_cls, drag_cls, sub_cls) = ensure_classes();
            g.action_map.clear();

            let has_update = g.ctrl.snapshot.available_update.is_some();
            let target_frame = compute_anchored_frame(
                g.ctrl.mode,
                has_update,
                g.right_inset,
                g.bottom_offset,
                g.last_gem,
            );
            send_set_frame(panel, target_frame, YES);

            let (w, h) = (target_frame.size.width, target_frame.size.height);
            let root = init_with_frame(
                send_id(cls("NSView"), sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 0.0, y: 0.0 },
                    size: NSSize {
                        width: w,
                        height: h,
                    },
                },
            );
            send_void_bool(root, sel("setWantsLayer:"), YES);
            let root_layer = send_id(root, sel("layer"));
            if !root_layer.is_null() {
                let radius = if g.ctrl.mode == PanelMode::Collapsed {
                    15.0
                } else {
                    13.0
                };
                send_void_f64(root_layer, sel("setCornerRadius:"), radius);
                send_void_f64(root_layer, sel("setBorderWidth:"), 1.0);
                let (bg, border) = if dark {
                    (
                        cgcolor(0.114, 0.122, 0.141, 0.97),
                        cgcolor(0.245, 0.260, 0.300, 1.0),
                    )
                } else {
                    (
                        cgcolor(0.992, 0.994, 0.998, 0.98),
                        cgcolor(0.835, 0.851, 0.886, 1.0),
                    )
                };
                send_void_id(root_layer, sel("setBackgroundColor:"), bg);
                send_void_id(root_layer, sel("setBorderColor:"), border);
            }

            let fg_primary = if dark {
                srgb(0.960, 0.968, 0.980, 1.0)
            } else {
                srgb(0.080, 0.105, 0.160, 1.0)
            };
            let fg_muted = if dark {
                srgb(0.620, 0.650, 0.705, 1.0)
            } else {
                srgb(0.420, 0.450, 0.510, 1.0)
            };
            let accent_blue_bg = if dark {
                cgcolor(0.055, 0.518, 1.0, 1.0)
            } else {
                cgcolor(0.0, 0.478, 1.0, 1.0)
            };
            let neutral_btn_bg = if dark {
                cgcolor(0.185, 0.196, 0.224, 1.0)
            } else {
                cgcolor(0.935, 0.942, 0.958, 1.0)
            };
            let reminder_dot_cg = cgcolor(1.0, 0.34, 0.18, 1.0);
            let white_fg = srgb(1.0, 1.0, 1.0, 1.0);

            match g.ctrl.mode {
                PanelMode::Collapsed => {
                    g.drag_click_expand = true;
                    let surf = init_with_frame(
                        send_id(drag_cls, sel("alloc")),
                        NSRect {
                            origin: NSPoint { x: 0.0, y: 0.0 },
                            size: NSSize {
                                width: w,
                                height: h,
                            },
                        },
                    );
                    let badge_txt = format!("◆ Unbox · {}", g.ctrl.snapshot.rules.len());
                    let lbl_w = if has_update { w - 24.0 } else { w - 16.0 };
                    let lbl = make_label(
                        NSRect {
                            origin: NSPoint { x: 8.0, y: 6.0 },
                            size: NSSize {
                                width: lbl_w,
                                height: 17.0,
                            },
                        },
                        &badge_txt,
                        sys_font(12.0, 0.28),
                        fg_primary,
                        ALIGN_CENTER,
                    );
                    send_void_id(surf, sel("addSubview:"), lbl);

                    if let Some(ref upg_ver) = g.ctrl.snapshot.available_update {
                        send_void_id(
                            surf,
                            sel("setToolTip:"),
                            nsstring(&format!("发现新版本 v{} — 点击展开一键更新", upg_ver)),
                        );
                        let dot = init_with_frame(
                            send_id(cls("NSView"), sel("alloc")),
                            NSRect {
                                origin: NSPoint {
                                    x: w - 16.0,
                                    y: 11.0,
                                },
                                size: NSSize {
                                    width: 8.0,
                                    height: 8.0,
                                },
                            },
                        );
                        send_void_bool(dot, sel("setWantsLayer:"), YES);
                        let dot_layer = send_id(dot, sel("layer"));
                        if !dot_layer.is_null() {
                            send_void_f64(dot_layer, sel("setCornerRadius:"), 4.0);
                            send_void_id(dot_layer, sel("setBackgroundColor:"), reminder_dot_cg);
                        }
                        send_void_id(surf, sel("addSubview:"), dot);
                    }

                    send_void_id(root, sel("addSubview:"), surf);
                }
                PanelMode::Expanded => {
                    g.drag_click_expand = false;
                    // Header (top 40pt)
                    let drag_hdr = init_with_frame(
                        send_id(drag_cls, sel("alloc")),
                        NSRect {
                            origin: NSPoint {
                                x: 0.0,
                                y: h - 40.0,
                            },
                            size: NSSize {
                                width: w - 176.0,
                                height: 40.0,
                            },
                        },
                    );
                    let hdr_title = format!("◆ Unbox v{}", env!("CARGO_PKG_VERSION"));
                    let hdr_lbl = make_label(
                        NSRect {
                            origin: NSPoint { x: 14.0, y: 10.0 },
                            size: NSSize {
                                width: 164.0,
                                height: 18.0,
                            },
                        },
                        &hdr_title,
                        sys_font(13.0, 0.32),
                        fg_primary,
                        ALIGN_LEFT,
                    );
                    send_void_id(drag_hdr, sel("addSubview:"), hdr_lbl);
                    send_void_id(root, sel("addSubview:"), drag_hdr);

                    let auto_on = g.ctrl.snapshot.auto_update_enabled;
                    let auto_tip = if auto_on {
                        "自动更新已开启：每 12 小时检测到新版本后将自动校验 SHA-256 并完成更新"
                    } else {
                        "自动更新已关闭：默认仅每 12 小时检查并提醒（点击开启自动更新）"
                    };
                    let toggle_auto = make_toggle_switch(
                        pill_cls,
                        sub_cls,
                        NSRect {
                            origin: NSPoint {
                                x: w - 170.0,
                                y: h - 33.0,
                            },
                            size: NSSize {
                                width: 94.0,
                                height: 24.0,
                            },
                        },
                        "自动更新",
                        auto_on,
                        dark,
                        if auto_on { fg_primary } else { fg_muted },
                        sys_font(11.2, 0.22),
                        auto_tip,
                        UiAction::ToggleAutoUpdate,
                        &mut g.action_map,
                    );
                    send_void_id(root, sel("addSubview:"), toggle_auto);

                    let btn_fold = make_pill_button(
                        pill_cls,
                        NSRect {
                            origin: NSPoint {
                                x: w - 68.0,
                                y: h - 33.0,
                            },
                            size: NSSize {
                                width: 54.0,
                                height: 24.0,
                            },
                        },
                        "收起 −",
                        neutral_btn_bg,
                        None,
                        fg_primary,
                        sys_font(11.5, 0.22),
                        UiAction::Collapse,
                        &mut g.action_map,
                    );
                    send_void_id(root, sel("addSubview:"), btn_fold);

                    // Optional Update Prompt Banner (y = 358..390 when available_update.is_some())
                    if let Some(upg_ver) = g.ctrl.snapshot.available_update.clone() {
                        let is_updating =
                            g.ctrl.updating_target.as_deref() == Some(upg_ver.as_str());
                        let banner = init_with_frame(
                            send_id(cls("NSView"), sel("alloc")),
                            NSRect {
                                origin: NSPoint { x: 12.0, y: 358.0 },
                                size: NSSize {
                                    width: w - 24.0,
                                    height: 32.0,
                                },
                            },
                        );
                        send_void_bool(banner, sel("setWantsLayer:"), YES);
                        let b_layer = send_id(banner, sel("layer"));
                        if !b_layer.is_null() {
                            send_void_f64(b_layer, sel("setCornerRadius:"), 8.0);
                            send_void_f64(b_layer, sel("setBorderWidth:"), 1.0);
                            let (b_bg, b_border) = if dark {
                                (
                                    cgcolor(0.310, 0.175, 0.105, 0.52),
                                    cgcolor(0.950, 0.420, 0.200, 0.55),
                                )
                            } else {
                                (
                                    cgcolor(1.0, 0.952, 0.910, 1.0),
                                    cgcolor(0.950, 0.520, 0.280, 0.65),
                                )
                            };
                            send_void_id(b_layer, sel("setBackgroundColor:"), b_bg);
                            send_void_id(b_layer, sel("setBorderColor:"), b_border);
                        }

                        let dot = init_with_frame(
                            send_id(cls("NSView"), sel("alloc")),
                            NSRect {
                                origin: NSPoint { x: 10.0, y: 12.0 },
                                size: NSSize {
                                    width: 8.0,
                                    height: 8.0,
                                },
                            },
                        );
                        send_void_bool(dot, sel("setWantsLayer:"), YES);
                        let d_layer = send_id(dot, sel("layer"));
                        if !d_layer.is_null() {
                            send_void_f64(d_layer, sel("setCornerRadius:"), 4.0);
                            send_void_id(d_layer, sel("setBackgroundColor:"), reminder_dot_cg);
                        }
                        send_void_id(banner, sel("addSubview:"), dot);

                        let msg_txt = if is_updating {
                            format!("正在校验 SHA-256 更新 v{}…", upg_ver)
                        } else {
                            format!("新版本 v{} 已就绪，可一键更新", upg_ver)
                        };
                        let b_lbl = make_label(
                            NSRect {
                                origin: NSPoint { x: 24.0, y: 7.0 },
                                size: NSSize {
                                    width: w - 128.0,
                                    height: 17.0,
                                },
                            },
                            &msg_txt,
                            sys_font(11.3, 0.24),
                            fg_primary,
                            ALIGN_LEFT,
                        );
                        send_void_id(banner, sel("addSubview:"), b_lbl);
                        send_void_id(root, sel("addSubview:"), banner);

                        let btn_upg = make_pill_button(
                            pill_cls,
                            NSRect {
                                origin: NSPoint {
                                    x: w - 84.0,
                                    y: 363.0,
                                },
                                size: NSSize {
                                    width: 66.0,
                                    height: 22.0,
                                },
                            },
                            if is_updating {
                                "更新中…"
                            } else {
                                "立即更新"
                            },
                            accent_blue_bg,
                            None,
                            white_fg,
                            sys_font(11.0, 0.28),
                            UiAction::TriggerUpdate,
                            &mut g.action_map,
                        );
                        send_void_id(root, sel("addSubview:"), btn_upg);
                    }

                    // Section 1: Recent (y = 252..352)
                    let sec1_lbl = make_label(
                        NSRect {
                            origin: NSPoint { x: 14.0, y: 332.0 },
                            size: NSSize {
                                width: w - 28.0,
                                height: 16.0,
                            },
                        },
                        "最近手动执行 (点 + 加入免确认)",
                        sys_font(11.2, 0.24),
                        fg_muted,
                        ALIGN_LEFT,
                    );
                    send_void_id(root, sel("addSubview:"), sec1_lbl);

                    if g.ctrl.snapshot.recent.is_empty() {
                        let empty = make_label(
                            NSRect {
                                origin: NSPoint { x: 14.0, y: 298.0 },
                                size: NSSize {
                                    width: w - 28.0,
                                    height: 16.0,
                                },
                            },
                            "暂无待提权记录 (官方卡片允许后自动记录)",
                            sys_font(11.5, 0.0),
                            fg_muted,
                            ALIGN_LEFT,
                        );
                        send_void_id(root, sel("addSubview:"), empty);
                    } else {
                        let recent_rows = g.ctrl.snapshot.recent.clone();
                        for (i, row) in recent_rows.iter().enumerate() {
                            let ry = 304.0 - (i as f64) * 26.0;
                            let txt = format!("{}  ({}x)", row.display, row.count);
                            let lbl = make_label(
                                NSRect {
                                    origin: NSPoint { x: 16.0, y: ry },
                                    size: NSSize {
                                        width: w - 98.0,
                                        height: 18.0,
                                    },
                                },
                                &txt,
                                mono_font(11.5, 0.18),
                                fg_primary,
                                ALIGN_LEFT,
                            );
                            send_void_id(
                                lbl,
                                sel("setToolTip:"),
                                nsstring(&shorten_home_path(&row.cwd)),
                            );
                            send_void_id(root, sel("addSubview:"), lbl);

                            if row.suggested.is_some() {
                                let btn = make_pill_button(
                                    pill_cls,
                                    NSRect {
                                        origin: NSPoint {
                                            x: w - 74.0,
                                            y: ry - 2.0,
                                        },
                                        size: NSSize {
                                            width: 60.0,
                                            height: 21.0,
                                        },
                                    },
                                    "+ 允许",
                                    accent_blue_bg,
                                    None,
                                    white_fg,
                                    sys_font(11.0, 0.28),
                                    UiAction::PromoteRecent(i),
                                    &mut g.action_map,
                                );
                                send_void_id(root, sel("addSubview:"), btn);
                            } else {
                                let tag = make_label(
                                    NSRect {
                                        origin: NSPoint { x: w - 74.0, y: ry },
                                        size: NSSize {
                                            width: 60.0,
                                            height: 17.0,
                                        },
                                    },
                                    "单次脚本",
                                    sys_font(10.5, 0.12),
                                    fg_muted,
                                    ALIGN_RIGHT,
                                );
                                send_void_id(root, sel("addSubview:"), tag);
                            }
                        }
                    }

                    // Section 2: Allowed Rules (y = 122..244)
                    let (r_start, r_slice_ref, r_pages) = g.ctrl.rules_slice();
                    let r_slice = r_slice_ref.to_vec();
                    let sec2_title = if r_pages > 1 {
                        format!(
                            "已生效命令白名单 ({}) · {}/{}",
                            g.ctrl.snapshot.rules.len(),
                            g.ctrl.rules_page + 1,
                            r_pages
                        )
                    } else {
                        format!("已生效命令白名单 ({})", g.ctrl.snapshot.rules.len())
                    };
                    let sec2_lbl = make_label(
                        NSRect {
                            origin: NSPoint { x: 14.0, y: 224.0 },
                            size: NSSize {
                                width: w - 90.0,
                                height: 16.0,
                            },
                        },
                        &sec2_title,
                        sys_font(11.2, 0.24),
                        fg_muted,
                        ALIGN_LEFT,
                    );
                    send_void_id(root, sel("addSubview:"), sec2_lbl);

                    if r_pages > 1 {
                        let prev = make_pill_button(
                            pill_cls,
                            NSRect {
                                origin: NSPoint {
                                    x: w - 66.0,
                                    y: 222.0,
                                },
                                size: NSSize {
                                    width: 24.0,
                                    height: 20.0,
                                },
                            },
                            "‹",
                            neutral_btn_bg,
                            None,
                            fg_primary,
                            sys_font(12.0, 0.25),
                            UiAction::RulesPrev,
                            &mut g.action_map,
                        );
                        let next = make_pill_button(
                            pill_cls,
                            NSRect {
                                origin: NSPoint {
                                    x: w - 38.0,
                                    y: 222.0,
                                },
                                size: NSSize {
                                    width: 24.0,
                                    height: 20.0,
                                },
                            },
                            "›",
                            neutral_btn_bg,
                            None,
                            fg_primary,
                            sys_font(12.0, 0.25),
                            UiAction::RulesNext,
                            &mut g.action_map,
                        );
                        send_void_id(root, sel("addSubview:"), prev);
                        send_void_id(root, sel("addSubview:"), next);
                    }

                    if r_slice.is_empty() {
                        let empty = make_label(
                            NSRect {
                                origin: NSPoint { x: 16.0, y: 194.0 },
                                size: NSSize {
                                    width: w - 32.0,
                                    height: 16.0,
                                },
                            },
                            "暂无白名单规则 (再次允许同一命令时可一键加入)",
                            sys_font(11.5, 0.0),
                            fg_muted,
                            ALIGN_LEFT,
                        );
                        send_void_id(root, sel("addSubview:"), empty);
                    } else {
                        for (idx, item) in r_slice.iter().enumerate() {
                            let ry = 196.0 - (idx as f64) * 24.0;
                            let lbl = make_label(
                                NSRect {
                                    origin: NSPoint { x: 16.0, y: ry },
                                    size: NSSize {
                                        width: w - 64.0,
                                        height: 17.0,
                                    },
                                },
                                &truncate_end(&item.display, 34),
                                mono_font(11.5, 0.18),
                                fg_primary,
                                ALIGN_LEFT,
                            );
                            send_void_id(root, sel("addSubview:"), lbl);

                            let del = make_pill_button(
                                pill_cls,
                                NSRect {
                                    origin: NSPoint {
                                        x: w - 42.0,
                                        y: ry - 2.0,
                                    },
                                    size: NSSize {
                                        width: 28.0,
                                        height: 20.0,
                                    },
                                },
                                "×",
                                neutral_btn_bg,
                                None,
                                fg_muted,
                                sys_font(12.5, 0.25),
                                UiAction::RemoveRule(r_start + idx),
                                &mut g.action_map,
                            );
                            send_void_id(root, sel("addSubview:"), del);
                        }
                    }

                    // Section 3: Workspace Roots (y = 12..114)
                    let (w_start, w_slice_ref, w_pages) = g.ctrl.roots_slice();
                    let w_slice = w_slice_ref.to_vec();
                    let sec3_title = if w_pages > 1 {
                        format!(
                            "授权工作区目录 ({}) · {}/{}",
                            g.ctrl.snapshot.roots.len(),
                            g.ctrl.roots_page + 1,
                            w_pages
                        )
                    } else {
                        format!("授权工作区目录 ({})", g.ctrl.snapshot.roots.len())
                    };
                    let sec3_lbl = make_label(
                        NSRect {
                            origin: NSPoint { x: 14.0, y: 92.0 },
                            size: NSSize {
                                width: w - 132.0,
                                height: 16.0,
                            },
                        },
                        &sec3_title,
                        sys_font(11.2, 0.24),
                        fg_muted,
                        ALIGN_LEFT,
                    );
                    send_void_id(root, sel("addSubview:"), sec3_lbl);

                    let add_root_btn = make_pill_button(
                        pill_cls,
                        NSRect {
                            origin: NSPoint {
                                x: w - 70.0,
                                y: 90.0,
                            },
                            size: NSSize {
                                width: 56.0,
                                height: 20.0,
                            },
                        },
                        "+ 目录",
                        neutral_btn_bg,
                        None,
                        fg_primary,
                        sys_font(11.0, 0.24),
                        UiAction::AddRootDialog,
                        &mut g.action_map,
                    );
                    send_void_id(root, sel("addSubview:"), add_root_btn);

                    if w_pages > 1 {
                        let prev = make_pill_button(
                            pill_cls,
                            NSRect {
                                origin: NSPoint {
                                    x: w - 124.0,
                                    y: 90.0,
                                },
                                size: NSSize {
                                    width: 22.0,
                                    height: 20.0,
                                },
                            },
                            "‹",
                            neutral_btn_bg,
                            None,
                            fg_primary,
                            sys_font(12.0, 0.25),
                            UiAction::RootsPrev,
                            &mut g.action_map,
                        );
                        let next = make_pill_button(
                            pill_cls,
                            NSRect {
                                origin: NSPoint {
                                    x: w - 98.0,
                                    y: 90.0,
                                },
                                size: NSSize {
                                    width: 22.0,
                                    height: 20.0,
                                },
                            },
                            "›",
                            neutral_btn_bg,
                            None,
                            fg_primary,
                            sys_font(12.0, 0.25),
                            UiAction::RootsNext,
                            &mut g.action_map,
                        );
                        send_void_id(root, sel("addSubview:"), prev);
                        send_void_id(root, sel("addSubview:"), next);
                    }

                    if w_slice.is_empty() {
                        let empty = make_label(
                            NSRect {
                                origin: NSPoint { x: 16.0, y: 62.0 },
                                size: NSSize {
                                    width: w - 32.0,
                                    height: 16.0,
                                },
                            },
                            "暂无授权目录 (点右上 + 目录添加)",
                            sys_font(11.5, 0.0),
                            fg_muted,
                            ALIGN_LEFT,
                        );
                        send_void_id(root, sel("addSubview:"), empty);
                    } else {
                        for (idx, item) in w_slice.iter().enumerate() {
                            let ry = 64.0 - (idx as f64) * 24.0;
                            let lbl = make_label(
                                NSRect {
                                    origin: NSPoint { x: 16.0, y: ry },
                                    size: NSSize {
                                        width: w - 64.0,
                                        height: 17.0,
                                    },
                                },
                                &truncate_end(&item.short_display, 34),
                                mono_font(11.3, 0.16),
                                fg_primary,
                                ALIGN_LEFT,
                            );
                            send_void_id(lbl, sel("setToolTip:"), nsstring(&item.full_path));
                            send_void_id(root, sel("addSubview:"), lbl);

                            let del = make_pill_button(
                                pill_cls,
                                NSRect {
                                    origin: NSPoint {
                                        x: w - 42.0,
                                        y: ry - 2.0,
                                    },
                                    size: NSSize {
                                        width: 28.0,
                                        height: 20.0,
                                    },
                                },
                                "×",
                                neutral_btn_bg,
                                None,
                                fg_muted,
                                sys_font(12.5, 0.25),
                                UiAction::RemoveRoot(w_start + idx),
                                &mut g.action_map,
                            );
                            send_void_id(root, sel("addSubview:"), del);
                        }
                    }
                }
            }

            send_void_id(panel, sel("setContentView:"), root);
        }
    }

    unsafe fn pick_directory_macos() -> Option<String> {
        unsafe {
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
            send_void_bool(app, sel("activateIgnoringOtherApps:"), YES);
            let open_panel = send_id(cls("NSOpenPanel"), sel("openPanel"));
            if open_panel.is_null() {
                return None;
            }
            send_void_bool(open_panel, sel("setCanChooseFiles:"), NO);
            send_void_bool(open_panel, sel("setCanChooseDirectories:"), YES);
            send_void_bool(open_panel, sel("setAllowsMultipleSelection:"), NO);
            send_void_bool(open_panel, sel("setCanCreateDirectories:"), YES);
            if send_isize(open_panel, sel("runModal")) != 1 {
                return None;
            }
            let url = send_id(open_panel, sel("URL"));
            if url.is_null() {
                return None;
            }
            nsstring_to_rust(send_id(url, sel("path")))
        }
    }

    unsafe fn set_pill_opacity(pill: Id, opacity: f32) {
        unsafe {
            let layer = send_id(pill, sel("layer"));
            if !layer.is_null() {
                let f: unsafe extern "C" fn(Id, Sel, f32) = transmute(objc_msgSend as *const ());
                f(layer, sel("setOpacity:"), opacity);
            }
        }
    }

    unsafe fn is_event_inside_view(view: Id, ev: Id) -> bool {
        if view.is_null() || ev.is_null() {
            return false;
        }
        unsafe {
            let win_pt = send_point(ev, sel("locationInWindow"));
            let conv_fn: unsafe extern "C" fn(Id, Sel, NSPoint, Id) -> NSPoint =
                transmute(objc_msgSend as *const ());
            let local = conv_fn(view, sel("convertPoint:fromView:"), win_pt, null_mut());
            let b = send_rect(view, sel("bounds"));
            local.x >= -2.0
                && local.x <= b.size.width + 2.0
                && local.y >= -2.0
                && local.y <= b.size.height + 2.0
        }
    }

    unsafe extern "C" fn pill_accepts_first_mouse(_this: Id, _cmd: Sel, _ev: Id) -> ObjcBool {
        YES
    }

    unsafe extern "C" fn pill_mouse_down(this: Id, _cmd: Sel, _ev: Id) {
        PRESSED_PILL_PTR.store(this as usize, Ordering::SeqCst);
        unsafe { set_pill_opacity(this, 0.72) };
    }

    unsafe extern "C" fn pill_mouse_dragged(this: Id, _cmd: Sel, ev: Id) {
        if PRESSED_PILL_PTR.load(Ordering::SeqCst) == this as usize {
            unsafe {
                let inside = is_event_inside_view(this, ev);
                set_pill_opacity(this, if inside { 0.72 } else { 1.0 });
            }
        }
    }

    unsafe extern "C" fn pill_mouse_up(this: Id, _cmd: Sel, ev: Id) {
        let prev = PRESSED_PILL_PTR.swap(0, Ordering::SeqCst);
        unsafe {
            set_pill_opacity(this, 1.0);
            if prev != this as usize || !is_event_inside_view(this, ev) {
                return;
            }
            let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
            if panel.is_null() {
                return;
            }
            let Some(lock) = STATE.get() else {
                return;
            };
            let action = {
                let Ok(g) = lock.lock() else {
                    return;
                };
                g.action_map
                    .iter()
                    .find(|(ptr, _)| *ptr == this as usize)
                    .map(|(_, a)| *a)
            };
            let Some(act) = action else {
                return;
            };
            let picked = if act == UiAction::AddRootDialog {
                pick_directory_macos()
            } else {
                None
            };
            if let Ok(mut g) = lock.lock()
                && g.ctrl.handle_action(act, picked)
            {
                rebuild_panel_ui(panel, &mut g);
            }
        }
    }

    unsafe extern "C" fn drag_mouse_down(_this: Id, _cmd: Sel, _ev: Id) {
        let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let mouse = send_point(cls("NSEvent"), sel("mouseLocation"));
            let frame = send_rect(panel, sel("frame"));
            if let Some(lock) = STATE.get()
                && let Ok(mut g) = lock.lock()
            {
                g.drag_start_mouse = mouse;
                g.drag_start_origin = frame.origin;
                g.dragging_active = true;
                g.did_drag = false;
            }
        }
    }

    unsafe extern "C" fn drag_mouse_dragged(_this: Id, _cmd: Sel, _ev: Id) {
        let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let mouse = send_point(cls("NSEvent"), sel("mouseLocation"));
            if let Some(lock) = STATE.get()
                && let Ok(mut g) = lock.lock()
                && g.dragging_active
            {
                let dx = mouse.x - g.drag_start_mouse.x;
                let dy = mouse.y - g.drag_start_mouse.y;
                if dx.abs() + dy.abs() > 4.0 {
                    g.did_drag = true;
                }
                if g.did_drag {
                    let (w, h) =
                        mode_dimensions(g.ctrl.mode, g.ctrl.snapshot.available_update.is_some());
                    let mut nx = g.drag_start_origin.x + dx;
                    let mut ny = g.drag_start_origin.y + dy;
                    if let Some(gem) = g.last_gem {
                        let min_x = gem.frame.origin.x + 12.0;
                        let max_x =
                            (gem.frame.origin.x + gem.frame.size.width - w - 12.0).max(min_x);
                        let min_y = gem.frame.origin.y + 12.0;
                        let max_y =
                            (gem.frame.origin.y + gem.frame.size.height - h - 12.0).max(min_y);
                        nx = nx.clamp(min_x, max_x);
                        ny = ny.clamp(min_y, max_y);
                        g.right_inset =
                            (gem.frame.origin.x + gem.frame.size.width - (nx + w)).max(8.0);
                        g.bottom_offset = (ny - gem.frame.origin.y).max(8.0);
                    }
                    send_void_point(
                        panel,
                        sel("setFrameOrigin:"),
                        NSPoint {
                            x: nx.round(),
                            y: ny.round(),
                        },
                    );
                }
            }
        }
    }

    unsafe extern "C" fn drag_mouse_up(_this: Id, _cmd: Sel, _ev: Id) {
        let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let frame = send_rect(panel, sel("frame"));
            if let Some(lock) = STATE.get()
                && let Ok(mut g) = lock.lock()
            {
                let was_drag = g.did_drag;
                let expand_on_click = g.drag_click_expand;
                g.dragging_active = false;
                g.did_drag = false;
                if was_drag {
                    save_anchor_offsets(
                        g.right_inset.round() as i64,
                        g.bottom_offset.round() as i64,
                        Some((frame.origin.x.round() as i64, frame.origin.y.round() as i64)),
                    );
                } else if expand_on_click && g.ctrl.handle_action(UiAction::Expand, None) {
                    rebuild_panel_ui(panel, &mut g);
                }
            }
        }
    }

    unsafe extern "C" fn on_companion_tick(_this: Id, _cmd: Sel, _timer: Id) {
        let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let pool = send_id(send_id(cls("NSAutoreleasePool"), sel("alloc")), sel("init"));

            if companion_stop_path().exists() || load_saved_ui_state().hidden {
                let app = send_id(cls("NSApplication"), sel("sharedApplication"));
                send_void_id(panel, sel("orderOut:"), null_mut());
                send_void_id(app, sel("stop:"), null_mut());
                let mk_ev: unsafe extern "C" fn(
                    Id,
                    Sel,
                    usize,
                    NSPoint,
                    usize,
                    f64,
                    isize,
                    Id,
                    c_short,
                    isize,
                    isize,
                ) -> Id = transmute(objc_msgSend as *const ());
                let ev = mk_ev(
                    cls("NSEvent"),
                    sel(
                        "otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
                    ),
                    15,
                    NSPoint { x: 0.0, y: 0.0 },
                    0,
                    0.0,
                    0,
                    null_mut(),
                    0,
                    0,
                    0,
                );
                if !ev.is_null() {
                    let post: unsafe extern "C" fn(Id, Sel, Id, ObjcBool) =
                        transmute(objc_msgSend as *const ());
                    post(app, sel("postEvent:atStart:"), ev, YES);
                }
                send_void(pool, sel("drain"));
                return;
            }

            if let Some(lock) = STATE.get()
                && let Ok(mut g) = lock.lock()
                && !g.dragging_active
            {
                // Sync saved offsets if `ui reset` deleted ui.json
                let saved = load_saved_ui_state();
                if (g.right_inset - saved.right_inset as f64).abs() > 1.0
                    || (g.bottom_offset - saved.bottom_offset as f64).abs() > 1.0
                {
                    g.right_inset = saved.right_inset as f64;
                    g.bottom_offset = saved.bottom_offset as f64;
                }

                g.tick_counter += 1;
                if g.tick_counter >= 180 {
                    g.tick_counter = 0;
                    crate::update::maybe_spawn_background_update_check();
                }

                let need_rebuild = g.ctrl.poll_external_changes();

                let (mut cur_gem, mut above) = scan_onscreen_windows(g.locked_win_num);
                if cur_gem.is_none() && g.locked_win_num > 0 {
                    let (re_gem, re_above) = scan_onscreen_windows(0);
                    if re_gem.is_some() {
                        cur_gem = re_gem;
                        above = re_above;
                    }
                }

                match cur_gem {
                    Some(gem) => {
                        g.locked_win_num = gem.window_number;
                        g.last_gem = Some(gem);
                        if need_rebuild {
                            rebuild_panel_ui(panel, &mut g);
                        }
                        let expected = compute_anchored_frame(
                            g.ctrl.mode,
                            g.ctrl.snapshot.available_update.is_some(),
                            g.right_inset,
                            g.bottom_offset,
                            Some(gem),
                        );
                        let cur_frame = send_rect(panel, sel("frame"));
                        if (cur_frame.origin.x - expected.origin.x).abs() > 1.0
                            || (cur_frame.origin.y - expected.origin.y).abs() > 1.0
                        {
                            send_void_point(panel, sel("setFrameOrigin:"), expected.origin);
                        }

                        if is_occluded_by_front_windows(expected, gem.frame, &above) {
                            if !g.hidden_by_tracker {
                                send_void_id(panel, sel("orderOut:"), null_mut());
                                g.hidden_by_tracker = true;
                            }
                        } else if g.hidden_by_tracker {
                            send_void_isize(panel, sel("setLevel:"), 3);
                            send_void(panel, sel("orderFrontRegardless"));
                            g.hidden_by_tracker = false;
                        }
                    }
                    None => {
                        if need_rebuild {
                            rebuild_panel_ui(panel, &mut g);
                        }
                        if !g.hidden_by_tracker {
                            send_void_id(panel, sel("orderOut:"), null_mut());
                            g.hidden_by_tracker = true;
                        }
                    }
                }
            }

            send_void(pool, sel("drain"));
        }
    }

    fn ensure_classes() -> (Id, Id, Id, Id) {
        let &(t_ptr, pill_ptr, drag_ptr, sub_ptr) = CLASSES_ONCE.get_or_init(|| unsafe {
            let sig_void_id = CString::new("v@:@").unwrap();
            let sig_first = CString::new("B@:@").unwrap();

            let t_name = CString::new("GeminiCompanionTargetV4").unwrap();
            let t_cls = objc_allocateClassPair(cls("NSObject"), t_name.as_ptr(), 0);
            let t_res = if t_cls.is_null() {
                cls("NSObject") as usize
            } else {
                let _ = class_addMethod(
                    t_cls,
                    sel("onCompanionTick:"),
                    on_companion_tick as *const c_void,
                    sig_void_id.as_ptr(),
                );
                objc_registerClassPair(t_cls);
                t_cls as usize
            };

            let p_name = CString::new("GeminiActionPillV4").unwrap();
            let p_cls = objc_allocateClassPair(cls("NSView"), p_name.as_ptr(), 0);
            let p_res = if p_cls.is_null() {
                cls("NSView") as usize
            } else {
                let _ = class_addMethod(
                    p_cls,
                    sel("acceptsFirstMouse:"),
                    pill_accepts_first_mouse as *const c_void,
                    sig_first.as_ptr(),
                );
                let _ = class_addMethod(
                    p_cls,
                    sel("mouseDown:"),
                    pill_mouse_down as *const c_void,
                    sig_void_id.as_ptr(),
                );
                let _ = class_addMethod(
                    p_cls,
                    sel("mouseDragged:"),
                    pill_mouse_dragged as *const c_void,
                    sig_void_id.as_ptr(),
                );
                let _ = class_addMethod(
                    p_cls,
                    sel("mouseUp:"),
                    pill_mouse_up as *const c_void,
                    sig_void_id.as_ptr(),
                );
                objc_registerClassPair(p_cls);
                p_cls as usize
            };

            let d_name = CString::new("GeminiDragSurfaceV4").unwrap();
            let d_cls = objc_allocateClassPair(cls("NSView"), d_name.as_ptr(), 0);
            let d_res = if d_cls.is_null() {
                cls("NSView") as usize
            } else {
                let _ = class_addMethod(
                    d_cls,
                    sel("acceptsFirstMouse:"),
                    pill_accepts_first_mouse as *const c_void,
                    sig_first.as_ptr(),
                );
                let _ = class_addMethod(
                    d_cls,
                    sel("mouseDown:"),
                    drag_mouse_down as *const c_void,
                    sig_void_id.as_ptr(),
                );
                let _ = class_addMethod(
                    d_cls,
                    sel("mouseDragged:"),
                    drag_mouse_dragged as *const c_void,
                    sig_void_id.as_ptr(),
                );
                let _ = class_addMethod(
                    d_cls,
                    sel("mouseUp:"),
                    drag_mouse_up as *const c_void,
                    sig_void_id.as_ptr(),
                );
                objc_registerClassPair(d_cls);
                d_cls as usize
            };

            let s_name = CString::new("GeminiSubLayerViewV4").unwrap();
            let s_cls = objc_allocateClassPair(cls("NSView"), s_name.as_ptr(), 0);
            let s_res = if s_cls.is_null() {
                cls("NSView") as usize
            } else {
                let _ = class_addMethod(
                    s_cls,
                    sel("acceptsFirstMouse:"),
                    pill_accepts_first_mouse as *const c_void,
                    sig_first.as_ptr(),
                );
                objc_registerClassPair(s_cls);
                s_cls as usize
            };

            (t_res, p_res, d_res, s_res)
        });
        (t_ptr as Id, pill_ptr as Id, drag_ptr as Id, sub_ptr as Id)
    }

    pub fn run_macos_companion(policy: PolicyConfig) -> Result<(), String> {
        let lock_path = companion_lock_path();
        if let Some(parent) = lock_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let lock_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("failed opening '{}': {}", lock_path.display(), e))?;

        let locked = unsafe { flock(lock_file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if locked != 0 {
            // Another companion instance is already active.
            return Ok(());
        }
        let _ = fs::write(companion_pid_path(), format!("{}\n", std::process::id()));

        let saved = load_saved_ui_state();
        let ctrl = CompanionController::new(policy);

        unsafe {
            let pool = send_id(send_id(cls("NSAutoreleasePool"), sel("alloc")), sel("init"));
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
            send_void_isize(app, sel("setActivationPolicy:"), 1);

            let (initial_gem, initial_above) = scan_onscreen_windows(0);
            let initial_frame = compute_anchored_frame(
                ctrl.mode,
                ctrl.snapshot.available_update.is_some(),
                saved.right_inset as f64,
                saved.bottom_offset as f64,
                initial_gem,
            );
            let initially_visible = match initial_gem {
                Some(gem) => {
                    !is_occluded_by_front_windows(initial_frame, gem.frame, &initial_above)
                }
                None => false,
            };

            // Borderless (0) | NonActivatingPanel (1 << 7)
            let style_mask: usize = 1 << 7;
            let init_panel: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let panel = init_panel(
                send_id(cls("NSPanel"), sel("alloc")),
                sel("initWithContentRect:styleMask:backing:defer:"),
                initial_frame,
                style_mask,
                2,
                NO,
            );
            if panel.is_null() {
                return Err("failed to create macOS companion NSPanel".to_string());
            }

            send_void_bool(panel, sel("setOpaque:"), NO);
            send_void_id(
                panel,
                sel("setBackgroundColor:"),
                send_id(cls("NSColor"), sel("clearColor")),
            );
            send_void_bool(panel, sel("setHasShadow:"), YES);
            send_void_bool(panel, sel("setFloatingPanel:"), YES);
            send_void_isize(panel, sel("setLevel:"), 3);
            send_void_bool(panel, sel("setHidesOnDeactivate:"), NO);
            send_void_bool(panel, sel("setBecomesKeyOnlyIfNeeded:"), YES);
            // Stationary | IgnoresCycle prevents jumping across multi-monitor Spaces
            send_void_usize(panel, sel("setCollectionBehavior:"), (1 << 4) | (1 << 6));

            PANEL_PTR.store(panel as usize, Ordering::SeqCst);

            let global = MacCompanionGlobal {
                ctrl,
                right_inset: saved.right_inset as f64,
                bottom_offset: saved.bottom_offset as f64,
                locked_win_num: initial_gem.map(|g| g.window_number).unwrap_or(0),
                last_gem: initial_gem,
                hidden_by_tracker: !initially_visible,
                drag_start_mouse: NSPoint { x: 0.0, y: 0.0 },
                drag_start_origin: initial_frame.origin,
                dragging_active: false,
                did_drag: false,
                drag_click_expand: true,
                tick_counter: 0,
                action_map: Vec::new(),
            };
            let _ = STATE.set(Mutex::new(global));
            if let Some(lock) = STATE.get()
                && let Ok(mut g) = lock.lock()
            {
                rebuild_panel_ui(panel, &mut g);
            }

            let (target_cls, _, _, _) = ensure_classes();
            let target = send_id(send_id(target_cls, sel("alloc")), sel("init"));
            let sched_timer: unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let timer = sched_timer(
                cls("NSTimer"),
                sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                0.35,
                target,
                sel("onCompanionTick:"),
                null_mut(),
                YES,
            );

            if initially_visible {
                send_void(panel, sel("orderFrontRegardless"));
            }

            send_void(app, sel("run"));

            if !timer.is_null() {
                send_void(timer, sel("invalidate"));
            }
            send_void(pool, sel("drain"));
        }

        let _ = fs::remove_file(companion_pid_path());
        drop(lock_file);
        Ok(())
    }
}

#[cfg(windows)]
mod win32_ui {
    use super::{
        CompanionController, PanelMode, UiAction, companion_stop_path, load_saved_ui_state,
        save_anchor_offsets, truncate_end,
    };
    use crate::policy::PolicyConfig;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::{Mutex, OnceLock};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;
    type Hfont = *mut c_void;
    type Hbrush = *mut c_void;
    type Hcursor = *mut c_void;
    type Hrgn = *mut c_void;
    type Handle = *mut c_void;

    const COLLAPSED_W: i32 = 120;
    const COLLAPSED_H: i32 = 32;
    const EXPANDED_W: i32 = 368;
    const EXPANDED_H: i32 = 412;

    const TIMER_ID_POLL: usize = 7001;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: *mut c_void,
        h_cursor: Hcursor,
        hbr_background: Hbrush,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: *mut c_void,
    }

    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: Hwnd,
        pidl_root: *const c_void,
        psz_display_name: *mut u16,
        lpsz_title: *const u16,
        ul_flags: u32,
        lpfn: Option<unsafe extern "system" fn(Hwnd, u32, isize, isize) -> i32>,
        l_param: isize,
        i_image: i32,
    }

    struct WinEnumCtx {
        my_pid: u32,
        locked_hwnd: usize,
        found_hwnd: usize,
        found_rect: Option<Rect>,
        above_rects: Vec<Rect>,
    }

    #[repr(C)]
    struct PaintStruct {
        hdc: *mut c_void,
        f_erase: i32,
        rc_paint: Rect,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    struct WinCompanionGlobal {
        ctrl: CompanionController,
        hinst: usize,
        ui_font: usize,
        mono_font: usize,
        right_inset: i32,
        bottom_offset: i32,
        locked_gem_hwnd: usize,
        last_gem_rect: Option<Rect>,
        hidden_by_tracker: bool,
        dragging: bool,
        did_drag: bool,
        drag_start_pt: Point,
        drag_start_win: Point,
        drag_click_expand: bool,
        tick_counter: u32,
        children: Vec<usize>,
        cmd_map: Vec<(usize, UiAction)>,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
        fn CreateMutexW(attrs: *mut c_void, initial_owner: i32, name: *const u16) -> Handle;
        fn GetLastError() -> u32;
        fn CloseHandle(h: Handle) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(
            proc: Handle,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassExW(wc: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn ShowWindow(hwnd: Hwnd, cmd_show: i32) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn SetWindowRgn(hwnd: Hwnd, hrgn: Hrgn, redraw: i32) -> i32;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostQuitMessage(code: i32);
        fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SetTimer(hwnd: Hwnd, id: usize, elapse_ms: u32, func: *const c_void) -> usize;
        fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn GetCursorPos(pt: *mut Point) -> i32;
        fn SetCapture(hwnd: Hwnd) -> Hwnd;
        fn ReleaseCapture() -> i32;
        fn LoadCursorW(instance: Hinstance, cursor_name: *const u16) -> Hcursor;
        fn EnumWindows(cb: unsafe extern "system" fn(Hwnd, isize) -> i32, lparam: isize) -> i32;
        fn IsWindowVisible(hwnd: Hwnd) -> i32;
        fn IsIconic(hwnd: Hwnd) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowThreadProcessId(hwnd: Hwnd, pid: *mut u32) -> u32;
        fn InvalidateRect(hwnd: Hwnd, rect: *const Rect, erase: i32) -> i32;
        fn BeginPaint(hwnd: Hwnd, ps: *mut PaintStruct) -> *mut c_void;
        fn EndPaint(hwnd: Hwnd, ps: *const PaintStruct) -> i32;
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateFontW(
            c_height: i32,
            c_width: i32,
            c_escapement: i32,
            c_orientation: i32,
            c_weight: i32,
            b_italic: u32,
            b_underline: u32,
            b_strikeout: u32,
            i_charset: u32,
            i_out_precision: u32,
            i_clip_precision: u32,
            i_quality: u32,
            i_pitch_and_family: u32,
            psz_face_name: *const u16,
        ) -> Hfont;
        fn CreateSolidBrush(color: u32) -> Hbrush;
        fn CreatePen(style: i32, width: i32, color: u32) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, obj: *mut c_void) -> *mut c_void;
        fn Ellipse(hdc: *mut c_void, left: i32, top: i32, right: i32, bottom: i32) -> i32;
        fn RoundRect(
            hdc: *mut c_void,
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
            width: i32,
            height: i32,
        ) -> i32;
        fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> Hrgn;
        fn DeleteObject(obj: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHBrowseForFolderW(bi: *const BrowseInfoW) -> *mut c_void;
        fn SHGetPathFromIDListW(pidl: *const c_void, psz_path: *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, coinit: u32) -> i32;
        fn CoTaskMemFree(pv: *mut c_void);
    }

    static WIN_STATE: OnceLock<Mutex<WinCompanionGlobal>> = OnceLock::new();

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn mode_dims(mode: PanelMode, has_update: bool) -> (i32, i32) {
        match mode {
            PanelMode::Collapsed => (
                if has_update {
                    COLLAPSED_W + 16
                } else {
                    COLLAPSED_W
                },
                COLLAPSED_H,
            ),
            PanelMode::Expanded => (
                EXPANDED_W,
                if has_update {
                    EXPANDED_H + 36
                } else {
                    EXPANDED_H
                },
            ),
        }
    }

    fn rect_intersection(a: Rect, b: Rect) -> i64 {
        let x1 = a.left.max(b.left) as i64;
        let y1 = a.top.max(b.top) as i64;
        let x2 = a.right.min(b.right) as i64;
        let y2 = a.bottom.min(b.bottom) as i64;
        if x2 > x1 && y2 > y1 {
            (x2 - x1) * (y2 - y1)
        } else {
            0
        }
    }

    fn is_occluded_win(panel_r: Rect, gem_r: Rect, above: &[Rect]) -> bool {
        let gem_area =
            ((gem_r.right - gem_r.left).max(1) as i64) * ((gem_r.bottom - gem_r.top).max(1) as i64);
        for r in above {
            if rect_intersection(*r, panel_r) > 16
                || rect_intersection(*r, gem_r) > (gem_area * 55 / 100)
            {
                return true;
            }
        }
        false
    }

    fn compute_win_rect(
        mode: PanelMode,
        has_update: bool,
        right_inset: i32,
        bottom_offset: i32,
        gem: Option<Rect>,
    ) -> Rect {
        let (w, h) = mode_dims(mode, has_update);
        if let Some(g) = gem {
            let raw_x = g.right - right_inset - w;
            let raw_y = g.bottom - bottom_offset - h;
            let min_x = g.left + 12;
            let max_x = (g.right - w - 12).max(min_x);
            let min_y = g.top + 12;
            let max_y = (g.bottom - h - 12).max(min_y);
            let x = raw_x.clamp(min_x, max_x);
            let y = raw_y.clamp(min_y, max_y);
            return Rect {
                left: x,
                top: y,
                right: x + w,
                bottom: y + h,
            };
        }
        let saved = load_saved_ui_state();
        let x = saved.window_x.unwrap_or(1100) as i32;
        let y = saved.window_y.unwrap_or(720) as i32;
        Rect {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    unsafe extern "system" fn enum_windows_proc(hwnd: Hwnd, lparam: isize) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut WinEnumCtx);
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return 1;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == ctx.my_pid {
                return 1;
            }
            let mut r = Rect::default();
            if GetWindowRect(hwnd, &mut r) == 0 {
                return 1;
            }
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w < 200 || h < 140 {
                return 1;
            }

            if ctx.locked_hwnd != 0 && hwnd as usize == ctx.locked_hwnd {
                ctx.found_hwnd = hwnd as usize;
                ctx.found_rect = Some(r);
                return 0;
            }

            let mut title_buf = [0u16; 256];
            let tlen = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), 255);
            let title = if tlen > 0 {
                String::from_utf16_lossy(&title_buf[..tlen as usize]).to_ascii_lowercase()
            } else {
                String::new()
            };

            let mut proc_match = false;
            if pid != 0 {
                const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
                let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !hproc.is_null() {
                    let mut pbuf = [0u16; 512];
                    let mut plen: u32 = 512;
                    if QueryFullProcessImageNameW(hproc, 0, pbuf.as_mut_ptr(), &mut plen) != 0 {
                        let exe =
                            String::from_utf16_lossy(&pbuf[..plen as usize]).to_ascii_lowercase();
                        if exe.contains("gemini") && !exe.contains("gemini-unbox") {
                            proc_match = true;
                        }
                    }
                    CloseHandle(hproc);
                }
            }

            let is_gemini = proc_match || (title.contains("gemini") && !title.contains("unbox"));
            if is_gemini && ctx.locked_hwnd == 0 && w >= 320 && h >= 240 {
                ctx.found_hwnd = hwnd as usize;
                ctx.found_rect = Some(r);
                return 0;
            }

            ctx.above_rects.push(r);
            1
        }
    }

    unsafe fn scan_gemini_win(locked_hwnd: usize) -> (usize, Option<Rect>, Vec<Rect>) {
        unsafe {
            let my_pid = GetCurrentProcessId();
            let mut ctx = WinEnumCtx {
                my_pid,
                locked_hwnd,
                found_hwnd: 0,
                found_rect: None,
                above_rects: Vec::new(),
            };
            EnumWindows(enum_windows_proc, &mut ctx as *mut WinEnumCtx as isize);
            if ctx.found_rect.is_none() && locked_hwnd != 0 {
                let mut retry = WinEnumCtx {
                    my_pid,
                    locked_hwnd: 0,
                    found_hwnd: 0,
                    found_rect: None,
                    above_rects: Vec::new(),
                };
                EnumWindows(enum_windows_proc, &mut retry as *mut WinEnumCtx as isize);
                return (retry.found_hwnd, retry.found_rect, retry.above_rects);
            }
            (ctx.found_hwnd, ctx.found_rect, ctx.above_rects)
        }
    }

    unsafe fn pick_directory_win32(owner: Hwnd) -> Option<String> {
        unsafe {
            let _ = CoInitializeEx(null_mut(), 2);
            let mut disp = [0u16; 260];
            let prompt = wide("选择要授权给 gemini-unbox 的工作区目录:");
            let bi = BrowseInfoW {
                hwnd_owner: owner,
                pidl_root: null(),
                psz_display_name: disp.as_mut_ptr(),
                lpsz_title: prompt.as_ptr(),
                ul_flags: 0x0000_0001 | 0x0000_0040,
                lpfn: None,
                l_param: 0,
                i_image: 0,
            };
            let pidl = SHBrowseForFolderW(&bi);
            if pidl.is_null() {
                return None;
            }
            let mut path_buf = [0u16; 520];
            let ok = SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr());
            CoTaskMemFree(pidl);
            if ok == 0 {
                return None;
            }
            let len = path_buf.iter().position(|&c| c == 0).unwrap_or(0);
            if len == 0 {
                None
            } else {
                Some(String::from_utf16_lossy(&path_buf[..len]))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn add_ctrl(
        parent: Hwnd,
        g: &mut WinCompanionGlobal,
        cls_name: &str,
        text: &str,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        font: usize,
        action: Option<UiAction>,
    ) {
        const WM_SETFONT: u32 = 0x0030;
        const WS_CHILD: u32 = 0x4000_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;
        unsafe {
            let id = if let Some(act) = action {
                let next_id = 1001usize + g.cmd_map.len();
                g.cmd_map.push((next_id, act));
                next_id
            } else {
                0
            };
            let child = CreateWindowExW(
                0,
                wide(cls_name).as_ptr(),
                wide(text).as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                parent,
                id as Hmenu,
                g.hinst as Hinstance,
                null_mut(),
            );
            if !child.is_null() {
                SendMessageW(child, WM_SETFONT, font, 1);
                g.children.push(child as usize);
            }
        }
    }

    unsafe fn rebuild_win32_ui(hwnd: Hwnd, g: &mut WinCompanionGlobal) {
        const SWP_NOACTIVATE: u32 = 0x0010;
        const SWP_NOZORDER: u32 = 0x0004;
        const SS_NOTIFY: u32 = 0x0100;

        unsafe {
            for ch in g.children.drain(..) {
                DestroyWindow(ch as Hwnd);
            }
            g.cmd_map.clear();

            let has_update = g.ctrl.snapshot.available_update.is_some();
            let r = compute_win_rect(
                g.ctrl.mode,
                has_update,
                g.right_inset,
                g.bottom_offset,
                g.last_gem_rect,
            );
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            SetWindowPos(
                hwnd,
                null_mut(),
                r.left,
                r.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let corner = if g.ctrl.mode == PanelMode::Collapsed {
                16
            } else {
                14
            };
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, corner, corner);
            if !rgn.is_null() {
                SetWindowRgn(hwnd, rgn, 1);
            }

            let ui_f = g.ui_font;
            let mono_f = g.mono_font;

            match g.ctrl.mode {
                PanelMode::Collapsed => {
                    g.drag_click_expand = true;
                    let txt = format!("◆ Unbox · {}", g.ctrl.snapshot.rules.len());
                    let lbl_w = if has_update { w - 32 } else { w - 24 };
                    add_ctrl(hwnd, g, "STATIC", &txt, 0, 10, 7, lbl_w, 18, ui_f, None);
                }
                PanelMode::Expanded => {
                    g.drag_click_expand = false;
                    let _ = SS_NOTIFY;
                    let hdr_txt = format!("◆ Unbox v{} (拖动顶部)", env!("CARGO_PKG_VERSION"));
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        &hdr_txt,
                        0,
                        14,
                        11,
                        w - 186,
                        20,
                        ui_f,
                        None,
                    );
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        "自动更新",
                        0,
                        w - 168,
                        11,
                        54,
                        18,
                        ui_f,
                        None,
                    );
                    add_ctrl(
                        hwnd,
                        g,
                        "BUTTON",
                        "收起 -",
                        0,
                        w - 70,
                        8,
                        58,
                        24,
                        ui_f,
                        Some(UiAction::Collapse),
                    );

                    let y_off = if let Some(upg_ver) = g.ctrl.snapshot.available_update.clone() {
                        let is_updating =
                            g.ctrl.updating_target.as_deref() == Some(upg_ver.as_str());
                        let b_txt = if is_updating {
                            format!("● 正在校验 SHA-256 更新 v{}...", upg_ver)
                        } else {
                            format!("● 新版本 v{} 已就绪，可一键更新", upg_ver)
                        };
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            &b_txt,
                            0,
                            14,
                            42,
                            w - 104,
                            20,
                            ui_f,
                            None,
                        );
                        add_ctrl(
                            hwnd,
                            g,
                            "BUTTON",
                            if is_updating {
                                "更新中..."
                            } else {
                                "立即更新"
                            },
                            0,
                            w - 84,
                            39,
                            72,
                            24,
                            ui_f,
                            Some(UiAction::TriggerUpdate),
                        );
                        36
                    } else {
                        0
                    };

                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        "最近手动执行 (点 + 加入免确认):",
                        0,
                        14,
                        42 + y_off,
                        w - 28,
                        18,
                        ui_f,
                        None,
                    );
                    if g.ctrl.snapshot.recent.is_empty() {
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            "  暂无待提权记录 (官方卡片允许后自动记录)",
                            0,
                            14,
                            68 + y_off,
                            w - 28,
                            18,
                            ui_f,
                            None,
                        );
                    } else {
                        let recent = g.ctrl.snapshot.recent.clone();
                        for (i, row) in recent.iter().enumerate() {
                            let y = 66 + y_off + (i as i32) * 26;
                            let txt = format!("{} ({}x)", row.display, row.count);
                            add_ctrl(
                                hwnd,
                                g,
                                "STATIC",
                                &txt,
                                0,
                                16,
                                y + 2,
                                w - 98,
                                20,
                                mono_f,
                                None,
                            );
                            if row.suggested.is_some() {
                                add_ctrl(
                                    hwnd,
                                    g,
                                    "BUTTON",
                                    "+ 允许",
                                    0,
                                    w - 74,
                                    y,
                                    60,
                                    22,
                                    ui_f,
                                    Some(UiAction::PromoteRecent(i)),
                                );
                            } else {
                                add_ctrl(
                                    hwnd,
                                    g,
                                    "STATIC",
                                    "单次脚本",
                                    0,
                                    w - 74,
                                    y + 2,
                                    60,
                                    20,
                                    ui_f,
                                    None,
                                );
                            }
                        }
                    }

                    let (r_start, r_slice_ref, r_pages) = g.ctrl.rules_slice();
                    let r_slice = r_slice_ref.to_vec();
                    let sec2 = if r_pages > 1 {
                        format!(
                            "已生效命令白名单 ({}) · {}/{}:",
                            g.ctrl.snapshot.rules.len(),
                            g.ctrl.rules_page + 1,
                            r_pages
                        )
                    } else {
                        format!("已生效命令白名单 ({}):", g.ctrl.snapshot.rules.len())
                    };
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        &sec2,
                        0,
                        14,
                        152 + y_off,
                        w - 90,
                        18,
                        ui_f,
                        None,
                    );
                    if r_pages > 1 {
                        add_ctrl(
                            hwnd,
                            g,
                            "BUTTON",
                            "<",
                            0,
                            w - 68,
                            150 + y_off,
                            24,
                            20,
                            ui_f,
                            Some(UiAction::RulesPrev),
                        );
                        add_ctrl(
                            hwnd,
                            g,
                            "BUTTON",
                            ">",
                            0,
                            w - 40,
                            150 + y_off,
                            24,
                            20,
                            ui_f,
                            Some(UiAction::RulesNext),
                        );
                    }
                    if r_slice.is_empty() {
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            "  暂无白名单规则 (再次允许同一命令时可一键加入)",
                            0,
                            14,
                            178 + y_off,
                            w - 28,
                            18,
                            ui_f,
                            None,
                        );
                    } else {
                        for (idx, item) in r_slice.iter().enumerate() {
                            let y = 176 + y_off + (idx as i32) * 24;
                            add_ctrl(
                                hwnd,
                                g,
                                "STATIC",
                                &truncate_end(&item.display, 34),
                                0,
                                16,
                                y + 2,
                                w - 64,
                                18,
                                mono_f,
                                None,
                            );
                            add_ctrl(
                                hwnd,
                                g,
                                "BUTTON",
                                "×",
                                0,
                                w - 42,
                                y,
                                28,
                                20,
                                ui_f,
                                Some(UiAction::RemoveRule(r_start + idx)),
                            );
                        }
                    }

                    let (w_start, w_slice_ref, w_pages) = g.ctrl.roots_slice();
                    let w_slice = w_slice_ref.to_vec();
                    let sec3 = if w_pages > 1 {
                        format!(
                            "授权工作区目录 ({}) · {}/{}:",
                            g.ctrl.snapshot.roots.len(),
                            g.ctrl.roots_page + 1,
                            w_pages
                        )
                    } else {
                        format!("授权工作区目录 ({}):", g.ctrl.snapshot.roots.len())
                    };
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        &sec3,
                        0,
                        14,
                        282 + y_off,
                        w - 134,
                        18,
                        ui_f,
                        None,
                    );
                    add_ctrl(
                        hwnd,
                        g,
                        "BUTTON",
                        "+ 目录",
                        0,
                        w - 70,
                        280 + y_off,
                        56,
                        22,
                        ui_f,
                        Some(UiAction::AddRootDialog),
                    );
                    if w_pages > 1 {
                        add_ctrl(
                            hwnd,
                            g,
                            "BUTTON",
                            "<",
                            0,
                            w - 126,
                            280 + y_off,
                            24,
                            22,
                            ui_f,
                            Some(UiAction::RootsPrev),
                        );
                        add_ctrl(
                            hwnd,
                            g,
                            "BUTTON",
                            ">",
                            0,
                            w - 98,
                            280 + y_off,
                            24,
                            22,
                            ui_f,
                            Some(UiAction::RootsNext),
                        );
                    }
                    if w_slice.is_empty() {
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            "  暂无授权目录 (点右上 + 目录添加)",
                            0,
                            14,
                            310 + y_off,
                            w - 28,
                            18,
                            ui_f,
                            None,
                        );
                    } else {
                        for (idx, item) in w_slice.iter().enumerate() {
                            let y = 308 + y_off + (idx as i32) * 24;
                            add_ctrl(
                                hwnd,
                                g,
                                "STATIC",
                                &truncate_end(&item.short_display, 34),
                                0,
                                16,
                                y + 2,
                                w - 64,
                                18,
                                mono_f,
                                None,
                            );
                            add_ctrl(
                                hwnd,
                                g,
                                "BUTTON",
                                "×",
                                0,
                                w - 42,
                                y,
                                28,
                                20,
                                ui_f,
                                Some(UiAction::RemoveRoot(w_start + idx)),
                            );
                        }
                    }
                }
            }

            InvalidateRect(hwnd, null(), 1);
        }
    }

    unsafe extern "system" fn companion_wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        const WM_PAINT: u32 = 0x000F;
        const WM_COMMAND: u32 = 0x0111;
        const WM_TIMER: u32 = 0x0113;
        const WM_LBUTTONDOWN: u32 = 0x0201;
        const WM_MOUSEMOVE: u32 = 0x0200;
        const WM_LBUTTONUP: u32 = 0x0202;
        const WM_DESTROY: u32 = 0x0002;
        const SW_HIDE: i32 = 0;
        const SW_SHOWNOACTIVATE: i32 = 4;
        const SWP_NOACTIVATE: u32 = 0x0010;
        const SWP_NOSIZE: u32 = 0x0001;

        unsafe {
            match msg {
                WM_PAINT => {
                    let mut ps: PaintStruct = std::mem::zeroed();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if !hdc.is_null()
                        && let Some(lock) = WIN_STATE.get()
                        && let Ok(g) = lock.lock()
                    {
                        if g.ctrl.mode == PanelMode::Collapsed
                            && g.ctrl.snapshot.available_update.is_some()
                        {
                            let (w, _) = mode_dims(g.ctrl.mode, true);
                            let dot_brush = CreateSolidBrush(0x002E_56FF);
                            let dot_pen = CreatePen(0, 1, 0x002E_56FF);
                            let old_b = SelectObject(hdc, dot_brush);
                            let old_p = SelectObject(hdc, dot_pen);
                            let _ = Ellipse(hdc, w - 18, 11, w - 8, 21);
                            SelectObject(hdc, old_b);
                            SelectObject(hdc, old_p);
                            DeleteObject(dot_brush);
                            DeleteObject(dot_pen);
                        } else if g.ctrl.mode == PanelMode::Expanded {
                            let (w, _) =
                                mode_dims(g.ctrl.mode, g.ctrl.snapshot.available_update.is_some());
                            let is_on = g.ctrl.snapshot.auto_update_enabled;
                            let tx = w - 110;
                            let ty = 11;
                            let (t_fill, t_border) = if is_on {
                                (0x0059_C734, 0x0059_C734)
                            } else {
                                (0x00DA_D2CE, 0x00C4_BAC0)
                            };
                            let t_brush = CreateSolidBrush(t_fill);
                            let t_pen = CreatePen(0, 1, t_border);
                            let old_b = SelectObject(hdc, t_brush);
                            let old_p = SelectObject(hdc, t_pen);
                            let _ = RoundRect(hdc, tx, ty, tx + 34, ty + 18, 18, 18);

                            let k_brush = CreateSolidBrush(0x00FF_FFFF);
                            let k_pen = CreatePen(0, 1, 0x00D0_D0D0);
                            SelectObject(hdc, k_brush);
                            SelectObject(hdc, k_pen);
                            let kx = if is_on { tx + 18 } else { tx + 2 };
                            let _ = Ellipse(hdc, kx, ty + 2, kx + 14, ty + 16);

                            SelectObject(hdc, old_b);
                            SelectObject(hdc, old_p);
                            DeleteObject(t_brush);
                            DeleteObject(t_pen);
                            DeleteObject(k_brush);
                            DeleteObject(k_pen);
                        }
                    }
                    EndPaint(hwnd, &ps);
                    0
                }
                WM_LBUTTONDOWN => {
                    let mut pt = Point::default();
                    let mut wr = Rect::default();
                    GetCursorPos(&mut pt);
                    GetWindowRect(hwnd, &mut wr);
                    if let Some(lock) = WIN_STATE.get()
                        && let Ok(mut g) = lock.lock()
                    {
                        if g.ctrl.mode == PanelMode::Expanded {
                            let (w, _) =
                                mode_dims(g.ctrl.mode, g.ctrl.snapshot.available_update.is_some());
                            let lx = pt.x - wr.left;
                            let ly = pt.y - wr.top;
                            if lx >= w - 170 && lx <= w - 74 && ly >= 6 && ly <= 34 {
                                if g.ctrl.handle_action(UiAction::ToggleAutoUpdate, None) {
                                    rebuild_win32_ui(hwnd, &mut g);
                                }
                                return 0;
                            }
                        }
                        g.dragging = true;
                        g.did_drag = false;
                        g.drag_start_pt = pt;
                        g.drag_start_win = Point {
                            x: wr.left,
                            y: wr.top,
                        };
                    }
                    SetCapture(hwnd);
                    0
                }
                WM_MOUSEMOVE => {
                    if let Some(lock) = WIN_STATE.get()
                        && let Ok(mut g) = lock.lock()
                        && g.dragging
                    {
                        let mut pt = Point::default();
                        GetCursorPos(&mut pt);
                        let dx = pt.x - g.drag_start_pt.x;
                        let dy = pt.y - g.drag_start_pt.y;
                        if dx.abs() + dy.abs() > 4 {
                            g.did_drag = true;
                        }
                        if g.did_drag {
                            let (w, h) =
                                mode_dims(g.ctrl.mode, g.ctrl.snapshot.available_update.is_some());
                            let mut nx = g.drag_start_win.x + dx;
                            let mut ny = g.drag_start_win.y + dy;
                            if let Some(gem) = g.last_gem_rect {
                                let min_x = gem.left + 12;
                                let max_x = (gem.right - w - 12).max(min_x);
                                let min_y = gem.top + 12;
                                let max_y = (gem.bottom - h - 12).max(min_y);
                                nx = nx.clamp(min_x, max_x);
                                ny = ny.clamp(min_y, max_y);
                                g.right_inset = (gem.right - (nx + w)).max(8);
                                g.bottom_offset = (gem.bottom - (ny + h)).max(8);
                            }
                            SetWindowPos(
                                hwnd,
                                -1isize as Hwnd,
                                nx,
                                ny,
                                0,
                                0,
                                SWP_NOACTIVATE | SWP_NOSIZE,
                            );
                        }
                    }
                    0
                }
                WM_LBUTTONUP => {
                    ReleaseCapture();
                    let mut wr = Rect::default();
                    GetWindowRect(hwnd, &mut wr);
                    if let Some(lock) = WIN_STATE.get()
                        && let Ok(mut g) = lock.lock()
                        && g.dragging
                    {
                        let was_drag = g.did_drag;
                        let click_expand = g.drag_click_expand;
                        g.dragging = false;
                        g.did_drag = false;
                        if was_drag {
                            save_anchor_offsets(
                                g.right_inset as i64,
                                g.bottom_offset as i64,
                                Some((wr.left as i64, wr.top as i64)),
                            );
                        } else if click_expand && g.ctrl.handle_action(UiAction::Expand, None) {
                            rebuild_win32_ui(hwnd, &mut g);
                        }
                    }
                    0
                }
                WM_COMMAND => {
                    let cmd_id = wparam & 0xFFFF;
                    let Some(lock) = WIN_STATE.get() else {
                        return 0;
                    };
                    let act = {
                        let Ok(g) = lock.lock() else {
                            return 0;
                        };
                        g.cmd_map
                            .iter()
                            .find(|(id, _)| *id == cmd_id)
                            .map(|(_, a)| *a)
                    };
                    if let Some(action) = act {
                        let picked = if action == UiAction::AddRootDialog {
                            pick_directory_win32(hwnd)
                        } else {
                            None
                        };
                        if let Ok(mut g) = lock.lock()
                            && g.ctrl.handle_action(action, picked)
                        {
                            rebuild_win32_ui(hwnd, &mut g);
                        }
                    }
                    0
                }
                WM_TIMER if wparam == TIMER_ID_POLL => {
                    if companion_stop_path().exists() || load_saved_ui_state().hidden {
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    if let Some(lock) = WIN_STATE.get()
                        && let Ok(mut g) = lock.lock()
                        && !g.dragging
                    {
                        g.tick_counter += 1;
                        if g.tick_counter >= 180 {
                            g.tick_counter = 0;
                            crate::update::maybe_spawn_background_update_check();
                        }

                        let saved = load_saved_ui_state();
                        g.right_inset = saved.right_inset as i32;
                        g.bottom_offset = saved.bottom_offset as i32;

                        let need_rebuild = g.ctrl.poll_external_changes();
                        let (found_h, found_r, above) = scan_gemini_win(g.locked_gem_hwnd);
                        match found_r {
                            Some(gem_r) => {
                                g.locked_gem_hwnd = found_h;
                                g.last_gem_rect = Some(gem_r);
                                if need_rebuild {
                                    rebuild_win32_ui(hwnd, &mut g);
                                }
                                let expected = compute_win_rect(
                                    g.ctrl.mode,
                                    g.ctrl.snapshot.available_update.is_some(),
                                    g.right_inset,
                                    g.bottom_offset,
                                    Some(gem_r),
                                );
                                let mut cur = Rect::default();
                                GetWindowRect(hwnd, &mut cur);
                                if (cur.left - expected.left).abs() > 1
                                    || (cur.top - expected.top).abs() > 1
                                {
                                    SetWindowPos(
                                        hwnd,
                                        -1isize as Hwnd,
                                        expected.left,
                                        expected.top,
                                        0,
                                        0,
                                        SWP_NOACTIVATE | SWP_NOSIZE,
                                    );
                                }
                                if is_occluded_win(expected, gem_r, &above) {
                                    if !g.hidden_by_tracker {
                                        ShowWindow(hwnd, SW_HIDE);
                                        g.hidden_by_tracker = true;
                                    }
                                } else if g.hidden_by_tracker {
                                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                                    g.hidden_by_tracker = false;
                                }
                            }
                            None => {
                                if need_rebuild {
                                    rebuild_win32_ui(hwnd, &mut g);
                                }
                                if !g.hidden_by_tracker {
                                    ShowWindow(hwnd, SW_HIDE);
                                    g.hidden_by_tracker = true;
                                }
                            }
                        }
                    }
                    0
                }
                WM_DESTROY => {
                    KillTimer(hwnd, TIMER_ID_POLL);
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub fn run_win32_companion(policy: PolicyConfig) -> Result<(), String> {
        unsafe {
            let mutex = CreateMutexW(
                null_mut(),
                1,
                wide("Local\\GeminiUnboxCompanionMutexV1").as_ptr(),
            );
            if mutex.is_null() {
                return Err("failed to create Win32 single-instance mutex".to_string());
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(mutex);
                return Ok(());
            }

            let hinst = GetModuleHandleW(null());
            let bg_brush = CreateSolidBrush(0x00F9_F7F5);
            let cls_name = wide("GeminiUnboxCompanionWndV4");
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: companion_wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: null_mut(),
                h_cursor: LoadCursorW(null_mut(), 32512usize as *const u16),
                hbr_background: bg_brush,
                lpsz_menu_name: null(),
                lpsz_class_name: cls_name.as_ptr(),
                h_icon_sm: null_mut(),
            };
            let _ = RegisterClassExW(&wc);

            let ui_font = CreateFontW(
                -14,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            let mono_font = CreateFontW(
                -14,
                0,
                0,
                0,
                500,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Consolas").as_ptr(),
            );

            let saved = load_saved_ui_state();
            let ctrl = CompanionController::new(policy);
            let (found_h, found_r, above) = scan_gemini_win(0);
            let init_r = compute_win_rect(
                ctrl.mode,
                ctrl.snapshot.available_update.is_some(),
                saved.right_inset as i32,
                saved.bottom_offset as i32,
                found_r,
            );
            let initially_vis = match found_r {
                Some(gr) => !is_occluded_win(init_r, gr, &above),
                None => false,
            };

            const WS_POPUP: u32 = 0x8000_0000;
            const WS_BORDER: u32 = 0x0080_0000;
            const WS_EX_TOPMOST: u32 = 0x0000_0008;
            const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
            const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
            const SW_SHOWNOACTIVATE: i32 = 4;

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls_name.as_ptr(),
                wide("gemini-unbox").as_ptr(),
                WS_POPUP | WS_BORDER,
                init_r.left,
                init_r.top,
                init_r.right - init_r.left,
                init_r.bottom - init_r.top,
                null_mut(),
                null_mut(),
                hinst,
                null_mut(),
            );
            if hwnd.is_null() {
                CloseHandle(mutex);
                return Err("failed creating Win32 companion window".to_string());
            }

            let global = WinCompanionGlobal {
                ctrl,
                hinst: hinst as usize,
                ui_font: ui_font as usize,
                mono_font: mono_font as usize,
                right_inset: saved.right_inset as i32,
                bottom_offset: saved.bottom_offset as i32,
                locked_gem_hwnd: found_h,
                last_gem_rect: found_r,
                hidden_by_tracker: !initially_vis,
                dragging: false,
                did_drag: false,
                drag_start_pt: Point::default(),
                drag_start_win: Point::default(),
                drag_click_expand: true,
                tick_counter: 0,
                children: Vec::new(),
                cmd_map: Vec::new(),
            };
            let _ = WIN_STATE.set(Mutex::new(global));
            if let Some(lock) = WIN_STATE.get()
                && let Ok(mut g) = lock.lock()
            {
                rebuild_win32_ui(hwnd, &mut g);
            }

            SetTimer(hwnd, TIMER_ID_POLL, 350, null());
            if initially_vis {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }

            let mut msg = std::mem::zeroed::<Msg>();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !ui_font.is_null() {
                DeleteObject(ui_font);
            }
            if !mono_font.is_null() {
                DeleteObject(mono_font);
            }
            if !bg_brush.is_null() {
                DeleteObject(bg_brush);
            }
            CloseHandle(mutex);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::record_manual_execution;
    use crate::policy::clean_canonical_path;
    use std::env;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn companion_controller_stays_quietly_collapsed_and_promotes_or_revokes_cleanly() {
        let base = env::temp_dir().join(format!("gemini_unbox_comp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo = clean_canonical_path(fs::canonicalize(&repo).unwrap());
        let policy = PolicyConfig {
            allowed_roots: Vec::new(),
            allowlist_path: base.join("allowlist.json"),
        };

        let mut ctrl = CompanionController::new(policy.clone());
        assert_eq!(ctrl.mode, PanelMode::Collapsed);

        // Manual runs update recent counts while keeping the capsule quietly Collapsed
        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy"]), &repo);
        let _ = record_manual_execution(&policy, &s(&["cargo", "clippy", "--all-targets"]), &repo);

        assert!(ctrl.poll_external_changes());
        assert_eq!(ctrl.mode, PanelMode::Collapsed);
        assert_eq!(ctrl.snapshot.recent.len(), 1);
        assert_eq!(ctrl.snapshot.recent[0].count, 2);

        // Expanding shows recent command and allows 1-click [+ 允许] promotion
        assert!(ctrl.handle_action(UiAction::Expand, None));
        assert_eq!(ctrl.mode, PanelMode::Expanded);
        assert!(ctrl.handle_action(UiAction::PromoteRecent(0), None));
        assert!(ctrl.snapshot.recent.is_empty());
        assert_eq!(ctrl.snapshot.rules.len(), 1);
        assert_eq!(ctrl.snapshot.roots.len(), 1);

        // Active rule can be revoked via [×] and panel collapsed via [收起 −]
        assert!(ctrl.handle_action(UiAction::RemoveRule(0), None));
        assert_eq!(ctrl.snapshot.rules.len(), 0);
        assert!(ctrl.handle_action(UiAction::Collapse, None));
        assert_eq!(ctrl.mode, PanelMode::Collapsed);

        // Auto-update is OFF by default; external update.json changes light up available_update
        assert!(!ctrl.snapshot.auto_update_enabled);
        assert!(ctrl.snapshot.available_update.is_none());
        let up_path = crate::update::update_state_path_for_policy(&policy);
        let up_st = crate::update::UpdateState {
            latest_version: Some("99.0.0".to_string()),
            ..Default::default()
        };
        crate::update::save_update_state_to(&up_path, &up_st).unwrap();
        assert!(ctrl.poll_external_changes());
        assert_eq!(ctrl.snapshot.available_update.as_deref(), Some("99.0.0"));

        // Toggling auto-update in capsule persists to update.json
        assert!(ctrl.handle_action(UiAction::ToggleAutoUpdate, None));
        assert!(ctrl.snapshot.auto_update_enabled);
        assert!(ctrl.handle_action(UiAction::ToggleAutoUpdate, None));
        assert!(!ctrl.snapshot.auto_update_enabled);

        let _ = fs::remove_dir_all(&base);
    }
}
