//! Minimalist two-row approval bar (`Allow Once` primary / `Always Allow` / `Cancel`)
//! anchored to Gemini Desktop App's window on macOS Apple Silicon (`AppKit` + `CoreGraphics`)
//! and Windows (`Win32`), with zero external crate dependencies.

use crate::json::{self, JsonValue};
use crate::policy::{default_config_dir, user_home_dir};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserChoice {
    AlwaysAllow,
    AllowOnce,
    Cancel,
}

impl UserChoice {
    pub fn as_str(&self) -> &'static str {
        match self {
            UserChoice::AlwaysAllow => "always",
            UserChoice::AllowOnce => "once",
            UserChoice::Cancel => "cancel",
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn from_str(s: &str) -> Self {
        match s {
            "always" => UserChoice::AlwaysAllow,
            "once" => UserChoice::AllowOnce,
            _ => UserChoice::Cancel,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    pub argv: Vec<String>,
    pub cwd: String,
    pub cwd_authorized: bool,
    pub external_path_arg: Option<String>,
    pub scope_labels: Vec<String>,
}

impl ApprovalRequest {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn to_json(&self) -> JsonValue {
        let mut fields = vec![
            (
                "argv",
                JsonValue::Array(self.argv.iter().map(JsonValue::str).collect()),
            ),
            ("cwd", JsonValue::str(&self.cwd)),
            ("cwd_authorized", JsonValue::Bool(self.cwd_authorized)),
            (
                "scope_labels",
                JsonValue::Array(self.scope_labels.iter().map(JsonValue::str).collect()),
            ),
        ];
        if let Some(ext) = &self.external_path_arg {
            fields.push(("external_path_arg", JsonValue::str(ext)));
        }
        JsonValue::obj(fields)
    }

    pub fn from_json(val: &JsonValue) -> Option<Self> {
        let argv = val
            .get("argv")?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect::<Vec<_>>();
        if argv.is_empty() {
            return None;
        }
        let cwd = val.get("cwd")?.as_str()?.to_string();
        let cwd_authorized = matches!(val.get("cwd_authorized"), Some(JsonValue::Bool(true)));
        let external_path_arg = val
            .get("external_path_arg")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let scope_labels = val
            .get("scope_labels")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        Some(Self {
            argv,
            cwd,
            cwd_authorized,
            external_path_arg,
            scope_labels,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ApprovalOutcome {
    pub choice: UserChoice,
    pub scope_index: usize,
}

impl ApprovalOutcome {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::obj(vec![
            ("choice", JsonValue::str(self.choice.as_str())),
            ("scope_index", JsonValue::Int(self.scope_index as i64)),
        ])
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn from_json(val: &JsonValue) -> Option<Self> {
        let choice = UserChoice::from_str(val.get("choice")?.as_str()?);
        let scope_index = val
            .get("scope_index")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as usize;
        Some(Self {
            choice,
            scope_index,
        })
    }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct SavedUiPosition {
    pub window_x: i64,
    pub window_y: i64,
    pub rel_dx: Option<i64>,
    pub rel_dy: Option<i64>,
}

pub fn ui_state_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("ui.json")
}

pub fn load_saved_ui_state() -> Option<SavedUiPosition> {
    let content = fs::read_to_string(ui_state_path()).ok()?;
    let parsed = json::parse(&content).ok()?;
    let window_x = parsed.get("window_x")?.as_i64()?;
    let window_y = parsed.get("window_y")?.as_i64()?;
    let rel_dx = parsed.get("rel_dx").and_then(|v| v.as_i64());
    let rel_dy = parsed.get("rel_dy").and_then(|v| v.as_i64());
    Some(SavedUiPosition {
        window_x,
        window_y,
        rel_dx,
        rel_dy,
    })
}

pub fn load_saved_position() -> Option<(i64, i64)> {
    load_saved_ui_state().map(|s| (s.window_x, s.window_y))
}

pub fn save_window_position_with_rel(x: i64, y: i64, rel: Option<(i64, i64)>) {
    let path = ui_state_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut fields = vec![
        ("window_x", JsonValue::Int(x)),
        ("window_y", JsonValue::Int(y)),
    ];
    if let Some((dx, dy)) = rel {
        fields.push(("rel_dx", JsonValue::Int(dx)));
        fields.push(("rel_dy", JsonValue::Int(dy)));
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

pub fn reset_saved_position() -> Result<bool, String> {
    let path = ui_state_path();
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|e| format!("failed to remove '{}': {}", path.display(), e))?;
        Ok(true)
    } else {
        Ok(false)
    }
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

pub fn format_argv_display(argv: &[String]) -> String {
    let joined = argv
        .iter()
        .map(|tok| {
            if tok.is_empty() {
                "\"\"".to_string()
            } else if tok
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '$' | '\\'))
            {
                format!("{:?}", tok)
            } else {
                tok.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let count = joined.chars().count();
    if count > 512 {
        let head: String = joined.chars().take(500).collect();
        format!("{}… ({} chars)", head, count)
    } else {
        joined
    }
}

/// Prompt the user via the native bottom-docked draggable 3-button panel.
pub fn prompt_approval(req: &ApprovalRequest) -> Result<ApprovalOutcome, String> {
    #[cfg(target_os = "macos")]
    {
        if let Some(res) = crate::runner::try_prompt_via_daemon(req) {
            return res;
        }
        spawn_local_dialog_helper(req)
    }

    #[cfg(windows)]
    {
        win32_ui::prompt_win32(req)
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = req;
        Err("native GUI approval panel is only supported on macOS and Windows".to_string())
    }
}

#[cfg(target_os = "macos")]
pub fn spawn_local_dialog_helper(req: &ApprovalRequest) -> Result<ApprovalOutcome, String> {
    use std::process::{Command, Stdio};

    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to locate gemini-unbox binary: {}", e))?;
    let mut child = Command::new(exe)
        .arg("--prompt-dialog")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn approval panel helper: {}", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = writeln!(stdin, "{}", req.to_json().to_json_string());
        let _ = stdin.flush();
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for approval panel: {}", e))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("approval panel exited with error: {}", err.trim()));
    }

    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let parsed = json::parse(stdout_str.trim())
        .map_err(|e| format!("invalid response from approval panel: {}", e))?;
    ApprovalOutcome::from_json(&parsed)
        .ok_or_else(|| "malformed outcome payload from approval panel".to_string())
}

/// Entry point for hidden `gemini-unbox --prompt-dialog` helper on macOS (runs on main thread).
pub fn run_dialog_subprocess() -> Result<(), String> {
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("failed reading dialog request from stdin: {}", e))?;
    let parsed =
        json::parse(line.trim()).map_err(|e| format!("invalid dialog JSON on stdin: {}", e))?;
    let req = ApprovalRequest::from_json(&parsed)
        .ok_or_else(|| "missing required fields in dialog request JSON".to_string())?;

    #[cfg(target_os = "macos")]
    {
        let outcome = macos_ui::show_macos_panel(&req)?;
        println!("{}", outcome.to_json().to_json_string());
        io::stdout().flush().ok();
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        let outcome = prompt_approval(&req)?;
        println!("{}", outcome.to_json().to_json_string());
        io::stdout().flush().ok();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos_ui {
    use super::{
        ApprovalOutcome, ApprovalRequest, UserChoice, format_argv_display, load_saved_ui_state,
        save_window_position_with_rel, shorten_home_path,
    };
    use std::ffi::{CStr, CString, c_char, c_short, c_void};
    use std::mem::transmute;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    type ObjcBool = bool;

    const YES: ObjcBool = true;
    const NO: ObjcBool = false;

    // 64-bit Apple Silicon AppKit NSTextAlignment values:
    const ALIGN_LEFT: usize = 0;
    const ALIGN_CENTER: usize = 1;
    const ALIGN_RIGHT: usize = 2;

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

    #[derive(Copy, Clone, Debug)]
    struct FollowTracker {
        locked_win_num: isize,
        rel_dx: f64,
        rel_dy: f64,
        has_anchor: bool,
        was_mouse_down: bool,
        idle_ticks_since_up: u8,
        ever_saw_gemini: bool,
        hidden_by_tracker: bool,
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

    #[link(name = "objc")]
    unsafe extern "C" {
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

    static DECISION: AtomicI32 = AtomicI32::new(0);
    static ACTIVE_PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
    static PRESSED_PILL_PTR: AtomicUsize = AtomicUsize::new(0);
    static TRACKER_STATE: Mutex<FollowTracker> = Mutex::new(FollowTracker {
        locked_win_num: 0,
        rel_dx: -278.0,
        rel_dy: 118.0,
        has_anchor: false,
        was_mouse_down: false,
        idle_ticks_since_up: 0,
        ever_saw_gemini: false,
        hidden_by_tracker: false,
    });
    static CLASSES_INIT: OnceLock<(usize, usize, usize, usize)> = OnceLock::new();

    const PANEL_W: f64 = 556.0;
    const PANEL_H_COMPACT: f64 = 108.0;
    const PANEL_H_MEDIUM: f64 = 120.0;
    const PANEL_H_WRAPPED: f64 = 136.0;
    // Default vertical offset above Gemini Desktop App's bottom window edge (~118pt clears input box)
    const GEMINI_BOTTOM_OFFSET_Y: f64 = 118.0;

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

    unsafe fn send_void_rect(obj: Id, s: Sel, r: NSRect) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSRect) = transmute(objc_msgSend as *const ());
            f(obj, s, r);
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
                4, // NSUTF8StringEncoding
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
                return false;
            }
            nsstring_to_rust(send_id(appearance, sel("name"))).is_some_and(|n| n.contains("Dark"))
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

    unsafe fn is_window_fullscreen_on_its_screen(gem_frame: NSRect) -> bool {
        unsafe {
            let screens = send_id(cls("NSScreen"), sel("screens"));
            if screens.is_null() {
                return false;
            }
            let cx = gem_frame.origin.x + gem_frame.size.width / 2.0;
            let cy = gem_frame.origin.y + gem_frame.size.height / 2.0;
            let count = send_usize(screens, sel("count"));
            for idx in 0..count {
                let scr = send_id_usize(screens, sel("objectAtIndex:"), idx);
                if scr.is_null() {
                    continue;
                }
                let full = send_rect(scr, sel("frame"));
                if cx >= full.origin.x
                    && cx <= full.origin.x + full.size.width
                    && cy >= full.origin.y
                    && cy <= full.origin.y + full.size.height
                {
                    return (gem_frame.size.width - full.size.width).abs() < 8.0
                        && (gem_frame.size.height - full.size.height).abs() < 8.0;
                }
            }
            false
        }
    }

    /// Scan front-to-back on-screen windows (`CGWindowListCopyWindowInfo`, zero TCC permissions).
    /// Locks onto Gemini's exact `kCGWindowNumber` once discovered so activating windows on
    /// another display can NEVER switch the anchor onto a different monitor.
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

            // kCGWindowListOptionOnScreenOnly (1) | kCGWindowListExcludeDesktopElements (16) = 17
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
                // Only normal app windows (layer == 0); ignore screenshot HUDs / menu bar / notifications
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
                    // Skip small child popovers belonging to Gemini itself
                    continue;
                }

                above_rects.push(ak_rect);
            }

            CFRelease(info_arr as *const c_void);
            (found, above_rects)
        }
    }

    /// Check whether Gemini Desktop App has any window in the session (including minimized or other Spaces).
    unsafe fn has_any_gemini_window_anywhere() -> bool {
        unsafe {
            // kCGWindowListExcludeDesktopElements = 16 (includes off-screen / minimized / other Spaces)
            let info_arr = CGWindowListCopyWindowInfo(16, 0);
            if info_arr.is_null() {
                return false;
            }
            let key_owner = nsstring("kCGWindowOwnerName");
            let count = send_usize(info_arr, sel("count"));
            let mut exists = false;
            for i in 0..count {
                let dict = send_id_usize(info_arr, sel("objectAtIndex:"), i);
                if dict.is_null() {
                    continue;
                }
                if let Some(owner) =
                    nsstring_to_rust(send_id_id(dict, sel("objectForKey:"), key_owner))
                {
                    let lower = owner.to_ascii_lowercase();
                    if lower.contains("gemini") && !lower.contains("unbox") {
                        exists = true;
                        break;
                    }
                }
            }
            CFRelease(info_arr as *const c_void);
            exists
        }
    }

    unsafe fn stop_app_with_decision(code: i32) {
        DECISION.store(code, Ordering::SeqCst);
        unsafe {
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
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
        }
    }

    unsafe fn set_pill_pressed_visual(pill: Id, pressed: bool) {
        unsafe {
            let layer = send_id(pill, sel("layer"));
            if !layer.is_null() {
                let f: unsafe extern "C" fn(Id, Sel, f32) = transmute(objc_msgSend as *const ());
                f(layer, sel("setOpacity:"), if pressed { 0.72 } else { 1.0 });
            }
        }
    }

    unsafe fn is_event_inside_pill(pill: Id, ev: Id) -> bool {
        if pill.is_null() || ev.is_null() {
            return false;
        }
        unsafe {
            let loc_fn: unsafe extern "C" fn(Id, Sel) -> NSPoint =
                transmute(objc_msgSend as *const ());
            let conv_fn: unsafe extern "C" fn(Id, Sel, NSPoint, Id) -> NSPoint =
                transmute(objc_msgSend as *const ());
            let win_pt = loc_fn(ev, sel("locationInWindow"));
            let local = conv_fn(pill, sel("convertPoint:fromView:"), win_pt, null_mut());
            let bounds = send_rect(pill, sel("bounds"));
            local.x >= -2.0
                && local.x <= bounds.size.width + 2.0
                && local.y >= -2.0
                && local.y <= bounds.size.height + 2.0
        }
    }

    /// Passive AppKit responder methods for NonActivatingPanel pills:
    /// `mouseDown:` ONLY records pressed state & dims opacity (NEVER closes the window);
    /// `mouseDragged:` updates pressed highlight if dragged out/in;
    /// `mouseUp:` triggers confirmation ONLY when the mouse button is physically released inside.
    unsafe extern "C" fn pill_mouse_down(this: Id, _cmd: Sel, _ev: Id) {
        PRESSED_PILL_PTR.store(this as usize, Ordering::SeqCst);
        unsafe { set_pill_pressed_visual(this, true) };
    }

    unsafe extern "C" fn pill_mouse_dragged(this: Id, _cmd: Sel, ev: Id) {
        if PRESSED_PILL_PTR.load(Ordering::SeqCst) == this as usize {
            unsafe {
                let inside = is_event_inside_pill(this, ev);
                set_pill_pressed_visual(this, inside);
            }
        }
    }

    unsafe fn handle_pill_mouse_up(this: Id, ev: Id, decision_code: i32) {
        let prev = PRESSED_PILL_PTR.swap(0, Ordering::SeqCst);
        unsafe {
            set_pill_pressed_visual(this, false);
            if prev == this as usize && is_event_inside_pill(this, ev) {
                stop_app_with_decision(decision_code);
            }
        }
    }

    unsafe extern "C" fn on_pill_mouse_up_always(this: Id, _cmd: Sel, ev: Id) {
        unsafe { handle_pill_mouse_up(this, ev, 1) };
    }

    unsafe extern "C" fn on_pill_mouse_up_once(this: Id, _cmd: Sel, ev: Id) {
        unsafe { handle_pill_mouse_up(this, ev, 2) };
    }

    unsafe extern "C" fn on_pill_mouse_up_cancel(this: Id, _cmd: Sel, ev: Id) {
        unsafe { handle_pill_mouse_up(this, ev, 0) };
    }

    unsafe extern "C" fn on_allow_once(_this: Id, _cmd: Sel, _sender: Id) {
        unsafe { stop_app_with_decision(2) };
    }

    unsafe extern "C" fn on_cancel(_this: Id, _cmd: Sel, _sender: Id) {
        unsafe { stop_app_with_decision(0) };
    }

    /// Periodic 80ms tracker: keeps the panel strictly pinned inside Gemini's own window on
    /// Gemini's own monitor (preventing any cross-monitor jump when activating another display),
    /// and hides (`orderOut:`) whenever another window covers Gemini on that monitor.
    unsafe extern "C" fn on_follow_tick(_this: Id, _cmd: Sel, _timer: Id) {
        let panel = ACTIVE_PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let tick_pool = send_id(send_id(cls("NSAutoreleasePool"), sel("alloc")), sel("init"));
            let mouse_down = send_usize(cls("NSEvent"), sel("pressedMouseButtons")) != 0;
            if let Ok(mut tr) = TRACKER_STATE.lock() {
                if mouse_down {
                    tr.was_mouse_down = true;
                    tr.idle_ticks_since_up = 0;
                } else {
                    tr.idle_ticks_since_up = tr.idle_ticks_since_up.saturating_add(1);
                    if tr.idle_ticks_since_up >= 4 {
                        let stale_pill = PRESSED_PILL_PTR.swap(0, Ordering::SeqCst) as Id;
                        if !stale_pill.is_null() {
                            set_pill_pressed_visual(stale_pill, false);
                        }
                    }
                    let (mut cur_gemini, mut above_rects) =
                        scan_onscreen_windows(tr.locked_win_num);
                    if cur_gemini.is_none() && tr.locked_win_num > 0 {
                        // Fallback in case Gemini opened a replacement window
                        let (re_gem, re_above) = scan_onscreen_windows(0);
                        if re_gem.is_some() {
                            cur_gemini = re_gem;
                            above_rects = re_above;
                        }
                    }

                    match cur_gemini {
                        Some(gem) => {
                            tr.ever_saw_gemini = true;
                            if gem.window_number > 0 {
                                tr.locked_win_num = gem.window_number;
                            }
                            let anchor_x = gem.frame.origin.x + gem.frame.size.width / 2.0;
                            let anchor_y = gem.frame.origin.y;
                            let mut panel_rect = send_rect(panel, sel("frame"));

                            if !tr.has_anchor {
                                let resolved =
                                    resolve_initial_frame(panel_rect.size.height, Some(gem));
                                tr.rel_dx = resolved.origin.x - anchor_x;
                                tr.rel_dy = resolved.origin.y - anchor_y;
                                tr.has_anchor = true;
                            } else if tr.was_mouse_down {
                                // Update user's custom drag offset ONLY if dragged within Gemini's window
                                if intersection_area(panel_rect, gem.frame) > 400.0 {
                                    let clamped_drag = clamp_to_gemini_window(
                                        panel_rect.origin.x,
                                        panel_rect.origin.y,
                                        panel_rect.size.height,
                                        gem.frame,
                                    );
                                    tr.rel_dx = clamped_drag.x - anchor_x;
                                    tr.rel_dy = clamped_drag.y - anchor_y;
                                }
                            }
                            tr.was_mouse_down = false;

                            // Always enforce position inside Gemini's window so OS Space switches
                            // on secondary monitors can NEVER pull the panel onto another screen!
                            let expected = clamp_to_gemini_window(
                                anchor_x + tr.rel_dx,
                                anchor_y + tr.rel_dy,
                                panel_rect.size.height,
                                gem.frame,
                            );
                            if (panel_rect.origin.x - expected.x).abs() > 1.0
                                || (panel_rect.origin.y - expected.y).abs() > 1.0
                            {
                                send_void_point(panel, sel("setFrameOrigin:"), expected);
                                panel_rect.origin = expected;
                            }

                            if is_occluded_by_front_windows(panel_rect, gem.frame, &above_rects) {
                                if !tr.hidden_by_tracker {
                                    send_void_id(panel, sel("orderOut:"), null_mut());
                                    tr.hidden_by_tracker = true;
                                }
                            } else if tr.hidden_by_tracker {
                                send_void_isize(panel, sel("setLevel:"), 3);
                                send_void(panel, sel("orderFrontRegardless"));
                                tr.hidden_by_tracker = false;
                            }
                        }
                        None => {
                            tr.was_mouse_down = false;
                            if tr.ever_saw_gemini && !tr.hidden_by_tracker {
                                send_void_id(panel, sel("orderOut:"), null_mut());
                                tr.hidden_by_tracker = true;
                            }
                        }
                    }
                }
            }
            send_void(tick_pool, sel("drain"));
        }
    }

    unsafe extern "C" fn pill_accepts_first_mouse(_this: Id, _cmd: Sel, _ev: Id) -> ObjcBool {
        YES
    }

    unsafe extern "C" fn pill_can_move_window(_this: Id, _cmd: Sel) -> ObjcBool {
        NO
    }

    unsafe extern "C" fn pill_hit_test(this: Id, _cmd: Sel, pt: NSPoint) -> Id {
        unsafe {
            let f = send_rect(this, sel("frame"));
            if pt.x >= f.origin.x
                && pt.x <= f.origin.x + f.size.width
                && pt.y >= f.origin.y
                && pt.y <= f.origin.y + f.size.height
            {
                this
            } else {
                null_mut()
            }
        }
    }

    unsafe extern "C" fn pill_reset_cursors(this: Id, _cmd: Sel) {
        unsafe {
            let bounds = send_rect(this, sel("bounds"));
            let hand = send_id(cls("NSCursor"), sel("pointingHandCursor"));
            if !hand.is_null() {
                let add_rect: unsafe extern "C" fn(Id, Sel, NSRect, Id) =
                    transmute(objc_msgSend as *const ());
                add_rect(this, sel("addCursorRect:cursor:"), bounds, hand);
            }
        }
    }

    unsafe fn register_pill_class(name: &str, mouse_up_fn: *const c_void) -> usize {
        unsafe {
            let cname = CString::new(name).unwrap();
            let new_cls = objc_allocateClassPair(cls("NSView"), cname.as_ptr(), 0);
            if new_cls.is_null() {
                return cls("NSView") as usize;
            }
            let sig_mouse = CString::new("v@:@").unwrap();
            let sig_first = CString::new("B@:@").unwrap();
            let sig_bool = CString::new("B@:").unwrap();
            let sig_hit = CString::new("@@:{CGPoint=dd}").unwrap();
            let sig_void = CString::new("v@:").unwrap();

            let _ = class_addMethod(
                new_cls,
                sel("mouseDown:"),
                pill_mouse_down as *const c_void,
                sig_mouse.as_ptr(),
            );
            let _ = class_addMethod(
                new_cls,
                sel("mouseDragged:"),
                pill_mouse_dragged as *const c_void,
                sig_mouse.as_ptr(),
            );
            let _ = class_addMethod(new_cls, sel("mouseUp:"), mouse_up_fn, sig_mouse.as_ptr());
            let _ = class_addMethod(
                new_cls,
                sel("acceptsFirstMouse:"),
                pill_accepts_first_mouse as *const c_void,
                sig_first.as_ptr(),
            );
            let _ = class_addMethod(
                new_cls,
                sel("mouseDownCanMoveWindow"),
                pill_can_move_window as *const c_void,
                sig_bool.as_ptr(),
            );
            let _ = class_addMethod(
                new_cls,
                sel("hitTest:"),
                pill_hit_test as *const c_void,
                sig_hit.as_ptr(),
            );
            let _ = class_addMethod(
                new_cls,
                sel("resetCursorRects"),
                pill_reset_cursors as *const c_void,
                sig_void.as_ptr(),
            );
            objc_registerClassPair(new_cls);
            new_cls as usize
        }
    }

    fn ensure_ui_classes() -> (Id, Id, Id, Id) {
        let &(t_cls, always_cls, once_cls, cancel_cls) = CLASSES_INIT.get_or_init(|| unsafe {
            let cname = CString::new("GeminiUnboxActionTargetV3").unwrap();
            let target_cls = objc_allocateClassPair(cls("NSObject"), cname.as_ptr(), 0);
            let t_ptr = if target_cls.is_null() {
                cls("NSObject") as usize
            } else {
                let sig = CString::new("v@:@").unwrap();
                let _ = class_addMethod(
                    target_cls,
                    sel("onCancel:"),
                    on_cancel as *const c_void,
                    sig.as_ptr(),
                );
                let _ = class_addMethod(
                    target_cls,
                    sel("onAllowOnce:"),
                    on_allow_once as *const c_void,
                    sig.as_ptr(),
                );
                let _ = class_addMethod(
                    target_cls,
                    sel("onFollowTick:"),
                    on_follow_tick as *const c_void,
                    sig.as_ptr(),
                );
                objc_registerClassPair(target_cls);
                target_cls as usize
            };

            let a_ptr = register_pill_class(
                "GeminiPillAlwaysV3",
                on_pill_mouse_up_always as *const c_void,
            );
            let o_ptr =
                register_pill_class("GeminiPillOnceV3", on_pill_mouse_up_once as *const c_void);
            let c_ptr = register_pill_class(
                "GeminiPillCancelV3",
                on_pill_mouse_up_cancel as *const c_void,
            );
            (t_ptr, a_ptr, o_ptr, c_ptr)
        });
        (
            t_cls as Id,
            always_cls as Id,
            once_cls as Id,
            cancel_cls as Id,
        )
    }

    /// Strictly confine `(target_x, target_y)` onto Gemini's own display AND inside
    /// Gemini's window bounds so dragging on another monitor earlier never causes
    /// future popups to land on the wrong display.
    unsafe fn clamp_to_gemini_window(
        target_x: f64,
        target_y: f64,
        panel_h: f64,
        gem_frame: NSRect,
    ) -> NSPoint {
        unsafe {
            let gem_cx = gem_frame.origin.x + gem_frame.size.width / 2.0;
            let gem_cy = gem_frame.origin.y + gem_frame.size.height / 2.0;

            let (min_wx, max_wx) = if gem_frame.size.width > PANEL_W + 24.0 {
                (
                    gem_frame.origin.x + 12.0,
                    gem_frame.origin.x + gem_frame.size.width - PANEL_W - 12.0,
                )
            } else {
                let centered = gem_cx - PANEL_W / 2.0;
                (centered, centered)
            };
            let (min_wy, max_wy) = if gem_frame.size.height > panel_h + 24.0 {
                (
                    gem_frame.origin.y + 12.0,
                    gem_frame.origin.y + gem_frame.size.height - panel_h - 12.0,
                )
            } else {
                (gem_frame.origin.y + 8.0, gem_frame.origin.y + 8.0)
            };

            let mut x = target_x.clamp(min_wx, max_wx);
            let mut y = target_y.clamp(min_wy, max_wy);

            let screens = send_id(cls("NSScreen"), sel("screens"));
            if !screens.is_null() {
                let count = send_usize(screens, sel("count"));
                for idx in 0..count {
                    let scr = send_id_usize(screens, sel("objectAtIndex:"), idx);
                    if scr.is_null() {
                        continue;
                    }
                    let full = send_rect(scr, sel("frame"));
                    if gem_cx >= full.origin.x
                        && gem_cx <= full.origin.x + full.size.width
                        && gem_cy >= full.origin.y
                        && gem_cy <= full.origin.y + full.size.height
                    {
                        let vis = send_rect(scr, sel("visibleFrame"));
                        if vis.size.width > PANEL_W + 16.0 {
                            x = x.clamp(
                                vis.origin.x + 8.0,
                                vis.origin.x + vis.size.width - PANEL_W - 8.0,
                            );
                        }
                        if vis.size.height > panel_h + 16.0 {
                            y = y.clamp(
                                vis.origin.y + 8.0,
                                vis.origin.y + vis.size.height - panel_h - 8.0,
                            );
                        }
                        break;
                    }
                }
            }

            NSPoint {
                x: x.round(),
                y: y.round(),
            }
        }
    }

    unsafe fn clamp_to_visible_screens(x: f64, y: f64, panel_h: f64) -> Option<NSPoint> {
        unsafe {
            let screen_cls = cls("NSScreen");
            let screens = send_id(screen_cls, sel("screens"));
            if screens.is_null() {
                return None;
            }
            let cx = x + PANEL_W / 2.0;
            let cy = y + panel_h / 2.0;
            let count = send_usize(screens, sel("count"));
            for idx in 0..count {
                let scr = send_id_usize(screens, sel("objectAtIndex:"), idx);
                if scr.is_null() {
                    continue;
                }
                let vis = send_rect(scr, sel("visibleFrame"));
                if cx >= vis.origin.x
                    && cx <= vis.origin.x + vis.size.width
                    && cy >= vis.origin.y
                    && cy <= vis.origin.y + vis.size.height
                {
                    return Some(NSPoint {
                        x: x.max(vis.origin.x + 8.0)
                            .min(vis.origin.x + vis.size.width - PANEL_W - 8.0)
                            .round(),
                        y: y.max(vis.origin.y + 8.0)
                            .min(vis.origin.y + vis.size.height - panel_h - 8.0)
                            .round(),
                    });
                }
            }
            None
        }
    }

    unsafe fn resolve_initial_frame(panel_h: f64, gemini_win: Option<HostWindowInfo>) -> NSRect {
        unsafe {
            let saved = load_saved_ui_state();

            if let Some(gem) = gemini_win {
                let anchor_x = gem.frame.origin.x + gem.frame.size.width / 2.0;
                let anchor_y = gem.frame.origin.y;
                let default_x = anchor_x - PANEL_W / 2.0;
                let default_y = anchor_y + GEMINI_BOTTOM_OFFSET_Y;
                let (raw_x, raw_y) = match saved.and_then(|s| s.rel_dx.zip(s.rel_dy)) {
                    Some((dx, dy)) => {
                        let cx = anchor_x + dx as f64;
                        let cy = anchor_y + dy as f64;
                        // If a saved offset points outside Gemini's window (e.g. dragged onto a second monitor),
                        // snap cleanly back to bottom-center above Gemini's input box on Gemini's monitor!
                        let out_of_bounds_x = cx < gem.frame.origin.x - 48.0
                            || cx + PANEL_W > gem.frame.origin.x + gem.frame.size.width + 48.0;
                        let out_of_bounds_y = cy < gem.frame.origin.y - 24.0
                            || cy + panel_h > gem.frame.origin.y + gem.frame.size.height + 24.0;
                        if out_of_bounds_x || out_of_bounds_y {
                            (default_x, default_y)
                        } else {
                            (cx, cy)
                        }
                    }
                    None => (default_x, default_y),
                };
                let pt = clamp_to_gemini_window(raw_x, raw_y, panel_h, gem.frame);
                return NSRect {
                    origin: pt,
                    size: NSSize {
                        width: PANEL_W,
                        height: panel_h,
                    },
                };
            }

            if let Some(s) = saved
                && let Some(pt) =
                    clamp_to_visible_screens(s.window_x as f64, s.window_y as f64, panel_h)
            {
                return NSRect {
                    origin: pt,
                    size: NSSize {
                        width: PANEL_W,
                        height: panel_h,
                    },
                };
            }

            let screen_cls = cls("NSScreen");
            let main_screen = send_id(screen_cls, sel("mainScreen"));
            let vis = if !main_screen.is_null() {
                send_rect(main_screen, sel("visibleFrame"))
            } else {
                NSRect {
                    origin: NSPoint { x: 0.0, y: 0.0 },
                    size: NSSize {
                        width: 1440.0,
                        height: 900.0,
                    },
                }
            };

            NSRect {
                origin: NSPoint {
                    x: (vis.origin.x + (vis.size.width - PANEL_W) / 2.0).round(),
                    y: (vis.origin.y + GEMINI_BOTTOM_OFFSET_Y).round(),
                },
                size: NSSize {
                    width: PANEL_W,
                    height: panel_h,
                },
            }
        }
    }

    unsafe fn make_label(
        frame: NSRect,
        text: &str,
        font: Id,
        color: Id,
        alignment: usize,
        wrap: bool,
    ) -> Id {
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
            if wrap {
                send_void_bool(tf, sel("setUsesSingleLineMode:"), NO);
                send_void_usize(tf, sel("setLineBreakMode:"), 1);
            } else {
                send_void_bool(tf, sel("setUsesSingleLineMode:"), YES);
                send_void_usize(tf, sel("setLineBreakMode:"), 5);
            }
            tf
        }
    }

    unsafe fn make_pill_button(
        pill_cls: Id,
        frame: NSRect,
        title: &str,
        bg_cg: Id,
        border_cg: Option<Id>,
        text_color: Id,
        font: Id,
    ) -> Id {
        unsafe {
            let pill = init_with_frame(send_id(pill_cls, sel("alloc")), frame);
            send_void_bool(pill, sel("setWantsLayer:"), YES);
            let layer = send_id(pill, sel("layer"));
            if !layer.is_null() {
                send_void_f64(layer, sel("setCornerRadius:"), 8.0);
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
                        y: ((frame.size.height - 17.0) / 2.0).floor(),
                    },
                    size: NSSize {
                        width: frame.size.width,
                        height: 17.0,
                    },
                },
                title,
                font,
                text_color,
                ALIGN_CENTER,
                false,
            );
            send_void_id(pill, sel("addSubview:"), lbl);
            pill
        }
    }

    pub fn show_macos_panel(req: &ApprovalRequest) -> Result<ApprovalOutcome, String> {
        DECISION.store(0, Ordering::SeqCst);
        ACTIVE_PANEL_PTR.store(0, Ordering::SeqCst);
        PRESSED_PILL_PTR.store(0, Ordering::SeqCst);

        unsafe {
            let pool = send_id(send_id(cls("NSAutoreleasePool"), sel("alloc")), sel("init"));
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
            send_void_isize(app, sel("setActivationPolicy:"), 1);

            let dark = is_dark_mode(app);
            let cmd_display = format_argv_display(&req.argv);
            let char_len = cmd_display.chars().count();
            // 3-tier height: compact single row (<=40), 1-line full width (41..=62), 2-line wrapped (>62)
            let (panel_h, code_h) = if char_len <= 40 {
                (PANEL_H_COMPACT, 42.0)
            } else if char_len <= 62 {
                (PANEL_H_MEDIUM, 54.0)
            } else {
                (PANEL_H_WRAPPED, 70.0)
            };

            let (initial_gemini, initial_above_rects) = scan_onscreen_windows(0);
            let frame = resolve_initial_frame(panel_h, initial_gemini);
            let is_gem_fullscreen =
                initial_gemini.is_some_and(|g| is_window_fullscreen_on_its_screen(g.frame));
            let show_immediately = if let Some(gem) = initial_gemini {
                let occluded = is_occluded_by_front_windows(frame, gem.frame, &initial_above_rects);
                let anchor_x = gem.frame.origin.x + gem.frame.size.width / 2.0;
                let anchor_y = gem.frame.origin.y;
                if let Ok(mut tr) = TRACKER_STATE.lock() {
                    tr.locked_win_num = gem.window_number;
                    tr.rel_dx = frame.origin.x - anchor_x;
                    tr.rel_dy = frame.origin.y - anchor_y;
                    tr.has_anchor = true;
                    tr.was_mouse_down = false;
                    tr.ever_saw_gemini = true;
                    tr.hidden_by_tracker = occluded;
                }
                !occluded
            } else {
                let gemini_exists_offscreen = has_any_gemini_window_anywhere();
                if let Ok(mut tr) = TRACKER_STATE.lock() {
                    tr.locked_win_num = 0;
                    tr.has_anchor = false;
                    tr.was_mouse_down = false;
                    tr.ever_saw_gemini = gemini_exists_offscreen;
                    tr.hidden_by_tracker = gemini_exists_offscreen;
                }
                !gemini_exists_offscreen
            };

            // Titled (1) | NonActivatingPanel (128) | FullSizeContentView (32768)
            let style_mask: usize = (1 << 0) | (1 << 7) | (1 << 15);
            let init_panel: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let panel = init_panel(
                send_id(cls("NSPanel"), sel("alloc")),
                sel("initWithContentRect:styleMask:backing:defer:"),
                frame,
                style_mask,
                2,
                NO,
            );
            if panel.is_null() {
                return Err("failed to create macOS NSPanel".to_string());
            }

            send_void_isize(panel, sel("setTitleVisibility:"), 1);
            send_void_bool(panel, sel("setTitlebarAppearsTransparent:"), YES);
            // Float above Gemini (level 3) ONLY while Gemini is unobstructed; onFollowTick hides when covered!
            send_void_bool(panel, sel("setFloatingPanel:"), YES);
            send_void_isize(panel, sel("setLevel:"), 3);
            send_void_bool(panel, sel("setHidesOnDeactivate:"), NO);
            send_void_bool(panel, sel("setBecomesKeyOnlyIfNeeded:"), YES);
            send_void_bool(panel, sel("setMovableByWindowBackground:"), YES);
            // CRITICAL FOR MULTI-MONITOR: Do NOT set FullScreenAuxiliary (1 << 8) when Gemini is a normal
            // desktop window — otherwise clicking a Full-Screen app on Monitor 2 causes macOS WindowServer
            // to migrate the panel into Monitor 2's corner! Use Stationary (1 << 4) | IgnoresCycle (1 << 6).
            let collection_behavior: usize = if is_gem_fullscreen {
                (1 << 8) | (1 << 6)
            } else {
                (1 << 4) | (1 << 6)
            };
            send_void_usize(panel, sel("setCollectionBehavior:"), collection_behavior);

            for btn_idx in 0..=2usize {
                let std_btn = send_id_usize(panel, sel("standardWindowButton:"), btn_idx);
                if !std_btn.is_null() {
                    send_void_bool(std_btn, sel("setHidden:"), YES);
                }
            }

            let card_bg = if dark {
                srgb(0.118, 0.122, 0.137, 1.0)
            } else {
                srgb(1.0, 1.0, 1.0, 1.0)
            };
            send_void_id(panel, sel("setBackgroundColor:"), card_bg);

            let root_view = init_with_frame(
                send_id(cls("NSView"), sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 0.0, y: 0.0 },
                    size: NSSize {
                        width: PANEL_W,
                        height: panel_h,
                    },
                },
            );
            send_void_id(panel, sel("setContentView:"), root_view);

            // Top Row: Embedded rounded code container (x=14..542, width=528)
            let code_box = init_with_frame(
                send_id(cls("NSView"), sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 14.0, y: 52.0 },
                    size: NSSize {
                        width: 528.0,
                        height: code_h,
                    },
                },
            );
            send_void_bool(code_box, sel("setWantsLayer:"), YES);
            let code_layer = send_id(code_box, sel("layer"));
            if !code_layer.is_null() {
                send_void_f64(code_layer, sel("setCornerRadius:"), 10.0);
                send_void_f64(code_layer, sel("setBorderWidth:"), 1.0);
                let (well_bg, well_border) = if dark {
                    (
                        cgcolor(0.075, 0.078, 0.090, 1.0),
                        cgcolor(0.190, 0.198, 0.224, 1.0),
                    )
                } else {
                    (
                        cgcolor(0.957, 0.961, 0.973, 1.0),
                        cgcolor(0.894, 0.902, 0.922, 1.0),
                    )
                };
                send_void_id(code_layer, sel("setBackgroundColor:"), well_bg);
                send_void_id(code_layer, sel("setBorderColor:"), well_border);
            }

            let prompt_color = if dark {
                srgb(0.376, 0.647, 0.980, 1.0)
            } else {
                srgb(0.0, 0.478, 1.0, 1.0)
            };
            let cmd_color = if dark {
                srgb(0.965, 0.969, 0.976, 1.0)
            } else {
                srgb(0.067, 0.094, 0.153, 1.0)
            };

            let short_cwd = shorten_home_path(&req.cwd);
            let (cwd_text, cwd_color, cwd_font) = if let Some(ext) = &req.external_path_arg {
                (
                    format!("EXT ({}) · {}", ext, short_cwd),
                    if dark {
                        srgb(0.984, 0.749, 0.141, 1.0)
                    } else {
                        srgb(0.851, 0.467, 0.024, 1.0)
                    },
                    sys_font(11.0, 0.23),
                )
            } else if !req.cwd_authorized {
                (
                    format!("NEW · {}", short_cwd),
                    if dark {
                        srgb(0.984, 0.749, 0.141, 1.0)
                    } else {
                        srgb(0.851, 0.467, 0.024, 1.0)
                    },
                    sys_font(11.0, 0.23),
                )
            } else {
                (
                    short_cwd,
                    if dark {
                        srgb(0.612, 0.639, 0.686, 1.0)
                    } else {
                        srgb(0.420, 0.447, 0.502, 1.0)
                    },
                    sys_font(11.5, 0.0),
                )
            };

            if char_len <= 40 {
                let dollar_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 14.0, y: 11.0 },
                        size: NSSize {
                            width: 14.0,
                            height: 20.0,
                        },
                    },
                    "$",
                    mono_font(13.5, 0.30),
                    prompt_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(code_box, sel("addSubview:"), dollar_lbl);

