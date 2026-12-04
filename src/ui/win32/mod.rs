//! Layer 3: Windows native Per-Monitor-DPI-Aware UI backend (`companion` + `toast`).

pub mod companion;
pub mod kit;
pub mod toast;

pub use companion::run_win32_companion;
pub use toast::run_win32_toast;
