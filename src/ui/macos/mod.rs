//! Layer 3: macOS native AppKit UI backend (`companion` + `toast`).

pub mod companion;
pub mod kit;
pub mod toast;

pub use companion::{diagnose_macos_companion, run_macos_companion};
pub use toast::run_macos_toast;
