//! Layer 3: Focus-preserving, auto-dismissing native macOS desktop toast (`NSPanel`)
//! — **Dynamic Prism Island (`灵动星岛`)** stream banner.
//!
//! Features:
//! - Obsidian HUD `NSVisualEffectView` frosted glass + 18pt continuous squircle curvature + top specular rim.
//! - Semantic 3D gradient Prism Gem icon (`◆` Brand / `✓` Installed / `!` Error) with breathing pulse when updating.
//! - 120Hz QuartzCore GPU `CASpringAnimation` slide-in + smooth glide-out (zero `setFrame:` resize stutter).
//! - Bottom `2.5pt` glowing cyan-indigo stream progress bar (`CAGradientLayer`).
//! - `NSTrackingArea` **Hover-to-Pause**: hovering freezes the countdown and displays `"已暂停"`,
//!   resuming seamlessly when the cursor leaves.
//! - In-place seamless transition when clicking `[更新]` (`"正在核验 SHA-256 并后台热更新…"`).

use super::kit::{
    ALIGN_CENTER, ALIGN_LEFT, LINE_BREAK_TRUNCATE_TAIL, LINE_BREAK_WORD_WRAP, PrismPalette, Rgba,
    add_subview, animate_layer_slide_x, attach_hover_tracking, create_non_activating_panel,
    is_dark_mode, main_or_primary_visible_frame, make_gradient_layer, make_label, make_layer_view,
    make_prism_badge, make_prism_glass_shell, point, rect, set_accessory_activation_policy,
    set_layer_bg, set_layer_border, set_layer_corner_radius, shared_app, srgb, stop_app_loop,
    sys_font, view_layer,
};
use crate::exec::is_macos_aqua_session;
use crate::paths::config_dir;
use crate::ui::{claim_active_toast_slot, is_active_toast_slot};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSString, ns_string};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const TOAST_W: f64 = 386.0;
const TOAST_H: f64 = 82.0;
const STAGE_PAD_RIGHT: f64 = 28.0;
const BAR_MAX_W: f64 = TOAST_W - 24.0;
const HOLD_TOTAL_TICKS: u32 = 440; // ~11.0s at 25ms/tick (freezes indefinitely while hovered)

#[derive(Copy, Clone, PartialEq, Eq)]
enum ToastBtnAction {
    TriggerUpdate,
    Dismiss,
}

struct ToastBtnEntry {
    addr: usize,
    action: ToastBtnAction,
    rest_bg: Rgba,
    hover_bg: Rgba,
}

struct ToastGlobal {
    slot_token: String,
    phase: u8,
    tick: u32,
    hovered: bool,
    updating_in_place: bool,
    glass_root_addr: usize,
    bar_grad_addr: usize,
    pause_pill_addr: usize,
    title_lbl_addr: usize,
    body_lbl_addr: usize,
    update_btn_addr: usize,
    buttons: Vec<ToastBtnEntry>,
}

struct ToastClasses {
    timer: &'static AnyClass,
    root_hover: &'static AnyClass,
    btn: &'static AnyClass,
}

static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
static STATE: OnceLock<Mutex<ToastGlobal>> = OnceLock::new();
static CLASSES: OnceLock<ToastClasses> = OnceLock::new();

fn toast_pid_path() -> PathBuf {
    config_dir().join("toast.pid")
}

fn classify_toast_style(title: &str) -> (&'static str, PrismPalette) {
    if title.contains("失败") || title.contains("错误") {
        ("!", PrismPalette::Warning)
    } else if title.contains("已更新") || title.contains("已自动更新") || title.contains("完成")
    {
        ("✓", PrismPalette::Success)
    } else {
        ("◆", PrismPalette::Brand)
    }
}

