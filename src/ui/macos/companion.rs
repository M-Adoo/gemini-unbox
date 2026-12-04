//! Layer 3: Native macOS Apple Silicon Companion Capsule & Settings Console
//! — **Dynamic Prism Island (`灵动星岛`)** architecture (`objc2` + `AppKit` + `QuartzCore`).
//!
//! Features:
//! - **Obsidian HUD Glass Material**: `NSVisualEffectView` live behind-window blur + specular top rim.
//! - **Crisp Breathing Prism Capsule**: Glowing blue-violet `◆` gem with real-time command pulse ring,
//!   AppKit `fittingSize`-measured `Unbox` wordmark (never truncated), actionable `⚡ N` pending
//!   promotion pill (hidden when 0), Aqua Keychain live dot, and coral-orange `vX.Y.Z ↑` update pill.
//! - **120Hz QuartzCore GPU Spring Transitions**: Single-frame `NSPanel` placement + out-of-process
//!   GPU `CASpringAnimation` anchored to the bottom-right corner (zero `setFrame:` resize stutter).
//! - **3-Tab Segmented Drawer + Inertial `NSScrollView`**: Smooth overlay-scrolled cards for
//!   `⚡ 待提权`, `🛡 白名单`, and `📁 目录环境`, with row hover highlights, hover-revealed
//!   revoke buttons, animated sliding toggle thumb, and `+ 免确认 -> ✓ 已加入` celebration.

use super::kit::{
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, LINE_BREAK_TRUNCATE_MIDDLE, LINE_BREAK_TRUNCATE_TAIL,
    PrismPalette, Rgba, add_subview, alloc_init_frame, animate_badge_flash,
    animate_island_spring_transition, animate_layer_slide_x, attach_hover_tracking,
    create_non_activating_panel, fitting_width, is_dark_mode, make_gradient_layer, make_label,
    make_layer_view, make_prism_badge, make_prism_glass_shell, make_symbol_or_label,
    measure_label_width, mono_font, point, primary_screen_height, rect,
    set_accessory_activation_policy, set_layer_bg, set_layer_border, set_layer_corner_radius,
    set_tooltip, shared_app, size, srgb, stop_app_loop, sys_font, view_layer,
};
use crate::fs_store::ProcessFileLock;
use crate::policy::PolicyConfig;
use crate::ui::companion::{
    CompanionController, CompanionViewModel, DrawerTab, RecentItemStatus, UPDATE_CHECK_TICK_STRIDE,
    UiAction, WorkspaceItemKind, companion_lock_path, companion_pid_path, companion_stop_path,
    load_saved_ui_state, save_anchor_offsets,
};
use crate::ui::geometry::{
    LogicalRect, OriginYAxis, PanelMode, clamp_drag_and_compute_offsets, compute_anchored_rect,
    is_gemini_window_label, is_occluded_by_front_windows,
};
use crate::ui::pick_workspace_folder;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSString, ns_string};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const CAPSULE_H: f64 = 34.0;
const EXPANDED_W: f64 = 382.0;
const EXPANDED_BASE_H: f64 = 424.0;
const EXPANDED_UPD_EXTRA_H: f64 = 44.0;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut AnyObject;
}

#[derive(Copy, Clone, Debug)]
struct HostWindowInfo {
    window_number: isize,
    rect: LogicalRect,
}

#[derive(Copy, Clone)]
struct HoverStyle {
    view_addr: usize,
    rest_bg: Rgba,
    hover_bg: Rgba,
    rest_border: Option<(f64, Rgba)>,
    hover_border: Option<(f64, Rgba)>,
    linked_reveal_addr: Option<usize>,
}

#[derive(Copy, Clone, PartialEq)]
enum TransitionKind {
    None,
    ExpandFromCapsule,
    CollapseToCapsule,
    SwitchTabSlide(f64),
}

#[derive(Copy, Clone)]
struct PendingPromote {
    recent_idx: usize,
    ticks_left: u8,
}

struct CollapsedMetrics {
    brand_w: f64,
    pending_pill_w: f64,
    update_pill_w: f64,
    total_w: f64,
}

impl CollapsedMetrics {
    fn measure(vm: &CompanionViewModel) -> Self {
        if vm.active_cmd_label.is_some() {
            return Self {
                brand_w: 0.0,
                pending_pill_w: 0.0,
                update_pill_w: 0.0,
                total_w: 212.0,
            };
        }
        let f_brand = sys_font(13.0, 0.44);
        let brand_w = measure_label_width("Unbox", &f_brand);

        let pending_pill_w = match vm.collapsed_pending_pill {
            Some(ref p) => {
                let f_p = sys_font(10.8, 0.38);
                (measure_label_width(p, &f_p) + 12.0).max(34.0)
            }
            None => 0.0,
        };

        let update_pill_w = match vm.collapsed_update_pill {
            Some(ref u) => {
                let f_u = sys_font(10.4, 0.42);
                (measure_label_width(u, &f_u) + 14.0).max(52.0)
            }
            None => 0.0,
        };

        // Layout: [8] [20 gem] [7] [brand_w] ([6] [pending_w]) [7] [6 dot] ([8] [update_w]) [11]
        let mut cursor = 8.0 + 20.0 + 7.0 + brand_w;
        if pending_pill_w > 0.0 {
            cursor += 6.0 + pending_pill_w;
        }
        cursor += 7.0 + 6.0;
        if update_pill_w > 0.0 {
            cursor += 8.0 + update_pill_w;
        }
        let total_w = (cursor + 11.0).ceil();

        Self {
            brand_w,
            pending_pill_w,
            update_pill_w,
            total_w,
        }
    }
}

struct MacCompanionGlobal {
    ctrl: CompanionController,
    right_inset: f64,
    bottom_offset: f64,
    locked_win_num: isize,
    last_gem: Option<HostWindowInfo>,
    hidden_by_tracker: bool,
    last_dark: bool,
    drag_start_mouse: NSPoint,
    drag_start_origin: NSPoint,
    dragging_active: bool,
    did_drag: bool,
    drag_click_expand: bool,
    tick_counter: u32,
    action_map: Vec<(usize, UiAction)>,
    hover_map: Vec<HoverStyle>,
    capsule_tint_addr: usize,
    anim_timer_addr: usize,
    pending_promote: Option<PendingPromote>,
    animate_toggle_delta: Option<f64>,
    celebrate_rules_badge: bool,
}

struct CompanionClasses {
    timer_target: &'static AnyClass,
    pill: &'static AnyClass,
    row_card: &'static AnyClass,
    drag: &'static AnyClass,
    sublayer: &'static AnyClass,
    flipped_doc: &'static AnyClass,
}

static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
static ANIM_TARGET_PTR: AtomicUsize = AtomicUsize::new(0);
static PRESSED_PILL_PTR: AtomicUsize = AtomicUsize::new(0);
static STATE: OnceLock<Mutex<MacCompanionGlobal>> = OnceLock::new();
static CLASSES_ONCE: OnceLock<CompanionClasses> = OnceLock::new();

#[inline]
fn to_ns_rect(r: LogicalRect) -> NSRect {
    rect(r.x, r.y, r.w, r.h)
}

#[inline]
fn tab_index(tab: DrawerTab) -> i32 {
    match tab {
        DrawerTab::Recent => 0,
        DrawerTab::Rules => 1,
        DrawerTab::Workspace => 2,
    }
}

fn dimensions_for_vm(vm: &CompanionViewModel) -> (f64, f64) {
    match vm.mode {
        PanelMode::Collapsed => (CollapsedMetrics::measure(vm).total_w, CAPSULE_H),
        PanelMode::Expanded => (
            EXPANDED_W,
            if vm.update_banner.is_some() {
                EXPANDED_BASE_H + EXPANDED_UPD_EXTRA_H
            } else {
                EXPANDED_BASE_H
            },
        ),
    }
}

fn anchored_rect_for_vm(
    vm: &CompanionViewModel,
    right_inset: f64,
    bottom_offset: f64,
    gem: Option<HostWindowInfo>,
) -> LogicalRect {
    let (w, h) = dimensions_for_vm(vm);
    let saved = load_saved_ui_state();
    let fallback = (
        saved.window_x.unwrap_or(960) as f64,
        saved.window_y.unwrap_or(160) as f64,
    );
    compute_anchored_rect(
        OriginYAxis::BottomUp,
        w,
        h,
        right_inset,
        bottom_offset,
        12.0,
        gem.map(|g| g.rect),
        fallback,
    )
}

fn ensure_promote_timer_running(g: &mut MacCompanionGlobal) {
    if g.anim_timer_addr != 0 {
        return;
    }
    let target_ptr = ANIM_TARGET_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if target_ptr.is_null() {
        return;
    }
    let target = unsafe { &*target_ptr };
    let timer: Retained<AnyObject> = unsafe {
        msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 0.020f64,
            target: target,
            selector: sel!(onAnimFrame:),
            userInfo: None::<&AnyObject>,
            repeats: true
        ]
    };
    g.anim_timer_addr = Retained::as_ptr(&timer) as usize;
}

fn stop_promote_timer_if_idle(g: &mut MacCompanionGlobal) {
    if g.pending_promote.is_none() && g.anim_timer_addr != 0 {
        let t_ptr = g.anim_timer_addr as *const AnyObject;
        g.anim_timer_addr = 0;
        unsafe {
            let _: () = msg_send![t_ptr, invalidate];
        }
    }
}

fn dict_number_isize(dict: &AnyObject, key: &NSString) -> Option<isize> {
    unsafe {
        let obj: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: key];
        obj.map(|n| msg_send![&n, integerValue])
    }
}

