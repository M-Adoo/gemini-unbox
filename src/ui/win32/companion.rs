//! Layer 3: Native Windows Per-Monitor-DPI-Aware Companion Capsule (`windows-sys`).
//!
//! Uses `fs_store::ProcessFileLock` (unified with macOS), shared `ui::geometry` anchoring
//! and occlusion math, and shared localized `CompanionViewModel` strings (`zh` / `en`).

use super::kit::{
    apply_round_region, create_dpi_font, enable_per_monitor_dpi_awareness, scale_px, system_dpi,
    unscale_px, wide, window_dpi,
};
use crate::fs_store::ProcessFileLock;
use crate::i18n::{UiLang, system_ui_lang};
use crate::policy::PolicyConfig;
use crate::ui::companion::{
    CompanionController, UPDATE_CHECK_TICK_STRIDE, UiAction, companion_lock_path,
    companion_stop_path, load_saved_ui_state, save_anchor_offsets,
};
use crate::ui::geometry::{
    LogicalRect, OriginYAxis, PanelMode, PanelSizing, clamp_drag_and_compute_offsets,
    compute_anchored_rect, is_gemini_window_label, is_occluded_by_front_windows,
};
use crate::ui::pick_workspace_folder;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, Ellipse, EndPaint, HFONT,
    InvalidateRect, PAINTSTRUCT, PS_SOLID, RoundRect, SelectObject,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetCursorPos,
    GetMessageW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, HMENU, HWND_TOPMOST,
    IDC_ARROW, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SendMessageW, SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_COMMAND, WM_DESTROY,
    WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETFONT, WM_TIMER,
    WNDCLASSEXW, WS_BORDER, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

const SIZING: PanelSizing = PanelSizing {
    collapsed_w: 120.0,
    collapsed_update_extra_w: 16.0,
    collapsed_h: 32.0,
    expanded_w: 396.0,
    expanded_h: 412.0,
    expanded_update_extra_h: 36.0,
};

const TIMER_ID_POLL: usize = 7001;

struct WinEnumCtx {
    my_pid: u32,
    locked_hwnd: usize,
    found_hwnd: usize,
    found_rect: Option<RECT>,
    above_rects: Vec<RECT>,
}

struct WinCompanionGlobal {
    ctrl: CompanionController,
    hinst: usize,
    dpi: u32,
    last_lang: UiLang,
    ui_font: usize,
    mono_font: usize,
    right_inset_logical: i32,
    bottom_offset_logical: i32,
    locked_gem_hwnd: usize,
    last_gem_rect: Option<RECT>,
    hidden_by_tracker: bool,
    dragging: bool,
    did_drag: bool,
    drag_start_pt: POINT,
    drag_start_win: POINT,
    drag_click_expand: bool,
    tick_counter: u32,
    children: Vec<usize>,
    cmd_map: Vec<(usize, UiAction)>,
}

static WIN_STATE: OnceLock<Mutex<WinCompanionGlobal>> = OnceLock::new();

fn rect_to_logical(r: RECT) -> LogicalRect {
    LogicalRect::new(
        r.left as f64,
        r.top as f64,
        (r.right - r.left) as f64,
        (r.bottom - r.top) as f64,
    )
}

fn mode_dims_px(mode: PanelMode, has_update: bool, dpi: u32) -> (i32, i32) {
    let (lw, lh) = SIZING.size_for(mode, has_update);
    (scale_px(lw as i32, dpi), scale_px(lh as i32, dpi))
}

