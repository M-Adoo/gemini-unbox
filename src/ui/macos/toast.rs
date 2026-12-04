//! Layer 3: Focus-preserving, auto-dismissing native macOS desktop toast (`NSPanel`).

use super::kit::{
    ALIGN_CENTER, ALIGN_LEFT, LINE_BREAK_TRUNCATE_TAIL, LINE_BREAK_WORD_WRAP, add_subview,
    alloc_init_frame, create_non_activating_panel, is_dark_mode, main_or_primary_visible_frame,
    make_label, make_layer_view, point, rect, set_accessory_activation_policy, set_layer_bg,
    set_layer_border, set_layer_corner_radius, shared_app, srgb, stop_app_loop, sys_font,
    view_layer,
};
use crate::exec::is_macos_aqua_session;
use crate::paths::config_dir;
use crate::ui::{claim_active_toast_slot, is_active_toast_slot};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const TOAST_W: f64 = 346.0;
const TOAST_H: f64 = 72.0;

#[derive(Copy, Clone, PartialEq, Eq)]
enum ToastBtnAction {
    TriggerUpdate,
    Dismiss,
}

struct ToastGlobal {
    slot_token: String,
    target_x: f64,
    target_y: f64,
    phase: u8,
    tick: u32,
    buttons: Vec<(usize, ToastBtnAction)>,
}

struct ToastClasses {
    timer: &'static AnyClass,
    btn: &'static AnyClass,
}

static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
static STATE: OnceLock<Mutex<ToastGlobal>> = OnceLock::new();
static CLASSES: OnceLock<ToastClasses> = OnceLock::new();

fn toast_pid_path() -> PathBuf {
    config_dir().join("toast.pid")
}

unsafe extern "C-unwind" fn btn_accepts_first_mouse(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn btn_mouse_up(this: *const AnyObject, _cmd: Sel, _ev: *mut AnyObject) {
    let this_addr = this as usize;
    let Some(lock) = STATE.get() else {
        return;
    };
    if let Ok(mut g) = lock.lock()
        && let Some(act) = g
            .buttons
            .iter()
            .find(|(ptr, _)| *ptr == this_addr)
            .map(|(_, a)| *a)
    {
        if act == ToastBtnAction::TriggerUpdate {
            let _ = crate::update::spawn_ui_update_now();
        }
        g.phase = 2;
        g.tick = 0;
    }
}

unsafe extern "C-unwind" fn on_toast_tick(
    _this: *const AnyObject,
    _cmd: Sel,
    _timer: *mut AnyObject,
) {
    let panel_ptr = PANEL_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if panel_ptr.is_null() {
        return;
    }
    let panel = unsafe { &*panel_ptr };
    let Some(lock) = STATE.get() else {
        return;
    };
    let Ok(mut g) = lock.lock() else {
        return;
    };

    if g.tick % 5 == 0 && !is_active_toast_slot(&g.slot_token) {
        stop_app_loop(panel);
        return;
    }

    g.tick += 1;
    match g.phase {
        0 => {
            let t = (g.tick as f64 / 6.0).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - t) * (1.0 - t);
            let cur_x = g.target_x + (1.0 - ease) * 24.0;
            unsafe {
                let _: () = msg_send![panel, setFrameOrigin: point(cur_x.round(), g.target_y)];
                let _: () = msg_send![panel, setAlphaValue: ease];
            }
            if g.tick >= 6 {
                g.phase = 1;
                g.tick = 0;
            }
        }
        1 => {
            if g.tick >= 284 {
                g.phase = 2;
                g.tick = 0;
            }
        }
        2 => {
            let t = (g.tick as f64 / 9.0).clamp(0.0, 1.0);
            unsafe {
                let _: () = msg_send![panel, setAlphaValue: (1.0 - t).max(0.0)];
            }
            if g.tick >= 9 {
                g.phase = 3;
                stop_app_loop(panel);
            }
        }
        _ => {}
    }
}

fn ensure_toast_classes() -> &'static ToastClasses {
    CLASSES.get_or_init(|| {
        let timer = match ClassBuilder::new(c"GeminiUnboxToastTimerV3", class!(NSObject)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(onToastTick:),
                        on_toast_tick
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiUnboxToastTimerV3").unwrap_or(class!(NSObject)),
        };

        let btn = match ClassBuilder::new(c"GeminiUnboxToastBtnV3", class!(NSView)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(acceptsFirstMouse:),
                        btn_accepts_first_mouse
                            as unsafe extern "C-unwind" fn(
                                *const AnyObject,
                                Sel,
                                *mut AnyObject,
                            ) -> Bool,
                    );
                    b.add_method(
                        sel!(mouseUp:),
                        btn_mouse_up
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiUnboxToastBtnV3").unwrap_or(class!(NSView)),
        };

        ToastClasses { timer, btn }
    })
}

fn replace_prior_toast_pid() {
    let pid_path = toast_pid_path();
    if let Ok(raw) = fs::read_to_string(&pid_path)
        && let Ok(old_pid) = raw.trim().parse::<i32>()
        && old_pid > 1
        && old_pid as u32 != std::process::id()
    {
        unsafe {
            let _ = libc::kill(old_pid, libc::SIGTERM);
        }
    }
    if let Some(parent) = pid_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&pid_path, format!("{}\n", std::process::id()));
}