fn dict_number_f64(dict: &AnyObject, key: &NSString) -> Option<f64> {
    unsafe {
        let obj: Option<Retained<AnyObject>> = msg_send![dict, objectForKey: key];
        obj.map(|n| msg_send![&n, doubleValue])
    }
}

fn scan_onscreen_windows(locked_win_num: isize) -> (Option<HostWindowInfo>, Vec<LogicalRect>) {
    let primary_h = primary_screen_height();

    let Some(info_arr) = (unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(17, 0)) }) else {
        return (None, Vec::new());
    };

    let my_pid = std::process::id() as isize;
    let key_layer = ns_string!("kCGWindowLayer");
    let key_pid = ns_string!("kCGWindowOwnerPID");
    let key_owner = ns_string!("kCGWindowOwnerName");
    let key_num = ns_string!("kCGWindowNumber");
    let key_alpha = ns_string!("kCGWindowAlpha");
    let key_bounds = ns_string!("kCGWindowBounds");
    let key_x = ns_string!("X");
    let key_y = ns_string!("Y");
    let key_w = ns_string!("Width");
    let key_h = ns_string!("Height");

    let count: usize = unsafe { msg_send![&info_arr, count] };
    let mut above_rects = Vec::new();
    let mut found = None;

    for i in 0..count {
        let dict: Retained<AnyObject> = unsafe { msg_send![&info_arr, objectAtIndex: i] };
        if dict_number_isize(&dict, key_pid) == Some(my_pid) {
            continue;
        }
        if dict_number_isize(&dict, key_layer) != Some(0) {
            continue;
        }
        if dict_number_f64(&dict, key_alpha).is_some_and(|a| a < 0.05) {
            continue;
        }
        let bounds: Option<Retained<AnyObject>> =
            unsafe { msg_send![&dict, objectForKey: key_bounds] };
        let Some(bounds) = bounds else {
            continue;
        };
        let cg_w = dict_number_f64(&bounds, key_w).unwrap_or(0.0);
        let cg_h = dict_number_f64(&bounds, key_h).unwrap_or(0.0);
        if cg_w < 200.0 || cg_h < 140.0 {
            continue;
        }
        let cg_x = dict_number_f64(&bounds, key_x).unwrap_or(0.0);
        let cg_y = dict_number_f64(&bounds, key_y).unwrap_or(0.0);
        let lrect = LogicalRect::new(cg_x, primary_h - (cg_y + cg_h), cg_w, cg_h);
        let win_num = dict_number_isize(&dict, key_num).unwrap_or(0);

        if locked_win_num > 0 && win_num == locked_win_num {
            found = Some(HostWindowInfo {
                window_number: win_num,
                rect: lrect,
            });
            break;
        }

        let owner_ns: Option<Retained<NSString>> =
            unsafe { msg_send![&dict, objectForKey: key_owner] };
        let owner = owner_ns.map(|s| s.to_string()).unwrap_or_default();
        if is_gemini_window_label(&owner) {
            if locked_win_num <= 0 && cg_w >= 320.0 && cg_h >= 240.0 {
                found = Some(HostWindowInfo {
                    window_number: win_num,
                    rect: lrect,
                });
                break;
            }
            continue;
        }
        above_rects.push(lrect);
    }

    (found, above_rects)
}

