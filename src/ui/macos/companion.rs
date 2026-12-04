//! Layer 3: Native macOS Apple Silicon Companion Capsule (`objc2` + `AppKit` + `CoreGraphics`).
//!
//! Renders pre-formatted `CompanionViewModel` and delegates all geometry/occlusion math
//! to `ui::geometry`.

use super::kit::{
    ALIGN_CENTER, ALIGN_LEFT, ALIGN_RIGHT, LINE_BREAK_TRUNCATE_MIDDLE, Rgba, add_subview,
    alloc_init_frame, create_non_activating_panel, is_dark_mode, make_label, make_layer_view,
    mono_font, point, primary_screen_height, rect, set_accessory_activation_policy, set_layer_bg,
    set_layer_border, set_layer_corner_radius, set_tooltip, shared_app, srgb, stop_app_loop,
    sys_font, view_layer,
};
use crate::fs_store::ProcessFileLock;
use crate::policy::PolicyConfig;
use crate::ui::companion::{
    CompanionController, UPDATE_CHECK_TICK_STRIDE, UiAction, companion_lock_path,
    companion_pid_path, companion_stop_path, load_saved_ui_state, save_anchor_offsets,
};
use crate::ui::geometry::{
    LogicalRect, OriginYAxis, PanelMode, PanelSizing, clamp_drag_and_compute_offsets,
    compute_anchored_rect, is_gemini_window_label, is_occluded_by_front_windows,
};
use crate::ui::pick_workspace_folder;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSString, ns_string};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

const SIZING: PanelSizing = PanelSizing {
    collapsed_w: 112.0,
    collapsed_update_extra_w: 14.0,
    collapsed_h: 30.0,
    expanded_w: 356.0,
    expanded_h: 398.0,
    expanded_update_extra_h: 38.0,
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut AnyObject;
}

#[derive(Copy, Clone, Debug)]
struct HostWindowInfo {
    window_number: isize,
    rect: LogicalRect,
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

struct CompanionClasses {
    timer_target: &'static AnyClass,
    pill: &'static AnyClass,
    drag: &'static AnyClass,
    sublayer: &'static AnyClass,
}

static PANEL_PTR: AtomicUsize = AtomicUsize::new(0);
static PRESSED_PILL_PTR: AtomicUsize = AtomicUsize::new(0);
static STATE: OnceLock<Mutex<MacCompanionGlobal>> = OnceLock::new();
static CLASSES_ONCE: OnceLock<CompanionClasses> = OnceLock::new();

#[inline]
fn to_ns_rect(r: LogicalRect) -> NSRect {
    rect(r.x, r.y, r.w, r.h)
}

fn anchored_rect_for(
    mode: PanelMode,
    has_update: bool,
    right_inset: f64,
    bottom_offset: f64,
    gem: Option<HostWindowInfo>,
) -> LogicalRect {
    let (w, h) = SIZING.size_for(mode, has_update);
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
        LINE_BREAK_TRUNCATE_MIDDLE,
    )
}

