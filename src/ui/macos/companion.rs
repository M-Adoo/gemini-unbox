//! Layer 3: Native macOS Apple Silicon Companion Capsule & Settings Console
//! — **Dynamic Prism Island (`灵动星岛`)** architecture (`objc2` + `AppKit` + `QuartzCore`).
//!
//! Features:
//! - **Obsidian HUD Glass Material**: `NSVisualEffectView` live behind-window blur + specular top rim.
//! - **Crisp Breathing Prism Capsule**: Glowing blue-violet `◆` gem with real-time command pulse ring,
//!   Dynamic Island horizontal stretch prompt (`📁 <repo> [+ 信任] [×]`) on untrusted workspaces,
//!   AppKit `fittingSize`-measured `Unbox` wordmark (never truncated), actionable `⚡ N` pending
//!   promotion pill (hidden when 0), Aqua Keychain live dot, and coral-orange `vX.Y.Z ↑` update pill.
//! - **120Hz QuartzCore GPU Spring Transitions**: Single-frame `NSPanel` placement + out-of-process
//!   GPU `CASpringAnimation` anchored to the bottom-right corner (zero `setFrame:` resize stutter).
//! - **3-Tab Segmented Drawer + Inertial `NSScrollView`**: Smooth overlay-scrolled cards localized
//!   automatically in Chinese (`⚡ 待提权` / `🛡 白名单` / `📁 目录环境`) and English
//!   (`⚡ Pending` / `🛡 Allowlist` / `📁 Workspace`) following macOS System Settings.