fn single_line_label(
    frame: NSRect,
    text: &str,
    font: &AnyObject,
    color: &AnyObject,
    alignment: usize,
) -> Retained<AnyObject> {
    make_label(
        frame,
        text,
        font,
        color,
        alignment,
        true,
        LINE_BREAK_TRUNCATE_TAIL,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_interactive_pill(
    pill_cls: &AnyClass,
    frame: NSRect,
    radius: f64,
    title: &str,
    rest_bg: Rgba,
    hover_bg: Rgba,
    rest_border: Option<(f64, Rgba)>,
    hover_border: Option<(f64, Rgba)>,
    text_color: &AnyObject,
    font: &AnyObject,
    action: UiAction,
    g: &mut MacCompanionGlobal,
) -> Retained<AnyObject> {
    let pill = make_layer_view(pill_cls, frame);
    attach_hover_tracking(&pill);
    if let Some(layer) = view_layer(&pill) {
        set_layer_corner_radius(&layer, radius);
        set_layer_bg(&layer, rest_bg);
        if let Some((bw, b_rgba)) = rest_border {
            set_layer_border(&layer, bw, b_rgba);
        }
    }
    let lbl = single_line_label(
        rect(
            0.0,
            ((frame.size.height - 16.0) * 0.5).floor(),
            frame.size.width,
            16.0,
        ),
        title,
        font,
        text_color,
        ALIGN_CENTER,
    );
    add_subview(&pill, &lbl);
    let addr = Retained::as_ptr(&pill) as usize;
    g.action_map.push((addr, action));
    g.hover_map.push(HoverStyle {
        view_addr: addr,
        rest_bg,
        hover_bg,
        rest_border,
        hover_border,
        linked_reveal_addr: None,
    });
    pill
}

#[allow(clippy::too_many_arguments)]
fn make_toggle_switch(
    pill_cls: &AnyClass,
    sub_cls: &AnyClass,
    frame: NSRect,
    label_text: &str,
    is_on: bool,
    dark: bool,
    label_color: &AnyObject,
    font: &AnyObject,
    tooltip: &str,
    slide_delta: Option<f64>,
    g: &mut MacCompanionGlobal,
) -> Retained<AnyObject> {
    let toggle = make_layer_view(pill_cls, frame);
    set_tooltip(&toggle, tooltip);

    let track_w = 36.0;
    let track_h = 20.0;
    let track_x = frame.size.width - track_w - 2.0;
    let track_y = ((frame.size.height - track_h) * 0.5).floor();

    let lbl = single_line_label(
        rect(
            0.0,
            ((frame.size.height - 16.0) * 0.5).floor(),
            (track_x - 6.0).max(10.0),
            16.0,
        ),
        label_text,
        font,
        label_color,
        ALIGN_RIGHT,
    );
    add_subview(&toggle, &lbl);

    let track = make_layer_view(sub_cls, rect(track_x, track_y, track_w, track_h));
    if let Some(t_layer) = view_layer(&track) {
        set_layer_corner_radius(&t_layer, track_h * 0.5);
        if is_on {
            let on_rgba = if dark {
                (0.188, 0.820, 0.345, 1.0)
            } else {
                (0.204, 0.780, 0.349, 1.0)
            };
            set_layer_bg(&t_layer, on_rgba);
        } else {
            let (off_bg, off_border) = if dark {
                ((0.220, 0.245, 0.310, 0.85), (0.420, 0.460, 0.560, 0.45))
            } else {
                ((0.820, 0.840, 0.880, 0.90), (0.680, 0.710, 0.770, 0.65))
            };
            set_layer_bg(&t_layer, off_bg);
            set_layer_border(&t_layer, 1.0, off_border);
        }
    }

    let knob_d = 16.0;
    let knob_x = if is_on { track_w - knob_d - 2.0 } else { 2.0 };
    let knob = make_layer_view(sub_cls, rect(knob_x, 2.0, knob_d, knob_d));
    if let Some(k_layer) = view_layer(&knob) {
        set_layer_corner_radius(&k_layer, knob_d * 0.5);
        set_layer_bg(&k_layer, (1.0, 1.0, 1.0, 1.0));
        set_layer_border(&k_layer, 0.5, (0.0, 0.0, 0.0, 0.14));
        if let Some(dx) = slide_delta {
            animate_layer_slide_x(&k_layer, dx, 0.28);
        }
    }
    add_subview(&track, &knob);
    add_subview(&toggle, &track);

    g.action_map.push((
        Retained::as_ptr(&toggle) as usize,
        UiAction::ToggleAutoUpdate,
    ));
    toggle
}

#[allow(clippy::too_many_arguments)]
fn make_drawer_tab(
    pill_cls: &AnyClass,
    sub_cls: &AnyClass,
    frame: NSRect,
    title: &str,
    count: usize,
    is_active: bool,
    celebrate_flash: bool,
    dark: bool,
    tab: DrawerTab,
    g: &mut MacCompanionGlobal,
) -> Retained<AnyObject> {
    let btn = make_layer_view(pill_cls, frame);
    attach_hover_tracking(&btn);

    let (rest_bg, hover_bg, rest_border) = if is_active {
        if dark {
            (
                (0.240, 0.275, 0.380, 0.76),
                (0.275, 0.315, 0.430, 0.85),
                Some((0.8, (0.700, 0.780, 1.0, 0.28))),
            )
        } else {
            (
                (1.0, 1.0, 1.0, 0.96),
                (1.0, 1.0, 1.0, 1.0),
                Some((0.8, (0.08, 0.14, 0.26, 0.10))),
            )
        }
    } else if dark {
        ((1.0, 1.0, 1.0, 0.0), (1.0, 1.0, 1.0, 0.06), None)
    } else {
        ((0.0, 0.0, 0.0, 0.0), (0.05, 0.08, 0.15, 0.05), None)
    };

    if let Some(layer) = view_layer(&btn) {
        set_layer_corner_radius(&layer, 8.5);
        set_layer_bg(&layer, rest_bg);
        if let Some((bw, bc)) = rest_border {
            set_layer_border(&layer, bw, bc);
        }
    }

    let fg = srgb(if is_active {
        if dark {
            (0.985, 0.990, 1.0, 1.0)
        } else {
            (0.065, 0.095, 0.170, 1.0)
        }
    } else if dark {
        (0.650, 0.690, 0.770, 1.0)
    } else {
        (0.380, 0.420, 0.500, 1.0)
    });

    let cnt_str = count.to_string();
    let f_cnt = mono_font(10.2, 0.28);
    let badge_w = (measure_label_width(&cnt_str, &f_cnt) + 8.0).max(18.0);
    let title_w = (frame.size.width - badge_w - 14.0).max(44.0);

    let f_tab = sys_font(11.3, if is_active { 0.38 } else { 0.22 });
    let lbl = single_line_label(
        rect(5.0, 5.0, title_w, 16.0),
        title,
        &f_tab,
        &fg,
        ALIGN_CENTER,
    );
    add_subview(&btn, &lbl);

    let badge = make_layer_view(
        sub_cls,
        rect(frame.size.width - badge_w - 6.0, 5.0, badge_w, 16.0),
    );
    let badge_bg = if is_active {
        if dark {
            (0.320, 0.520, 0.980, 0.34)
        } else {
            (0.145, 0.388, 0.922, 0.15)
        }
    } else if dark {
        (1.0, 1.0, 1.0, 0.10)
    } else {
        (0.06, 0.10, 0.18, 0.07)
    };
    if let Some(b_layer) = view_layer(&badge) {
        set_layer_corner_radius(&b_layer, 8.0);
        set_layer_bg(&b_layer, badge_bg);
        if celebrate_flash {
            animate_badge_flash(&b_layer, badge_bg);
        }
    }
    let cnt_lbl = single_line_label(
        rect(0.0, 1.0, badge_w, 14.0),
        &cnt_str,
        &f_cnt,
        &fg,
        ALIGN_CENTER,
    );
    add_subview(&badge, &cnt_lbl);
    add_subview(&btn, &badge);

    let addr = Retained::as_ptr(&btn) as usize;
    g.action_map.push((addr, UiAction::SwitchTab(tab)));
    g.hover_map.push(HoverStyle {
        view_addr: addr,
        rest_bg,
        hover_bg,
        rest_border,
        hover_border: rest_border,
        linked_reveal_addr: None,
    });
    btn
}

fn rebuild_panel_ui(panel: &AnyObject, g: &mut MacCompanionGlobal, transition: TransitionKind) {
    let app = shared_app();
    let dark = is_dark_mode(&app);
    g.last_dark = dark;
    let classes = ensure_classes();
    g.action_map.clear();
    g.hover_map.clear();
    g.capsule_tint_addr = 0;

    let toggle_dx = g.animate_toggle_delta.take();
    let celebrate_rules = g.celebrate_rules_badge;
    g.celebrate_rules_badge = false;

    let vm = g.ctrl.view_model();
    let target_lrect = anchored_rect_for_vm(&vm, g.right_inset, g.bottom_offset, g.last_gem);
    let (w, h) = (target_lrect.w, target_lrect.h);
    let radius = if vm.mode == PanelMode::Collapsed {
        CAPSULE_H * 0.5
    } else {
        20.0
    };

    // Outer transparent stage view so `glass_root.layer` is a child layer that QuartzCore can
    // animate at native 120Hz ProMotion without WindowServer `setFrame:` resize thrashing.
    let stage = make_layer_view(class!(NSView), rect(0.0, 0.0, w, h));
    if let Some(st_layer) = view_layer(&stage) {
        unsafe {
            let _: () = msg_send![&st_layer, setMasksToBounds: false];
        }
    }

    let (glass_root, glass_tint) = make_prism_glass_shell(rect(0.0, 0.0, w, h), dark, radius);
    let content_wrap = make_layer_view(class!(NSView), rect(0.0, 0.0, w, h));

    let fg_primary = srgb(if dark {
        (0.988, 0.992, 1.0, 1.0)
    } else {
        (0.055, 0.082, 0.148, 1.0)
    });
    let fg_muted = srgb(if dark {
        (0.620, 0.665, 0.755, 1.0)
    } else {
        (0.385, 0.425, 0.505, 1.0)
    });
    let white_fg = srgb((1.0, 1.0, 1.0, 1.0));
    let emerald_fg = srgb(if dark {
        (0.204, 0.827, 0.600, 1.0)
    } else {
        (0.020, 0.588, 0.412, 1.0)
    });
    let blue_text_fg = srgb(if dark {
        (0.680, 0.830, 1.0, 1.0)
    } else {
        (0.090, 0.340, 0.860, 1.0)
    });

    match vm.mode {
        PanelMode::Collapsed => {
            g.drag_click_expand = true;
            g.capsule_tint_addr = Retained::as_ptr(&glass_tint) as usize;

            let surf = alloc_init_frame(classes.drag, rect(0.0, 0.0, w, h));
            attach_hover_tracking(&surf);
            set_tooltip(&surf, &vm.collapsed_hover_tooltip);

            let is_busy = vm.active_cmd_label.is_some();
            let gem = make_prism_badge(
                rect(8.0, 7.0, 20.0, 20.0),
                6.5,
                "◆",
                11.0,
                is_busy,
                PrismPalette::Brand,
            );
            add_subview(&surf, &gem);

            if let Some(ref cmd_lbl) = vm.active_cmd_label {
                let f_cmd = mono_font(11.5, 0.26);
                let lbl = single_line_label(
                    rect(34.0, 8.0, w - 58.0, 18.0),
                    cmd_lbl,
                    &f_cmd,
                    &fg_primary,
                    ALIGN_LEFT,
                );
                add_subview(&surf, &lbl);

                let run_dot = make_layer_view(class!(NSView), rect(w - 17.0, 13.5, 7.0, 7.0));
                if let Some(dl) = view_layer(&run_dot) {
                    set_layer_corner_radius(&dl, 3.5);
                    set_layer_bg(&dl, (0.235, 0.650, 1.0, 1.0));
                }
                add_subview(&surf, &run_dot);
            } else {
                let metrics = CollapsedMetrics::measure(&vm);
                let f_brand = sys_font(13.0, 0.44);
                let brand_lbl = single_line_label(
                    rect(35.0, 8.0, metrics.brand_w, 18.0),
                    "Unbox",
                    &f_brand,
                    &fg_primary,
                    ALIGN_LEFT,
                );
                add_subview(&surf, &brand_lbl);

                let mut cursor_x = 35.0 + metrics.brand_w;

                // Actionable Pending-Promotion Badge (`⚡ N`), shown ONLY when `recent_total > 0`
                if let Some(ref pending_txt) = vm.collapsed_pending_pill {
                    cursor_x += 6.0;
                    let pw = metrics.pending_pill_w;
                    let pending_pill =
                        make_layer_view(classes.sublayer, rect(cursor_x, 7.5, pw, 19.0));
                    if let Some(pl) = view_layer(&pending_pill) {
                        set_layer_corner_radius(&pl, 9.5);
                        let (p_bg, p_bdr) = if dark {
                            ((0.220, 0.480, 0.980, 0.30), (0.480, 0.720, 1.0, 0.52))
                        } else {
                            ((0.145, 0.388, 0.922, 0.14), (0.145, 0.388, 0.922, 0.36))
                        };
                        set_layer_bg(&pl, p_bg);
                        set_layer_border(&pl, 0.8, p_bdr);
                    }
                    let f_p = sys_font(10.8, 0.38);
                    let p_lbl = single_line_label(
                        rect(0.0, 2.0, pw, 15.0),
                        pending_txt,
                        &f_p,
                        &blue_text_fg,
                        ALIGN_CENTER,
                    );
                    add_subview(&pending_pill, &p_lbl);
                    add_subview(&surf, &pending_pill);
                    cursor_x += pw;
                }

                let dot_x = cursor_x + 7.0;
                let aqua_dot = make_layer_view(classes.sublayer, rect(dot_x, 14.0, 6.0, 6.0));
                if let Some(al) = view_layer(&aqua_dot) {
                    set_layer_corner_radius(&al, 3.0);
                    set_layer_bg(
                        &al,
                        if vm.aqua_ready {
                            (0.204, 0.827, 0.600, 1.0)
                        } else {
                            (0.960, 0.620, 0.140, 0.90)
                        },
                    );
                }
                add_subview(&surf, &aqua_dot);
                cursor_x = dot_x + 6.0;

                if let Some(ref upg_text) = vm.collapsed_update_pill {
                    let pill_x = cursor_x + 8.0;
                    let pill_w = metrics.update_pill_w;
                    let upg_pill =
                        make_layer_view(classes.sublayer, rect(pill_x, 7.5, pill_w, 19.0));
                    if let Some(ul) = view_layer(&upg_pill) {
                        let grad = make_gradient_layer(
                            rect(0.0, 0.0, pill_w, 19.0),
                            &[(1.0, 0.420, 0.290, 1.0), (0.976, 0.451, 0.086, 1.0)],
                            point(0.0, 0.5),
                            point(1.0, 0.5),
                            9.5,
                        );
                        unsafe {
                            let _: () = msg_send![&ul, addSublayer: &*grad];
                        }
                    }
                    let f_upg = sys_font(10.4, 0.42);
                    let u_lbl = single_line_label(
                        rect(0.0, 2.0, pill_w, 15.0),
                        upg_text,
                        &f_upg,
                        &white_fg,
                        ALIGN_CENTER,
                    );
                    add_subview(&upg_pill, &u_lbl);
                    add_subview(&surf, &upg_pill);
                }
            }

            add_subview(&content_wrap, &surf);
        }
        PanelMode::Expanded => {
            g.drag_click_expand = false;

            // 1. Header Bar (top 48pt, dynamically measured so zero text ever clips)
            let hdr_y = h - 48.0;
            let drag_hdr = alloc_init_frame(classes.drag, rect(0.0, hdr_y, w - 152.0, 48.0));

            let gem = make_prism_badge(
                rect(15.0, 13.0, 22.0, 22.0),
                7.0,
                "◆",
                12.0,
                g.ctrl.is_busy(),
                PrismPalette::Brand,
            );
            add_subview(&drag_hdr, &gem);

            let f_title = sys_font(14.2, 0.46);
            let title_w = measure_label_width("Unbox", &f_title);
            let brand_lbl = single_line_label(
                rect(44.0, 14.0, title_w, 20.0),
                "Unbox",
                &f_title,
                &fg_primary,
                ALIGN_LEFT,
            );
            add_subview(&drag_hdr, &brand_lbl);

            let ver_x = 44.0 + title_w + 5.0;
            let f_ver = mono_font(11.0, 0.20);
            let ver_w = measure_label_width(vm.version_text, &f_ver);
            let ver_lbl = single_line_label(
                rect(ver_x, 14.0, ver_w, 18.0),
                vm.version_text,
                &f_ver,
                &fg_muted,
                ALIGN_LEFT,
            );
            add_subview(&drag_hdr, &ver_lbl);

            let aqua_txt = if vm.aqua_ready {
                "● Aqua 在线"
            } else {
                "● 独立会话"
            };
            let f_aqua = sys_font(10.2, 0.36);
            let aqua_w = (measure_label_width(aqua_txt, &f_aqua) + 12.0).max(66.0);
            let aqua_x = ver_x + ver_w + 7.0;
            let aqua_badge = make_layer_view(classes.sublayer, rect(aqua_x, 14.5, aqua_w, 19.0));
            if let Some(al) = view_layer(&aqua_badge) {
                set_layer_corner_radius(&al, 9.5);
                if vm.aqua_ready {
                    set_layer_bg(&al, (0.063, 0.725, 0.506, 0.16));
                    set_layer_border(&al, 0.8, (0.204, 0.827, 0.600, 0.36));
                } else {
                    set_layer_bg(&al, (0.960, 0.620, 0.140, 0.16));
                    set_layer_border(&al, 0.8, (0.960, 0.620, 0.140, 0.36));
                }
            }
            let aqua_lbl = single_line_label(
                rect(0.0, 2.0, aqua_w, 15.0),
                aqua_txt,
                &f_aqua,
                if vm.aqua_ready {
                    &emerald_fg
                } else {
                    &fg_muted
                },
                ALIGN_CENTER,
            );
            let _ = fitting_width(&aqua_lbl);
            add_subview(&aqua_badge, &aqua_lbl);
            add_subview(&drag_hdr, &aqua_badge);
            add_subview(&content_wrap, &drag_hdr);

            let f_toggle = sys_font(11.2, 0.26);
            let toggle_auto = make_toggle_switch(
                classes.pill,
                classes.sublayer,
                rect(w - 148.0, h - 36.0, 98.0, 24.0),
                "自动更新",
                vm.auto_update_enabled,
                dark,
                if vm.auto_update_enabled {
                    &fg_primary
                } else {
                    &fg_muted
                },
                &f_toggle,
                vm.auto_update_tooltip,
                toggle_dx,
                g,
            );
            add_subview(&content_wrap, &toggle_auto);

            let f_fold = sys_font(13.5, 0.32);
            let (fold_rest, fold_hover) = if dark {
                ((1.0, 1.0, 1.0, 0.09), (1.0, 1.0, 1.0, 0.18))
            } else {
                ((0.06, 0.10, 0.18, 0.07), (0.06, 0.10, 0.18, 0.14))
            };
            let btn_fold = make_interactive_pill(
                classes.pill,
                rect(w - 41.0, h - 37.0, 26.0, 26.0),
                13.0,
                "−",
                fold_rest,
                fold_hover,
                None,
                None,
                &fg_primary,
                &f_fold,
                UiAction::Collapse,
                g,
            );
            set_tooltip(&btn_fold, "收起为右下角灵动胶囊");
            add_subview(&content_wrap, &btn_fold);

            // 2. Optional Update Banner
            let mut cursor_top = h - 52.0;
            if let Some(ref banner_vm) = vm.update_banner {
                let banner_y = cursor_top - 38.0;
                let banner = make_layer_view(class!(NSView), rect(14.0, banner_y, w - 28.0, 36.0));
                if let Some(b_layer) = view_layer(&banner) {
                    set_layer_corner_radius(&b_layer, 11.0);
                    let (b_bg, b_border) = if dark {
                        ((0.360, 0.175, 0.110, 0.46), (0.980, 0.480, 0.240, 0.48))
                    } else {
                        ((1.0, 0.945, 0.900, 0.92), (0.950, 0.500, 0.250, 0.55))
                    };
                    set_layer_bg(&b_layer, b_bg);
                    set_layer_border(&b_layer, 1.0, b_border);
                }

                let coral_fg = srgb((0.984, 0.520, 0.260, 1.0));
                let shield_ic = make_symbol_or_label(
                    rect(10.0, 9.0, 18.0, 18.0),
                    "checkmark.shield.fill",
                    "🛡",
                    13.0,
                    0.35,
                    &coral_fg,
                );
                add_subview(&banner, &shield_ic);

                let f_banner = sys_font(11.4, 0.28);
                let b_lbl = make_label(
                    rect(32.0, 9.0, w - 146.0, 18.0),
                    &banner_vm.message,
                    &f_banner,
                    &fg_primary,
                    ALIGN_LEFT,
                    true,
                    LINE_BREAK_TRUNCATE_TAIL,
                );
                add_subview(&banner, &b_lbl);
                add_subview(&content_wrap, &banner);

                let f_upg = sys_font(11.2, 0.36);
                let (upg_rest, upg_hover) = if banner_vm.is_updating {
                    ((0.180, 0.340, 0.720, 0.62), (0.180, 0.340, 0.720, 0.62))
                } else {
                    ((0.145, 0.388, 0.922, 1.0), (0.231, 0.510, 0.965, 1.0))
                };
                let btn_upg = make_interactive_pill(
                    classes.pill,
                    rect(w - 96.0, banner_y + 6.0, 74.0, 24.0),
                    12.0,
                    banner_vm.button_title,
                    upg_rest,
                    upg_hover,
                    Some((0.5, (0.65, 0.80, 1.0, 0.45))),
                    Some((0.8, (0.78, 0.88, 1.0, 0.70))),
                    &white_fg,
                    &f_upg,
                    UiAction::TriggerUpdate,
                    g,
                );
                add_subview(&content_wrap, &btn_upg);
                cursor_top = banner_y - 8.0;
            }

            // 3. Segmented 3-Tab Pill Bar
            let seg_y = cursor_top - 32.0;
            let seg_w = w - 28.0;
            let seg_well = make_layer_view(class!(NSView), rect(14.0, seg_y, seg_w, 32.0));
            if let Some(sl) = view_layer(&seg_well) {
                set_layer_corner_radius(&sl, 11.0);
                set_layer_bg(
                    &sl,
                    if dark {
                        (1.0, 1.0, 1.0, 0.065)
                    } else {
                        (0.06, 0.10, 0.18, 0.055)
                    },
                );
            }
            let tab_w = ((seg_w - 8.0) / 3.0).floor();
            let t0 = make_drawer_tab(
                classes.pill,
                classes.sublayer,
                rect(3.0, 3.0, tab_w, 26.0),
                "⚡ 待提权",
                vm.recent_total,
                vm.active_tab == DrawerTab::Recent,
                false,
                dark,
                DrawerTab::Recent,
                g,
            );
            let t1 = make_drawer_tab(
                classes.pill,
                classes.sublayer,
                rect(4.0 + tab_w, 3.0, tab_w, 26.0),
                "🛡 白名单",
                vm.rules_total,
                vm.active_tab == DrawerTab::Rules,
                celebrate_rules,
                dark,
                DrawerTab::Rules,
                g,
            );
            let t2 = make_drawer_tab(
                classes.pill,
                classes.sublayer,
                rect(5.0 + tab_w * 2.0, 3.0, seg_w - 8.0 - tab_w * 2.0, 26.0),
                "📁 目录环境",
                vm.workspace_total,
                vm.active_tab == DrawerTab::Workspace,
                false,
                dark,
                DrawerTab::Workspace,
                g,
            );
            add_subview(&seg_well, &t0);
            add_subview(&seg_well, &t1);
            add_subview(&seg_well, &t2);
            add_subview(&content_wrap, &seg_well);

            // 4. Native Inertial NSScrollView Drawer
            let footer_h = 40.0;
            let scroll_y = footer_h + 6.0;
            let scroll_h = (seg_y - 8.0 - scroll_y).max(120.0);
            let list_w = w - 28.0;

            let sv = make_layer_view(class!(NSScrollView), rect(14.0, scroll_y, list_w, scroll_h));
            unsafe {
                let _: () = msg_send![&sv, setDrawsBackground: false];
                let _: () = msg_send![&sv, setHasVerticalScroller: true];
                let _: () = msg_send![&sv, setAutohidesScrollers: true];
                let _: () = msg_send![&sv, setScrollerStyle: 1isize];
                let clip: Retained<AnyObject> = msg_send![&sv, contentView];
                let _: () = msg_send![&clip, setDrawsBackground: false];
            }

            let row_h = 46.0;
            let row_gap = 6.0;
            let item_count = match vm.active_tab {
                DrawerTab::Recent => vm.drawer_recent.len(),
                DrawerTab::Rules => vm.drawer_rules.len(),
                DrawerTab::Workspace => vm.drawer_workspace.len(),
            };
            let doc_h = if item_count == 0 {
                scroll_h
            } else {
                ((item_count as f64) * (row_h + row_gap) + 4.0).max(scroll_h)
            };
            let doc_view = alloc_init_frame(classes.flipped_doc, rect(0.0, 0.0, list_w, doc_h));

            let (card_rest, card_hover, card_border) = if dark {
                (
                    (1.0, 1.0, 1.0, 0.052),
                    (1.0, 1.0, 1.0, 0.098),
                    (1.0, 1.0, 1.0, 0.085),
                )
            } else {
                (
                    (1.0, 1.0, 1.0, 0.68),
                    (1.0, 1.0, 1.0, 0.95),
                    (0.06, 0.10, 0.18, 0.075),
                )
            };

            let f_cmd = mono_font(11.6, 0.22);
            let f_sub = sys_font(10.4, 0.12);
            let f_pill_btn = sys_font(11.0, 0.34);
            let f_del = sys_font(13.0, 0.28);

            if item_count == 0 {
                let empty_card = make_layer_view(
                    class!(NSView),
                    rect(0.0, ((scroll_h - 94.0) * 0.42).max(8.0), list_w, 94.0),
                );
                if let Some(el) = view_layer(&empty_card) {
                    set_layer_corner_radius(&el, 12.0);
                    set_layer_bg(&el, card_rest);
                    set_layer_border(&el, 1.0, card_border);
                }
                let (sym, fb, headline, subline) = match vm.active_tab {
                    DrawerTab::Recent => (
                        "sparkles",
                        "✨",
                        "暂无待提权的手动命令",
                        "首次通过官方确认卡片允许后会自动记录在此，支持一键免确认",
                    ),
                    DrawerTab::Rules => (
                        "checkmark.shield",
                        "🛡",
                        "尚未配置免确认白名单",
                        "在「待提权」抽屉点击 + 免确认，或通过 CLI allow 添加规则",
                    ),
                    DrawerTab::Workspace => (
                        "folder.badge.plus",
                        "📁",
                        "尚未添加授权工作区目录",
                        "点击右下角「+ 授权目录」选择项目目录，即刻解锁宿主机工具链",
                    ),
                };
                let ic = make_symbol_or_label(
                    rect((list_w - 22.0) * 0.5, 62.0, 22.0, 22.0),
                    sym,
                    fb,
                    16.0,
                    0.30,
                    &fg_muted,
                );
                let h_lbl = single_line_label(
                    rect(16.0, 36.0, list_w - 32.0, 18.0),
                    headline,
                    &sys_font(12.0, 0.32),
                    &fg_primary,
                    ALIGN_CENTER,
                );
                let s_lbl = single_line_label(
                    rect(16.0, 14.0, list_w - 32.0, 16.0),
                    subline,
                    &f_sub,
                    &fg_muted,
                    ALIGN_CENTER,
                );
                add_subview(&empty_card, &ic);
                add_subview(&empty_card, &h_lbl);
                add_subview(&empty_card, &s_lbl);
                add_subview(&doc_view, &empty_card);
            } else {
                match vm.active_tab {
                    DrawerTab::Recent => {
                        for (pos, item) in vm.drawer_recent.iter().enumerate() {
                            let y = 2.0 + (pos as f64) * (row_h + row_gap);
                            let card =
                                make_layer_view(classes.row_card, rect(0.0, y, list_w, row_h));
                            attach_hover_tracking(&card);
                            set_tooltip(&card, &item.tooltip);
                            if let Some(cl) = view_layer(&card) {
                                set_layer_corner_radius(&cl, 11.0);
                                set_layer_bg(&cl, card_rest);
                                set_layer_border(&cl, 1.0, card_border);
                            }

                            let cmd_lbl = make_label(
                                rect(12.0, 23.0, list_w - 126.0, 17.0),
                                &item.command,
                                &f_cmd,
                                &fg_primary,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            let sub_lbl = make_label(
                                rect(12.0, 6.0, list_w - 126.0, 15.0),
                                &item.subtitle,
                                &f_sub,
                                &fg_muted,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            add_subview(&card, &cmd_lbl);
                            add_subview(&card, &sub_lbl);

                            let is_promoting = g
                                .pending_promote
                                .as_ref()
                                .is_some_and(|p| p.recent_idx == item.index);

                            match item.status {
                                RecentItemStatus::Promotable { is_exact } => {
                                    let idle_label = if is_exact {
                                        "+ 精确放行"
                                    } else {
                                        "+ 免确认"
                                    };
                                    let (btn_txt, b_rest, b_hover, b_bdr, txt_col) = if is_promoting
                                    {
                                        (
                                            "✓ 已加入",
                                            (0.063, 0.725, 0.506, 0.24),
                                            (0.063, 0.725, 0.506, 0.32),
                                            Some((1.0, (0.204, 0.827, 0.600, 0.55))),
                                            &emerald_fg,
                                        )
                                    } else if dark {
                                        (
                                            idle_label,
                                            (0.180, 0.440, 0.960, 0.22),
                                            (0.180, 0.440, 0.960, 0.88),
                                            Some((1.0, (0.380, 0.640, 1.0, 0.45))),
                                            &blue_text_fg,
                                        )
                                    } else {
                                        (
                                            idle_label,
                                            (0.145, 0.388, 0.922, 0.12),
                                            (0.145, 0.388, 0.922, 0.24),
                                            Some((1.0, (0.145, 0.388, 0.922, 0.32))),
                                            &blue_text_fg,
                                        )
                                    };
                                    let btn = make_interactive_pill(
                                        classes.pill,
                                        rect(list_w - 108.0, 11.0, 70.0, 24.0),
                                        12.0,
                                        btn_txt,
                                        b_rest,
                                        b_hover,
                                        b_bdr,
                                        b_bdr,
                                        txt_col,
                                        &f_pill_btn,
                                        UiAction::PromoteRecent(item.index),
                                        g,
                                    );
                                    add_subview(&card, &btn);
                                }
                                RecentItemStatus::ClientReview => {
                                    let rev_pill = make_layer_view(
                                        classes.sublayer,
                                        rect(list_w - 106.0, 12.0, 68.0, 22.0),
                                    );
                                    if let Some(rl) = view_layer(&rev_pill) {
                                        set_layer_corner_radius(&rl, 11.0);
                                        set_layer_bg(&rl, (0.960, 0.620, 0.140, 0.15));
                                        set_layer_border(&rl, 0.8, (0.980, 0.680, 0.220, 0.38));
                                    }
                                    let amber_fg = srgb(if dark {
                                        (0.985, 0.745, 0.320, 1.0)
                                    } else {
                                        (0.760, 0.420, 0.040, 1.0)
                                    });
                                    let rev_lbl = single_line_label(
                                        rect(0.0, 3.5, 68.0, 15.0),
                                        "客户端复核",
                                        &sys_font(10.2, 0.36),
                                        &amber_fg,
                                        ALIGN_CENTER,
                                    );
                                    add_subview(&rev_pill, &rev_lbl);
                                    add_subview(&card, &rev_pill);
                                }
                                RecentItemStatus::DynamicOneTime => {
                                    let tag = single_line_label(
                                        rect(list_w - 106.0, 15.0, 68.0, 16.0),
                                        "仅单次确认",
                                        &f_sub,
                                        &fg_muted,
                                        ALIGN_RIGHT,
                                    );
                                    add_subview(&card, &tag);
                                }
                            }

                            let del = make_interactive_pill(
                                classes.pill,
                                rect(list_w - 32.0, 11.0, 22.0, 24.0),
                                8.0,
                                "×",
                                (0.94, 0.27, 0.27, 0.0),
                                (0.94, 0.27, 0.27, 0.22),
                                None,
                                Some((0.8, (0.96, 0.38, 0.38, 0.40))),
                                &fg_muted,
                                &f_del,
                                UiAction::DismissRecent(item.index),
                                g,
                            );
                            set_tooltip(&del, "忽略并移除此记录");
                            set_pill_opacity(&del, 0.30);
                            let del_addr = Retained::as_ptr(&del) as usize;
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal_addr: Some(del_addr),
                            });
                            add_subview(&doc_view, &card);
                        }
                    }
                    DrawerTab::Rules => {
                        for (pos, item) in vm.drawer_rules.iter().enumerate() {
                            let y = 2.0 + (pos as f64) * (row_h + row_gap);
                            let card =
                                make_layer_view(classes.row_card, rect(0.0, y, list_w, row_h));
                            attach_hover_tracking(&card);
                            if let Some(cl) = view_layer(&card) {
                                set_layer_corner_radius(&cl, 11.0);
                                set_layer_bg(&cl, card_rest);
                                set_layer_border(&cl, 1.0, card_border);
                            }

                            let icon_col = if item.is_exact {
                                srgb((0.680, 0.520, 0.980, 1.0))
                            } else {
                                srgb((0.360, 0.660, 1.0, 1.0))
                            };
                            let sym_ic = make_symbol_or_label(
                                rect(11.0, 14.0, 18.0, 18.0),
                                if item.is_exact {
                                    "lock.shield.fill"
                                } else {
                                    "terminal.fill"
                                },
                                "◆",
                                12.0,
                                0.30,
                                &icon_col,
                            );
                            add_subview(&card, &sym_ic);

                            let cmd_lbl = make_label(
                                rect(35.0, 23.0, list_w - 78.0, 17.0),
                                &item.command,
                                &f_cmd,
                                &fg_primary,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            let sub_lbl = make_label(
                                rect(35.0, 6.0, list_w - 78.0, 15.0),
                                item.subtitle,
                                &f_sub,
                                &fg_muted,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            add_subview(&card, &cmd_lbl);
                            add_subview(&card, &sub_lbl);

                            let del = make_interactive_pill(
                                classes.pill,
                                rect(list_w - 36.0, 11.0, 24.0, 24.0),
                                8.0,
                                "×",
                                (0.94, 0.27, 0.27, 0.0),
                                (0.94, 0.27, 0.27, 0.22),
                                None,
                                Some((0.8, (0.96, 0.38, 0.38, 0.40))),
                                &fg_muted,
                                &f_del,
                                UiAction::RemoveRule(item.index),
                                g,
                            );
                            set_tooltip(&del, "撤销此白名单规则");
                            set_pill_opacity(&del, 0.34);
                            let del_addr = Retained::as_ptr(&del) as usize;
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal_addr: Some(del_addr),
                            });
                            add_subview(&doc_view, &card);
                        }
                    }
                    DrawerTab::Workspace => {
                        for (pos, item) in vm.drawer_workspace.iter().enumerate() {
                            let y = 2.0 + (pos as f64) * (row_h + row_gap);
                            let card =
                                make_layer_view(classes.row_card, rect(0.0, y, list_w, row_h));
                            attach_hover_tracking(&card);
                            set_tooltip(&card, &item.tooltip);
                            if let Some(cl) = view_layer(&card) {
                                set_layer_corner_radius(&cl, 11.0);
                                set_layer_bg(&cl, card_rest);
                                set_layer_border(&cl, 1.0, card_border);
                            }

                            let (sym, fb, col) = match item.kind {
                                WorkspaceItemKind::RootFolder => {
                                    ("folder.fill", "📁", srgb((0.240, 0.680, 0.980, 1.0)))
                                }
                                WorkspaceItemKind::EnvVariable => {
                                    ("key.fill", "🔑", srgb((0.960, 0.680, 0.240, 1.0)))
                                }
                            };
                            let ic = make_symbol_or_label(
                                rect(11.0, 14.0, 18.0, 18.0),
                                sym,
                                fb,
                                12.0,
                                0.30,
                                &col,
                            );
                            add_subview(&card, &ic);

                            let title_lbl = make_label(
                                rect(35.0, 23.0, list_w - 78.0, 17.0),
                                &item.title,
                                &f_cmd,
                                &fg_primary,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_MIDDLE,
                            );
                            let sub_lbl = make_label(
                                rect(35.0, 6.0, list_w - 78.0, 15.0),
                                &item.subtitle,
                                &f_sub,
                                &fg_muted,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            add_subview(&card, &title_lbl);
                            add_subview(&card, &sub_lbl);

                            let del = make_interactive_pill(
                                classes.pill,
                                rect(list_w - 36.0, 11.0, 24.0, 24.0),
                                8.0,
                                "×",
                                (0.94, 0.27, 0.27, 0.0),
                                (0.94, 0.27, 0.27, 0.22),
                                None,
                                Some((0.8, (0.96, 0.38, 0.38, 0.40))),
                                &fg_muted,
                                &f_del,
                                item.remove_action,
                                g,
                            );
                            set_tooltip(&del, "移除此项");
                            set_pill_opacity(&del, 0.34);
                            let del_addr = Retained::as_ptr(&del) as usize;
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal_addr: Some(del_addr),
                            });
                            add_subview(&doc_view, &card);
                        }
                    }
                }
            }

            unsafe {
                let _: () = msg_send![&sv, setDocumentView: &*doc_view];
                let clip: Retained<AnyObject> = msg_send![&sv, contentView];
                let _: () = msg_send![&clip, scrollToPoint: point(0.0, 0.0)];
            }
            if let TransitionKind::SwitchTabSlide(dx) = transition
                && let Some(sv_layer) = view_layer(&sv)
            {
                animate_layer_slide_x(&sv_layer, dx, 0.22);
            }
            add_subview(&content_wrap, &sv);

            // 5. Footer Bar (bottom 40pt)
            let divider = make_layer_view(class!(NSView), rect(14.0, footer_h, w - 28.0, 1.0));
            if let Some(dl) = view_layer(&divider) {
                set_layer_bg(
                    &dl,
                    if dark {
                        (1.0, 1.0, 1.0, 0.08)
                    } else {
                        (0.06, 0.10, 0.18, 0.08)
                    },
                );
            }
            add_subview(&content_wrap, &divider);

            let f_foot = sys_font(10.5, 0.12);
            let foot_hint = single_line_label(
                rect(16.0, 12.0, w - 122.0, 15.0),
                "拖拽顶部自由停靠 · 窗口遮挡自动避让",
                &f_foot,
                &fg_muted,
                ALIGN_LEFT,
            );
            add_subview(&content_wrap, &foot_hint);

            let (add_rest, add_hover) = if dark {
                ((1.0, 1.0, 1.0, 0.09), (1.0, 1.0, 1.0, 0.18))
            } else {
                ((0.06, 0.10, 0.18, 0.07), (0.06, 0.10, 0.18, 0.14))
            };
            let btn_add_dir = make_interactive_pill(
                classes.pill,
                rect(w - 94.0, 8.0, 80.0, 24.0),
                12.0,
                "+ 授权目录",
                add_rest,
                add_hover,
                Some((0.8, card_border)),
                Some((0.8, card_border)),
                &fg_primary,
                &sys_font(11.0, 0.30),
                UiAction::AddRootDialog,
                g,
            );
            add_subview(&content_wrap, &btn_add_dir);
        }
    }

    add_subview(&glass_root, &content_wrap);
    add_subview(&stage, &glass_root);

    unsafe {
        let _: () = msg_send![panel, setContentView: &*stage];
        let _: () = msg_send![panel, setFrame: to_ns_rect(target_lrect), display: true];
        let _: () = msg_send![panel, invalidateShadow];
    }

    match transition {
        TransitionKind::ExpandFromCapsule => {
            if let Some(gl) = view_layer(&glass_root) {
                animate_island_spring_transition(&gl, w, h, 0.85, 0.15, 450.0, 38.0, 0.26);
            }
        }
        TransitionKind::CollapseToCapsule => {
            if let Some(gl) = view_layer(&glass_root) {
                animate_island_spring_transition(&gl, w, h, 0.88, 0.45, 500.0, 42.0, 0.22);
            }
        }
        TransitionKind::None | TransitionKind::SwitchTabSlide(_) => {}
    }
}

fn set_pill_opacity(pill: &AnyObject, opacity: f32) {
    if let Some(layer) = view_layer(pill) {
        unsafe {
            let _: () = msg_send![&layer, setOpacity: opacity];
        }
    }
}

fn apply_hover_state(view_addr: usize, entered: bool) {
    let Some(lock) = STATE.get() else {
        return;
    };
    let Ok(g) = lock.lock() else {
        return;
    };
    if let Some(style) = g
        .hover_map
        .iter()
        .find(|h| h.view_addr == view_addr)
        .copied()
    {
        let view = unsafe { &*(style.view_addr as *const AnyObject) };
        if let Some(layer) = view_layer(view) {
            set_layer_bg(
                &layer,
                if entered {
                    style.hover_bg
                } else {
                    style.rest_bg
                },
            );
            if let Some((bw, bc)) = if entered {
                style.hover_border
            } else {
                style.rest_border
            } {
                set_layer_border(&layer, bw, bc);
            }
        }
        if let Some(rev_addr) = style.linked_reveal_addr {
            let rev_view = unsafe { &*(rev_addr as *const AnyObject) };
            set_pill_opacity(rev_view, if entered { 0.92 } else { 0.34 });
        }
    }
}

fn is_event_inside_view(view: &AnyObject, ev: *mut AnyObject) -> bool {
    if ev.is_null() {
        return false;
    }
    unsafe {
        let win_pt: NSPoint = msg_send![ev, locationInWindow];
        let local: NSPoint = msg_send![view, convertPoint: win_pt, fromView: None::<&AnyObject>];
        let b: NSRect = msg_send![view, bounds];
        local.x >= -2.0
            && local.x <= b.size.width + 2.0
            && local.y >= -2.0
            && local.y <= b.size.height + 2.0
    }
}

unsafe extern "C-unwind" fn is_flipped(_this: *const AnyObject, _cmd: Sel) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn accepts_first_mouse(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) -> Bool {
    Bool::YES
}

unsafe extern "C-unwind" fn view_mouse_entered(
    this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if !this.is_null() {
        apply_hover_state(this as usize, true);
    }
}

unsafe extern "C-unwind" fn view_mouse_exited(
    this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if !this.is_null() {
        apply_hover_state(this as usize, false);
    }
}

unsafe extern "C-unwind" fn drag_mouse_entered(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if let Some(lock) = STATE.get()
        && let Ok(g) = lock.lock()
        && g.ctrl.mode == PanelMode::Collapsed
        && g.capsule_tint_addr != 0
    {
        let tint = unsafe { &*(g.capsule_tint_addr as *const AnyObject) };
        if let Some(layer) = view_layer(tint) {
            set_layer_border(
                &layer,
                1.2,
                if g.last_dark {
                    (0.62, 0.78, 1.0, 0.56)
                } else {
                    (0.15, 0.42, 0.95, 0.36)
                },
            );
        }
    }
}

unsafe extern "C-unwind" fn drag_mouse_exited(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if let Some(lock) = STATE.get()
        && let Ok(g) = lock.lock()
        && g.ctrl.mode == PanelMode::Collapsed
        && g.capsule_tint_addr != 0
    {
        let tint = unsafe { &*(g.capsule_tint_addr as *const AnyObject) };
        if let Some(layer) = view_layer(tint) {
            set_layer_border(
                &layer,
                1.0,
                if g.last_dark {
                    (0.580, 0.720, 1.0, 0.36)
                } else {
                    (0.080, 0.130, 0.260, 0.18)
                },
            );
        }
    }
}

unsafe extern "C-unwind" fn pill_mouse_down(
    this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if this.is_null() {
        return;
    }
    PRESSED_PILL_PTR.store(this as usize, Ordering::SeqCst);
    set_pill_opacity(unsafe { &*this }, 0.74);
}

unsafe extern "C-unwind" fn pill_mouse_dragged(
    this: *const AnyObject,
    _cmd: Sel,
    ev: *mut AnyObject,
) {
    if !this.is_null() && PRESSED_PILL_PTR.load(Ordering::SeqCst) == this as usize {
        let view = unsafe { &*this };
        let inside = is_event_inside_view(view, ev);
        set_pill_opacity(view, if inside { 0.74 } else { 1.0 });
    }
}

unsafe extern "C-unwind" fn pill_mouse_up(this: *const AnyObject, _cmd: Sel, ev: *mut AnyObject) {
    if this.is_null() {
        return;
    }
    let view = unsafe { &*this };
    let this_addr = this as usize;
    let prev = PRESSED_PILL_PTR.swap(0, Ordering::SeqCst);
    set_pill_opacity(view, 1.0);
    if prev != this_addr || !is_event_inside_view(view, ev) {
        return;
    }
    let panel_ptr = PANEL_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if panel_ptr.is_null() {
        return;
    }
    let panel = unsafe { &*panel_ptr };
    let Some(lock) = STATE.get() else {
        return;
    };

    let action = {
        let Ok(mut g) = lock.lock() else {
            return;
        };
        if let Some(pending) = g.pending_promote.take() {
            let _ = g
                .ctrl
                .handle_action(UiAction::PromoteRecent(pending.recent_idx), None);
        }
        g.action_map
            .iter()
            .find(|(ptr, _)| *ptr == this_addr)
            .map(|(_, a)| *a)
    };
    let Some(act) = action else {
        return;
    };

    let picked = if act == UiAction::AddRootDialog {
        let app = shared_app();
        unsafe {
            let _: () = msg_send![&app, activateIgnoringOtherApps: true];
        }
        pick_workspace_folder()
    } else {
        None
    };

    if let Ok(mut g) = lock.lock() {
        match act {
            UiAction::PromoteRecent(idx) => {
                g.pending_promote = Some(PendingPromote {
                    recent_idx: idx,
                    ticks_left: 11,
                });
                ensure_promote_timer_running(&mut g);
                autoreleasepool(|_| rebuild_panel_ui(panel, &mut g, TransitionKind::None));
            }
            UiAction::ToggleAutoUpdate => {
                let was_on = g.ctrl.snapshot.auto_update_enabled;
                if g.ctrl.handle_action(act, None) {
                    g.animate_toggle_delta = Some(if was_on { -16.0 } else { 16.0 });
                    autoreleasepool(|_| rebuild_panel_ui(panel, &mut g, TransitionKind::None));
                }
            }
            UiAction::SwitchTab(next_tab) => {
                let prev_idx = tab_index(g.ctrl.active_tab);
                if g.ctrl.handle_action(act, None) {
                    let next_idx = tab_index(next_tab);
                    let dx = if next_idx > prev_idx { 12.0 } else { -12.0 };
                    autoreleasepool(|_| {
                        rebuild_panel_ui(panel, &mut g, TransitionKind::SwitchTabSlide(dx))
                    });
                }
            }
            UiAction::Collapse => {
                if g.ctrl.handle_action(act, None) {
                    autoreleasepool(|_| {
                        rebuild_panel_ui(panel, &mut g, TransitionKind::CollapseToCapsule)
                    });
                }
            }
            UiAction::Expand => {
                if g.ctrl.handle_action(act, None) {
                    autoreleasepool(|_| {
                        rebuild_panel_ui(panel, &mut g, TransitionKind::ExpandFromCapsule)
                    });
                }
            }
            _ => {
                if g.ctrl.handle_action(act, picked) {
                    autoreleasepool(|_| rebuild_panel_ui(panel, &mut g, TransitionKind::None));
                }
            }
        }
    }
}

unsafe extern "C-unwind" fn drag_mouse_down(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    let panel_ptr = PANEL_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if panel_ptr.is_null() {
        return;
    }
    let panel = unsafe { &*panel_ptr };
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
    {
        let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
        let frame: NSRect = unsafe { msg_send![panel, frame] };
        g.drag_start_mouse = mouse;
        g.drag_start_origin = frame.origin;
        g.dragging_active = true;
        g.did_drag = false;
    }
}

unsafe extern "C-unwind" fn drag_mouse_dragged(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    let panel_ptr = PANEL_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if panel_ptr.is_null() {
        return;
    }
    let panel = unsafe { &*panel_ptr };
    let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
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
            let vm = g.ctrl.view_model();
            let (w, h) = dimensions_for_vm(&vm);
            let mut nx = (g.drag_start_origin.x + dx).round();
            let mut ny = (g.drag_start_origin.y + dy).round();
            if let Some(gem) = g.last_gem {
                let (clamped_xy, (r_in, b_off)) = clamp_drag_and_compute_offsets(
                    OriginYAxis::BottomUp,
                    nx,
                    ny,
                    w,
                    h,
                    12.0,
                    8.0,
                    gem.rect,
                );
                nx = clamped_xy.0;
                ny = clamped_xy.1;
                g.right_inset = r_in;
                g.bottom_offset = b_off;
            }
            unsafe {
                let _: () = msg_send![panel, setFrameOrigin: point(nx, ny)];
            }
        }
    }
}

