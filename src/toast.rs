//! Focus-preserving, auto-dismissing native desktop notification banner (`--toast-notify`)
//! for macOS Apple Silicon (`AppKit` non-activating `NSPanel`) and Windows (`Win32` `WS_EX_NOACTIVATE`).
//!
//! Why native self-rendered toast banners instead of `osascript` or `MessageBoxW`:
//! - Modal dialogs (`NSAlert` / `MessageBoxW`) steal keyboard focus and interrupt user work.
//! - On macOS 14/15+, `osascript -e 'display notification'` silently drops notifications unless the
//!   user has manually granted notification permissions to `Script Editor.app` in System Settings,
//!   and bare CLI binaries outside `.app` bundles cannot call `UNUserNotificationCenter`.
//! - Rendering a lightweight `NonActivatingPanel` / `WS_EX_NOACTIVATE` banner at the system
//!   notification corner guarantees 100% reliable delivery with zero focus stealing, smooth
//!   auto-dismissal (~6.5s), and an optional 1-click `[更新]` action button.

use crate::policy::{default_config_dir, user_home_dir};
use std::env;
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn toast_pid_path() -> PathBuf {
    default_config_dir(&user_home_dir()).join("toast.pid")
}

/// Spawn a detached, non-blocking `--toast-notify` process to display a quiet banner.
pub fn spawn_toast_notification(title: &str, body: &str, action_update: bool) {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("--toast-notify").arg(title).arg(body);
    if action_update {
        cmd.arg("--action-update");
    }
    cmd.stdin(Stdio::null())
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

/// Entry point for detached `gemini-unbox --toast-notify <title> <body> [--action-update]`.
pub fn run_toast_process(title: &str, body: &str, action_update: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos_toast::run_macos_toast(title, body, action_update)
    }
    #[cfg(windows)]
    {
        win32_toast::run_win32_toast(title, body, action_update)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (title, body, action_update);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos_toast {
    use super::toast_pid_path;
    use std::ffi::{CStr, CString, c_char, c_short, c_void};
    use std::fs;
    use std::mem::transmute;
    use std::process::{Command, Stdio};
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

    const TOAST_W: f64 = 346.0;
    const TOAST_H: f64 = 72.0;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum ToastBtnAction {
        TriggerUpdate,
        Dismiss,
    }

    struct ToastGlobal {
        target_x: f64,
        target_y: f64,
        phase: u8,
        tick: u32,
        buttons: Vec<(usize, ToastBtnAction)>,
    }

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

    static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
    static STATE: OnceLock<Mutex<ToastGlobal>> = OnceLock::new();
    static CLASSES: OnceLock<(usize, usize)> = OnceLock::new();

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

    unsafe fn send_usize(obj: Id, s: Sel) -> usize {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> usize = transmute(objc_msgSend as *const ());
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

    unsafe fn is_dark_mode(app: Id) -> bool {
        unsafe {
            let appearance = send_id(app, sel("effectiveAppearance"));
            if appearance.is_null() {
                return true;
            }
            nsstring_to_rust(send_id(appearance, sel("name"))).is_some_and(|n| n.contains("Dark"))
        }
    }

    unsafe fn make_label(
        frame: NSRect,
        text: &str,
        font: Id,
        color: Id,
        alignment: usize,
        single_line: bool,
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
            send_void_bool(
                tf,
                sel("setUsesSingleLineMode:"),
                if single_line { YES } else { NO },
            );
            send_void_usize(
                tf,
                sel("setLineBreakMode:"),
                if single_line { 4 } else { 0 },
            );
            tf
        }
    }

    unsafe fn stop_toast_loop(panel: Id) {
        unsafe {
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
        }
    }

    unsafe extern "C" fn btn_accepts_first_mouse(_this: Id, _cmd: Sel, _ev: Id) -> ObjcBool {
        YES
    }

    unsafe extern "C" fn btn_mouse_up(this: Id, _cmd: Sel, _ev: Id) {
        let Some(lock) = STATE.get() else {
            return;
        };
        if let Ok(mut g) = lock.lock() {
            let found = g
                .buttons
                .iter()
                .find(|(ptr, _)| *ptr == this as usize)
                .map(|(_, a)| *a);
            if let Some(act) = found {
                if act == ToastBtnAction::TriggerUpdate {
                    let _ = crate::update::spawn_ui_triggered_update_now();
                }
                g.phase = 2;
                g.tick = 0;
            }
        }
    }

    unsafe extern "C" fn on_toast_tick(_this: Id, _cmd: Sel, _timer: Id) {
        let panel = PANEL_PTR.load(Ordering::SeqCst) as Id;
        if panel.is_null() {
            return;
        }
        unsafe {
            let Some(lock) = STATE.get() else {
                return;
            };
            let Ok(mut g) = lock.lock() else {
                return;
            };
            g.tick += 1;
            match g.phase {
                0 => {
                    let t = (g.tick as f64 / 6.0).clamp(0.0, 1.0);
                    let ease = 1.0 - (1.0 - t) * (1.0 - t);
                    let cur_x = g.target_x + (1.0 - ease) * 24.0;
                    send_void_point(
                        panel,
                        sel("setFrameOrigin:"),
                        NSPoint {
                            x: cur_x.round(),
                            y: g.target_y,
                        },
                    );
                    send_void_f64(panel, sel("setAlphaValue:"), ease);
                    if g.tick >= 6 {
                        g.phase = 1;
                        g.tick = 0;
                    }
                }
                1 => {
                    // Hold quietly for ~8.5 seconds (284 * 30ms)
                    if g.tick >= 284 {
                        g.phase = 2;
                        g.tick = 0;
                    }
                }
                2 => {
                    let t = (g.tick as f64 / 9.0).clamp(0.0, 1.0);
                    send_void_f64(panel, sel("setAlphaValue:"), (1.0 - t).max(0.0));
                    if g.tick >= 9 {
                        g.phase = 3;
                        stop_toast_loop(panel);
                    }
                }
                _ => {}
            }
        }
    }

    fn ensure_toast_classes() -> (Id, Id) {
        let &(t_ptr, b_ptr) = CLASSES.get_or_init(|| unsafe {
            let sig_void_id = CString::new("v@:@").unwrap();
            let sig_first = CString::new("B@:@").unwrap();

            let t_name = CString::new("GeminiUnboxToastTimerV1").unwrap();
            let t_cls = objc_allocateClassPair(cls("NSObject"), t_name.as_ptr(), 0);
            let t_res = if t_cls.is_null() {
                cls("NSObject") as usize
            } else {
                let _ = class_addMethod(
                    t_cls,
                    sel("onToastTick:"),
                    on_toast_tick as *const c_void,
                    sig_void_id.as_ptr(),
                );
                objc_registerClassPair(t_cls);
                t_cls as usize
            };

            let b_name = CString::new("GeminiUnboxToastBtnV1").unwrap();
            let b_cls = objc_allocateClassPair(cls("NSView"), b_name.as_ptr(), 0);
            let b_res = if b_cls.is_null() {
                cls("NSView") as usize
            } else {
                let _ = class_addMethod(
                    b_cls,
                    sel("acceptsFirstMouse:"),
                    btn_accepts_first_mouse as *const c_void,
                    sig_first.as_ptr(),
                );
                let _ = class_addMethod(
                    b_cls,
                    sel("mouseUp:"),
                    btn_mouse_up as *const c_void,
                    sig_void_id.as_ptr(),
                );
                objc_registerClassPair(b_cls);
                b_cls as usize
            };

            (t_res, b_res)
        });
        (t_ptr as Id, b_ptr as Id)
    }

    fn replace_prior_toast() {
        let pid_path = toast_pid_path();
        if let Ok(raw) = fs::read_to_string(&pid_path)
            && let Ok(old_pid) = raw.trim().parse::<u32>()
            && old_pid > 1
            && old_pid != std::process::id()
        {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &old_pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(parent) = pid_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&pid_path, format!("{}\n", std::process::id()));
    }

    pub fn run_macos_toast(title: &str, body: &str, action_update: bool) -> Result<(), String> {
        if !crate::update::is_macos_aqua_session() {
            return Ok(());
        }
        replace_prior_toast();

        unsafe {
            let pool = send_id(send_id(cls("NSAutoreleasePool"), sel("alloc")), sel("init"));
            let app = send_id(cls("NSApplication"), sel("sharedApplication"));
            send_void_isize(app, sel("setActivationPolicy:"), 1);

            let screen = {
                let main_s = send_id(cls("NSScreen"), sel("mainScreen"));
                if !main_s.is_null() {
                    main_s
                } else {
                    let screens = send_id(cls("NSScreen"), sel("screens"));
                    if !screens.is_null() && send_usize(screens, sel("count")) > 0 {
                        send_id_usize(screens, sel("objectAtIndex:"), 0)
                    } else {
                        null_mut()
                    }
                }
            };
            let vis = if !screen.is_null() {
                send_rect(screen, sel("visibleFrame"))
            } else {
                NSRect {
                    origin: NSPoint { x: 0.0, y: 0.0 },
                    size: NSSize {
                        width: 1440.0,
                        height: 900.0,
                    },
                }
            };

            let target_x = (vis.origin.x + vis.size.width - TOAST_W - 16.0).round();
            let target_y = (vis.origin.y + vis.size.height - TOAST_H - 12.0).round();
            let init_frame = NSRect {
                origin: NSPoint {
                    x: target_x + 24.0,
                    y: target_y,
                },
                size: NSSize {
                    width: TOAST_W,
                    height: TOAST_H,
                },
            };

            // Borderless | NonActivatingPanel (never steals focus!)
            let style_mask: usize = 1 << 7;
            let init_panel: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let panel = init_panel(
                send_id(cls("NSPanel"), sel("alloc")),
                sel("initWithContentRect:styleMask:backing:defer:"),
                init_frame,
                style_mask,
                2,
                NO,
            );
            if panel.is_null() {
                return Err("failed creating toast NSPanel".to_string());
            }

            send_void_bool(panel, sel("setOpaque:"), NO);
            send_void_id(
                panel,
                sel("setBackgroundColor:"),
                send_id(cls("NSColor"), sel("clearColor")),
            );
            send_void_bool(panel, sel("setHasShadow:"), YES);
            send_void_bool(panel, sel("setFloatingPanel:"), YES);
            send_void_isize(panel, sel("setLevel:"), 25);
            send_void_bool(panel, sel("setHidesOnDeactivate:"), NO);
            send_void_bool(panel, sel("setBecomesKeyOnlyIfNeeded:"), YES);
            send_void_usize(
                panel,
                sel("setCollectionBehavior:"),
                (1 << 0) | (1 << 4) | (1 << 6),
            );
            send_void_f64(panel, sel("setAlphaValue:"), 0.0);

            let dark = is_dark_mode(app);
            let (timer_cls, btn_cls) = ensure_toast_classes();
            let mut buttons = Vec::new();

            let root = init_with_frame(
                send_id(cls("NSView"), sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 0.0, y: 0.0 },
                    size: NSSize {
                        width: TOAST_W,
                        height: TOAST_H,
                    },
                },
            );
            send_void_bool(root, sel("setWantsLayer:"), YES);
            let r_layer = send_id(root, sel("layer"));
            if !r_layer.is_null() {
                send_void_f64(r_layer, sel("setCornerRadius:"), 15.0);
                send_void_f64(r_layer, sel("setBorderWidth:"), 1.0);
                let (bg, border) = if dark {
                    (
                        cgcolor(0.140, 0.150, 0.176, 0.96),
                        cgcolor(0.290, 0.310, 0.355, 0.90),
                    )
                } else {
                    (
                        cgcolor(0.990, 0.992, 0.998, 0.97),
                        cgcolor(0.820, 0.840, 0.878, 0.95),
                    )
                };
                send_void_id(r_layer, sel("setBackgroundColor:"), bg);
                send_void_id(r_layer, sel("setBorderColor:"), border);
            }

            let fg_primary = if dark {
                srgb(0.965, 0.972, 0.985, 1.0)
            } else {
                srgb(0.085, 0.110, 0.165, 1.0)
            };
            let fg_muted = if dark {
                srgb(0.650, 0.680, 0.735, 1.0)
            } else {
                srgb(0.400, 0.435, 0.495, 1.0)
            };
            let white_fg = srgb(1.0, 1.0, 1.0, 1.0);
            let blue_cg = if dark {
                cgcolor(0.055, 0.518, 1.0, 1.0)
            } else {
                cgcolor(0.0, 0.478, 1.0, 1.0)
            };

            // Left App Badge Icon
            let badge = init_with_frame(
                send_id(cls("NSView"), sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 14.0, y: 18.0 },
                    size: NSSize {
                        width: 36.0,
                        height: 36.0,
                    },
                },
            );
            send_void_bool(badge, sel("setWantsLayer:"), YES);
            let b_layer = send_id(badge, sel("layer"));
            if !b_layer.is_null() {
                send_void_f64(b_layer, sel("setCornerRadius:"), 9.0);
                send_void_id(b_layer, sel("setBackgroundColor:"), blue_cg);
            }
            let glyph = make_label(
                NSRect {
                    origin: NSPoint { x: 0.0, y: 7.0 },
                    size: NSSize {
                        width: 36.0,
                        height: 22.0,
                    },
                },
                "◆",
                sys_font(17.0, 0.40),
                white_fg,
                ALIGN_CENTER,
                true,
            );
            send_void_id(badge, sel("addSubview:"), glyph);
            send_void_id(root, sel("addSubview:"), badge);

            let text_w = if action_update { 202.0 } else { 256.0 };
            let title_lbl = make_label(
                NSRect {
                    origin: NSPoint { x: 60.0, y: 40.0 },
                    size: NSSize {
                        width: text_w,
                        height: 18.0,
                    },
                },
                title,
                sys_font(12.8, 0.36),
                fg_primary,
                ALIGN_LEFT,
                true,
            );
            let body_lbl = make_label(
                NSRect {
                    origin: NSPoint { x: 60.0, y: 10.0 },
                    size: NSSize {
                        width: text_w,
                        height: 28.0,
                    },
                },
                body,
                sys_font(11.2, 0.0),
                fg_muted,
                ALIGN_LEFT,
                false,
            );
            send_void_id(root, sel("addSubview:"), title_lbl);
            send_void_id(root, sel("addSubview:"), body_lbl);

            if action_update {
                let up_btn = init_with_frame(
                    send_id(btn_cls, sel("alloc")),
                    NSRect {
                        origin: NSPoint { x: 268.0, y: 23.0 },
                        size: NSSize {
                            width: 50.0,
                            height: 25.0,
                        },
                    },
                );
                send_void_bool(up_btn, sel("setWantsLayer:"), YES);
                let u_layer = send_id(up_btn, sel("layer"));
                if !u_layer.is_null() {
                    send_void_f64(u_layer, sel("setCornerRadius:"), 8.0);
                    send_void_id(u_layer, sel("setBackgroundColor:"), blue_cg);
                }
                let u_lbl = make_label(
                    NSRect {
                        origin: NSPoint { x: 0.0, y: 4.0 },
                        size: NSSize {
                            width: 50.0,
                            height: 16.0,
                        },
                    },
                    "更新",
                    sys_font(11.3, 0.30),
                    white_fg,
                    ALIGN_CENTER,
                    true,
                );
                send_void_id(up_btn, sel("addSubview:"), u_lbl);
                buttons.push((up_btn as usize, ToastBtnAction::TriggerUpdate));
                send_void_id(root, sel("addSubview:"), up_btn);
            }

            let close_btn = init_with_frame(
                send_id(btn_cls, sel("alloc")),
                NSRect {
                    origin: NSPoint { x: 322.0, y: 48.0 },
                    size: NSSize {
                        width: 18.0,
                        height: 18.0,
                    },
                },
            );
            let close_lbl = make_label(
                NSRect {
                    origin: NSPoint { x: 0.0, y: 1.0 },
                    size: NSSize {
                        width: 18.0,
                        height: 16.0,
                    },
                },
                "×",
                sys_font(13.0, 0.25),
                fg_muted,
                ALIGN_CENTER,
                true,
            );
            send_void_id(close_btn, sel("addSubview:"), close_lbl);
            buttons.push((close_btn as usize, ToastBtnAction::Dismiss));
            send_void_id(root, sel("addSubview:"), close_btn);

            send_void_id(panel, sel("setContentView:"), root);
            PANEL_PTR.store(panel as usize, Ordering::SeqCst);
            let _ = STATE.set(Mutex::new(ToastGlobal {
                target_x,
                target_y,
                phase: 0,
                tick: 0,
                buttons,
            }));

            let timer_target = send_id(send_id(timer_cls, sel("alloc")), sel("init"));
            let sched: unsafe extern "C" fn(Id, Sel, f64, Id, Sel, Id, ObjcBool) -> Id =
                transmute(objc_msgSend as *const ());
            let timer = sched(
                cls("NSTimer"),
                sel("scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"),
                0.03,
                timer_target,
                sel("onToastTick:"),
                null_mut(),
                YES,
            );

            send_void(panel, sel("orderFrontRegardless"));
            send_void(app, sel("run"));

            if !timer.is_null() {
                send_void(timer, sel("invalidate"));
            }
            send_void(pool, sel("drain"));
        }

        let _ = fs::remove_file(toast_pid_path());
        Ok(())
    }
}