unsafe extern "C-unwind" fn accepts_first_mouse(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn toast_mouse_entered(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
    {
        g.hovered = true;
        if g.pause_pill_addr != 0 && !g.updating_in_place {
            let pill = unsafe { &*(g.pause_pill_addr as *const AnyObject) };
            unsafe {
                let _: () = msg_send![pill, setHidden: false];
            }
        }
    }
}

unsafe extern "C-unwind" fn toast_mouse_exited(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
    {
        g.hovered = false;
        if g.pause_pill_addr != 0 {
            let pill = unsafe { &*(g.pause_pill_addr as *const AnyObject) };
            unsafe {
                let _: () = msg_send![pill, setHidden: true];
            }
        }
    }
}

unsafe extern "C-unwind" fn btn_mouse_entered(
    this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    let addr = this as usize;
    if let Some(lock) = STATE.get()
        && let Ok(g) = lock.lock()
        && let Some(entry) = g.buttons.iter().find(|b| b.addr == addr)
        && let Some(layer) = view_layer(unsafe { &*this })
    {
        set_layer_bg(&layer, entry.hover_bg);
    }
}

unsafe extern "C-unwind" fn btn_mouse_exited(
    this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    let addr = this as usize;
    if let Some(lock) = STATE.get()
        && let Ok(g) = lock.lock()
        && let Some(entry) = g.buttons.iter().find(|b| b.addr == addr)
        && let Some(layer) = view_layer(unsafe { &*this })
    {
        set_layer_bg(&layer, entry.rest_bg);
    }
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
            .find(|b| b.addr == this_addr)
            .map(|b| b.action)
    {
        match act {
            ToastBtnAction::TriggerUpdate => {
                if !g.updating_in_place {
                    let _ = crate::update::spawn_ui_update_now();
                    g.updating_in_place = true;
                    g.hovered = false;
                    g.phase = 1;
                    g.tick = HOLD_TOTAL_TICKS.saturating_sub(56);
                    unsafe {
                        if g.pause_pill_addr != 0 {
                            let pill = &*(g.pause_pill_addr as *const AnyObject);
                            let _: () = msg_send![pill, setHidden: true];
                        }
                        if g.title_lbl_addr != 0 {
                            let t_lbl = &*(g.title_lbl_addr as *const AnyObject);
                            let ns = NSString::from_str("正在核验 SHA-256 并后台热更新…");
                            let _: () = msg_send![t_lbl, setStringValue: &*ns];
                        }
                        if g.body_lbl_addr != 0 {
                            let b_lbl = &*(g.body_lbl_addr as *const AnyObject);
                            let ns =
                                NSString::from_str("更新完成后伴随胶囊与守护进程将自动无感重载");
                            let _: () = msg_send![b_lbl, setStringValue: &*ns];
                        }
                        if g.update_btn_addr != 0 {
                            let u_btn = &*(g.update_btn_addr as *const AnyObject);
                            let _: () = msg_send![u_btn, setHidden: true];
                        }
                    }
                }
            }
            ToastBtnAction::Dismiss => {
                begin_glide_out(&mut g);
            }
        }
    }
}

fn begin_glide_out(g: &mut ToastGlobal) {
    if g.phase == 2 {
        return;
    }
    g.phase = 2;
    g.tick = 0;
    if g.glass_root_addr != 0 {
        let glass = unsafe { &*(g.glass_root_addr as *const AnyObject) };
        if let Some(gl) = view_layer(glass) {
            unsafe {
                let fade: Retained<AnyObject> = msg_send![
                    class!(CABasicAnimation),
                    animationWithKeyPath: ns_string!("opacity")
                ];
                let from_n: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 1.0f64];
                let to_n: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 0.0f64];
                let _: () = msg_send![&fade, setFromValue: &*from_n];
                let _: () = msg_send![&fade, setToValue: &*to_n];
                let _: () = msg_send![&fade, setDuration: 0.18f64];
                let _: () = msg_send![&fade, setRemovedOnCompletion: false];
                let _: () = msg_send![&gl, setOpacity: 0.0f32];
                let _: () = msg_send![&gl, addAnimation: &*fade, forKey: ns_string!("toastOut")];
            }
        }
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
    autoreleasepool(|_| {
        let Some(lock) = STATE.get() else {
            return;
        };
        let Ok(mut g) = lock.lock() else {
            return;
        };

        if g.tick % 6 == 0 && !is_active_toast_slot(&g.slot_token) {
            stop_app_loop(panel);
            return;
        }

        match g.phase {
            1 => {
                if !g.hovered || g.updating_in_place {
                    g.tick += 1;
                }
                let rem = 1.0 - (g.tick as f64 / HOLD_TOTAL_TICKS as f64).clamp(0.0, 1.0);
                if g.bar_grad_addr != 0 {
                    let grad = unsafe { &*(g.bar_grad_addr as *const AnyObject) };
                    let cur_w = (BAR_MAX_W * rem).max(0.0);
                    unsafe {
                        let _: () = msg_send![class!(CATransaction), begin];
                        let _: () = msg_send![class!(CATransaction), setDisableActions: true];
                        let _: () = msg_send![grad, setFrame: rect(0.0, 0.0, cur_w, 2.5)];
                        let _: () = msg_send![class!(CATransaction), commit];
                    }
                }
                if g.tick >= HOLD_TOTAL_TICKS {
                    begin_glide_out(&mut g);
                }
            }
            2 => {
                g.tick += 1;
                if g.tick >= 8 {
                    g.phase = 3;
                    stop_app_loop(panel);
                }
            }
            _ => {}
        }
    });
}