unsafe extern "C-unwind" fn drag_mouse_up(_this: *const AnyObject, _cmd: Sel, _ev: *mut AnyObject) {
    let panel_ptr = PANEL_PTR.load(Ordering::SeqCst) as *const AnyObject;
    if panel_ptr.is_null() {
        return;
    }
    let panel = unsafe { &*panel_ptr };
    let frame: NSRect = unsafe { msg_send![panel, frame] };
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
            autoreleasepool(|_| rebuild_panel_ui(panel, &mut g, TransitionKind::ExpandFromCapsule));
        }
    }
}

unsafe extern "C-unwind" fn on_anim_frame(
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

        let mut finish_promote = None;
        if let Some(ref mut p) = g.pending_promote {
            if p.ticks_left <= 1 {
                finish_promote = Some(p.recent_idx);
            } else {
                p.ticks_left -= 1;
            }
        }
        if let Some(idx) = finish_promote {
            g.pending_promote = None;
            if g.ctrl.handle_action(UiAction::PromoteRecent(idx), None) {
                g.celebrate_rules_badge = true;
                rebuild_panel_ui(panel, &mut g, TransitionKind::None);
            }
        }

        stop_promote_timer_if_idle(&mut g);
    });
}

unsafe extern "C-unwind" fn on_companion_tick(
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
        if companion_stop_path().exists() || load_saved_ui_state().hidden {
            stop_app_loop(panel);
            return;
        }

        if let Some(lock) = STATE.get()
            && let Ok(mut g) = lock.lock()
            && !g.dragging_active
        {
            let saved = load_saved_ui_state();
            if (g.right_inset - saved.right_inset as f64).abs() > 1.0
                || (g.bottom_offset - saved.bottom_offset as f64).abs() > 1.0
            {
                g.right_inset = saved.right_inset as f64;
                g.bottom_offset = saved.bottom_offset as f64;
            }

            g.tick_counter += 1;
            if g.tick_counter >= UPDATE_CHECK_TICK_STRIDE {
                g.tick_counter = 0;
                crate::update::maybe_spawn_update_tick_direct();
            }

            let app = shared_app();
            let cur_dark = is_dark_mode(&app);
            let theme_changed = cur_dark != g.last_dark;
            let data_changed = g.ctrl.poll_external_changes();
            let need_rebuild = (theme_changed || data_changed) && g.pending_promote.is_none();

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
                        rebuild_panel_ui(panel, &mut g, TransitionKind::None);
                    }
                    let vm = g.ctrl.view_model();
                    let expected =
                        anchored_rect_for_vm(&vm, g.right_inset, g.bottom_offset, Some(gem));

                    let cur_frame: NSRect = unsafe { msg_send![panel, frame] };
                    if (cur_frame.origin.x - expected.x).abs() > 1.0
                        || (cur_frame.origin.y - expected.y).abs() > 1.0
                    {
                        unsafe {
                            let _: () =
                                msg_send![panel, setFrameOrigin: point(expected.x, expected.y)];
                        }
                    }

                    let is_vis: Bool = unsafe { msg_send![panel, isVisible] };
                    if is_occluded_by_front_windows(expected, gem.rect, &above) {
                        if !g.hidden_by_tracker || is_vis.as_bool() {
                            unsafe {
                                let _: () = msg_send![panel, orderOut: None::<&AnyObject>];
                            }
                            g.hidden_by_tracker = true;
                        }
                    } else if g.hidden_by_tracker || !is_vis.as_bool() {
                        unsafe {
                            let _: () = msg_send![panel, setLevel: 3isize];
                            let _: () = msg_send![panel, orderFrontRegardless];
                        }
                        g.hidden_by_tracker = false;
                    }
                }
                None => {
                    if need_rebuild {
                        rebuild_panel_ui(panel, &mut g, TransitionKind::None);
                    }
                    if !g.hidden_by_tracker {
                        unsafe {
                            let _: () = msg_send![panel, orderOut: None::<&AnyObject>];
                        }
                        g.hidden_by_tracker = true;
                    }
                }
            }
        }
    });
}