                let cmd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 30.0, y: 11.0 },
                        size: NSSize {
                            width: 320.0,
                            height: 20.0,
                        },
                    },
                    &cmd_display,
                    mono_font(13.5, 0.23),
                    cmd_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(cmd_lbl, sel("setToolTip:"), nsstring(&cmd_display));
                send_void_id(code_box, sel("addSubview:"), cmd_lbl);

                let cwd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 354.0, y: 12.0 },
                        size: NSSize {
                            width: 160.0,
                            height: 18.0,
                        },
                    },
                    &cwd_text,
                    cwd_font,
                    cwd_color,
                    ALIGN_RIGHT,
                    false,
                );
                send_void_id(cwd_lbl, sel("setToolTip:"), nsstring(&req.cwd));
                send_void_id(code_box, sel("addSubview:"), cwd_lbl);
            } else if char_len <= 62 {
                let cwd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 14.0, y: 31.0 },
                        size: NSSize {
                            width: 500.0,
                            height: 16.0,
                        },
                    },
                    &cwd_text,
                    cwd_font,
                    cwd_color,
                    ALIGN_RIGHT,
                    false,
                );
                send_void_id(cwd_lbl, sel("setToolTip:"), nsstring(&req.cwd));
                send_void_id(code_box, sel("addSubview:"), cwd_lbl);

                let dollar_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 14.0, y: 9.0 },
                        size: NSSize {
                            width: 14.0,
                            height: 19.0,
                        },
                    },
                    "$",
                    mono_font(13.0, 0.30),
                    prompt_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(code_box, sel("addSubview:"), dollar_lbl);

                let cmd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 30.0, y: 9.0 },
                        size: NSSize {
                            width: 484.0,
                            height: 19.0,
                        },
                    },
                    &cmd_display,
                    mono_font(13.0, 0.22),
                    cmd_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(cmd_lbl, sel("setToolTip:"), nsstring(&cmd_display));
                send_void_id(code_box, sel("addSubview:"), cmd_lbl);
            } else {
                let cwd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 14.0, y: 47.0 },
                        size: NSSize {
                            width: 500.0,
                            height: 16.0,
                        },
                    },
                    &cwd_text,
                    cwd_font,
                    cwd_color,
                    ALIGN_RIGHT,
                    false,
                );
                send_void_id(cwd_lbl, sel("setToolTip:"), nsstring(&req.cwd));
                send_void_id(code_box, sel("addSubview:"), cwd_lbl);

                let dollar_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 14.0, y: 26.0 },
                        size: NSSize {
                            width: 14.0,
                            height: 18.0,
                        },
                    },
                    "$",
                    mono_font(13.0, 0.30),
                    prompt_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(code_box, sel("addSubview:"), dollar_lbl);

                let cmd_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 30.0, y: 8.0 },
                        size: NSSize {
                            width: 484.0,
                            height: 36.0,
                        },
                    },
                    &cmd_display,
                    mono_font(13.0, 0.20),
                    cmd_color,
                    ALIGN_LEFT,
                    true,
                );
                send_void_id(cmd_lbl, sel("setToolTip:"), nsstring(&cmd_display));
                send_void_id(code_box, sel("addSubview:"), cmd_lbl);
            }

            send_void_id(root_view, sel("addSubview:"), code_box);

            // Shells, script interpreters & dynamic runners strictly allow one-time execution only
            // (hide both Scope dropdown and Always Allow button).
            let can_always_allow =
                !req.scope_labels.is_empty() && !crate::policy::is_script_or_shell_argv(&req.argv);

            let (target_cls, always_cls, once_cls, cancel_cls) = ensure_ui_classes();
            let target = send_id(send_id(target_cls, sel("alloc")), sel("init"));

            let popup: Id = if can_always_allow {
                let init_popup: unsafe extern "C" fn(Id, Sel, NSRect, ObjcBool) -> Id =
                    transmute(objc_msgSend as *const ());
                let p = init_popup(
                    send_id(cls("NSPopUpButton"), sel("alloc")),
                    sel("initWithFrame:pullsDown:"),
                    NSRect {
                        origin: NSPoint { x: 12.0, y: 13.0 },
                        size: NSSize {
                            width: 160.0,
                            height: 28.0,
                        },
                    },
                    NO,
                );
                send_void_id(p, sel("setFont:"), sys_font(12.0, 0.0));
                for item in &req.scope_labels {
                    let clean = if let Some(inner) = item
                        .strip_prefix("Always: prefix \"")
                        .or_else(|| item.strip_prefix("Always: any \""))
                        .and_then(|s| s.strip_suffix('"'))
                    {
                        format!("Scope: {}", inner)
                    } else if item.starts_with("Always: exact ") {
                        "Scope: Exact command".to_string()
                    } else {
                        item.clone()
                    };
                    send_void_id(p, sel("addItemWithTitle:"), nsstring(&clean));
                }
                send_void_isize(p, sel("selectItemAtIndex:"), 0);
                // Shrink Scope dropdown snugly to its content width (clamped 118..190pt)
                send_void(p, sel("sizeToFit"));
                let fitted = send_rect(p, sel("frame"));
                send_void_rect(
                    p,
                    sel("setFrame:"),
                    NSRect {
                        origin: NSPoint { x: 12.0, y: 13.0 },
                        size: NSSize {
                            width: fitted.size.width.clamp(118.0, 190.0),
                            height: 28.0,
                        },
                    },
                );
                send_void_id(root_view, sel("addSubview:"), p);
                p
            } else {
                let note_color = if dark {
                    srgb(0.612, 0.639, 0.686, 1.0)
                } else {
                    srgb(0.420, 0.447, 0.502, 1.0)
                };
                let note_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 16.0, y: 18.0 },
                        size: NSSize {
                            width: 320.0,
                            height: 17.0,
                        },
                    },
                    "Script / shell · one-time approval only",
                    sys_font(11.5, 0.12),
                    note_color,
                    ALIGN_LEFT,
                    false,
                );
                send_void_id(root_view, sel("addSubview:"), note_lbl);
                null_mut()
            };

            let font_med = sys_font(12.5, 0.23);
            let font_semi = sys_font(12.5, 0.32);

            let cancel_bg = if dark {
                cgcolor(0.173, 0.176, 0.196, 1.0)
            } else {
                cgcolor(0.949, 0.953, 0.965, 1.0)
            };
            let cancel_fg = if dark {
                srgb(0.686, 0.702, 0.737, 1.0)
            } else {
                srgb(0.345, 0.376, 0.427, 1.0)
            };
            let cancel_x = if can_always_allow { 240.0 } else { 356.0 };
            let btn_cancel = make_pill_button(
                cancel_cls,
                NSRect {
                    origin: NSPoint {
                        x: cancel_x,
                        y: 12.0,
                    },
                    size: NSSize {
                        width: 76.0,
                        height: 30.0,
                    },
                },
                "Cancel",
                cancel_bg,
                None,
                cancel_fg,
                font_med,
            );
            send_void_id(root_view, sel("addSubview:"), btn_cancel);

            if can_always_allow {
                let always_bg = if dark {
                    cgcolor(0.173, 0.176, 0.196, 1.0)
                } else {
                    cgcolor(1.0, 1.0, 1.0, 1.0)
                };
                let always_border = if dark {
                    cgcolor(0.275, 0.286, 0.322, 1.0)
                } else {
                    cgcolor(0.816, 0.835, 0.867, 1.0)
                };
                let always_fg = if dark {
                    srgb(0.957, 0.961, 0.969, 1.0)
                } else {
                    srgb(0.118, 0.149, 0.196, 1.0)
                };
                let btn_always = make_pill_button(
                    always_cls,
                    NSRect {
                        origin: NSPoint { x: 324.0, y: 12.0 },
                        size: NSSize {
                            width: 108.0,
                            height: 30.0,
                        },
                    },
                    "Always Allow",
                    always_bg,
                    Some(always_border),
                    always_fg,
                    font_med,
                );
                send_void_id(root_view, sel("addSubview:"), btn_always);
            }

            // Allow Once (PRIMARY highlighted Apple Blue pill on far right — safe default!)
            let once_bg = if dark {
                cgcolor(0.039, 0.518, 1.0, 1.0)
            } else {
                cgcolor(0.0, 0.478, 1.0, 1.0)
            };
            let once_fg = srgb(1.0, 1.0, 1.0, 1.0);
            let btn_once = make_pill_button(
                once_cls,
                NSRect {
                    origin: NSPoint { x: 440.0, y: 12.0 },
                    size: NSSize {
                        width: 102.0,
                        height: 30.0,
                    },
                },
                "Allow Once",
                once_bg,
                None,
                once_fg,
                font_semi,
            );
            send_void_id(root_view, sel("addSubview:"), btn_once);

            // Hidden Esc -> Cancel and Return -> Allow Once shortcuts when panel is focused
            let set_action: unsafe extern "C" fn(Id, Sel, Sel) =
                transmute(objc_msgSend as *const ());
            for (equiv, action_sel) in [("\x1b", sel("onCancel:")), ("\r", sel("onAllowOnce:"))] {
                let hk = init_with_frame(
                    send_id(cls("NSButton"), sel("alloc")),
                    NSRect {
                        origin: NSPoint {
                            x: -100.0,
                            y: -100.0,
                        },
                        size: NSSize {
                            width: 1.0,
                            height: 1.0,
                        },
                    },
                );
                send_void_id(hk, sel("setTarget:"), target);
                set_action(hk, sel("setAction:"), action_sel);
                send_void_id(hk, sel("setKeyEquivalent:"), nsstring(equiv));
                send_void_id(root_view, sel("addSubview:"), hk);
            }

            ACTIVE_PANEL_PTR.store(panel as usize, Ordering::SeqCst);

            let sched_timer: unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let follow_timer = sched_timer(
                cls("NSTimer"),
                sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                0.08,
                target,
                sel("onFollowTick:"),
                null_mut(),
                YES,
            );

            if show_immediately {
                send_void(panel, sel("orderFrontRegardless"));
            }

            // Stay open indefinitely until the user explicitly chooses Allow Once / Always Allow / Cancel
            send_void(app, sel("run"));

            ACTIVE_PANEL_PTR.store(0, Ordering::SeqCst);
            if !follow_timer.is_null() {
                send_void(follow_timer, sel("invalidate"));
            }

            let selected_idx = if !popup.is_null() {
                send_isize(popup, sel("indexOfSelectedItem")).max(0) as usize
            } else {
                0
            };
            let final_frame = send_rect(panel, sel("frame"));
            let locked_num = TRACKER_STATE.lock().map(|t| t.locked_win_num).unwrap_or(0);
            if let Some(gem) = scan_onscreen_windows(locked_num).0 {
                let safe_pt = clamp_to_gemini_window(
                    final_frame.origin.x,
                    final_frame.origin.y,
                    final_frame.size.height,
                    gem.frame,
                );
                let ax = gem.frame.origin.x + gem.frame.size.width / 2.0;
                let ay = gem.frame.origin.y;
                save_window_position_with_rel(
                    safe_pt.x.round() as i64,
                    safe_pt.y.round() as i64,
                    Some((
                        (safe_pt.x - ax).round() as i64,
                        (safe_pt.y - ay).round() as i64,
                    )),
                );
            } else {
                save_window_position_with_rel(
                    final_frame.origin.x.round() as i64,
                    final_frame.origin.y.round() as i64,
                    None,
                );
            }

            send_void_id(panel, sel("orderOut:"), null_mut());
            send_void(pool, sel("drain"));

            let choice = match DECISION.load(Ordering::SeqCst) {
                1 if can_always_allow => UserChoice::AlwaysAllow,
                2 => UserChoice::AllowOnce,
                _ => UserChoice::Cancel,
            };

            Ok(ApprovalOutcome {
                choice,
                scope_index: selected_idx,
            })
        }
    }
}