pub fn run_macos_toast(title: &str, body: &str, action_update: bool) -> Result<(), String> {
    if !is_macos_aqua_session() {
        return Ok(());
    }
    let slot_token = claim_active_toast_slot();
    replace_prior_toast_pid();

    let res = autoreleasepool(|_| -> Result<(), String> {
        let app = shared_app();
        set_accessory_activation_policy(&app);

        let vis = main_or_primary_visible_frame();
        let target_x = (vis.origin.x + vis.size.width - TOAST_W - 16.0).round();
        let target_y = (vis.origin.y + vis.size.height - TOAST_H - 12.0).round();
        let init_frame = rect(target_x + 24.0, target_y, TOAST_W, TOAST_H);

        let panel = create_non_activating_panel(init_frame, 25, (1 << 0) | (1 << 4) | (1 << 6))
            .ok_or_else(|| "failed creating toast NSPanel".to_string())?;
        unsafe {
            let _: () = msg_send![&panel, setAlphaValue: 0.0f64];
        }

        let dark = is_dark_mode(&app);
        let classes = ensure_toast_classes();
        let mut buttons = Vec::new();

        let root = make_layer_view(class!(NSView), rect(0.0, 0.0, TOAST_W, TOAST_H));
        if let Some(r_layer) = view_layer(&root) {
            set_layer_corner_radius(&r_layer, 15.0);
            let (bg, border) = if dark {
                ((0.140, 0.150, 0.176, 0.96), (0.290, 0.310, 0.355, 0.90))
            } else {
                ((0.990, 0.992, 0.998, 0.97), (0.820, 0.840, 0.878, 0.95))
            };
            set_layer_bg(&r_layer, bg);
            set_layer_border(&r_layer, 1.0, border);
        }

        let fg_primary = srgb(if dark {
            (0.965, 0.972, 0.985, 1.0)
        } else {
            (0.085, 0.110, 0.165, 1.0)
        });
        let fg_muted = srgb(if dark {
            (0.650, 0.680, 0.735, 1.0)
        } else {
            (0.400, 0.435, 0.495, 1.0)
        });
        let white_fg = srgb((1.0, 1.0, 1.0, 1.0));
        let blue_rgba = if dark {
            (0.055, 0.518, 1.0, 1.0)
        } else {
            (0.0, 0.478, 1.0, 1.0)
        };

        let badge = make_layer_view(class!(NSView), rect(14.0, 18.0, 36.0, 36.0));
        if let Some(b_layer) = view_layer(&badge) {
            set_layer_corner_radius(&b_layer, 9.0);
            set_layer_bg(&b_layer, blue_rgba);
        }
        let f_glyph = sys_font(17.0, 0.40);
        let glyph = make_label(
            rect(0.0, 7.0, 36.0, 22.0),
            "◆",
            &f_glyph,
            &white_fg,
            ALIGN_CENTER,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        add_subview(&badge, &glyph);
        add_subview(&root, &badge);

        let text_w = if action_update { 202.0 } else { 256.0 };
        let f_title = sys_font(12.8, 0.36);
        let f_body = sys_font(11.2, 0.0);
        let title_lbl = make_label(
            rect(60.0, 40.0, text_w, 18.0),
            title,
            &f_title,
            &fg_primary,
            ALIGN_LEFT,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        let body_lbl = make_label(
            rect(60.0, 10.0, text_w, 28.0),
            body,
            &f_body,
            &fg_muted,
            ALIGN_LEFT,
            false,
            LINE_BREAK_WORD_WRAP,
        );
        add_subview(&root, &title_lbl);
        add_subview(&root, &body_lbl);

        if action_update {
            let up_btn = make_layer_view(classes.btn, rect(268.0, 23.0, 50.0, 25.0));
            if let Some(u_layer) = view_layer(&up_btn) {
                set_layer_corner_radius(&u_layer, 8.0);
                set_layer_bg(&u_layer, blue_rgba);
            }
            let f_up = sys_font(11.3, 0.30);
            let u_lbl = make_label(
                rect(0.0, 4.0, 50.0, 16.0),
                "更新",
                &f_up,
                &white_fg,
                ALIGN_CENTER,
                true,
                LINE_BREAK_TRUNCATE_TAIL,
            );
            add_subview(&up_btn, &u_lbl);
            buttons.push((
                Retained::as_ptr(&up_btn) as usize,
                ToastBtnAction::TriggerUpdate,
            ));
            add_subview(&root, &up_btn);
        }

        let close_btn = alloc_init_frame(classes.btn, rect(322.0, 48.0, 18.0, 18.0));
        let f_close = sys_font(13.0, 0.25);
        let close_lbl = make_label(
            rect(0.0, 1.0, 18.0, 16.0),
            "×",
            &f_close,
            &fg_muted,
            ALIGN_CENTER,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        add_subview(&close_btn, &close_lbl);
        buttons.push((
            Retained::as_ptr(&close_btn) as usize,
            ToastBtnAction::Dismiss,
        ));
        add_subview(&root, &close_btn);

        unsafe {
            let _: () = msg_send![&panel, setContentView: &*root];
        }
        PANEL_PTR.store(Retained::as_ptr(&panel) as usize, Ordering::SeqCst);
        let _ = STATE.set(Mutex::new(ToastGlobal {
            slot_token: slot_token.clone(),
            target_x,
            target_y,
            phase: 0,
            tick: 0,
            buttons,
        }));

        let timer_target: Retained<AnyObject> = unsafe { msg_send![classes.timer, new] };
        let timer: Retained<AnyObject> = unsafe {
            msg_send![
                class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.03f64,
                target: &*timer_target,
                selector: sel!(onToastTick:),
                userInfo: None::<&AnyObject>,
                repeats: true
            ]
        };

        unsafe {
            let _: () = msg_send![&panel, orderFrontRegardless];
            let _: () = msg_send![&app, run];
            let _: () = msg_send![&timer, invalidate];
        }
        PANEL_PTR.store(0, Ordering::SeqCst);
        Ok(())
    });

    if is_active_toast_slot(&slot_token) {
        let _ = fs::remove_file(toast_pid_path());
    }
    res
}