fn ensure_classes() -> &'static CompanionClasses {
    CLASSES_ONCE.get_or_init(|| {
        let timer_target = match ClassBuilder::new(c"GeminiCompanionTargetV8", class!(NSObject)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(onCompanionTick:),
                        on_companion_tick
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(onAnimFrame:),
                        on_anim_frame
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiCompanionTargetV8").unwrap_or(class!(NSObject)),
        };

        let pill = match ClassBuilder::new(c"GeminiActionPillV8", class!(NSView)) {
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
                        view_mouse_entered
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseExited:),
                        view_mouse_exited
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseDown:),
                        pill_mouse_down
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseDragged:),
                        pill_mouse_dragged
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseUp:),
                        pill_mouse_up
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiActionPillV8").unwrap_or(class!(NSView)),
        };

        let row_card = match ClassBuilder::new(c"GeminiRowCardV8", class!(NSView)) {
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
                        view_mouse_entered
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseExited:),
                        view_mouse_exited
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiRowCardV8").unwrap_or(class!(NSView)),
        };

        let drag = match ClassBuilder::new(c"GeminiDragSurfaceV8", class!(NSView)) {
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
                        drag_mouse_entered
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseExited:),
                        drag_mouse_exited
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseDown:),
                        drag_mouse_down
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseDragged:),
                        drag_mouse_dragged
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                    b.add_method(
                        sel!(mouseUp:),
                        drag_mouse_up
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiDragSurfaceV8").unwrap_or(class!(NSView)),
        };

        let sublayer = match ClassBuilder::new(c"GeminiSubLayerViewV8", class!(NSView)) {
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
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiSubLayerViewV8").unwrap_or(class!(NSView)),
        };

        let flipped_doc = match ClassBuilder::new(c"GeminiFlippedDocViewV8", class!(NSView)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(isFlipped),
                        is_flipped as unsafe extern "C-unwind" fn(*const AnyObject, Sel) -> Bool,
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiFlippedDocViewV8").unwrap_or(class!(NSView)),
        };

        CompanionClasses {
            timer_target,
            pill,
            row_card,
            drag,
            sublayer,
            flipped_doc,
        }
    })
}