#[allow(clippy::too_many_arguments)]
fn make_pill_button(
    pill_cls: &AnyClass,
    frame: NSRect,
    title: &str,
    bg_rgba: Rgba,
    border_rgba: Option<Rgba>,
    text_color: &AnyObject,
    font: &AnyObject,
    action: UiAction,
    action_map: &mut Vec<(usize, UiAction)>,
) -> Retained<AnyObject> {
    let pill = make_layer_view(pill_cls, frame);
    if let Some(layer) = view_layer(&pill) {
        set_layer_corner_radius(&layer, 7.0);
        set_layer_bg(&layer, bg_rgba);
        if let Some(b_rgba) = border_rgba {
            set_layer_border(&layer, 1.0, b_rgba);
        }
    }
    let lbl = single_line_label(
        rect(
            0.0,
            ((frame.size.height - 16.0) / 2.0).floor(),
            frame.size.width,
            16.0,
        ),
        title,
        font,
        text_color,
        ALIGN_CENTER,
    );
    add_subview(&pill, &lbl);
    action_map.push((Retained::as_ptr(&pill) as usize, action));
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
    action: UiAction,
    action_map: &mut Vec<(usize, UiAction)>,
) -> Retained<AnyObject> {
    let toggle = make_layer_view(pill_cls, frame);
    set_tooltip(&toggle, tooltip);

    let track_w = 34.0;
    let track_h = 18.0;
    let track_x = frame.size.width - track_w - 2.0;
    let track_y = ((frame.size.height - track_h) / 2.0).floor();

    let lbl = single_line_label(
        rect(
            0.0,
            ((frame.size.height - 16.0) / 2.0).floor(),
            (track_x - 5.0).max(10.0),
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
        set_layer_corner_radius(&t_layer, track_h / 2.0);
        if is_on {
            let on_rgba = if dark {
                (0.188, 0.820, 0.345, 1.0)
            } else {
                (0.204, 0.780, 0.349, 1.0)
            };
            set_layer_bg(&t_layer, on_rgba);
        } else {
            let (off_bg, off_border) = if dark {
                ((0.245, 0.260, 0.298, 1.0), (0.335, 0.355, 0.400, 0.90))
            } else {
                ((0.825, 0.840, 0.870, 1.0), (0.745, 0.765, 0.805, 0.95))
            };
            set_layer_bg(&t_layer, off_bg);
            set_layer_border(&t_layer, 1.0, off_border);
        }
    }

    let knob_d = 14.0;
    let knob_x = if is_on { track_w - knob_d - 2.0 } else { 2.0 };
    let knob = make_layer_view(sub_cls, rect(knob_x, 2.0, knob_d, knob_d));
    if let Some(k_layer) = view_layer(&knob) {
        set_layer_corner_radius(&k_layer, knob_d / 2.0);
        set_layer_bg(&k_layer, (1.0, 1.0, 1.0, 1.0));
        set_layer_border(&k_layer, 0.5, (0.0, 0.0, 0.0, 0.12));
    }
    add_subview(&track, &knob);
    add_subview(&toggle, &track);

    action_map.push((Retained::as_ptr(&toggle) as usize, action));
    toggle
}

fn rebuild_panel_ui(panel: &AnyObject, g: &mut MacCompanionGlobal) {
    let app = shared_app();
    let dark = is_dark_mode(&app);
    let classes = ensure_classes();
    g.action_map.clear();

    let vm = g.ctrl.view_model();
    let has_update = vm.update_banner.is_some();
    let target_lrect = anchored_rect_for(
        vm.mode,
        has_update,
        g.right_inset,
        g.bottom_offset,
        g.last_gem,
    );
    let target_frame = to_ns_rect(target_lrect);
    unsafe {
        let _: () = msg_send![panel, setFrame: target_frame, display: true];
    }

    let (w, h) = (target_lrect.w, target_lrect.h);
    let root = make_layer_view(class!(NSView), rect(0.0, 0.0, w, h));
    if let Some(root_layer) = view_layer(&root) {
        let radius = if vm.mode == PanelMode::Collapsed {
            15.0
        } else {
            13.0
        };
        set_layer_corner_radius(&root_layer, radius);
        let (bg, border) = if dark {
            ((0.114, 0.122, 0.141, 0.97), (0.245, 0.260, 0.300, 1.0))
        } else {
            ((0.992, 0.994, 0.998, 0.98), (0.835, 0.851, 0.886, 1.0))
        };
        set_layer_bg(&root_layer, bg);
        set_layer_border(&root_layer, 1.0, border);
    }

    let fg_primary = srgb(if dark {
        (0.960, 0.968, 0.980, 1.0)
    } else {
        (0.080, 0.105, 0.160, 1.0)
    });
    let fg_muted = srgb(if dark {
        (0.620, 0.650, 0.705, 1.0)
    } else {
        (0.420, 0.450, 0.510, 1.0)
    });
    let white_fg = srgb((1.0, 1.0, 1.0, 1.0));
    let accent_blue_bg: Rgba = if dark {
        (0.055, 0.518, 1.0, 1.0)
    } else {
        (0.0, 0.478, 1.0, 1.0)
    };
    let neutral_btn_bg: Rgba = if dark {
        (0.185, 0.196, 0.224, 1.0)
    } else {
        (0.935, 0.942, 0.958, 1.0)
    };
    let reminder_dot_rgba: Rgba = (1.0, 0.34, 0.18, 1.0);

    match vm.mode {
        PanelMode::Collapsed => {
            g.drag_click_expand = true;
            let surf = alloc_init_frame(classes.drag, rect(0.0, 0.0, w, h));
            let lbl_w = if has_update { w - 24.0 } else { w - 16.0 };
            let f_badge = sys_font(12.0, 0.28);
            let lbl = single_line_label(
                rect(8.0, 6.0, lbl_w, 17.0),
                &vm.collapsed_badge,
                &f_badge,
                &fg_primary,
                ALIGN_CENTER,
            );
            add_subview(&surf, &lbl);

            if let Some(ref tip) = vm.collapsed_update_tooltip {
                set_tooltip(&surf, tip);
                let dot = make_layer_view(class!(NSView), rect(w - 16.0, 11.0, 8.0, 8.0));
                if let Some(dot_layer) = view_layer(&dot) {
                    set_layer_corner_radius(&dot_layer, 4.0);
                    set_layer_bg(&dot_layer, reminder_dot_rgba);
                }
                add_subview(&surf, &dot);
            }

            add_subview(&root, &surf);
        }
        PanelMode::Expanded => {
            g.drag_click_expand = false;
            let drag_hdr = alloc_init_frame(classes.drag, rect(0.0, h - 40.0, w - 176.0, 40.0));
            let f_hdr = sys_font(13.0, 0.32);
            let hdr_lbl = single_line_label(
                rect(14.0, 10.0, 164.0, 18.0),
                &vm.header_title,
                &f_hdr,
                &fg_primary,
                ALIGN_LEFT,
            );
            add_subview(&drag_hdr, &hdr_lbl);
            add_subview(&root, &drag_hdr);

            let f_toggle = sys_font(11.2, 0.22);
            let toggle_auto = make_toggle_switch(
                classes.pill,
                classes.sublayer,
                rect(w - 170.0, h - 33.0, 94.0, 24.0),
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
                UiAction::ToggleAutoUpdate,
                &mut g.action_map,
            );
            add_subview(&root, &toggle_auto);

            let f_fold = sys_font(11.5, 0.22);
            let btn_fold = make_pill_button(
                classes.pill,
                rect(w - 68.0, h - 33.0, 54.0, 24.0),
                "收起 −",
                neutral_btn_bg,
                None,
                &fg_primary,
                &f_fold,
                UiAction::Collapse,
                &mut g.action_map,
            );
            add_subview(&root, &btn_fold);

            if let Some(ref banner_vm) = vm.update_banner {
                let banner = make_layer_view(class!(NSView), rect(12.0, 358.0, w - 24.0, 32.0));
                if let Some(b_layer) = view_layer(&banner) {
                    set_layer_corner_radius(&b_layer, 8.0);
                    let (b_bg, b_border) = if dark {
                        ((0.310, 0.175, 0.105, 0.52), (0.950, 0.420, 0.200, 0.55))
                    } else {
                        ((1.0, 0.952, 0.910, 1.0), (0.950, 0.520, 0.280, 0.65))
                    };
                    set_layer_bg(&b_layer, b_bg);
                    set_layer_border(&b_layer, 1.0, b_border);
                }

                let dot = make_layer_view(class!(NSView), rect(10.0, 12.0, 8.0, 8.0));
                if let Some(d_layer) = view_layer(&dot) {
                    set_layer_corner_radius(&d_layer, 4.0);
                    set_layer_bg(&d_layer, reminder_dot_rgba);
                }
                add_subview(&banner, &dot);

                let f_banner = sys_font(11.3, 0.24);
                let b_lbl = single_line_label(
                    rect(24.0, 7.0, w - 128.0, 17.0),
                    &banner_vm.message,
                    &f_banner,
                    &fg_primary,
                    ALIGN_LEFT,
                );
                add_subview(&banner, &b_lbl);
                add_subview(&root, &banner);

                let f_upg = sys_font(11.0, 0.28);
                let btn_upg = make_pill_button(
                    classes.pill,
                    rect(w - 84.0, 363.0, 66.0, 22.0),
                    banner_vm.button_title,
                    accent_blue_bg,
                    None,
                    &white_fg,
                    &f_upg,
                    UiAction::TriggerUpdate,
                    &mut g.action_map,
                );
                add_subview(&root, &btn_upg);
            }

            let f_sec = sys_font(11.2, 0.24);
            let f_empty = sys_font(11.5, 0.0);
            let f_mono = mono_font(11.5, 0.18);
            let f_mono_root = mono_font(11.3, 0.16);
            let f_btn_sm = sys_font(11.0, 0.28);
            let f_nav = sys_font(12.0, 0.25);
            let f_del = sys_font(12.5, 0.25);

            // Section 1: Recent
            let sec1_lbl = single_line_label(
                rect(14.0, 332.0, w - 28.0, 16.0),
                vm.recent_heading,
                &f_sec,
                &fg_muted,
                ALIGN_LEFT,
            );
            add_subview(&root, &sec1_lbl);

            if vm.recent_rows.is_empty() {
                let empty = single_line_label(
                    rect(14.0, 298.0, w - 28.0, 16.0),
                    vm.recent_empty,
                    &f_empty,
                    &fg_muted,
                    ALIGN_LEFT,
                );
                add_subview(&root, &empty);
            } else {
                let f_tag = sys_font(10.5, 0.12);
                for row in &vm.recent_rows {
                    let ry = 304.0 - (row.index as f64) * 26.0;
                    let lbl = single_line_label(
                        rect(16.0, ry, w - 98.0, 18.0),
                        &row.label,
                        &f_mono,
                        &fg_primary,
                        ALIGN_LEFT,
                    );
                    set_tooltip(&lbl, &row.tooltip);
                    add_subview(&root, &lbl);

                    if row.can_promote {
                        let btn = make_pill_button(
                            classes.pill,
                            rect(w - 74.0, ry - 2.0, 60.0, 21.0),
                            "+ 允许",
                            accent_blue_bg,
                            None,
                            &white_fg,
                            &f_btn_sm,
                            UiAction::PromoteRecent(row.index),
                            &mut g.action_map,
                        );
                        add_subview(&root, &btn);
                    } else {
                        let tag = single_line_label(
                            rect(w - 74.0, ry, 60.0, 17.0),
                            "单次脚本",
                            &f_tag,
                            &fg_muted,
                            ALIGN_RIGHT,
                        );
                        add_subview(&root, &tag);
                    }
                }
            }

            // Section 2: Allowed Rules
            let sec2_lbl = single_line_label(
                rect(14.0, 224.0, w - 90.0, 16.0),
                &vm.rules_heading,
                &f_sec,
                &fg_muted,
                ALIGN_LEFT,
            );
            add_subview(&root, &sec2_lbl);

            if vm.rules_has_pager {
                let prev = make_pill_button(
                    classes.pill,
                    rect(w - 66.0, 222.0, 24.0, 20.0),
                    "‹",
                    neutral_btn_bg,
                    None,
                    &fg_primary,
                    &f_nav,
                    UiAction::RulesPrev,
                    &mut g.action_map,
                );
                let next = make_pill_button(
                    classes.pill,
                    rect(w - 38.0, 222.0, 24.0, 20.0),
                    "›",
                    neutral_btn_bg,
                    None,
                    &fg_primary,
                    &f_nav,
                    UiAction::RulesNext,
                    &mut g.action_map,
                );
                add_subview(&root, &prev);
                add_subview(&root, &next);
            }

            if vm.rules_rows.is_empty() {
                let empty = single_line_label(
                    rect(16.0, 194.0, w - 32.0, 16.0),
                    vm.rules_empty,
                    &f_empty,
                    &fg_muted,
                    ALIGN_LEFT,
                );
                add_subview(&root, &empty);
            } else {
                for (row_pos, (abs_idx, disp)) in vm.rules_rows.iter().enumerate() {
                    let ry = 196.0 - (row_pos as f64) * 24.0;
                    let lbl = single_line_label(
                        rect(16.0, ry, w - 64.0, 17.0),
                        disp,
                        &f_mono,
                        &fg_primary,
                        ALIGN_LEFT,
                    );
                    add_subview(&root, &lbl);

                    let del = make_pill_button(
                        classes.pill,
                        rect(w - 42.0, ry - 2.0, 28.0, 20.0),
                        "×",
                        neutral_btn_bg,
                        None,
                        &fg_muted,
                        &f_del,
                        UiAction::RemoveRule(*abs_idx),
                        &mut g.action_map,
                    );
                    add_subview(&root, &del);
                }
            }

            // Section 3: Workspace Roots
            let sec3_lbl = single_line_label(
                rect(14.0, 92.0, w - 132.0, 16.0),
                &vm.roots_heading,
                &f_sec,
                &fg_muted,
                ALIGN_LEFT,
            );
            add_subview(&root, &sec3_lbl);

            let f_add_dir = sys_font(11.0, 0.24);
            let add_root_btn = make_pill_button(
                classes.pill,
                rect(w - 70.0, 90.0, 56.0, 20.0),
                "+ 目录",
                neutral_btn_bg,
                None,
                &fg_primary,
                &f_add_dir,
                UiAction::AddRootDialog,
                &mut g.action_map,
            );
            add_subview(&root, &add_root_btn);

            if vm.roots_has_pager {
                let prev = make_pill_button(
                    classes.pill,
                    rect(w - 124.0, 90.0, 22.0, 20.0),
                    "‹",
                    neutral_btn_bg,
                    None,
                    &fg_primary,
                    &f_nav,
                    UiAction::RootsPrev,
                    &mut g.action_map,
                );
                let next = make_pill_button(
                    classes.pill,
                    rect(w - 98.0, 90.0, 22.0, 20.0),
                    "›",
                    neutral_btn_bg,
                    None,
                    &fg_primary,
                    &f_nav,
                    UiAction::RootsNext,
                    &mut g.action_map,
                );
                add_subview(&root, &prev);
                add_subview(&root, &next);
            }

            if vm.roots_rows.is_empty() {
                let empty = single_line_label(
                    rect(16.0, 62.0, w - 32.0, 16.0),
                    vm.roots_empty,
                    &f_empty,
                    &fg_muted,
                    ALIGN_LEFT,
                );
                add_subview(&root, &empty);
            } else {
                for (row_pos, (abs_idx, short_disp, full_path)) in vm.roots_rows.iter().enumerate()
                {
                    let ry = 64.0 - (row_pos as f64) * 24.0;
                    let lbl = single_line_label(
                        rect(16.0, ry, w - 64.0, 17.0),
                        short_disp,
                        &f_mono_root,
                        &fg_primary,
                        ALIGN_LEFT,
                    );
                    set_tooltip(&lbl, full_path);
                    add_subview(&root, &lbl);

                    let del = make_pill_button(
                        classes.pill,
                        rect(w - 42.0, ry - 2.0, 28.0, 20.0),
                        "×",
                        neutral_btn_bg,
                        None,
                        &fg_muted,
                        &f_del,
                        UiAction::RemoveRoot(*abs_idx),
                        &mut g.action_map,
                    );
                    add_subview(&root, &del);
                }
            }
        }
    }

    unsafe {
        let _: () = msg_send![panel, setContentView: &*root];
    }
}

fn set_pill_opacity(pill: &AnyObject, opacity: f32) {
    if let Some(layer) = view_layer(pill) {
        unsafe {
            let _: () = msg_send![&layer, setOpacity: opacity];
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

unsafe extern "C-unwind" fn accepts_first_mouse(
    _this: *const AnyObject,
    _cmd: Sel,
    _ev: *mut AnyObject,
) -> Bool {
    Bool::YES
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
    set_pill_opacity(unsafe { &*this }, 0.72);
}

unsafe extern "C-unwind" fn pill_mouse_dragged(
    this: *const AnyObject,
    _cmd: Sel,
    ev: *mut AnyObject,
) {
    if !this.is_null() && PRESSED_PILL_PTR.load(Ordering::SeqCst) == this as usize {
        let view = unsafe { &*this };
        let inside = is_event_inside_view(view, ev);
        set_pill_opacity(view, if inside { 0.72 } else { 1.0 });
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
        let Ok(g) = lock.lock() else {
            return;
        };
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
    if let Ok(mut g) = lock.lock()
        && g.ctrl.handle_action(act, picked)
    {
        autoreleasepool(|_| rebuild_panel_ui(panel, &mut g));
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
    let mouse: NSPoint = unsafe { msg_send![class!(NSEvent), mouseLocation] };
    let frame: NSRect = unsafe { msg_send![panel, frame] };
    if let Some(lock) = STATE.get()
        && let Ok(mut g) = lock.lock()
    {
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
            let (w, h) = SIZING.size_for(g.ctrl.mode, g.ctrl.has_update());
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
            autoreleasepool(|_| rebuild_panel_ui(panel, &mut g));
        }
    }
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
                    let expected = anchored_rect_for(
                        g.ctrl.mode,
                        g.ctrl.has_update(),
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

                    if is_occluded_by_front_windows(expected, gem.rect, &above) {
                        if !g.hidden_by_tracker {
                            unsafe {
                                let _: () = msg_send![panel, orderOut: None::<&AnyObject>];
                            }
                            g.hidden_by_tracker = true;
                        }
                    } else if g.hidden_by_tracker {
                        unsafe {
                            let _: () = msg_send![panel, setLevel: 3isize];
                            let _: () = msg_send![panel, orderFrontRegardless];
                        }
                        g.hidden_by_tracker = false;
                    }
                }
                None => {
                    if need_rebuild {
                        rebuild_panel_ui(panel, &mut g);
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
        let timer_target = match ClassBuilder::new(c"GeminiCompanionTargetV6", class!(NSObject)) {
            Some(mut b) => {
                unsafe {
                    b.add_method(
                        sel!(onCompanionTick:),
                        on_companion_tick
                            as unsafe extern "C-unwind" fn(*const AnyObject, Sel, *mut AnyObject),
                    );
                }
                b.register()
            }
            None => AnyClass::get(c"GeminiCompanionTargetV6").unwrap_or(class!(NSObject)),
        };

        let pill = match ClassBuilder::new(c"GeminiActionPillV6", class!(NSView)) {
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
            None => AnyClass::get(c"GeminiActionPillV6").unwrap_or(class!(NSView)),
        };

        let drag = match ClassBuilder::new(c"GeminiDragSurfaceV6", class!(NSView)) {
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
            None => AnyClass::get(c"GeminiDragSurfaceV6").unwrap_or(class!(NSView)),
        };

        let sublayer = match ClassBuilder::new(c"GeminiSubLayerViewV6", class!(NSView)) {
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
            None => AnyClass::get(c"GeminiSubLayerViewV6").unwrap_or(class!(NSView)),
        };

        CompanionClasses {
            timer_target,
            pill,
            drag,
            sublayer,
        }
    })
}

pub fn run_macos_companion(policy: PolicyConfig) -> Result<(), String> {
    let Some(_lock_guard) = ProcessFileLock::try_acquire(&companion_lock_path()) else {
        return Ok(());
    };
    let _ = fs::write(companion_pid_path(), format!("{}\n", std::process::id()));

    let saved = load_saved_ui_state();
    let ctrl = CompanionController::new(policy);

    let run_res = autoreleasepool(|_| -> Result<(), String> {
        let app = shared_app();
        set_accessory_activation_policy(&app);

        let (initial_gem, initial_above) = scan_onscreen_windows(0);
        let initial_lrect = anchored_rect_for(
            ctrl.mode,
            ctrl.has_update(),
            saved.right_inset as f64,
            saved.bottom_offset as f64,
            initial_gem,
        );
        let initially_visible = match initial_gem {
            Some(gem) => !is_occluded_by_front_windows(initial_lrect, gem.rect, &initial_above),
            None => false,
        };

        let panel = create_non_activating_panel(to_ns_rect(initial_lrect), 3, (1 << 4) | (1 << 6))
            .ok_or_else(|| "failed to create macOS companion NSPanel".to_string())?;

        PANEL_PTR.store(Retained::as_ptr(&panel) as usize, Ordering::SeqCst);

        let global = MacCompanionGlobal {
            ctrl,
            right_inset: saved.right_inset as f64,
            bottom_offset: saved.bottom_offset as f64,
            locked_win_num: initial_gem.map(|g| g.window_number).unwrap_or(0),
            last_gem: initial_gem,
            hidden_by_tracker: !initially_visible,
            drag_start_mouse: point(0.0, 0.0),
            drag_start_origin: point(initial_lrect.x, initial_lrect.y),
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
            rebuild_panel_ui(&panel, &mut g);
        }

        let classes = ensure_classes();
        let target: Retained<AnyObject> = unsafe { msg_send![classes.timer_target, new] };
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
        PANEL_PTR.store(0, Ordering::SeqCst);
        Ok(())
    });

    let _ = fs::remove_file(companion_pid_path());
    run_res
}
