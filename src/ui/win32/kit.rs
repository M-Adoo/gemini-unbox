//! Layer 3: Shared Per-Monitor-DPI-Aware Win32 + GDI helpers (`windows-sys`).

use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontW, CreateRoundRectRgn, DEFAULT_CHARSET, DEFAULT_PITCH, HFONT,
    OUT_DEFAULT_PRECIS, SetWindowRgn,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};

pub const BASE_DPI: u32 = 96;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn enable_per_monitor_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn system_dpi() -> u32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi >= 72 { dpi } else { BASE_DPI }
}

pub fn window_dpi(hwnd: HWND) -> u32 {
    if !hwnd.is_null() {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi >= 72 {
            return dpi;
        }
    }
    system_dpi()
}

#[inline]
pub fn scale_px(logical_px: i32, dpi: u32) -> i32 {
    let d = dpi.max(72) as i64;
    if logical_px >= 0 {
        ((logical_px as i64 * d + 48) / BASE_DPI as i64) as i32
    } else {
        -(((-logical_px as i64) * d + 48) / BASE_DPI as i64) as i32
    }
}

#[inline]
pub fn unscale_px(physical_px: i32, dpi: u32) -> i32 {
    let d = dpi.max(72) as i64;
    if physical_px >= 0 {
        ((physical_px as i64 * BASE_DPI as i64 + d / 2) / d) as i32
    } else {
        -(((-physical_px as i64) * BASE_DPI as i64 + d / 2) / d) as i32
    }
}

pub fn create_dpi_font(logical_px_height: i32, weight: i32, face: &str, dpi: u32) -> HFONT {
    let face_w = wide(face);
    unsafe {
        CreateFontW(
            -scale_px(logical_px_height.abs(), dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            0,
            CLEARTYPE_QUALITY as u32,
            DEFAULT_PITCH as u32,
            face_w.as_ptr(),
        )
    }
}

pub fn apply_round_region(hwnd: HWND, width: i32, height: i32, logical_radius: i32, dpi: u32) {
    let r = scale_px(logical_radius, dpi);
    unsafe {
        let rgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, r, r);
        if !rgn.is_null() {
            let _ = SetWindowRgn(hwnd, rgn, 1);
        } else {
            let _ = null_mut::<core::ffi::c_void>();
        }
    }
}