pub fn run_macos_companion(policy: PolicyConfig) -> Result<(), String> {
    let _ = size;
    let Some(_lock_guard) = ProcessFileLock::try_acquire(&companion_lock_path()) else {
        return Ok(());
    };
    let _ = fs::write(companion_pid_path(), format!("{}\n", std::process::id()));

    let saved = load_saved_ui_state();
    let ctrl = CompanionController::new(policy);

    let run_res = autoreleasepool(|_| -> Result<(), String> {
        let app = shared_app();
        set_accessory_activation_policy(&app);
        let dark = is_dark_mode(&app);

        let (initial_gem, initial_above) = scan_onscreen_windows(0);
        let init_vm = ctrl.view_model();
        let initial_lrect = anchored_rect_for_vm(
            &init_vm,
            saved.right_inset as f64,
            saved.bottom_offset as f64,
            initial_gem,
        );
        let initially_visible = match initial_gem {
            Some(gem) => !is_occluded_by_front_windows(initial_lrect, gem.rect, &initial_above),
            None => false,
        };

        let panel = create_non_activating_panel(
            to_ns_rect(initial_lrect),
            3,
            (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8),
        )
        .ok_or_else(|| "failed to create macOS companion NSPanel".to_string())?;

        PANEL_PTR.store(Retained::as_ptr(&panel) as usize, Ordering::SeqCst);

        let classes = ensure_classes();
        let target: Retained<AnyObject> = unsafe { msg_send![classes.timer_target, new] };
        ANIM_TARGET_PTR.store(Retained::as_ptr(&target) as usize, Ordering::SeqCst);

        let global = MacCompanionGlobal {
            ctrl,
            right_inset: saved.right_inset as f64,
            bottom_offset: saved.bottom_offset as f64,
            locked_win_num: initial_gem.map(|g| g.window_number).unwrap_or(0),
            last_gem: initial_gem,
            hidden_by_tracker: !initially_visible,
            last_dark: dark,
            drag_start_mouse: point(0.0, 0.0),
            drag_start_origin: point(initial_lrect.x, initial_lrect.y),
            dragging_active: false,
            did_drag: false,
            drag_click_expand: true,
            tick_counter: 0,
            action_map: Vec::new(),
            hover_map: Vec::new(),
            capsule_tint_addr: 0,
            anim_timer_addr: 0,
            pending_promote: None,
            animate_toggle_delta: None,
            celebrate_rules_badge: false,
        };
        let _ = STATE.set(Mutex::new(global));
        if let Some(lock) = STATE.get()
            && let Ok(mut g) = lock.lock()
        {
            rebuild_panel_ui(&panel, &mut g, TransitionKind::None);
        }

        let timer: Retained<AnyObject> = unsafe {
            msg_send![
                class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.35f64,
                target: &*target,
                selector: sel!(onCompanionTick:),
                userInfo: None::<&AnyObject>,
                repeats: true
            ]
        };

        if initially_visible {
            unsafe {
                let _: () = msg_send![&panel, orderFrontRegardless];
            }
        }

        unsafe {
            let _: () = msg_send![&app, run];
            let _: () = msg_send![&timer, invalidate];
        }
        ANIM_TARGET_PTR.store(0, Ordering::SeqCst);
        PANEL_PTR.store(0, Ordering::SeqCst);
        Ok(())
    });

    let _ = fs::remove_file(companion_pid_path());
    run_res
}