use super::kit::{
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, LINE_BREAK_TRUNCATE_MIDDLE, LINE_BREAK_TRUNCATE_TAIL,
    MainObj, PrismPalette, Rgba, add_subview, alloc_init_frame, animate_badge_flash,
    animate_island_spring_transition, animate_layer_slide_x, attach_hover_tracking,
    create_non_activating_panel, fitting_width, is_dark_mode, make_gradient_layer, make_label,
    make_layer_view, make_prism_badge, make_prism_glass_shell, make_symbol_or_label,
    measure_label_width, mono_font, point, primary_screen_height, rect,
    set_accessory_activation_policy, set_layer_bg, set_layer_border, set_layer_corner_radius,
    set_tooltip, shared_app, size, srgb, stop_app_loop, sys_font, view_layer,
};
use crate::fs_store::{ProcessFileLock, is_gemini_unbox_process, write_private_bytes_atomic};
use crate::i18n::{UiLang, system_ui_lang};
use crate::policy::PolicyConfig;
use crate::ui::companion::{
    CompanionController, CompanionViewModel, DrawerTab, PendingRootCardVm, RecentItemStatus,
    UPDATE_CHECK_TICK_STRIDE, UiAction, WorkspaceItemKind, companion_lock_path, companion_pid_path,
    companion_stop_path, load_saved_ui_state, save_anchor_offsets,
};
use crate::ui::geometry::{
    LogicalRect, OriginYAxis, PanelMode, clamp_drag_and_compute_offsets, compute_anchored_rect,
    intersection_area, is_gemini_window_label, is_occluded_by_front_windows,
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
const EXPANDED_W: f64 = 444.0;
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

#[derive(Clone)]
struct HoverStyle {
    view_addr: usize,
    view: MainObj,
    rest_bg: Rgba,
    hover_bg: Rgba,
    rest_border: Option<(f64, Rgba)>,
    hover_border: Option<(f64, Rgba)>,
    linked_reveal: Option<MainObj>,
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
    root_folder_w: f64,
    root_trust_btn_w: f64,
    total_w: f64,
}

impl CollapsedMetrics {
    fn measure(vm: &CompanionViewModel, approving_root: bool) -> Self {
        if vm.active_cmd_label.is_some() {
            return Self {
                brand_w: 0.0,
                pending_pill_w: 0.0,
                update_pill_w: 0.0,
                root_folder_w: 0.0,
                root_trust_btn_w: 0.0,
                total_w: 212.0,
            };
        }

        if let Some(ref root_p) = vm.collapsed_root_prompt {
            let f_folder = mono_font(11.6, 0.28);
            let root_folder_w =
                measure_label_width(&root_p.folder_label, &f_folder).clamp(36.0, 140.0);
            let f_btn = sys_font(11.0, 0.38);
            let btn_txt = if approving_root {
                root_p.trusted_done_btn
            } else {
                root_p.trust_btn
            };
            let root_trust_btn_w = (measure_label_width(btn_txt, &f_btn).ceil() + 16.0).max(54.0);

            // Layout: [8] [20 gem] [6] [16 folder_ic] [4] [folder_w] [8] [trust_btn_w] ([4] [22 ×] [8] | [9])
            let mut cursor = 8.0 + 20.0 + 6.0 + 16.0 + 4.0 + root_folder_w + 8.0 + root_trust_btn_w;
            if approving_root {
                cursor += 9.0;
            } else {
                cursor += 4.0 + 22.0 + 8.0;
            }
            return Self {
                brand_w: 0.0,
                pending_pill_w: 0.0,
                update_pill_w: 0.0,
                root_folder_w,
                root_trust_btn_w,
                total_w: cursor.ceil(),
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
            root_folder_w: 0.0,
            root_trust_btn_w: 0.0,
            total_w,
        }
    }
}

struct MacCompanionGlobal {
    ctrl: CompanionController,
    panel: Option<MainObj>,
    anim_target: Option<MainObj>,
    activity_token: Option<MainObj>,
    right_inset: f64,
    bottom_offset: f64,
    last_gem: Option<HostWindowInfo>,
    hidden_by_tracker: bool,
    last_dark: bool,
    last_lang: UiLang,
    last_collapsed_w: f64,
    drag_start_mouse: NSPoint,
    drag_start_origin: NSPoint,
    dragging_active: bool,
    did_drag: bool,
    drag_click_expand: bool,
    tick_counter: u32,
    action_map: Vec<(usize, UiAction)>,
    hover_map: Vec<HoverStyle>,
    capsule_tint: Option<MainObj>,
    anim_timer: Option<MainObj>,
    pending_promote: Option<PendingPromote>,
    pending_root_approve_ticks: u8,
    animate_toggle_delta: Option<f64>,
    animate_builtin_toggle_delta: Option<f64>,
    celebrate_rules_badge: bool,
    celebrate_workspace_badge: bool,
}

struct CompanionClasses {
    timer_target: &'static AnyClass,
    pill: &'static AnyClass,
    row_card: &'static AnyClass,
    drag: &'static AnyClass,
    sublayer: &'static AnyClass,
    flipped_doc: &'static AnyClass,
}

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

fn dimensions_for_vm(vm: &CompanionViewModel, approving_root: bool) -> (f64, f64) {
    match vm.mode {
        PanelMode::Collapsed => (
            CollapsedMetrics::measure(vm, approving_root).total_w,
            CAPSULE_H,
        ),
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

/// Intersect a host window rectangle with its containing `NSScreen`'s `visibleFrame`
/// so the capsule never slips underneath the macOS Dock or menu bar.
fn clamp_to_screen_visible_frame(gem_rect: LogicalRect) -> LogicalRect {
    unsafe {
        let screens: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), screens];
        let Some(screens) = screens else {
            return gem_rect;
        };
        let count: usize = msg_send![&screens, count];
        let mut best_vis: Option<LogicalRect> = None;
        let mut best_area = 0.0f64;
        for i in 0..count {
            let scr: Retained<AnyObject> = msg_send![&screens, objectAtIndex: i];
            let f: NSRect = msg_send![&scr, frame];
            let s_rect = LogicalRect::new(f.origin.x, f.origin.y, f.size.width, f.size.height);
            let area = intersection_area(gem_rect, s_rect);
            if area > best_area {
                best_area = area;
                let vf: NSRect = msg_send![&scr, visibleFrame];
                best_vis = Some(LogicalRect::new(
                    vf.origin.x,
                    vf.origin.y,
                    vf.size.width,
                    vf.size.height,
                ));
            }
        }
        if let Some(vf) = best_vis {
            let x1 = gem_rect.x.max(vf.x);
            let y1 = gem_rect.y.max(vf.y);
            let x2 = gem_rect.right().min(vf.right());
            let y2 = gem_rect.far_y().min(vf.far_y());
            if x2 - x1 >= 200.0 && y2 - y1 >= 120.0 {
                return LogicalRect::new(x1, y1, x2 - x1, y2 - y1);
            }
        }
        gem_rect
    }
}

fn anchored_rect_for_vm(
    vm: &CompanionViewModel,
    approving_root: bool,
    right_inset: f64,
    bottom_offset: f64,
    gem: Option<HostWindowInfo>,
) -> LogicalRect {
    let (w, h) = dimensions_for_vm(vm, approving_root);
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
        gem.map(|g| clamp_to_screen_visible_frame(g.rect)),
        fallback,
    )
}

fn ensure_promote_timer_running(g: &mut MacCompanionGlobal) {
    if g.anim_timer.is_some() {
        return;
    }
    let Some(ref target) = g.anim_target else {
        return;
    };
    let timer: Retained<AnyObject> = unsafe {
        msg_send![
            class!(NSTimer),
            scheduledTimerWithTimeInterval: 0.020f64,
            target: target.as_ref(),
            selector: sel!(onAnimFrame:),
            userInfo: None::<&AnyObject>,
            repeats: true
        ]
    };
    g.anim_timer = Some(MainObj::new(&timer));
}

fn stop_promote_timer_if_idle(g: &mut MacCompanionGlobal) {
    if g.pending_promote.is_none()
        && g.pending_root_approve_ticks == 0
        && let Some(timer) = g.anim_timer.take()
    {
        unsafe {
            let _: () = msg_send![timer.as_ref(), invalidate];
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

struct OnscreenScan {
    gemini: Option<HostWindowInfo>,
    above_rects: Vec<LogicalRect>,
    own_window_onscreen: bool,
}

#[inline]
fn should_clear_stuck_drag(dragging_active: bool, pressed_mouse_buttons: usize) -> bool {
    dragging_active && (pressed_mouse_buttons & 1) == 0
}

#[inline]
fn should_restore_companion_panel(
    hidden_by_tracker: bool,
    appkit_visible: bool,
    own_window_onscreen: bool,
) -> bool {
    hidden_by_tracker || !appkit_visible || !own_window_onscreen
}

fn scan_onscreen_windows() -> OnscreenScan {
    let primary_h = primary_screen_height();

    let Some(info_arr) = (unsafe { Retained::from_raw(CGWindowListCopyWindowInfo(17, 0)) }) else {
        return OnscreenScan {
            gemini: None,
            above_rects: Vec::new(),
            own_window_onscreen: false,
        };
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
    let mut candidates: Vec<(HostWindowInfo, usize)> = Vec::new();
    let mut own_window_onscreen = false;

    for i in 0..count {
        let dict: Retained<AnyObject> = unsafe { msg_send![&info_arr, objectAtIndex: i] };
        if dict_number_isize(&dict, key_pid) == Some(my_pid) {
            if dict_number_f64(&dict, key_alpha).unwrap_or(1.0) >= 0.05 {
                own_window_onscreen = true;
            }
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

        let owner_ns: Option<Retained<NSString>> =
            unsafe { msg_send![&dict, objectForKey: key_owner] };
        let owner = owner_ns.map(|s| s.to_string()).unwrap_or_default();
        if is_gemini_window_label(&owner) {
            if cg_w >= 320.0 && cg_h >= 240.0 {
                candidates.push((
                    HostWindowInfo {
                        window_number: win_num,
                        rect: lrect,
                    },
                    above_rects.len(),
                ));
            }
            continue;
        }
        above_rects.push(lrect);
    }

    // Prefer the frontmost Gemini window that isn't majority-occluded across multi-monitor setups;
    // fall back to the frontmost Gemini window if all Gemini windows are currently covered.
    if let Some(&(best_gem, above_len)) = candidates
        .iter()
        .find(|&&(gem, n)| {
            let gem_area = gem.rect.area().max(1.0);
            !above_rects[..n]
                .iter()
                .any(|r| intersection_area(*r, gem.rect) > gem_area * 0.55)
        })
        .or_else(|| candidates.first())
    {
        above_rects.truncate(above_len);
        return OnscreenScan {
            gemini: Some(best_gem),
            above_rects,
            own_window_onscreen,
        };
    }

    OnscreenScan {
        gemini: None,
        above_rects: Vec::new(),
        own_window_onscreen,
    }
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
        view: MainObj::new(&pill),
        rest_bg,
        hover_bg,
        rest_border,
        hover_border,
        linked_reveal: None,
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
    action: UiAction,
    g: &mut MacCompanionGlobal,
) -> Retained<AnyObject> {
    let toggle = make_layer_view(pill_cls, frame);
    set_tooltip(&toggle, tooltip);

    let track_w = 36.0;
    let track_h = 20.0;
    let track_x = frame.size.width - track_w - 2.0;
    let track_y = ((frame.size.height - track_h) * 0.5).floor();

    if !label_text.is_empty() {
        let lbl = single_line_label(
            rect(
                0.0,
                ((frame.size.height - 16.0) * 0.5).floor(),
                (track_x - 7.0).max(10.0),
                16.0,
            ),
            label_text,
            font,
            label_color,
            ALIGN_RIGHT,
        );
        add_subview(&toggle, &lbl);
    }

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

    g.action_map
        .push((Retained::as_ptr(&toggle) as usize, action));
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
    let title_w = (frame.size.width - badge_w - 10.0).max(44.0);

    let f_tab = sys_font(11.0, if is_active { 0.38 } else { 0.22 });
    let lbl = single_line_label(
        rect(4.0, 5.0, title_w, 16.0),
        title,
        &f_tab,
        &fg,
        ALIGN_CENTER,
    );
    add_subview(&btn, &lbl);

    let badge = make_layer_view(
        sub_cls,
        rect(frame.size.width - badge_w - 5.0, 5.0, badge_w, 16.0),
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
        view: MainObj::new(&btn),
        rest_bg,
        hover_bg,
        rest_border,
        hover_border: rest_border,
        linked_reveal: None,
    });
    btn
}

#[allow(clippy::too_many_arguments)]
fn build_pending_root_card(
    classes: &CompanionClasses,
    pr_card: &PendingRootCardVm,
    y: f64,
    list_w: f64,
    row_h: f64,
    dark: bool,
    approving_root: bool,
    fg_primary: &AnyObject,
    fg_muted: &AnyObject,
    emerald_fg: &AnyObject,
    blue_text_fg: &AnyObject,
    f_cmd: &AnyObject,
    f_sub: &AnyObject,
    f_pill_btn: &AnyObject,
    f_del: &AnyObject,
    g: &mut MacCompanionGlobal,
) -> Retained<AnyObject> {
    let (p_rest, p_hover, p_border) = if dark {
        (
            (0.110, 0.250, 0.480, 0.24),
            (0.130, 0.290, 0.540, 0.34),
            (0.320, 0.680, 1.0, 0.42),
        )
    } else {
        (
            (0.925, 0.965, 1.0, 0.88),
            (0.955, 0.980, 1.0, 0.98),
            (0.145, 0.440, 0.920, 0.34),
        )
    };

    let card = make_layer_view(classes.row_card, rect(0.0, y, list_w, row_h));
    attach_hover_tracking(&card);
    set_tooltip(&card, &pr_card.tooltip);
    if let Some(cl) = view_layer(&card) {
        set_layer_corner_radius(&cl, 11.0);
        set_layer_bg(&cl, p_rest);
        set_layer_border(&cl, 1.0, p_border);
    }

    let sky_col = srgb(if dark {
        (0.280, 0.740, 1.0, 1.0)
    } else {
        (0.090, 0.440, 0.900, 1.0)
    });
    let ic = make_symbol_or_label(
        rect(11.0, 14.0, 18.0, 18.0),
        "folder.fill.badge.plus",
        "📁",
        12.5,
        0.34,
        &sky_col,
    );
    add_subview(&card, &ic);

    let title_lbl = make_label(
        rect(35.0, 23.0, list_w - 150.0, 17.0),
        &pr_card.title,
        f_cmd,
        fg_primary,
        ALIGN_LEFT,
        true,
        LINE_BREAK_TRUNCATE_MIDDLE,
    );
    let sub_lbl = make_label(
        rect(35.0, 6.0, list_w - 150.0, 15.0),
        pr_card.subtitle,
        f_sub,
        fg_muted,
        ALIGN_LEFT,
        true,
        LINE_BREAK_TRUNCATE_TAIL,
    );
    add_subview(&card, &title_lbl);
    add_subview(&card, &sub_lbl);

    let (btn_txt, b_rest, b_hover, b_bdr, txt_col) = if approving_root {
        (
            pr_card.trusted_done_btn,
            (0.063, 0.725, 0.506, 0.24),
            (0.063, 0.725, 0.506, 0.32),
            Some((1.0, (0.204, 0.827, 0.600, 0.55))),
            emerald_fg,
        )
    } else if dark {
        (
            pr_card.trust_btn,
            (0.180, 0.460, 0.980, 0.28),
            (0.180, 0.480, 0.980, 0.90),
            Some((1.0, (0.420, 0.700, 1.0, 0.52))),
            blue_text_fg,
        )
    } else {
        (
            pr_card.trust_btn,
            (0.145, 0.388, 0.922, 0.14),
            (0.145, 0.388, 0.922, 0.26),
            Some((1.0, (0.145, 0.388, 0.922, 0.36))),
            blue_text_fg,
        )
    };
    let btn_trust = make_interactive_pill(
        classes.pill,
        rect(list_w - 110.0, 11.0, 72.0, 24.0),
        12.0,
        btn_txt,
        b_rest,
        b_hover,
        b_bdr,
        b_bdr,
        txt_col,
        f_pill_btn,
        UiAction::ApprovePendingRoot,
        g,
    );
    add_subview(&card, &btn_trust);

    let del = make_interactive_pill(
        classes.pill,
        rect(list_w - 32.0, 11.0, 22.0, 24.0),
        8.0,
        "×",
        (0.94, 0.27, 0.27, 0.0),
        (0.94, 0.27, 0.27, 0.22),
        None,
        Some((0.8, (0.96, 0.38, 0.38, 0.40))),
        fg_muted,
        f_del,
        UiAction::DismissPendingRoot,
        g,
    );
    set_tooltip(&del, pr_card.dismiss_tooltip);
    set_pill_opacity(&del, 0.34);
    add_subview(&card, &del);

    let card_addr = Retained::as_ptr(&card) as usize;
    g.hover_map.push(HoverStyle {
        view_addr: card_addr,
        view: MainObj::new(&card),
        rest_bg: p_rest,
        hover_bg: p_hover,
        rest_border: Some((1.0, p_border)),
        hover_border: Some((1.0, p_border)),
        linked_reveal: Some(MainObj::new(&del)),
    });
    card
}

fn rebuild_panel_ui(panel: &AnyObject, g: &mut MacCompanionGlobal, transition: TransitionKind) {
    let app = shared_app();
    let dark = is_dark_mode(&app);
    let lang = system_ui_lang();
    g.last_dark = dark;
    g.last_lang = lang;
    let classes = ensure_classes();
    PRESSED_PILL_PTR.store(0, Ordering::SeqCst);
    g.action_map.clear();
    g.hover_map.clear();
    g.capsule_tint = None;

    let toggle_dx = g.animate_toggle_delta.take();
    let builtin_toggle_dx = g.animate_builtin_toggle_delta.take();
    let celebrate_rules = g.celebrate_rules_badge;
    g.celebrate_rules_badge = false;
    let celebrate_workspace = g.celebrate_workspace_badge;
    g.celebrate_workspace_badge = false;
    let approving_root = g.pending_root_approve_ticks > 0;

    let vm = g.ctrl.view_model_for_lang(lang);
    let target_lrect = anchored_rect_for_vm(
        &vm,
        approving_root,
        g.right_inset,
        g.bottom_offset,
        g.last_gem,
    );
    let (w, h) = (target_lrect.w, target_lrect.h);
    let prev_collapsed_w = g.last_collapsed_w;
    if vm.mode == PanelMode::Collapsed {
        g.last_collapsed_w = w;
    }
    let radius = if vm.mode == PanelMode::Collapsed {
        CAPSULE_H * 0.5
    } else {
        20.0
    };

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
            g.capsule_tint = Some(MainObj::new(&glass_tint));

            let surf = alloc_init_frame(classes.drag, rect(0.0, 0.0, w, h));
            attach_hover_tracking(&surf);
            set_tooltip(&surf, &vm.collapsed_hover_tooltip);

            let is_busy = vm.active_cmd_label.is_some();
            let gem_palette = if approving_root {
                PrismPalette::Success
            } else {
                PrismPalette::Brand
            };
            let gem = make_prism_badge(
                rect(8.0, 7.0, 20.0, 20.0),
                6.5,
                if approving_root { "✓" } else { "◆" },
                11.0,
                is_busy,
                gem_palette,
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
                add_subview(&content_wrap, &surf);
            } else if let Some(ref root_p) = vm.collapsed_root_prompt {
                let metrics = CollapsedMetrics::measure(&vm, approving_root);
                let sky_col = srgb(if dark {
                    (0.280, 0.740, 1.0, 1.0)
                } else {
                    (0.090, 0.440, 0.900, 1.0)
                });
                let folder_ic = make_symbol_or_label(
                    rect(34.0, 8.5, 16.0, 17.0),
                    "folder.fill.badge.plus",
                    "📁",
                    11.8,
                    0.34,
                    &sky_col,
                );
                add_subview(&surf, &folder_ic);

                let f_folder = mono_font(11.6, 0.28);
                let folder_lbl = single_line_label(
                    rect(54.0, 8.0, metrics.root_folder_w, 18.0),
                    &root_p.folder_label,
                    &f_folder,
                    &fg_primary,
                    ALIGN_LEFT,
                );
                add_subview(&surf, &folder_lbl);
                add_subview(&content_wrap, &surf);

                // Interactive `+ 信任` / `+ Trust` and `×` pills sit above `surf` for 1-click focus-safe action
                let btn_x = 62.0 + metrics.root_folder_w;
                let f_btn = sys_font(11.0, 0.38);
                let (btn_txt, b_rest, b_hover, b_bdr, txt_col) = if approving_root {
                    (
                        root_p.trusted_done_btn,
                        (0.063, 0.725, 0.506, 0.26),
                        (0.063, 0.725, 0.506, 0.34),
                        Some((1.0, (0.204, 0.827, 0.600, 0.58))),
                        &emerald_fg,
                    )
                } else if dark {
                    (
                        root_p.trust_btn,
                        (0.180, 0.460, 0.980, 0.30),
                        (0.180, 0.480, 0.980, 0.90),
                        Some((1.0, (0.450, 0.720, 1.0, 0.54))),
                        &blue_text_fg,
                    )
                } else {
                    (
                        root_p.trust_btn,
                        (0.145, 0.388, 0.922, 0.14),
                        (0.145, 0.388, 0.922, 0.26),
                        Some((1.0, (0.145, 0.388, 0.922, 0.36))),
                        &blue_text_fg,
                    )
                };
                let btn_trust = make_interactive_pill(
                    classes.pill,
                    rect(btn_x, 6.0, metrics.root_trust_btn_w, 22.0),
                    11.0,
                    btn_txt,
                    b_rest,
                    b_hover,
                    b_bdr,
                    b_bdr,
                    txt_col,
                    &f_btn,
                    UiAction::ApprovePendingRoot,
                    g,
                );
                add_subview(&content_wrap, &btn_trust);

                if !approving_root {
                    let dis_x = btn_x + metrics.root_trust_btn_w + 4.0;
                    let (d_rest, d_hover) = if dark {
                        ((1.0, 1.0, 1.0, 0.07), (0.94, 0.27, 0.27, 0.26))
                    } else {
                        ((0.06, 0.10, 0.18, 0.06), (0.94, 0.27, 0.27, 0.18))
                    };
                    let btn_dis = make_interactive_pill(
                        classes.pill,
                        rect(dis_x, 6.0, 22.0, 22.0),
                        11.0,
                        "×",
                        d_rest,
                        d_hover,
                        None,
                        Some((0.8, (0.96, 0.38, 0.38, 0.42))),
                        &fg_muted,
                        &sys_font(12.5, 0.28),
                        UiAction::DismissPendingRoot,
                        g,
                    );
                    set_tooltip(&btn_dis, root_p.dismiss_tooltip);
                    add_subview(&content_wrap, &btn_dis);
                }
            } else {
                let metrics = CollapsedMetrics::measure(&vm, false);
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
                add_subview(&content_wrap, &surf);
            }
        }
        PanelMode::Expanded => {
            g.drag_click_expand = false;

            // 1. Header Bar (top 48pt, dynamically measured so zero text ever overlaps in Zh or En)
            let hdr_y = h - 48.0;
            let f_toggle = sys_font(11.2, 0.26);
            let toggle_lbl_w = measure_label_width(vm.auto_update_label, &f_toggle).ceil();
            let toggle_w = toggle_lbl_w + 45.0;
            let toggle_x = (w - 49.0 - toggle_w).round();
            let drag_w = (toggle_x - 8.0).max(160.0);
            let drag_hdr = alloc_init_frame(classes.drag, rect(0.0, hdr_y, drag_w, 48.0));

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
                rect(43.0, 14.0, title_w, 20.0),
                "Unbox",
                &f_title,
                &fg_primary,
                ALIGN_LEFT,
            );
            add_subview(&drag_hdr, &brand_lbl);

            let ver_x = 43.0 + title_w + 4.0;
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

            let f_aqua = sys_font(10.2, 0.36);
            let raw_aqua_w = (measure_label_width(vm.aqua_status_badge, &f_aqua) + 10.0).max(66.0);
            let aqua_x = ver_x + ver_w + 6.0;
            let max_aqua_w = (drag_w - aqua_x - 2.0).max(0.0);
            if max_aqua_w >= 54.0 {
                let aqua_w = raw_aqua_w.min(max_aqua_w);
                let aqua_badge =
                    make_layer_view(classes.sublayer, rect(aqua_x, 14.5, aqua_w, 19.0));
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
                    vm.aqua_status_badge,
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
            }
            add_subview(&content_wrap, &drag_hdr);

            let toggle_auto = make_toggle_switch(
                classes.pill,
                classes.sublayer,
                rect(toggle_x, h - 36.0, toggle_w, 24.0),
                vm.auto_update_label,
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
                UiAction::ToggleAutoUpdate,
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
            set_tooltip(&btn_fold, vm.collapse_tooltip);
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

                let f_upg = sys_font(11.2, 0.36);
                let upg_btn_w =
                    (measure_label_width(banner_vm.button_title, &f_upg).ceil() + 20.0).max(74.0);
                let f_banner = sys_font(11.4, 0.28);
                let b_lbl = make_label(
                    rect(32.0, 9.0, w - 74.0 - upg_btn_w, 18.0),
                    &banner_vm.message,
                    &f_banner,
                    &fg_primary,
                    ALIGN_LEFT,
                    true,
                    LINE_BREAK_TRUNCATE_TAIL,
                );
                add_subview(&banner, &b_lbl);
                add_subview(&content_wrap, &banner);

                let (upg_rest, upg_hover) = if banner_vm.is_updating {
                    ((0.180, 0.340, 0.720, 0.62), (0.180, 0.340, 0.720, 0.62))
                } else {
                    ((0.145, 0.388, 0.922, 1.0), (0.231, 0.510, 0.965, 1.0))
                };
                let btn_upg = make_interactive_pill(
                    classes.pill,
                    rect(w - 22.0 - upg_btn_w, banner_y + 6.0, upg_btn_w, 24.0),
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
                vm.tab_recent_title,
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
                vm.tab_rules_title,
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
                vm.tab_workspace_title,
                vm.workspace_total,
                vm.active_tab == DrawerTab::Workspace,
                celebrate_workspace,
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
            let pinned_root_n = usize::from(
                vm.pending_root_card.is_some()
                    && matches!(vm.active_tab, DrawerTab::Recent | DrawerTab::Workspace),
            );
            let item_count = match vm.active_tab {
                DrawerTab::Recent => vm.drawer_recent.len() + pinned_root_n,
                DrawerTab::Rules => vm.drawer_rules.len() + 1,
                DrawerTab::Workspace => vm.drawer_workspace.len() + pinned_root_n,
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
                        vm.empty_recent_headline,
                        vm.empty_recent_subline,
                    ),
                    DrawerTab::Rules => (
                        "checkmark.shield",
                        "🛡",
                        vm.empty_rules_headline,
                        vm.empty_rules_subline,
                    ),
                    DrawerTab::Workspace => (
                        "folder.badge.plus",
                        "📁",
                        vm.empty_workspace_headline,
                        vm.empty_workspace_subline,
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
                    rect(12.0, 36.0, list_w - 24.0, 18.0),
                    headline,
                    &sys_font(12.0, 0.32),
                    &fg_primary,
                    ALIGN_CENTER,
                );
                let s_lbl = single_line_label(
                    rect(12.0, 14.0, list_w - 24.0, 16.0),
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
                        if let Some(ref pr_card) = vm.pending_root_card {
                            let top_card = build_pending_root_card(
                                classes,
                                pr_card,
                                2.0,
                                list_w,
                                row_h,
                                dark,
                                approving_root,
                                &fg_primary,
                                &fg_muted,
                                &emerald_fg,
                                &blue_text_fg,
                                &f_cmd,
                                &f_sub,
                                &f_pill_btn,
                                &f_del,
                                g,
                            );
                            add_subview(&doc_view, &top_card);
                        }
                        for (pos, item) in vm.drawer_recent.iter().enumerate() {
                            let y = 2.0 + ((pos + pinned_root_n) as f64) * (row_h + row_gap);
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
                                rect(12.0, 23.0, list_w - 132.0, 17.0),
                                &item.command,
                                &f_cmd,
                                &fg_primary,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            let sub_lbl = make_label(
                                rect(12.0, 6.0, list_w - 132.0, 15.0),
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
                                        vm.promote_exact_btn
                                    } else {
                                        vm.promote_prefix_btn
                                    };
                                    let (btn_txt, b_rest, b_hover, b_bdr, txt_col) = if is_promoting
                                    {
                                        (
                                            vm.promoted_done_btn,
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
                                        rect(list_w - 110.0, 11.0, 72.0, 24.0),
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
                                        rect(list_w - 114.0, 12.0, 76.0, 22.0),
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
                                        rect(0.0, 3.5, 76.0, 15.0),
                                        vm.client_review_tag,
                                        &sys_font(10.2, 0.36),
                                        &amber_fg,
                                        ALIGN_CENTER,
                                    );
                                    add_subview(&rev_pill, &rev_lbl);
                                    add_subview(&card, &rev_pill);
                                }
                                RecentItemStatus::DynamicOneTime => {
                                    let tag = single_line_label(
                                        rect(list_w - 110.0, 15.0, 72.0, 16.0),
                                        vm.dynamic_onetime_tag,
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
                            set_tooltip(&del, vm.dismiss_recent_tooltip);
                            set_pill_opacity(&del, 0.30);
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                view: MainObj::new(&card),
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal: Some(MainObj::new(&del)),
                            });
                            add_subview(&doc_view, &card);
                        }
                    }
                    DrawerTab::Rules => {
                        // Row 0: Built-in Safe Read-Only Layer toggle card
                        {
                            let (b_rest, b_hover, b_border) = if vm.builtin_card.enabled {
                                if dark {
                                    (
                                        (0.063, 0.420, 0.320, 0.22),
                                        (0.063, 0.480, 0.360, 0.30),
                                        (0.204, 0.827, 0.600, 0.36),
                                    )
                                } else {
                                    (
                                        (0.920, 0.985, 0.955, 0.88),
                                        (0.945, 0.995, 0.970, 0.98),
                                        (0.063, 0.680, 0.460, 0.32),
                                    )
                                }
                            } else {
                                (card_rest, card_hover, card_border)
                            };
                            let b_card =
                                make_layer_view(classes.row_card, rect(0.0, 2.0, list_w, row_h));
                            attach_hover_tracking(&b_card);
                            set_tooltip(&b_card, vm.builtin_card.tooltip);
                            if let Some(bl) = view_layer(&b_card) {
                                set_layer_corner_radius(&bl, 11.0);
                                set_layer_bg(&bl, b_rest);
                                set_layer_border(&bl, 1.0, b_border);
                            }
                            let b_ic = make_symbol_or_label(
                                rect(11.0, 14.0, 18.0, 18.0),
                                if vm.builtin_card.enabled {
                                    "checkmark.shield.fill"
                                } else {
                                    "shield.slash"
                                },
                                "🛡",
                                12.5,
                                0.34,
                                if vm.builtin_card.enabled {
                                    &emerald_fg
                                } else {
                                    &fg_muted
                                },
                            );
                            add_subview(&b_card, &b_ic);

                            let b_title = make_label(
                                rect(35.0, 23.0, list_w - 92.0, 17.0),
                                vm.builtin_card.title,
                                &f_cmd,
                                &fg_primary,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            let b_sub = make_label(
                                rect(35.0, 6.0, list_w - 92.0, 15.0),
                                &vm.builtin_card.subtitle,
                                &f_sub,
                                &fg_muted,
                                ALIGN_LEFT,
                                true,
                                LINE_BREAK_TRUNCATE_TAIL,
                            );
                            add_subview(&b_card, &b_title);
                            add_subview(&b_card, &b_sub);

                            let toggle_builtin = make_toggle_switch(
                                classes.pill,
                                classes.sublayer,
                                rect(list_w - 50.0, 11.0, 40.0, 24.0),
                                "",
                                vm.builtin_card.enabled,
                                dark,
                                &fg_primary,
                                &f_toggle,
                                vm.builtin_card.tooltip,
                                builtin_toggle_dx,
                                UiAction::ToggleBuiltinReadonly,
                                g,
                            );
                            add_subview(&b_card, &toggle_builtin);

                            let b_addr = Retained::as_ptr(&b_card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: b_addr,
                                view: MainObj::new(&b_card),
                                rest_bg: b_rest,
                                hover_bg: b_hover,
                                rest_border: Some((1.0, b_border)),
                                hover_border: Some((1.0, b_border)),
                                linked_reveal: None,
                            });
                            add_subview(&doc_view, &b_card);
                        }

                        for (pos, item) in vm.drawer_rules.iter().enumerate() {
                            let y = 2.0 + ((pos + 1) as f64) * (row_h + row_gap);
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
                            set_tooltip(&del, vm.revoke_rule_tooltip);
                            set_pill_opacity(&del, 0.34);
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                view: MainObj::new(&card),
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal: Some(MainObj::new(&del)),
                            });
                            add_subview(&doc_view, &card);
                        }
                    }
                    DrawerTab::Workspace => {
                        if let Some(ref pr_card) = vm.pending_root_card {
                            let top_card = build_pending_root_card(
                                classes,
                                pr_card,
                                2.0,
                                list_w,
                                row_h,
                                dark,
                                approving_root,
                                &fg_primary,
                                &fg_muted,
                                &emerald_fg,
                                &blue_text_fg,
                                &f_cmd,
                                &f_sub,
                                &f_pill_btn,
                                &f_del,
                                g,
                            );
                            add_subview(&doc_view, &top_card);
                        }
                        for (pos, item) in vm.drawer_workspace.iter().enumerate() {
                            let y = 2.0 + ((pos + pinned_root_n) as f64) * (row_h + row_gap);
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
                            set_tooltip(&del, vm.remove_item_tooltip);
                            set_pill_opacity(&del, 0.34);
                            add_subview(&card, &del);

                            let card_addr = Retained::as_ptr(&card) as usize;
                            g.hover_map.push(HoverStyle {
                                view_addr: card_addr,
                                view: MainObj::new(&card),
                                rest_bg: card_rest,
                                hover_bg: card_hover,
                                rest_border: Some((1.0, card_border)),
                                hover_border: Some((1.0, card_border)),
                                linked_reveal: Some(MainObj::new(&del)),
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

            let f_add_btn = sys_font(11.0, 0.30);
            let add_btn_w =
                (measure_label_width(vm.add_folder_btn, &f_add_btn).ceil() + 22.0).max(90.0);
            let add_btn_x = w - 14.0 - add_btn_w;

            let f_foot = sys_font(10.5, 0.12);
            let foot_hint = single_line_label(
                rect(16.0, 12.0, (add_btn_x - 24.0).max(120.0), 15.0),
                vm.footer_hint,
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
                rect(add_btn_x, 8.0, add_btn_w, 24.0),
                12.0,
                vm.add_folder_btn,
                add_rest,
                add_hover,
                Some((0.8, card_border)),
                Some((0.8, card_border)),
                &fg_primary,
                &f_add_btn,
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
        TransitionKind::None => {
            if vm.mode == PanelMode::Collapsed
                && prev_collapsed_w > 0.0
                && (w - prev_collapsed_w).abs() > 14.0
                && let Some(gl) = view_layer(&glass_root)
            {
                animate_island_spring_transition(&gl, w, h, 0.88, 0.72, 460.0, 36.0, 0.24);
            }
        }
        TransitionKind::SwitchTabSlide(_) => {}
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
    let Ok(g) = lock.try_lock() else {
        return;
    };
    if let Some(style) = g
        .hover_map
        .iter()
        .find(|h| h.view_addr == view_addr)
        .cloned()
    {
        if let Some(layer) = view_layer(style.view.as_ref()) {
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
        if let Some(ref rev_view) = style.linked_reveal {
            set_pill_opacity(rev_view.as_ref(), if entered { 0.92 } else { 0.34 });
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
        && let Ok(g) = lock.try_lock()
        && g.ctrl.mode == PanelMode::Collapsed
        && let Some(ref tint) = g.capsule_tint
        && let Some(layer) = view_layer(tint.as_ref())
    {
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

unsafe extern "C-unwind" fn drag_mouse_exited(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) {
    if let Some(lock) = STATE.get()
        && let Ok(g) = lock.try_lock()
        && g.ctrl.mode == PanelMode::Collapsed
        && let Some(ref tint) = g.capsule_tint
        && let Some(layer) = view_layer(tint.as_ref())
    {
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
    let Some(lock) = STATE.get() else {
        return;
    };

    let (panel_obj, action) = {
        let Ok(mut g) = lock.lock() else {
            return;
        };
        let Some(p_obj) = g.panel.clone() else {
            return;
        };
        if let Some(pending) = g.pending_promote.take() {
            let _ = g
                .ctrl
                .handle_action(UiAction::PromoteRecent(pending.recent_idx), None);
        }
        if g.pending_root_approve_ticks > 0 {
            g.pending_root_approve_ticks = 0;
            let _ = g.ctrl.handle_action(UiAction::ApprovePendingRoot, None);
        }
        let act = g
            .action_map
            .iter()
            .find(|(ptr, _)| *ptr == this_addr)
            .map(|(_, a)| *a);
        (p_obj, act)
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

    let panel = panel_obj.as_ref();
    if let Ok(mut g) = lock.lock() {
        match act {
            UiAction::ApprovePendingRoot => {
                g.pending_root_approve_ticks = 11;
                ensure_promote_timer_running(&mut g);
                autoreleasepool(|_| rebuild_panel_ui(panel, &mut g, TransitionKind::None));
            }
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
            UiAction::ToggleBuiltinReadonly => {
                let was_on = g.ctrl.snapshot.builtin_readonly_enabled;
                if g.ctrl.handle_action(act, None) {
                    g.animate_builtin_toggle_delta = Some(if was_on { -16.0 } else { 16.0 });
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
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
        && let Some(ref panel_obj) = g.panel
    {
        let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
        let frame: NSRect = unsafe { msg_send![panel_obj.as_ref(), frame] };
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
    let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
        && g.dragging_active
        && let Some(panel_obj) = g.panel.clone()
    {
        let dx = mouse.x - g.drag_start_mouse.x;
        let dy = mouse.y - g.drag_start_mouse.y;
        if dx.abs() + dy.abs() > 4.0 {
            g.did_drag = true;
        }
        if g.did_drag {
            let vm = g.ctrl.view_model_for_lang(g.last_lang);
            let (w, h) = dimensions_for_vm(&vm, g.pending_root_approve_ticks > 0);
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
                    clamp_to_screen_visible_frame(gem.rect),
                );
                nx = clamped_xy.0;
                ny = clamped_xy.1;
                g.right_inset = r_in;
                g.bottom_offset = b_off;
            }
            unsafe {
                let _: () = msg_send![panel_obj.as_ref(), setFrameOrigin: point(nx, ny)];
            }
        }
    }
}

unsafe extern "C-unwind" fn drag_mouse_up(_this: *const AnyObject, _cmd: Sel, _ev: *mut AnyObject) {
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
        && let Some(panel_obj) = g.panel.clone()
    {
        let panel = panel_obj.as_ref();
        let frame: NSRect = unsafe { msg_send![panel, frame] };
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
    autoreleasepool(|_| {
        let Some(lock) = STATE.get() else {
            return;
        };
        let Ok(mut g) = lock.lock() else {
            return;
        };
        let Some(panel_obj) = g.panel.clone() else {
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
                rebuild_panel_ui(panel_obj.as_ref(), &mut g, TransitionKind::None);
            }
        }

        if g.pending_root_approve_ticks > 0 {
            if g.pending_root_approve_ticks <= 1 {
                g.pending_root_approve_ticks = 0;
                if g.ctrl.handle_action(UiAction::ApprovePendingRoot, None) {
                    g.celebrate_workspace_badge = true;
                    rebuild_panel_ui(panel_obj.as_ref(), &mut g, TransitionKind::None);
                }
            } else {
                g.pending_root_approve_ticks -= 1;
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
    autoreleasepool(|_| {
        let Some(lock) = STATE.get() else {
            return;
        };

        if companion_stop_path().exists() || load_saved_ui_state().hidden {
            let panel_opt = lock.lock().ok().and_then(|g| g.panel.clone());
            if let Some(panel_obj) = panel_opt {
                stop_app_loop(panel_obj.as_ref());
            }
            return;
        }

        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.dragging_active {
            let pressed: usize = unsafe { msg_send![class!(NSEvent), pressedMouseButtons] };
            if should_clear_stuck_drag(g.dragging_active, pressed) {
                g.dragging_active = false;
                g.did_drag = false;
            }
        }
        if !g.dragging_active
            && let Some(panel_obj) = g.panel.clone()
        {
            let panel = panel_obj.as_ref();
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
            let lang_changed = g.tick_counter % 2 == 0 && system_ui_lang() != g.last_lang;
            let data_changed = g.ctrl.poll_external_changes();
            let need_rebuild = (theme_changed || lang_changed || data_changed)
                && g.pending_promote.is_none()
                && g.pending_root_approve_ticks == 0;

            let scan = scan_onscreen_windows();

            match scan.gemini {
                Some(gem) => {
                    g.last_gem = Some(gem);
                    if need_rebuild {
                        rebuild_panel_ui(panel, &mut g, TransitionKind::None);
                    }
                    let vm = g.ctrl.view_model_for_lang(g.last_lang);
                    let expected = anchored_rect_for_vm(
                        &vm,
                        g.pending_root_approve_ticks > 0,
                        g.right_inset,
                        g.bottom_offset,
                        Some(gem),
                    );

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
                    if is_occluded_by_front_windows(expected, gem.rect, &scan.above_rects) {
                        if !g.hidden_by_tracker || is_vis.as_bool() || scan.own_window_onscreen {
                            unsafe {
                                let _: () = msg_send![panel, orderOut: None::<&AnyObject>];
                            }
                            g.hidden_by_tracker = true;
                        }
                    } else if should_restore_companion_panel(
                        g.hidden_by_tracker,
                        is_vis.as_bool(),
                        scan.own_window_onscreen,
                    ) {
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
                    if !g.hidden_by_tracker || scan.own_window_onscreen {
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
    if !crate::exec::can_host_macos_gui() {
        return Ok(());
    }
    let _ = size;
    let Some(_lock_guard) = ProcessFileLock::try_acquire(&companion_lock_path()) else {
        return Ok(());
    };
    let _ = write_private_bytes_atomic(
        &companion_pid_path(),
        format!("{}\n", std::process::id()).as_bytes(),
    );

    let saved = load_saved_ui_state();
    let ctrl = CompanionController::new(policy);

    let run_res = autoreleasepool(|_| -> Result<(), String> {
        let app = shared_app();
        set_accessory_activation_policy(&app);
        let dark = is_dark_mode(&app);
        let lang = system_ui_lang();

        // Prevent macOS App Nap from suspending our 0.35s window-tracking timer while the
        // accessory NSPanel is ordered out (`NSActivityUserInitiatedAllowingIdleSystemSleep`).
        let activity_token = unsafe {
            let proc_info: Retained<AnyObject> = msg_send![class!(NSProcessInfo), processInfo];
            let tok: Option<Retained<AnyObject>> = msg_send![
                &proc_info,
                beginActivityWithOptions: 0x00FF_FFFFu64,
                reason: ns_string!("Track Gemini window focus and companion capsule visibility")
            ];
            tok.map(|t| MainObj::new(&t))
        };

        let initial_scan = scan_onscreen_windows();
        let initial_gem = initial_scan.gemini;
        let init_vm = ctrl.view_model_for_lang(lang);
        let initial_lrect = anchored_rect_for_vm(
            &init_vm,
            false,
            saved.right_inset as f64,
            saved.bottom_offset as f64,
            initial_gem,
        );
        let initially_visible = match initial_gem {
            Some(gem) => {
                !is_occluded_by_front_windows(initial_lrect, gem.rect, &initial_scan.above_rects)
            }
            None => false,
        };

        let panel = create_non_activating_panel(
            to_ns_rect(initial_lrect),
            3,
            (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8),
        )
        .ok_or_else(|| "failed to create macOS companion NSPanel".to_string())?;

        let classes = ensure_classes();
        let target: Retained<AnyObject> = unsafe { msg_send![classes.timer_target, new] };

        let global = MacCompanionGlobal {
            ctrl,
            panel: Some(MainObj::new(&panel)),
            anim_target: Some(MainObj::new(&target)),
            activity_token,
            right_inset: saved.right_inset as f64,
            bottom_offset: saved.bottom_offset as f64,
            last_gem: initial_gem,
            hidden_by_tracker: !initially_visible,
            last_dark: dark,
            last_lang: lang,
            last_collapsed_w: initial_lrect.w,
            drag_start_mouse: point(0.0, 0.0),
            drag_start_origin: point(initial_lrect.x, initial_lrect.y),
            dragging_active: false,
            did_drag: false,
            drag_click_expand: true,
            tick_counter: 0,
            action_map: Vec::new(),
            hover_map: Vec::new(),
            capsule_tint: None,
            anim_timer: None,
            pending_promote: None,
            pending_root_approve_ticks: 0,
            animate_toggle_delta: None,
            animate_builtin_toggle_delta: None,
            celebrate_rules_badge: false,
            celebrate_workspace_badge: false,
        };
        let _ = STATE.set(Mutex::new(global));
        if let Some(lock) = STATE.get()
            && let Ok(mut g) = lock.lock()
        {
            rebuild_panel_ui(&panel, &mut g, TransitionKind::None);
        }

        let timer: Retained<AnyObject> = unsafe {
            let t: Retained<AnyObject> = msg_send![
                class!(NSTimer),
                scheduledTimerWithTimeInterval: 0.35f64,
                target: &*target,
                selector: sel!(onCompanionTick:),
                userInfo: None::<&AnyObject>,
                repeats: true
            ];
            let rl: Retained<AnyObject> = msg_send![class!(NSRunLoop), currentRunLoop];
            let _: () = msg_send![&rl, addTimer: &*t, forMode: ns_string!("kCFRunLoopCommonModes")];
            t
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
        PRESSED_PILL_PTR.store(0, Ordering::SeqCst);
        if let Some(lock) = STATE.get()
            && let Ok(mut g) = lock.lock()
        {
            stop_promote_timer_if_idle(&mut g);
            g.hover_map.clear();
            g.action_map.clear();
            g.capsule_tint = None;
            g.anim_target = None;
            g.activity_token = None;
            g.panel = None;
        }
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
                let alive = is_gemini_unbox_process(pid);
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
        let scan = scan_onscreen_windows();
        match scan.gemini {
            Some(g) => {
                let expected = anchored_rect_for_vm(
                    &vm,
                    false,
                    saved.right_inset as f64,
                    saved.bottom_offset as f64,
                    Some(g),
                );
                let occluded = is_occluded_by_front_windows(expected, g.rect, &scan.above_rects);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::note_untrusted_workspace;
    use crate::paths::canonicalize_clean;

    #[test]
    fn companion_self_heal_helpers_recover_from_stuck_drag_and_windowserver_desync() {
        assert!(should_clear_stuck_drag(true, 0));
        assert!(should_clear_stuck_drag(true, 1 << 1)); // right button only
        assert!(!should_clear_stuck_drag(true, 1)); // primary button still held
        assert!(!should_clear_stuck_drag(false, 0));

        assert!(!should_restore_companion_panel(false, true, true));
        assert!(should_restore_companion_panel(true, true, true));
        assert!(should_restore_companion_panel(false, false, true));
        assert!(should_restore_companion_panel(false, true, false)); // WindowServer dropped panel
    }

    #[test]
    fn bilingual_labels_fit_macos_prism_island_widths_without_clipping() {
        autoreleasepool(|_| {
            let _app = shared_app();
            let tmp = tempfile::tempdir().unwrap();
            let long_repo = tmp
                .path()
                .join("very-long-enterprise-monorepo-workspace-name");
            fs::create_dir_all(&long_repo).unwrap();
            let long_repo = canonicalize_clean(&long_repo).unwrap();

            let policy = PolicyConfig {
                allowed_roots: Vec::new(),
                allowlist_path: tmp.path().join("allowlist.json"),
            };
            assert!(note_untrusted_workspace(&policy, &long_repo).is_some());
            let ctrl = CompanionController::new(policy);

            let seg_w = EXPANDED_W - 28.0;
            let tab_w = ((seg_w - 8.0) / 3.0).floor();
            let max_tab_title_w = tab_w - 18.0 - 10.0; // badge_w >= 18.0

            let f_tab = sys_font(11.0, 0.38);
            let f_pill_btn = sys_font(11.0, 0.34);
            let f_add_btn = sys_font(11.0, 0.30);
            let f_sub = sys_font(10.4, 0.12);
            let f_foot = sys_font(10.5, 0.12);

            let f_title = sys_font(14.2, 0.46);
            let f_ver = mono_font(11.0, 0.20);
            let f_aqua = sys_font(10.2, 0.36);
            let f_toggle = sys_font(11.2, 0.26);

            for lang in [UiLang::Zh, UiLang::En] {
                let vm = ctrl.view_model_for_lang(lang);

                // Assert stretched Dynamic Island root prompt fits comfortably inside min Gemini width (320pt)
                let m_idle = CollapsedMetrics::measure(&vm, false);
                let m_done = CollapsedMetrics::measure(&vm, true);
                assert!(
                    m_idle.total_w <= 304.0,
                    "stretched collapsed capsule ({:.1}pt) exceeds 304pt budget",
                    m_idle.total_w
                );
                assert!(
                    m_done.total_w <= 304.0,
                    "celebrating collapsed capsule ({:.1}pt) exceeds 304pt budget",
                    m_done.total_w
                );

                let pr_card = vm
                    .pending_root_card
                    .as_ref()
                    .expect("pending_root_card should exist");
                for root_pill in [pr_card.trust_btn, pr_card.trusted_done_btn] {
                    let rw = measure_label_width(root_pill, &f_pill_btn);
                    assert!(
                        rw <= 72.0,
                        "pending root pill '{}' ({:.1}pt) exceeds 72pt",
                        root_pill,
                        rw
                    );
                }
                let root_sub_w = measure_label_width(pr_card.subtitle, &f_sub);
                assert!(
                    root_sub_w <= (seg_w - 150.0),
                    "pending root subtitle '{}' ({:.1}pt) exceeds {:.1}pt",
                    pr_card.subtitle,
                    root_sub_w,
                    seg_w - 150.0
                );

                // Assert header bar left cluster + status badge never collide with Auto-Update toggle
                let title_w = measure_label_width("Unbox", &f_title);
                let ver_w = measure_label_width("v12.34.56", &f_ver); // worst-case multi-digit version
                let toggle_lbl_w = measure_label_width(vm.auto_update_label, &f_toggle).ceil();
                let toggle_w = toggle_lbl_w + 45.0;
                let toggle_x = (EXPANDED_W - 49.0 - toggle_w).round();
                for badge_txt in ["● Aqua 在线", "● Aqua Live", "● 独立会话", "● Isolated"]
                {
                    let aqua_x = 43.0 + title_w + 4.0 + ver_w + 6.0;
                    let aqua_w = (measure_label_width(badge_txt, &f_aqua) + 10.0).max(66.0);
                    assert!(
                        aqua_x + aqua_w + 10.0 <= toggle_x,
                        "header badge '{}' right edge ({:.1}pt) collides with '{}' toggle_x ({:.1}pt)",
                        badge_txt,
                        aqua_x + aqua_w,
                        vm.auto_update_label,
                        toggle_x
                    );
                }

                for tab_lbl in [
                    vm.tab_recent_title,
                    vm.tab_rules_title,
                    vm.tab_workspace_title,
                ] {
                    let w = measure_label_width(tab_lbl, &f_tab);
                    assert!(
                        w <= max_tab_title_w + 1.0,
                        "tab label '{}' ({:.1}pt) exceeds {:.1}pt",
                        tab_lbl,
                        w,
                        max_tab_title_w
                    );
                }

                for pill_lbl in [
                    vm.promote_exact_btn,
                    vm.promote_prefix_btn,
                    vm.promoted_done_btn,
                ] {
                    let w = measure_label_width(pill_lbl, &f_pill_btn);
                    assert!(
                        w <= 72.0,
                        "promote pill '{}' ({:.1}pt) exceeds 72pt",
                        pill_lbl,
                        w
                    );
                }

                let rev_w = measure_label_width(vm.client_review_tag, &sys_font(10.2, 0.36));
                assert!(
                    rev_w <= 76.0,
                    "client review pill '{}' ({:.1}pt) exceeds 76pt",
                    vm.client_review_tag,
                    rev_w
                );

                let onetime_w = measure_label_width(vm.dynamic_onetime_tag, &f_sub);
                assert!(
                    onetime_w <= 72.0,
                    "one-time tag '{}' ({:.1}pt) exceeds 72pt",
                    vm.dynamic_onetime_tag,
                    onetime_w
                );

                let add_w = measure_label_width(vm.add_folder_btn, &f_add_btn);
                let add_btn_w = (add_w.ceil() + 22.0).max(90.0);
                let add_btn_x = EXPANDED_W - 14.0 - add_btn_w;

                for subline in [
                    vm.empty_recent_subline,
                    vm.empty_rules_subline,
                    vm.empty_workspace_subline,
                ] {
                    let w = measure_label_width(subline, &f_sub);
                    assert!(
                        w <= (seg_w - 24.0),
                        "empty subline '{}' ({:.1}pt) exceeds {:.1}pt",
                        subline,
                        w,
                        seg_w - 24.0
                    );
                }

                let f_cmd = mono_font(11.6, 0.22);
                let b_title_w = measure_label_width(vm.builtin_card.title, &f_cmd);
                assert!(
                    b_title_w <= (seg_w - 92.0),
                    "builtin card title '{}' ({:.1}pt) exceeds {:.1}pt",
                    vm.builtin_card.title,
                    b_title_w,
                    seg_w - 92.0
                );
                for sub_variant in [
                    vm.builtin_card.subtitle.as_str(),
                    lang.pick(
                        "授权目录内默认放行 · 已单独屏蔽 12 项",
                        "Active in trusted folders · 12 muted",
                    ),
                    lang.pick(
                        "已关闭 · 只读命令需手动确认或单独加白名单",
                        "Disabled · Read-only commands require approval",
                    ),
                ] {
                    let b_sub_w = measure_label_width(sub_variant, &f_sub);
                    assert!(
                        b_sub_w <= (seg_w - 92.0),
                        "builtin card subtitle '{}' ({:.1}pt) exceeds {:.1}pt",
                        sub_variant,
                        b_sub_w,
                        seg_w - 92.0
                    );
                }

                let foot_w = measure_label_width(vm.footer_hint, &f_foot);
                assert!(
                    foot_w <= (add_btn_x - 24.0),
                    "footer hint '{}' ({:.1}pt) exceeds {:.1}pt",
                    vm.footer_hint,
                    foot_w,
                    add_btn_x - 24.0
                );
            }
        });
    }
}
