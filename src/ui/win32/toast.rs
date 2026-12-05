//! Layer 3: Focus-preserving, auto-dismissing native Win32 desktop toast (`WS_EX_NOACTIVATE`).
//!
//! Shares active-slot replacement (`toast.active`) with macOS so newer notifications
//! cleanly supersede older banners without stacking on screen.

use super::kit::{
    apply_round_region, create_dpi_font, enable_per_monitor_dpi_awareness, scale_px, system_dpi,
    wide,
};
use crate::i18n::system_ui_lang;
use crate::ui::{claim_active_toast_slot, is_active_toast_slot};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HMENU,
    IDC_ARROW, KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA,
    SW_SHOWNOACTIVATE, SendMessageW, SetTimer, ShowWindow, SystemParametersInfoW, TranslateMessage,
    WM_COMMAND, WM_DESTROY, WM_SETFONT, WM_TIMER, WNDCLASSEXW, WS_BORDER, WS_CHILD,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

const TOAST_W_LOGICAL: i32 = 356;
const TOAST_H_LOGICAL: i32 = 76;
const TIMER_CLOSE: usize = 8801;
const TIMER_SLOT_POLL: usize = 8802;
const BTN_UPDATE_ID: usize = 2001;
const BTN_CLOSE_ID: usize = 2002;

static SLOT_TOKEN: OnceLock<String> = OnceLock::new();

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                if id == BTN_UPDATE_ID {
                    let _ = crate::update::spawn_ui_update_now();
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
            WM_TIMER if wparam == TIMER_SLOT_POLL => {
                if let Some(tok) = SLOT_TOKEN.get()
                    && !is_active_toast_slot(tok)
                {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                KillTimer(hwnd, TIMER_CLOSE);
                KillTimer(hwnd, TIMER_SLOT_POLL);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

pub fn run_win32_toast(title: &str, body: &str, action_update: bool) -> Result<(), String> {
    let slot = claim_active_toast_slot();
    let _ = SLOT_TOKEN.set(slot);

    enable_per_monitor_dpi_awareness();
    unsafe {
        let dpi = system_dpi();
        let w_px = scale_px(TOAST_W_LOGICAL, dpi);
        let h_px = scale_px(TOAST_H_LOGICAL, dpi);
        let margin = scale_px(16, dpi);

        let hinst = GetModuleHandleW(null());
        let bg_brush = CreateSolidBrush(0x00FB_F9F8);
        let cls_name = wide("GeminiUnboxToastWndV3");
        let mut wc: WNDCLASSEXW = zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(toast_wnd_proc);
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hbrBackground = bg_brush;
        wc.lpszClassName = cls_name.as_ptr();
        let _ = RegisterClassExW(&wc);

        let mut work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut work as *mut RECT as *mut c_void, 0);
        let x = (work.right - w_px - margin).max(margin);
        let y = (work.bottom - h_px - margin).max(margin);

        let win_title = wide("gemini-unbox");
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_name.as_ptr(),
            win_title.as_ptr(),
            WS_POPUP | WS_BORDER,
            x,
            y,
            w_px,
            h_px,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            DeleteObject(bg_brush as _);
            return Err("failed creating Win32 toast window".to_string());
        }

        apply_round_region(hwnd, w_px, h_px, 14, dpi);

        let bold_f = create_dpi_font(14, 600, "Segoe UI", dpi);
        let reg_f = create_dpi_font(13, 400, "Segoe UI", dpi);

        let text_w = scale_px(if action_update { 246 } else { 306 }, dpi);
        let static_cls = wide("STATIC");
        let btn_cls = wide("BUTTON");
        let heading_w = wide(&format!("◆ {}", title));
        let body_w = wide(body);

        let t_ctrl = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            heading_w.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            scale_px(14, dpi),
            scale_px(12, dpi),
            text_w,
            scale_px(20, dpi),
            hwnd,
            null_mut(),
            hinst,
            null(),
        );
        let b_ctrl = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            body_w.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            scale_px(14, dpi),
            scale_px(36, dpi),
            text_w,
            scale_px(30, dpi),
            hwnd,
            null_mut(),
            hinst,
            null(),
        );
        if !t_ctrl.is_null() {
            SendMessageW(t_ctrl, WM_SETFONT, bold_f as usize, 1);
        }
        if !b_ctrl.is_null() {
            SendMessageW(b_ctrl, WM_SETFONT, reg_f as usize, 1);
        }

        if action_update {
            let up_lbl = wide(system_ui_lang().pick("更新", "Update"));
            let u_btn = CreateWindowExW(
                0,
                btn_cls.as_ptr(),
                up_lbl.as_ptr(),
                WS_CHILD | WS_VISIBLE,
                w_px - scale_px(88, dpi),
                scale_px(25, dpi),
                scale_px(60, dpi),
                scale_px(26, dpi),
                hwnd,
                BTN_UPDATE_ID as HMENU,
                hinst,
                null(),
            );
            if !u_btn.is_null() {
                SendMessageW(u_btn, WM_SETFONT, reg_f as usize, 1);
            }
        }

        let close_lbl = wide("×");
        let c_btn = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            close_lbl.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            w_px - scale_px(24, dpi),
            scale_px(6, dpi),
            scale_px(18, dpi),
            scale_px(18, dpi),
            hwnd,
            BTN_CLOSE_ID as HMENU,
            hinst,
            null(),
        );
        if !c_btn.is_null() {
            SendMessageW(c_btn, WM_SETFONT, reg_f as usize, 1);
        }

        SetTimer(hwnd, TIMER_CLOSE, 6500, None);
        SetTimer(hwnd, TIMER_SLOT_POLL, 200, None);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if !bold_f.is_null() {
            DeleteObject(bold_f as _);
        }
        if !reg_f.is_null() {
            DeleteObject(reg_f as _);
        }
        DeleteObject(bg_brush as _);
        Ok(())
    }
}