pub fn diagnose_macos_companion(policy: &PolicyConfig) -> Vec<String> {
    let mut lines = Vec::new();
    let pid_path = companion_pid_path();
    let mut comp_pid: isize = 0;
    match fs::read_to_string(&pid_path) {
        Ok(raw) => {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                let alive = pid > 1 && unsafe { libc::kill(pid, 0) } == 0;
                if alive {
                    comp_pid = pid as isize;
                }
                lines.push(format!(
                    "Companion PID : {} ({})",
                    pid,
                    if alive { "running" } else { "stopped" }
                ));
            }
        }
        Err(_) => lines.push("Companion PID : not running".to_string()),
    }

    if comp_pid > 0
        && let Some(all_arr) = unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(0, 0)) }
    {
        let count: usize = unsafe { msg_send![&all_arr, count] };
        let key_pid = ns_string!("kCGWindowOwnerPID");
        let key_onscreen = ns_string!("kCGWindowIsOnscreen");
        let key_layer = ns_string!("kCGWindowLayer");
        let key_alpha = ns_string!("kCGWindowAlpha");
        let key_bounds = ns_string!("kCGWindowBounds");
        let key_x = ns_string!("X");
        let key_y = ns_string!("Y");
        let key_w = ns_string!("Width");
        let key_h = ns_string!("Height");
        for i in 0..count {
            let dict: Retained<AnyObject> = unsafe { msg_send![&all_arr, objectAtIndex: i] };
            if dict_number_isize(&dict, key_pid) != Some(comp_pid) {
                continue;
            }
            let onscreen = dict_number_isize(&dict, key_onscreen).unwrap_or(0) != 0;
            let layer = dict_number_isize(&dict, key_layer).unwrap_or(-1);
            let alpha = dict_number_f64(&dict, key_alpha).unwrap_or(0.0);
            let bounds: Option<Retained<AnyObject>> =
                unsafe { msg_send![&dict, objectForKey: key_bounds] };
            let (bx, by, bw, bh) = bounds
                .map(|b| {
                    (
                        dict_number_f64(&b, key_x).unwrap_or(0.0),
                        dict_number_f64(&b, key_y).unwrap_or(0.0),
                        dict_number_f64(&b, key_w).unwrap_or(0.0),
                        dict_number_f64(&b, key_h).unwrap_or(0.0),
                    )
                })
                .unwrap_or((0.0, 0.0, 0.0, 0.0));
            lines.push(format!(
                "Companion Win : onscreen={} layer={} alpha={:.2} cg_bounds=({:.0},{:.0} {:.0}x{:.0})",
                onscreen, layer, alpha, bx, by, bw, bh
            ));
        }
    }

    autoreleasepool(|_| {
        let saved = load_saved_ui_state();
        let ctrl = CompanionController::new(policy.clone());
        let vm = ctrl.view_model();
        let (gem, above) = scan_onscreen_windows(0);
        match gem {
            Some(g) => {
                let expected = anchored_rect_for_vm(
                    &vm,
                    saved.right_inset as f64,
                    saved.bottom_offset as f64,
                    Some(g),
                );
                let occluded = is_occluded_by_front_windows(expected, g.rect, &above);
                lines.push(format!(
                    "Gemini window : matched win#{} rect=({:.0}, {:.0}, {:.0}x{:.0})",
                    g.window_number, g.rect.x, g.rect.y, g.rect.w, g.rect.h
                ));
                lines.push(format!(
                    "Anchor target : ({:.0}, {:.0}, {:.0}x{:.0}) -> {}",
                    expected.x,
                    expected.y,
                    expected.w,
                    expected.h,
                    if occluded {
                        "occluded by front window"
                    } else {
                        "visible"
                    }
                ));
            }
            None => {
                lines.push("Gemini window : not currently on active space".to_string());
            }
        }
    });
    lines
}