#[cfg(windows)]
mod win32_ui {
    use super::{
        ApprovalOutcome, ApprovalRequest, UserChoice, format_argv_display, load_saved_position,
        save_window_position_with_rel, shorten_home_path,
    };
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::thread;

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;
    type Hfont = *mut c_void;
    type Hbrush = *mut c_void;
    type Hcursor = *mut c_void;

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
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

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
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
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn PostQuitMessage(code: i32);
        fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn SystemParametersInfoW(
            action: u32,
            param: u32,
            pv_param: *mut c_void,
            win_ini: u32,
        ) -> i32;
        fn GetWindowRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
        fn LoadCursorW(instance: Hinstance, cursor_name: *const u16) -> Hcursor;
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
        fn DeleteObject(obj: *mut c_void) -> i32;
    }

    static WIN_CHOICE: AtomicI32 = AtomicI32::new(0);
    static WIN_COMBO_HWND: AtomicUsize = AtomicUsize::new(0);
    static WIN_SCOPE_IDX: AtomicUsize = AtomicUsize::new(0);

    const ID_ALWAYS: usize = 101;
    const ID_ONCE: usize = 102;
    const ID_CANCEL: usize = 2;
    const ID_COMBO: usize = 103;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        const WM_COMMAND: u32 = 0x0111;
        const WM_CLOSE: u32 = 0x0010;
        const WM_DESTROY: u32 = 0x0002;
        const WM_NCHITTEST: u32 = 0x0084;
        const CB_GETCURSEL: u32 = 0x0147;

        unsafe {
            match msg {
                WM_NCHITTEST => {
                    let hit = DefWindowProcW(hwnd, msg, wparam, lparam);
                    if hit == 1 { 2 } else { hit }
                }
                WM_COMMAND => {
                    let id = wparam & 0xFFFF;
                    if matches!(id, ID_ALWAYS | ID_ONCE | ID_CANCEL) {
                        let code = match id {
                            ID_ALWAYS => 1,
                            ID_ONCE => 2,
                            _ => 0,
                        };
                        WIN_CHOICE.store(code, Ordering::SeqCst);
                        let combo = WIN_COMBO_HWND.load(Ordering::SeqCst) as Hwnd;
                        if !combo.is_null() {
                            let sel = SendMessageW(combo, CB_GETCURSEL, 0, 0);
                            WIN_SCOPE_IDX.store(sel.max(0) as usize, Ordering::SeqCst);
                        }
                        let mut r = Rect::default();
                        if GetWindowRect(hwnd, &mut r) != 0 {
                            save_window_position_with_rel(r.left as i64, r.top as i64, None);
                        }
                        DestroyWindow(hwnd);
                        return 0;
                    }
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                }
                WM_CLOSE => {
                    WIN_CHOICE.store(0, Ordering::SeqCst);
                    let mut r = Rect::default();
                    if GetWindowRect(hwnd, &mut r) != 0 {
                        save_window_position_with_rel(r.left as i64, r.top as i64, None);
                    }
                    DestroyWindow(hwnd);
                    0
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub fn prompt_win32(req: &ApprovalRequest) -> Result<ApprovalOutcome, String> {
        let req_clone = req.clone();
        thread::spawn(move || show_win32_on_thread(&req_clone))
            .join()
            .map_err(|_| "Win32 approval dialog thread panicked".to_string())?
    }

    fn show_win32_on_thread(req: &ApprovalRequest) -> Result<ApprovalOutcome, String> {
        WIN_CHOICE.store(0, Ordering::SeqCst);
        WIN_SCOPE_IDX.store(0, Ordering::SeqCst);

        const WS_POPUP: u32 = 0x8000_0000;
        const WS_CAPTION: u32 = 0x00C0_0000;
        const WS_SYSMENU: u32 = 0x0008_0000;
        const WS_CHILD: u32 = 0x4000_0000;
        const WS_VISIBLE: u32 = 0x1000_0000;
        const WS_TABSTOP: u32 = 0x0001_0000;
        const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
        const CBS_DROPDOWNLIST: u32 = 0x0003;
        const BS_DEFPUSHBUTTON: u32 = 0x0001;
        const WM_SETFONT: u32 = 0x0030;
        const CB_ADDSTRING: u32 = 0x0143;
        const CB_SETCURSEL: u32 = 0x014E;
        const SPI_GETWORKAREA: u32 = 0x0030;
        const SW_SHOWNOACTIVATE: i32 = 4;

        const WIN_W: i32 = 572;
        const WIN_H: i32 = 148;

        unsafe {
            let hinst = GetModuleHandleW(null());
            let class_name = wide("GeminiUnboxApprovalWndV3");
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: wnd_proc,
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: hinst,
                h_icon: null_mut(),
                h_cursor: LoadCursorW(null_mut(), 32512usize as *const u16),
                hbr_background: 6usize as Hbrush,
                lpsz_menu_name: null(),
                lpsz_class_name: class_name.as_ptr(),
                h_icon_sm: null_mut(),
            };
            let _ = RegisterClassExW(&wc);

            let mut work = Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            };
            let _ =
                SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut Rect as *mut c_void, 0);

            let work_w = (work.right - work.left).max(WIN_W);
            let default_x = work.left + (work_w - WIN_W) / 2;
            let default_y = (work.bottom - WIN_H - 118).max(work.top + 16);

            let (win_x, win_y) = match load_saved_position() {
                Some((sx, sy))
                    if (sx as i32) >= work.left - 40
                        && (sx as i32) <= work.right - 120
                        && (sy as i32) >= work.top
                        && (sy as i32) <= work.bottom - 60 =>
                {
                    (sx as i32, sy as i32)
                }
                _ => (default_x, default_y),
            };

            let short_cwd = shorten_home_path(&req.cwd);
            let title = if let Some(ext) = &req.external_path_arg {
                wide(&format!("EXT ({}) · {}", ext, short_cwd))
            } else if !req.cwd_authorized {
                wide(&format!("NEW · {}", short_cwd))
            } else {
                wide(&short_cwd)
            };

            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                win_x,
                win_y,
                WIN_W,
                WIN_H,
                null_mut(),
                null_mut(),
                hinst,
                null_mut(),
            );
            if hwnd.is_null() {
                return Err("failed to create Win32 approval window".to_string());
            }

            let ui_font = CreateFontW(
                -15,
                0,
                0,
                0,
                400,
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
                -16,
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

            let static_cls = wide("STATIC");
            let btn_cls = wide("BUTTON");
            let combo_cls = wide("COMBOBOX");

            let cmd_str = wide(&format!("$ {}", format_argv_display(&req.argv)));
            let lbl_cmd = CreateWindowExW(
                0,
                static_cls.as_ptr(),
                cmd_str.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                16,
                16,
                524,
                38,
                hwnd,
                null_mut(),
                hinst,
                null_mut(),
            );
            SendMessageW(lbl_cmd, WM_SETFONT, mono_font as usize, 1);

            let can_always_allow =
                !req.scope_labels.is_empty() && !crate::policy::is_script_or_shell_argv(&req.argv);

            if can_always_allow {
                let combo = CreateWindowExW(
                    0,
                    combo_cls.as_ptr(),
                    wide("").as_ptr(),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | CBS_DROPDOWNLIST,
                    16,
                    64,
                    188,
                    200,
                    hwnd,
                    ID_COMBO as Hmenu,
                    hinst,
                    null_mut(),
                );
                SendMessageW(combo, WM_SETFONT, ui_font as usize, 1);
                for label in &req.scope_labels {
                    let w = wide(label);
                    SendMessageW(combo, CB_ADDSTRING, 0, w.as_ptr() as isize);
                }
                SendMessageW(combo, CB_SETCURSEL, 0, 0);
                WIN_COMBO_HWND.store(combo as usize, Ordering::SeqCst);
            } else {
                WIN_COMBO_HWND.store(0, Ordering::SeqCst);
                let lbl_note = CreateWindowExW(
                    0,
                    static_cls.as_ptr(),
                    wide("Script / shell · one-time approval only").as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    16,
                    68,
                    320,
                    22,
                    hwnd,
                    null_mut(),
                    hinst,
                    null_mut(),
                );
                SendMessageW(lbl_note, WM_SETFONT, ui_font as usize, 1);
            }

            let cancel_x = if can_always_allow { 244 } else { 356 };
            let btn_cancel = CreateWindowExW(
                0,
                btn_cls.as_ptr(),
                wide("Cancel").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                cancel_x,
                62,
                78,
                30,
                hwnd,
                ID_CANCEL as Hmenu,
                hinst,
                null_mut(),
            );
            SendMessageW(btn_cancel, WM_SETFONT, ui_font as usize, 1);

            if can_always_allow {
                let btn_always = CreateWindowExW(
                    0,
                    btn_cls.as_ptr(),
                    wide("Always Allow").as_ptr(),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                    330,
                    62,
                    104,
                    30,
                    hwnd,
                    ID_ALWAYS as Hmenu,
                    hinst,
                    null_mut(),
                );
                SendMessageW(btn_always, WM_SETFONT, ui_font as usize, 1);
            }

            // Allow Once is the primary default button on Windows too!
            let btn_once = CreateWindowExW(
                0,
                btn_cls.as_ptr(),
                wide("Allow Once").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON,
                442,
                62,
                102,
                30,
                hwnd,
                ID_ONCE as Hmenu,
                hinst,
                null_mut(),
            );
            SendMessageW(btn_once, WM_SETFONT, ui_font as usize, 1);

            ShowWindow(hwnd, SW_SHOWNOACTIVATE);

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

            let choice = match WIN_CHOICE.load(Ordering::SeqCst) {
                1 if can_always_allow => UserChoice::AlwaysAllow,
                2 => UserChoice::AllowOnce,
                _ => UserChoice::Cancel,
            };
            Ok(ApprovalOutcome {
                choice,
                scope_index: WIN_SCOPE_IDX.load(Ordering::SeqCst),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_request_and_outcome_json_roundtrip() {
        let req = ApprovalRequest {
            argv: vec!["cargo".to_string(), "check".to_string()],
            cwd: "/Users/test/repo".to_string(),
            cwd_authorized: false,
            external_path_arg: None,
            scope_labels: vec![
                "Scope: cargo check *".to_string(),
                "Scope: Exact command".to_string(),
            ],
        };
        let encoded = req.to_json().to_json_string();
        let decoded = ApprovalRequest::from_json(&json::parse(&encoded).unwrap()).unwrap();
        assert_eq!(decoded.argv, req.argv);
        assert_eq!(decoded.cwd, req.cwd);
        assert!(!decoded.cwd_authorized);
        assert_eq!(decoded.scope_labels.len(), 2);

        let out = ApprovalOutcome {
            choice: UserChoice::AlwaysAllow,
            scope_index: 1,
        };
        let out_dec =
            ApprovalOutcome::from_json(&json::parse(&out.to_json().to_json_string()).unwrap())
                .unwrap();
        assert_eq!(out_dec.choice, UserChoice::AlwaysAllow);
        assert_eq!(out_dec.scope_index, 1);
    }
}