fn compute_win_rect(
    mode: PanelMode,
    has_update: bool,
    right_inset_logical: i32,
    bottom_offset_logical: i32,
    dpi: u32,
    gem: Option<RECT>,
) -> RECT {
    let (w, h) = mode_dims_px(mode, has_update, dpi);
    let saved = load_saved_ui_state();
    let fallback = (
        saved.window_x.unwrap_or(1100) as f64,
        saved.window_y.unwrap_or(720) as f64,
    );
    let anchored = compute_anchored_rect(
        OriginYAxis::TopDown,
        w as f64,
        h as f64,
        scale_px(right_inset_logical, dpi) as f64,
        scale_px(bottom_offset_logical, dpi) as f64,
        scale_px(12, dpi) as f64,
        gem.map(rect_to_logical),
        fallback,
    );
    let x = anchored.x as i32;
    let y = anchored.y as i32;
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn is_occluded_win(panel_r: RECT, gem_r: RECT, above: &[RECT]) -> bool {
    let above_l: Vec<LogicalRect> = above.iter().copied().map(rect_to_logical).collect();
    is_occluded_by_front_windows(rect_to_logical(panel_r), rect_to_logical(gem_r), &above_l)
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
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
        let mut r: RECT = zeroed();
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
            String::from_utf16_lossy(&title_buf[..tlen as usize])
        } else {
            String::new()
        };

        let mut proc_match = false;
        if pid != 0 {
            let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if !hproc.is_null() {
                let mut pbuf = [0u16; 512];
                let mut plen: u32 = 512;
                if QueryFullProcessImageNameW(hproc, 0, pbuf.as_mut_ptr(), &mut plen) != 0 {
                    let exe = String::from_utf16_lossy(&pbuf[..plen as usize]);
                    if is_gemini_window_label(&exe) {
                        proc_match = true;
                    }
                }
                CloseHandle(hproc);
            }
        }

        if (proc_match || is_gemini_window_label(&title))
            && ctx.locked_hwnd == 0
            && w >= 320
            && h >= 240
        {
            ctx.found_hwnd = hwnd as usize;
            ctx.found_rect = Some(r);
            return 0;
        }

        ctx.above_rects.push(r);
        1
    }
}

