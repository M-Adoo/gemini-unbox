//! Layer 0: Lightweight zero-dependency OS UI language detection & override (`zh` / `en`).
//!
//! Strictly `L0` (depends only on `crate::paths::config_dir` in `L0`). Resolves UI language in order:
//! 1. Explicit `GEMINI_UNBOX_LANG` environment override (`zh*` or `en*`).
//! 2. Optional user UI preference `"lang"` in `~/.config/gemini-unbox/ui.json` (`"zh"` or `"en"`;
//!    `"auto"` or omitted follows the host OS).
//! 3. Native OS UI language preference:
//!    - **macOS**: `[NSLocale preferredLanguages]` ordered user language list in System Settings.
//!    - **Windows**: `GetUserDefaultUILanguage()` Win32 primary language ID (`LANG_CHINESE = 0x04`).
//! 4. Standard POSIX locale environment variables (`LC_ALL`, `LC_MESSAGES`, `LANG`).
//! 5. Fallback to English (`UiLang::En`) for non-Chinese locales.

use crate::paths::config_dir;
use serde::Deserialize;
use std::env;
use std::fs;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLang {
    Zh,
    En,
}

impl UiLang {
    #[inline]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Zh => "Chinese (中文)",
            Self::En => "English",
        }
    }

    #[inline]
    pub const fn pick<T: Copy>(self, zh: T, en: T) -> T {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }
}

#[derive(Deserialize)]
struct UiLangOnly {
    #[serde(default)]
    lang: Option<String>,
}

/// Parse a BCP-47 or POSIX locale tag (e.g. `"zh-Hans-CN"`, `"zh_CN.UTF-8"`, `"en-US"`)
/// into a supported `UiLang`, returning `None` for `"auto"` or other/unset locales (`"ja-JP"`, `"C"`).
pub fn parse_lang_tag(raw: &str) -> Option<UiLang> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'' || c == '\u{feff}');
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "auto" | "system" | "default" | "c" | "c.utf-8" | "c.utf8" | "posix"
    ) {
        return None;
    }
    let primary = lower.split(['-', '_', '.', '@', ':']).next().unwrap_or("");
    match primary {
        "zh" | "zho" | "chi" | "cn" => Some(UiLang::Zh),
        "en" | "eng" => Some(UiLang::En),
        _ => None,
    }
}

fn read_ui_json_lang_override() -> Option<UiLang> {
    let path = config_dir().join("ui.json");
    let raw = fs::read_to_string(path).ok()?;
    let parsed: UiLangOnly = serde_json::from_str(&raw).ok()?;
    parsed.lang.as_deref().and_then(parse_lang_tag)
}

/// Detect the active UI language (`Zh` or `En`) together with its resolution source label.
pub fn system_ui_lang_with_source() -> (UiLang, &'static str) {
    if let Ok(ovr) = env::var("GEMINI_UNBOX_LANG")
        && let Some(lang) = parse_lang_tag(&ovr)
    {
        return (lang, "GEMINI_UNBOX_LANG");
    }

    if let Some(saved_lang) = read_ui_json_lang_override() {
        return (
            saved_lang,
            "ui.json override — reset with 'gemini-unbox ui lang auto'",
        );
    }

    if let Some(os_lang) = detect_native_os_ui_lang() {
        return os_lang;
    }

    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = env::var(var)
            && let Some(lang) = parse_lang_tag(&val)
        {
            return (lang, "env locale");
        }
    }

    (UiLang::En, "default")
}

/// Detect the active UI language (`UiLang::Zh` or `UiLang::En`) following user override or host OS.
#[inline]
pub fn system_ui_lang() -> UiLang {
    system_ui_lang_with_source().0
}

#[cfg(target_os = "macos")]
fn detect_native_os_ui_lang() -> Option<(UiLang, &'static str)> {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;

    autoreleasepool(|_| unsafe {
        let langs: Option<Retained<AnyObject>> = msg_send![class!(NSLocale), preferredLanguages];
        let arr = langs?;
        let count: usize = msg_send![&arr, count];
        if count == 0 {
            return None;
        }
        for i in 0..count {
            let item: Retained<NSString> = msg_send![&arr, objectAtIndex: i];
            let tag = item.to_string();
            if let Some(lang) = parse_lang_tag(&tag) {
                return Some((lang, "macOS System Settings"));
            }
        }
        // User has non-zh/non-en preferred languages configured (e.g. `ja-JP` only) -> English UI.
        Some((UiLang::En, "macOS System Settings"))
    })
}

#[cfg(windows)]
fn detect_native_os_ui_lang() -> Option<(UiLang, &'static str)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }

    let lang_id = unsafe { GetUserDefaultUILanguage() };
    if lang_id == 0 {
        return None;
    }
    // Win32 PRIMARYLANGID(lang_id) = lang_id & 0x03ff; LANG_CHINESE = 0x0004.
    let primary = lang_id & 0x03ff;
    let lang = if primary == 0x0004 {
        UiLang::Zh
    } else {
        UiLang::En
    };
    Some((lang, "Windows UI Language"))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn detect_native_os_ui_lang() -> Option<(UiLang, &'static str)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bcp47_and_posix_language_tags_cleanly() {
        for zh_tag in [
            "zh",
            "zh-CN",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-Hans-US",
            "zh-Hant-TW",
            "zh-Hant-HK",
            "zh_CN.UTF-8",
            "ZH_TW",
            "zho",
        ] {
            assert_eq!(
                parse_lang_tag(zh_tag),
                Some(UiLang::Zh),
                "expected Zh for {}",
                zh_tag
            );
        }

        for en_tag in ["en", "en-US", "en-GB", "en_US.UTF-8", "EN", "eng"] {
            assert_eq!(
                parse_lang_tag(en_tag),
                Some(UiLang::En),
                "expected En for {}",
                en_tag
            );
        }

        for other in [
            "",
            "auto",
            "system",
            "C",
            "C.UTF-8",
            "POSIX",
            "ja-JP",
            "fr_FR.UTF-8",
            "zhx",
        ] {
            assert_eq!(parse_lang_tag(other), None, "expected None for '{}'", other);
        }

        assert_eq!(UiLang::Zh.pick("中文", "English"), "中文");
        assert_eq!(UiLang::En.pick("中文", "English"), "English");

        let (detected, src) = system_ui_lang_with_source();
        assert!(matches!(detected, UiLang::Zh | UiLang::En));
        assert!(!src.is_empty());
    }
}