fn ensure_toast_classes() -> &'static ToastClasses {
    CLASSES.get_or_init(|| {
        let timer = match ClassBuilder::new(c"GeminiUnboxToastTimerV5", class!(NSObject)) {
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
            None => AnyClass::get(c"GeminiUnboxToastTimerV5").unwrap_or(class!(NSObject)),
        };

        let root_hover = match ClassBuilder::new(c"GeminiUnboxToastRootV5", class!(NSView)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(acceptsFirstMouse:),
                        accepts_first_mouse
                            as unsafe extern "C-unwind" fn(
                                *const AnyObject,
                                Sel,
                                *mut AnyObject,
                            ) -> Bool,
                    );
                    b.add_method(
                        sel!(mouseEntered:),
                        toast_mouse_entered
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseExited:),
                        toast_mouse_exited
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiUnboxToastRootV5").unwrap_or(class!(NSView)),
        };

        let btn = match ClassBuilder::new(c"GeminiUnboxToastBtnV5", class!(NSView)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(acceptsFirstMouse:),
                        accepts_first_mouse
                            as unsafe extern "C-unwind" fn(
                                *const AnyObject,
                                Sel,
                                *mut AnyObject,
                            ) -> Bool,
                    );
                    b.add_method(
                        sel!(mouseEntered:),
                        btn_mouse_entered
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseExited:),
                        btn_mouse_exited
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseUp:),
                        btn_mouse_up
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiUnboxToastBtnV5").unwrap_or(class!(NSView)),
        };

        ToastClasses {
            timer,
            root_hover,
            btn,
        }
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
        let stage_w = TOAST_W + STAGE_PAD_RIGHT;
        let target_x = (vis.origin.x + vis.size.width - TOAST_W - 16.0).round();
        let target_y = (vis.origin.y + vis.size.height - TOAST_H - 12.0).round();
        let panel_frame = rect(target_x, target_y, stage_w, TOAST_H);

        let panel =
            create_non_activating_panel(panel_frame, 25, (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8))
                .ok_or_else(|| "failed creating toast NSPanel".to_string())?;

        let dark = is_dark_mode(&app);
        let classes = ensure_toast_classes();
        let mut buttons = Vec::new();

        let stage = make_layer_view(class!(NSView), rect(0.0, 0.0, stage_w, TOAST_H));
        if let Some(st_layer) = view_layer(&stage) {
            unsafe {
                let _: () = msg_send![&st_layer, setMasksToBounds: false];
            }
        }

        let (glass_root, _) = make_prism_glass_shell(rect(0.0, 0.0, TOAST_W, TOAST_H), dark, 18.0);
        let hover_surf = make_layer_view(classes.root_hover, rect(0.0, 0.0, TOAST_W, TOAST_H));
        attach_hover_tracking(&hover_surf);

        let fg_primary = srgb(if dark {
            (0.985, 0.990, 1.0, 1.0)
        } else {
            (0.060, 0.090, 0.155, 1.0)
        });
        let fg_muted = srgb(if dark {
            (0.640, 0.685, 0.770, 1.0)
        } else {
            (0.385, 0.425, 0.505, 1.0)
        });
        let white_fg = srgb((1.0, 1.0, 1.0, 1.0));

        // 1. 3D Prism Badge Icon (left)
        let (glyph, palette) = classify_toast_style(title);
        let badge = make_prism_badge(
            rect(14.0, 22.0, 38.0, 38.0),
            11.5,
            glyph,
            17.0,
            action_update,
            palette,
        );
        add_subview(&hover_surf, &badge);

        // 2. Title + Hover-Paused Pill + Subtitle Body
        let text_w = if action_update { 230.0 } else { 290.0 };
        let f_title = sys_font(13.0, 0.44);
        let f_body = sys_font(11.2, 0.10);
        let title_lbl = make_label(
            rect(64.0, 48.0, text_w, 19.0),
            title,
            &f_title,
            &fg_primary,
            ALIGN_LEFT,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        let body_lbl = make_label(
            rect(64.0, 13.0, text_w, 31.0),
            body,
            &f_body,
            &fg_muted,
            ALIGN_LEFT,
            false,
            LINE_BREAK_WORD_WRAP,
        );
        add_subview(&hover_surf, &title_lbl);
        add_subview(&hover_surf, &body_lbl);

        // Hover-paused micro-pill (top-right next to close button, hidden by default)
        let pause_pill = make_layer_view(class!(NSView), rect(TOAST_W - 84.0, 55.0, 50.0, 16.0));
        if let Some(pl) = view_layer(&pause_pill) {
            set_layer_corner_radius(&pl, 6.0);
            set_layer_bg(
                &pl,
                if dark {
                    (1.0, 1.0, 1.0, 0.13)
                } else {
                    (0.06, 0.10, 0.18, 0.08)
                },
            );
        }
        let pause_lbl = make_label(
            rect(0.0, 1.0, 50.0, 14.0),
            "已暂停",
            &sys_font(9.6, 0.30),
            &fg_muted,
            ALIGN_CENTER,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        add_subview(&pause_pill, &pause_lbl);
        unsafe {
            let _: () = msg_send![&pause_pill, setHidden: true];
        }
        add_subview(&hover_surf, &pause_pill);

        // 3. Optional 1-Click Update Pill Button
        let mut update_btn_addr = 0usize;
        if action_update {
            let u_rest = (0.145, 0.388, 0.922, 1.0);
            let u_hover = (0.231, 0.510, 0.965, 1.0);
            let up_btn = make_layer_view(classes.btn, rect(302.0, 26.0, 56.0, 27.0));
            attach_hover_tracking(&up_btn);
            if let Some(u_layer) = view_layer(&up_btn) {
                set_layer_corner_radius(&u_layer, 13.5);
                set_layer_bg(&u_layer, u_rest);
                set_layer_border(&u_layer, 0.5, (0.72, 0.85, 1.0, 0.48));
            }
            let f_up = sys_font(11.4, 0.40);
            let u_lbl = make_label(
                rect(0.0, 5.5, 56.0, 16.0),
                "更新",
                &f_up,
                &white_fg,
                ALIGN_CENTER,
                true,
                LINE_BREAK_TRUNCATE_TAIL,
            );
            add_subview(&up_btn, &u_lbl);
            update_btn_addr = Retained::as_ptr(&up_btn) as usize;
            buttons.push(ToastBtnEntry {
                addr: update_btn_addr,
                action: ToastBtnAction::TriggerUpdate,
                rest_bg: u_rest,
                hover_bg: u_hover,
            });
            add_subview(&hover_surf, &up_btn);
        }

        // 4. Close Button (top-right)
        let c_rest = (1.0, 1.0, 1.0, 0.0);
        let c_hover = if dark {
            (1.0, 1.0, 1.0, 0.14)
        } else {
            (0.06, 0.10, 0.18, 0.10)
        };
        let close_btn = make_layer_view(classes.btn, rect(TOAST_W - 28.0, 53.0, 20.0, 20.0));
        attach_hover_tracking(&close_btn);
        if let Some(cl) = view_layer(&close_btn) {
            set_layer_corner_radius(&cl, 10.0);
            set_layer_bg(&cl, c_rest);
        }
        let f_close = sys_font(13.0, 0.28);
        let close_lbl = make_label(
            rect(0.0, 2.0, 20.0, 16.0),
            "×",
            &f_close,
            &fg_muted,
            ALIGN_CENTER,
            true,
            LINE_BREAK_TRUNCATE_TAIL,
        );
        add_subview(&close_btn, &close_lbl);
        buttons.push(ToastBtnEntry {
            addr: Retained::as_ptr(&close_btn) as usize,
            action: ToastBtnAction::Dismiss,
            rest_bg: c_rest,
            hover_bg: c_hover,
        });
        add_subview(&hover_surf, &close_btn);

        // 5. Bottom 2.5pt Glowing Stream Countdown Bar
        let bar_track = make_layer_view(class!(NSView), rect(12.0, 2.5, BAR_MAX_W, 2.5));
        let mut bar_grad_addr = 0usize;
        if let Some(tl) = view_layer(&bar_track) {
            set_layer_corner_radius(&tl, 1.25);
            set_layer_bg(
                &tl,
                if dark {
                    (1.0, 1.0, 1.0, 0.08)
                } else {
                    (0.06, 0.10, 0.18, 0.07)
                },
            );
            let grad = make_gradient_layer(
                rect(0.0, 0.0, BAR_MAX_W, 2.5),
                &[(0.220, 0.741, 0.973, 0.95), (0.506, 0.549, 0.973, 0.95)],
                point(0.0, 0.5),
                point(1.0, 0.5),
                1.25,
            );
            bar_grad_addr = Retained::as_ptr(&grad) as usize;
            unsafe {
                let _: () = msg_send![&tl, addSublayer: &*grad];
            }
        }
        add_subview(&hover_surf, &bar_track);

        add_subview(&glass_root, &hover_surf);
        add_subview(&stage, &glass_root);
        unsafe {
            let _: () = msg_send![&panel, setContentView: &*stage];
        }

        let glass_root_addr = Retained::as_ptr(&glass_root) as usize;
        PANEL_PTR.store(Retained::as_ptr(&panel) as usize, Ordering::SeqCst);
        let _ = STATE.set(Mutex::new(ToastGlobal {
            slot_token: slot_token.clone(),
            phase: 1,
            tick: 0,
            hovered: false,
            updating_in_place: false,
            glass_root_addr,
            bar_grad_addr,
            pause_pill_addr: Retained::as_ptr(&pause_pill) as usize,
            title_lbl_addr: Retained::as_ptr(&title_lbl) as usize,
            body_lbl_addr: Retained::as_ptr(&body_lbl) as usize,
            update_btn_addr,
            buttons,
        }));

        let timer_target: Retained<AnyObject> = unsafe { msg_send![classes.timer, new] };
        let timer: Retained<AnyObject> = unsafe {
            msg_send![
                class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.025f64,
                target: &*timer_target,
                selector: sel!(onToastTick:),
                userInfo: None::<&AnyObject>,
                repeats: true
            ]
        };

        unsafe {
            let _: () = msg_send![&panel, orderFrontRegardless];
            let _: () = msg_send![&panel, invalidateShadow];
        }
        // 120Hz QuartzCore GPU spring slide-in from right (+26pt -> 0) + crisp fade-in
        if let Some(gl) = view_layer(&glass_root) {
            animate_layer_slide_x(&gl, -26.0, 0.30);
            unsafe {
                let fade: Retained<AnyObject> = msg_send![
                    class!(CABasicAnimation),
                    animationWithKeyPath: ns_string!("opacity")
                ];
                let from_n: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 0.0f64];
                let to_n: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 1.0f64];
                let _: () = msg_send![&fade, setFromValue: &*from_n];
                let _: () = msg_send![&fade, setToValue: &*to_n];
                let _: () = msg_send![&fade, setDuration: 0.16f64];
                let _: () = msg_send![&gl, addAnimation: &*fade, forKey: ns_string!("toastIn")];
            }
        }

        unsafe {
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