unsafe fn scan_gemini_win(locked_hwnd: usize) -> (usize, Option<RECT>, Vec<RECT>) {
    unsafe {
        let my_pid = GetCurrentProcessId();
        let mut ctx = WinEnumCtx {
            my_pid,
            locked_hwnd,
            found_hwnd: 0,
            found_rect: None,
            above_rects: Vec::new(),
        };
        EnumWindows(
            Some(enum_windows_proc),
            &mut ctx as *mut WinEnumCtx as LPARAM,
        );
        if ctx.found_rect.is_none() && locked_hwnd != 0 {
            let mut retry = WinEnumCtx {
                my_pid,
                locked_hwnd: 0,
                found_hwnd: 0,
                found_rect: None,
                above_rects: Vec::new(),
            };
            EnumWindows(
                Some(enum_windows_proc),
                &mut retry as *mut WinEnumCtx as LPARAM,
            );
            return (retry.found_hwnd, retry.found_rect, retry.above_rects);
        }
        (ctx.found_hwnd, ctx.found_rect, ctx.above_rects)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn add_ctrl(
    parent: HWND,
    g: &mut WinCompanionGlobal,
    cls_name: &str,
    text: &str,
    style: u32,
    lx: i32,
    ly: i32,
    lw: i32,
    lh: i32,
    font: usize,
    action: Option<UiAction>,
) {
    let dpi = g.dpi;
    unsafe {
        let id = if let Some(act) = action {
            let next_id = 1001usize + g.cmd_map.len();
            g.cmd_map.push((next_id, act));
            next_id
        } else {
            0
        };
        let cls_w = wide(cls_name);
        let text_w = wide(text);
        let child = CreateWindowExW(
            0,
            cls_w.as_ptr(),
            text_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            scale_px(lx, dpi),
            scale_px(ly, dpi),
            scale_px(lw, dpi),
            scale_px(lh, dpi),
            parent,
            id as HMENU,
            g.hinst as HINSTANCE,
            null_mut(),
        );
        if !child.is_null() {
            SendMessageW(child, WM_SETFONT, font, 1);
            g.children.push(child as usize);
        }
    }
}

unsafe fn refresh_fonts_for_dpi(g: &mut WinCompanionGlobal, new_dpi: u32) {
    if g.dpi == new_dpi && g.ui_font != 0 && g.mono_font != 0 {
        return;
    }
    unsafe {
        if g.ui_font != 0 {
            DeleteObject(g.ui_font as _);
        }
        if g.mono_font != 0 {
            DeleteObject(g.mono_font as _);
        }
    }
    g.dpi = new_dpi;
    g.ui_font = create_dpi_font(14, 500, "Segoe UI", new_dpi) as usize;
    g.mono_font = create_dpi_font(14, 500, "Consolas", new_dpi) as usize;
}

unsafe fn rebuild_win32_ui(hwnd: HWND, g: &mut WinCompanionGlobal) {
    unsafe {
        for ch in g.children.drain(..) {
            DestroyWindow(ch as HWND);
        }
        g.cmd_map.clear();

        let cur_dpi = window_dpi(hwnd);
        refresh_fonts_for_dpi(g, cur_dpi);
        let lang = system_ui_lang();
        g.last_lang = lang;

        let vm = g.ctrl.view_model_for_lang(lang);
        let has_update = vm.update_banner.is_some();
        let r = compute_win_rect(
            vm.mode,
            has_update,
            g.right_inset_logical,
            g.bottom_offset_logical,
            g.dpi,
            g.last_gem_rect,
        );
        let w_px = r.right - r.left;
        let h_px = r.bottom - r.top;
        SetWindowPos(
            hwnd,
            null_mut(),
            r.left,
            r.top,
            w_px,
            h_px,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        let corner_logical = if vm.mode == PanelMode::Collapsed {
            16
        } else {
            14
        };
        apply_round_region(hwnd, w_px, h_px, corner_logical, g.dpi);

        let ui_f = g.ui_font;
        let mono_f = g.mono_font;
        let lw = SIZING.size_for(vm.mode, has_update).0 as i32;

        match vm.mode {
            PanelMode::Collapsed => {
                g.drag_click_expand = true;
                let lbl_w = if has_update { lw - 32 } else { lw - 24 };
                add_ctrl(
                    hwnd,
                    g,
                    "STATIC",
                    &vm.collapsed_badge,
                    0,
                    10,
                    7,
                    lbl_w,
                    18,
                    ui_f,
                    None,
                );
            }
            PanelMode::Expanded => {
                g.drag_click_expand = false;
                add_ctrl(
                    hwnd,
                    g,
                    "STATIC",
                    &vm.win32_header_title,
                    0,
                    14,
                    11,
                    lw - 222,
                    20,
                    ui_f,
                    None,
                );
                add_ctrl(
                    hwnd,
                    g,
                    "STATIC",
                    vm.auto_update_label,
                    0x0002, // SS_RIGHT so 'Auto-Update' aligns cleanly next to switch
                    lw - 204,
                    11,
                    88,
                    18,
                    ui_f,
                    None,
                );
                add_ctrl(
                    hwnd,
                    g,
                    "BUTTON",
                    vm.win32_collapse_btn,
                    0,
                    lw - 70,
                    8,
                    58,
                    24,
                    ui_f,
                    Some(UiAction::Collapse),
                );

                let y_off = if let Some(ref banner) = vm.update_banner {
                    let b_txt = format!("● {}", banner.message);
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        &b_txt,
                        0,
                        14,
                        42,
                        lw - 104,
                        20,
                        ui_f,
                        None,
                    );
                    add_ctrl(
                        hwnd,
                        g,
                        "BUTTON",
                        banner.button_title,
                        0,
                        lw - 84,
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
                    vm.recent_heading,
                    0,
                    14,
                    42 + y_off,
                    lw - 28,
                    18,
                    ui_f,
                    None,
                );
                if vm.recent_rows.is_empty() {
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        vm.recent_empty,
                        0,
                        16,
                        68 + y_off,
                        lw - 32,
                        18,
                        ui_f,
                        None,
                    );
                } else {
                    for row in &vm.recent_rows {
                        let y = 66 + y_off + (row.index as i32) * 26;
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            &row.label,
                            0,
                            16,
                            y + 2,
                            lw - 102,
                            20,
                            mono_f,
                            None,
                        );
                        if row.can_promote {
                            add_ctrl(
                                hwnd,
                                g,
                                "BUTTON",
                                vm.win32_promote_btn,
                                0,
                                lw - 78,
                                y,
                                64,
                                22,
                                ui_f,
                                Some(row.action),
                            );
                        } else {
                            add_ctrl(
                                hwnd,
                                g,
                                "STATIC",
                                vm.win32_onetime_label,
                                0,
                                lw - 78,
                                y + 2,
                                64,
                                20,
                                ui_f,
                                None,
                            );
                        }
                    }
                }

                let rules_hdr_w = if vm.rules_has_pager {
                    lw - 186
                } else {
                    lw - 128
                };
                let builtin_btn_x = if vm.rules_has_pager {
                    lw - 168
                } else {
                    lw - 110
                };
                add_ctrl(
                    hwnd,
                    g,
                    "STATIC",
                    &vm.rules_heading,
                    0,
                    14,
                    152 + y_off,
                    rules_hdr_w,
                    18,
                    ui_f,
                    None,
                );
                add_ctrl(
                    hwnd,
                    g,
                    "BUTTON",
                    vm.win32_builtin_btn,
                    0,
                    builtin_btn_x,
                    150 + y_off,
                    94,
                    20,
                    ui_f,
                    Some(UiAction::ToggleBuiltinReadonly),
                );
                if vm.rules_has_pager {
                    add_ctrl(
                        hwnd,
                        g,
                        "BUTTON",
                        "<",
                        0,
                        lw - 68,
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
                        lw - 40,
                        150 + y_off,
                        24,
                        20,
                        ui_f,
                        Some(UiAction::RulesNext),
                    );
                }
                if vm.rules_rows.is_empty() {
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        vm.rules_empty,
                        0,
                        16,
                        178 + y_off,
                        lw - 32,
                        18,
                        ui_f,
                        None,
                    );
                } else {
                    for (pos, (abs_idx, disp)) in vm.rules_rows.iter().enumerate() {
                        let y = 176 + y_off + (pos as i32) * 24;
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            disp,
                            0,
                            16,
                            y + 2,
                            lw - 64,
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
                            lw - 42,
                            y,
                            28,
                            20,
                            ui_f,
                            Some(UiAction::RemoveRule(*abs_idx)),
                        );
                    }
                }

                add_ctrl(
                    hwnd,
                    g,
                    "STATIC",
                    &vm.roots_heading,
                    0,
                    14,
                    282 + y_off,
                    lw - 142,
                    18,
                    ui_f,
                    None,
                );
                add_ctrl(
                    hwnd,
                    g,
                    "BUTTON",
                    vm.win32_add_folder_btn,
                    0,
                    lw - 78,
                    280 + y_off,
                    64,
                    22,
                    ui_f,
                    Some(UiAction::AddRootDialog),
                );
                if vm.roots_has_pager {
                    add_ctrl(
                        hwnd,
                        g,
                        "BUTTON",
                        "<",
                        0,
                        lw - 134,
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
                        lw - 106,
                        280 + y_off,
                        24,
                        22,
                        ui_f,
                        Some(UiAction::RootsNext),
                    );
                }
                if vm.roots_rows.is_empty() {
                    add_ctrl(
                        hwnd,
                        g,
                        "STATIC",
                        vm.roots_empty,
                        0,
                        16,
                        310 + y_off,
                        lw - 32,
                        18,
                        ui_f,
                        None,
                    );
                } else {
                    for (pos, (abs_idx, short_disp, _)) in vm.roots_rows.iter().enumerate() {
                        let y = 308 + y_off + (pos as i32) * 24;
                        add_ctrl(
                            hwnd,
                            g,
                            "STATIC",
                            short_disp,
                            0,
                            16,
                            y + 2,
                            lw - 64,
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
                            lw - 42,
                            y,
                            28,
                            20,
                            ui_f,
                            Some(UiAction::RemoveRoot(*abs_idx)),
                        );
                    }
                }
            }
        }

        InvalidateRect(hwnd, null(), 1);
    }
}