#[cfg(windows)]
mod win32_toast {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;
    type Hfont = *mut c_void;
    type Hbrush = *mut c_void;
    type Hcursor = *mut c_void;
    type Hrgn = *mut c_void;

    const TOAST_W: i32 = 356;
    const TOAST_H: i32 = 76;
    const TIMER_CLOSE: usize = 8801;
    const BTN_UPDATE_ID: usize = 2001;
    const BTN_CLOSE_ID: usize = 2002;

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
        fn LoadCursorW(instance: Hinstance, cursor_name: *const u16) -> Hcursor;
        fn SystemParametersInfoW(action: u32, param: u32, pv: *mut c_void, win_ini: u32) -> i32;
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
        fn CreateRoundRectRgn(x1: i32, y1: i32, x2: i32, y2: i32, w: i32, h: i32) -> Hrgn;
        fn DeleteObject(obj: *mut c_void) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn toast_wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        const WM_COMMAND: u32 = 0x0111;
        const WM_TIMER: u32 = 0x0113;
        const WM_DESTROY: u32 = 0x0002;
        unsafe {
            match msg {
                WM_COMMAND => {
                    let id = wparam & 0xFFFF;
                    if id == BTN_UPDATE_ID {
                        let _ = crate::update::spawn_ui_triggered_update_now();
                        DestroyWindow(hwnd);
                    } else if id == BTN_CLOSE_ID {
                        DestroyWindow(hwnd);
                    }
                    0
                }
                WM_TIMER if wparam == TIMER_CLOSE => {
                    DestroyWindow(hwnd);
                    0
                }
                WM_DESTROY => {
                    KillTimer(hwnd, TIMER_CLOSE);
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    pub fn run_win32_toast(title: &str, body: &str, action_update: bool) -> Result<(), String> {
        unsafe {
            let hinst = GetModuleHandleW(null());
            let bg_brush = CreateSolidBrush(0x00FB_F9F8);
            let cls_name = wide("GeminiUnboxToastWndV1");
            let wc = WndClassExW {
                cb_size: std::mem::size_of::<WndClassExW>() as u32,
                style: 0,
                lpfn_wnd_proc: toast_wnd_proc,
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

            let mut work = Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            };
            let _ = SystemParametersInfoW(0x0030, 0, &mut work as *mut Rect as *mut c_void, 0);
            let x = (work.right - TOAST_W - 16).max(16);
            let y = (work.bottom - TOAST_H - 16).max(16);

            const WS_POPUP: u32 = 0x8000_0000;
            const WS_BORDER: u32 = 0x0080_0000;
            const WS_CHILD: u32 = 0x4000_0000;
            const WS_VISIBLE: u32 = 0x1000_0000;
            const WS_EX_TOPMOST: u32 = 0x0000_0008;
            const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
            const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
            const SW_SHOWNOACTIVATE: i32 = 4;
            const WM_SETFONT: u32 = 0x0030;

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls_name.as_ptr(),
                wide("gemini-unbox").as_ptr(),
                WS_POPUP | WS_BORDER,
                x,
                y,
                TOAST_W,
                TOAST_H,
                null_mut(),
                null_mut(),
                hinst,
                null_mut(),
            );
            if hwnd.is_null() {
                DeleteObject(bg_brush);
                return Err("failed creating Win32 toast window".to_string());
            }

            let rgn = CreateRoundRectRgn(0, 0, TOAST_W + 1, TOAST_H + 1, 14, 14);
            if !rgn.is_null() {
                SetWindowRgn(hwnd, rgn, 1);
            }

            let bold_f = CreateFontW(
                -14,
                0,
                0,
                0,
                600,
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
            let reg_f = CreateFontW(
                -13,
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

            let text_w = if action_update { 250 } else { 306 };
            let t_ctrl = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide(&format!("◆ {}", title)).as_ptr(),
                WS_CHILD | WS_VISIBLE,
                14,
                12,
                text_w,
                20,
                hwnd,
                null_mut(),
                hinst,
                null_mut(),
            );
            let b_ctrl = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                wide(body).as_ptr(),
                WS_CHILD | WS_VISIBLE,
                14,
                36,
                text_w,
                30,
                hwnd,
                null_mut(),
                hinst,
                null_mut(),
            );
            if !t_ctrl.is_null() {
                SendMessageW(t_ctrl, WM_SETFONT, bold_f as usize, 1);
            }
            if !b_ctrl.is_null() {
                SendMessageW(b_ctrl, WM_SETFONT, reg_f as usize, 1);
            }

            if action_update {
                let u_btn = CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    wide("更新").as_ptr(),
                    WS_CHILD | WS_VISIBLE,
                    TOAST_W - 84,
                    25,
                    54,
                    26,
                    hwnd,
                    BTN_UPDATE_ID as Hmenu,
                    hinst,
                    null_mut(),
                );
                if !u_btn.is_null() {
                    SendMessageW(u_btn, WM_SETFONT, reg_f as usize, 1);
                }
            }

            let c_btn = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("×").as_ptr(),
                WS_CHILD | WS_VISIBLE,
                TOAST_W - 24,
                6,
                18,
                18,
                hwnd,
                BTN_CLOSE_ID as Hmenu,
                hinst,
                null_mut(),
            );
            if !c_btn.is_null() {
                SendMessageW(c_btn, WM_SETFONT, reg_f as usize, 1);
            }

            SetTimer(hwnd, TIMER_CLOSE, 6500, null());
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);

            let mut msg = std::mem::zeroed::<Msg>();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !bold_f.is_null() {
                DeleteObject(bold_f);
            }
            if !reg_f.is_null() {
                DeleteObject(reg_f);
            }
            DeleteObject(bg_brush);
            Ok(())
        }
    }
}