unsafe extern "system" fn companion_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_DPICHANGED => {
                let new_dpi = (wparam & 0xFFFF) as u32;
                if let Some(lock) = WIN_STATE.get()
                    && let Ok(mut g) = lock.lock()
                {
                    refresh_fonts_for_dpi(&mut g, new_dpi);
                    rebuild_win32_ui(hwnd, &mut g);
                }
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_null()
                    && let Some(lock) = WIN_STATE.get()
                    && let Ok(g) = lock.lock()
                {
                    let dpi = g.dpi;
                    if g.ctrl.mode == PanelMode::Collapsed && g.ctrl.has_update() {
                        let (w, _) = mode_dims_px(g.ctrl.mode, true, dpi);
                        let dot_brush = CreateSolidBrush(0x002E_56FF);
                        let dot_pen = CreatePen(PS_SOLID, 1, 0x002E_56FF);
                        let old_b = SelectObject(hdc, dot_brush as _);
                        let old_p = SelectObject(hdc, dot_pen as _);
                        let _ = Ellipse(
                            hdc,
                            w - scale_px(18, dpi),
                            scale_px(11, dpi),
                            w - scale_px(8, dpi),
                            scale_px(21, dpi),
                        );
                        SelectObject(hdc, old_b);
                        SelectObject(hdc, old_p);
                        DeleteObject(dot_brush as _);
                        DeleteObject(dot_pen as _);
                    } else if g.ctrl.mode == PanelMode::Expanded {
                        let (w, _) = mode_dims_px(g.ctrl.mode, g.ctrl.has_update(), dpi);
                        let is_on = g.ctrl.snapshot.auto_update_enabled;
                        let tx = w - scale_px(110, dpi);
                        let ty = scale_px(11, dpi);
                        let tw = scale_px(34, dpi);
                        let th = scale_px(18, dpi);
                        let (t_fill, t_border) = if is_on {
                            (0x0059_C734, 0x0059_C734)
                        } else {
                            (0x00DA_D2CE, 0x00C4_BAC0)
                        };
                        let t_brush = CreateSolidBrush(t_fill);
                        let t_pen = CreatePen(PS_SOLID, scale_px(1, dpi).max(1), t_border);
                        let old_b = SelectObject(hdc, t_brush as _);
                        let old_p = SelectObject(hdc, t_pen as _);
                        let _ = RoundRect(hdc, tx, ty, tx + tw, ty + th, th, th);

                        let k_brush = CreateSolidBrush(0x00FF_FFFF);
                        let k_pen = CreatePen(PS_SOLID, scale_px(1, dpi).max(1), 0x00D0_D0D0);
                        SelectObject(hdc, k_brush as _);
                        SelectObject(hdc, k_pen as _);
                        let kd = scale_px(14, dpi);
                        let pad = scale_px(2, dpi);
                        let kx = if is_on { tx + tw - kd - pad } else { tx + pad };
                        let _ = Ellipse(hdc, kx, ty + pad, kx + kd, ty + pad + kd);

                        SelectObject(hdc, old_b);
                        SelectObject(hdc, old_p);
                        DeleteObject(t_brush as _);
                        DeleteObject(t_pen as _);
                        DeleteObject(k_brush as _);
                        DeleteObject(k_pen as _);
                    }
                }
                EndPaint(hwnd, &ps);
                0
            }
            WM_LBUTTONDOWN => {
                let mut pt: POINT = zeroed();
                let mut wr: RECT = zeroed();
                GetCursorPos(&mut pt);
                GetWindowRect(hwnd, &mut wr);
                if let Some(lock) = WIN_STATE.get()
                    && let Ok(mut g) = lock.lock()
                {
                    if g.ctrl.mode == PanelMode::Expanded {
                        let dpi = g.dpi;
                        let (w, _) = mode_dims_px(g.ctrl.mode, g.ctrl.has_update(), dpi);
                        let lx = pt.x - wr.left;
                        let ly = pt.y - wr.top;
                        if lx >= w - scale_px(204, dpi)
                            && lx <= w - scale_px(74, dpi)
                            && ly >= scale_px(6, dpi)
                            && ly <= scale_px(34, dpi)
                        {
                            if g.ctrl.handle_action(UiAction::ToggleAutoUpdate, None) {
                                rebuild_win32_ui(hwnd, &mut g);
                            }
                            return 0;
                        }
                    }
                    g.dragging = true;
                    g.did_drag = false;
                    g.drag_start_pt = pt;
                    g.drag_start_win = POINT {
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
                    let mut pt: POINT = zeroed();
                    GetCursorPos(&mut pt);
                    let dx = pt.x - g.drag_start_pt.x;
                    let dy = pt.y - g.drag_start_pt.y;
                    let dpi = g.dpi;
                    if dx.abs() + dy.abs() > scale_px(4, dpi) {
                        g.did_drag = true;
                    }
                    if g.did_drag {
                        let (w, h) = mode_dims_px(g.ctrl.mode, g.ctrl.has_update(), dpi);
                        let mut nx = g.drag_start_win.x + dx;
                        let mut ny = g.drag_start_win.y + dy;
                        if let Some(gem) = g.last_gem_rect {
                            let (clamped_xy, (r_px, b_px)) = clamp_drag_and_compute_offsets(
                                OriginYAxis::TopDown,
                                nx as f64,
                                ny as f64,
                                w as f64,
                                h as f64,
                                scale_px(12, dpi) as f64,
                                scale_px(8, dpi) as f64,
                                rect_to_logical(gem),
                            );
                            nx = clamped_xy.0 as i32;
                            ny = clamped_xy.1 as i32;
                            g.right_inset_logical = unscale_px(r_px as i32, dpi).max(8);
                            g.bottom_offset_logical = unscale_px(b_px as i32, dpi).max(8);
                        }
                        SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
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
                let mut wr: RECT = zeroed();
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
                            g.right_inset_logical as i64,
                            g.bottom_offset_logical as i64,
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
                        pick_workspace_folder()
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
                    if g.tick_counter >= UPDATE_CHECK_TICK_STRIDE {
                        g.tick_counter = 0;
                        crate::update::maybe_spawn_update_tick_direct();
                    }

                    let saved = load_saved_ui_state();
                    g.right_inset_logical = saved.right_inset as i32;
                    g.bottom_offset_logical = saved.bottom_offset as i32;

                    let cur_dpi = window_dpi(hwnd);
                    let dpi_changed = cur_dpi != g.dpi;
                    let lang_changed = g.tick_counter % 2 == 0 && system_ui_lang() != g.last_lang;
                    let need_rebuild =
                        g.ctrl.poll_external_changes() || dpi_changed || lang_changed;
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
                                g.ctrl.has_update(),
                                g.right_inset_logical,
                                g.bottom_offset_logical,
                                g.dpi,
                                Some(gem_r),
                            );
                            let mut cur: RECT = zeroed();
                            GetWindowRect(hwnd, &mut cur);
                            if (cur.left - expected.left).abs() > 1
                                || (cur.top - expected.top).abs() > 1
                            {
                                SetWindowPos(
                                    hwnd,
                                    HWND_TOPMOST,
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
    let Some(_lock_guard) = ProcessFileLock::try_acquire(&companion_lock_path()) else {
        return Ok(());
    };
    enable_per_monitor_dpi_awareness();

    unsafe {
        let hinst = GetModuleHandleW(null());
        let bg_brush = CreateSolidBrush(0x00F9_F7F5);
        let cls_name = wide("GeminiUnboxCompanionWndV6");
        let mut wc: WNDCLASSEXW = zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(companion_wnd_proc);
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hbrBackground = bg_brush;
        wc.lpszClassName = cls_name.as_ptr();
        let _ = RegisterClassExW(&wc);

        let init_dpi = system_dpi();
        let ui_font: HFONT = create_dpi_font(14, 500, "Segoe UI", init_dpi);
        let mono_font: HFONT = create_dpi_font(14, 500, "Consolas", init_dpi);

        let saved = load_saved_ui_state();
        let ctrl = CompanionController::new(policy);
        let (found_h, found_r, above) = scan_gemini_win(0);
        let init_r = compute_win_rect(
            ctrl.mode,
            ctrl.has_update(),
            saved.right_inset as i32,
            saved.bottom_offset as i32,
            init_dpi,
            found_r,
        );
        let initially_vis = match found_r {
            Some(gr) => !is_occluded_win(init_r, gr, &above),
            None => false,
        };

        let title_w = wide("gemini-unbox");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            title_w.as_ptr(),
            WS_POPUP | WS_BORDER,
            init_r.left,
            init_r.top,
            init_r.right - init_r.left,
            init_r.bottom - init_r.top,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            if !ui_font.is_null() {
                DeleteObject(ui_font as _);
            }
            if !mono_font.is_null() {
                DeleteObject(mono_font as _);
            }
            if !bg_brush.is_null() {
                DeleteObject(bg_brush as _);
            }
            return Err("failed creating Win32 companion window".to_string());
        }

        let global = WinCompanionGlobal {
            ctrl,
            hinst: hinst as usize,
            dpi: init_dpi,
            last_lang: system_ui_lang(),
            ui_font: ui_font as usize,
            mono_font: mono_font as usize,
            right_inset_logical: saved.right_inset as i32,
            bottom_offset_logical: saved.bottom_offset as i32,
            locked_gem_hwnd: found_h,
            last_gem_rect: found_r,
            hidden_by_tracker: !initially_vis,
            dragging: false,
            did_drag: false,
            drag_start_pt: zeroed(),
            drag_start_win: zeroed(),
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

        SetTimer(hwnd, TIMER_ID_POLL, 350, None);
        if initially_vis {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if let Some(lock) = WIN_STATE.get()
            && let Ok(mut g) = lock.lock()
        {
            if g.ui_font != 0 {
                DeleteObject(g.ui_font as _);
                g.ui_font = 0;
            }
            if g.mono_font != 0 {
                DeleteObject(g.mono_font as _);
                g.mono_font = 0;
            }
        }
        if !bg_brush.is_null() {
            DeleteObject(bg_brush as _);
        }
        Ok(())
    }
}
