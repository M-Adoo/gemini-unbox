//! Layer 3: Shared AppKit / CoreGraphics UI primitives on macOS (`objc2` + `objc2-foundation`).
//!
//! Uses `objc2::rc::Retained` RAII smart pointers so views, fonts, strings, and panels
//! never leak across periodic redraws or timers.

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{class, msg_send};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

pub const ALIGN_LEFT: usize = 0;
pub const ALIGN_CENTER: usize = 1;
pub const ALIGN_RIGHT: usize = 2;

pub const LINE_BREAK_WORD_WRAP: usize = 0;
pub const LINE_BREAK_TRUNCATE_TAIL: usize = 4;
pub const LINE_BREAK_TRUNCATE_MIDDLE: usize = 5;

#[repr(C)]
pub struct OpaqueCGColor {
    _priv: [u8; 0],
}

unsafe impl RefEncode for OpaqueCGColor {
    const ENCODING_REF: Encoding = Encoding::Struct("CGColor", &[]);
}

pub type CGColorPtr = *mut OpaqueCGColor;
pub type Rgba = (f64, f64, f64, f64);

#[inline]
pub const fn point(x: f64, y: f64) -> NSPoint {
    NSPoint::new(x, y)
}

#[inline]
pub const fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

pub fn shared_app() -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

pub fn set_accessory_activation_policy(app: &AnyObject) {
    // NSApplicationActivationPolicyAccessory = 1 (no Dock icon, no menu bar takeover)
    let _: bool = unsafe { msg_send![app, setActivationPolicy: 1isize] };
}

pub fn alloc_init_frame(cls: &AnyClass, frame: NSRect) -> Retained<AnyObject> {
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![cls, alloc];
        msg_send![alloc, initWithFrame: frame]
    }
}

pub fn is_dark_mode(app: &AnyObject) -> bool {
    unsafe {
        let appearance: Option<Retained<AnyObject>> = msg_send![app, effectiveAppearance];
        let Some(appearance) = appearance else {
            return true;
        };
        let name: Option<Retained<NSString>> = msg_send![&appearance, name];
        name.is_some_and(|n| n.to_string().contains("Dark"))
    }
}

pub fn srgb(rgba: Rgba) -> Retained<AnyObject> {
    let (r, g, b, a) = rgba;
    unsafe { msg_send![class!(NSColor), colorWithSRGBRed: r, green: g, blue: b, alpha: a] }
}

pub fn set_layer_bg(layer: &AnyObject, rgba: Rgba) {
    let ns_color = srgb(rgba);
    unsafe {
        let cg: CGColorPtr = msg_send![&ns_color, CGColor];
        let _: () = msg_send![layer, setBackgroundColor: cg];
    }
}

pub fn set_layer_border(layer: &AnyObject, width: f64, rgba: Rgba) {
    let ns_color = srgb(rgba);
    unsafe {
        let cg: CGColorPtr = msg_send![&ns_color, CGColor];
        let _: () = msg_send![layer, setBorderWidth: width];
        let _: () = msg_send![layer, setBorderColor: cg];
    }
}

pub fn set_layer_corner_radius(layer: &AnyObject, radius: f64) {
    unsafe {
        let _: () = msg_send![layer, setCornerRadius: radius];
    }
}

pub fn view_layer(view: &AnyObject) -> Option<Retained<AnyObject>> {
    unsafe { msg_send![view, layer] }
}

pub fn make_layer_view(cls: &AnyClass, frame: NSRect) -> Retained<AnyObject> {
    let view = alloc_init_frame(cls, frame);
    unsafe {
        let _: () = msg_send![&view, setWantsLayer: true];
    }
    view
}

pub fn add_subview(parent: &AnyObject, child: &AnyObject) {
    unsafe {
        let _: () = msg_send![parent, addSubview: child];
    }
}

pub fn set_tooltip(view: &AnyObject, text: &str) {
    let ns = NSString::from_str(text);
    unsafe {
        let _: () = msg_send![view, setToolTip: &*ns];
    }
}

pub fn sys_font(size: f64, weight: f64) -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSFont), systemFontOfSize: size, weight: weight] }
}

pub fn mono_font(size: f64, weight: f64) -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSFont), monospacedSystemFontOfSize: size, weight: weight] }
}

pub fn make_label(
    frame: NSRect,
    text: &str,
    font: &AnyObject,
    color: &AnyObject,
    alignment: usize,
    single_line: bool,
    line_break_mode: usize,
) -> Retained<AnyObject> {
    let tf = alloc_init_frame(class!(NSTextField), frame);
    let ns_text = NSString::from_str(text);
    unsafe {
        let _: () = msg_send![&tf, setStringValue: &*ns_text];
        let _: () = msg_send![&tf, setBezeled: false];
        let _: () = msg_send![&tf, setDrawsBackground: false];
        let _: () = msg_send![&tf, setEditable: false];
        let _: () = msg_send![&tf, setSelectable: false];
        let _: () = msg_send![&tf, setFont: font];
        let _: () = msg_send![&tf, setTextColor: color];
        let _: () = msg_send![&tf, setAlignment: alignment];
        let _: () = msg_send![&tf, setUsesSingleLineMode: single_line];
        let _: () = msg_send![&tf, setLineBreakMode: line_break_mode];
    }
    tf
}

/// Create a borderless, non-activating `NSPanel` (`NSWindowStyleMaskNonActivatingPanel = 1 << 7`)
/// that never steals keyboard focus from the active foreground app.
pub fn create_non_activating_panel(
    frame: NSRect,
    level: isize,
    collection_behavior: usize,
) -> Option<Retained<AnyObject>> {
    unsafe {
        let style_mask: usize = 1 << 7;
        let alloc: Allocated<AnyObject> = msg_send![class!(NSPanel), alloc];
        let panel: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithContentRect: frame,
            styleMask: style_mask,
            backing: 2usize,
            defer: false
        ];
        let panel = panel?;
        let clear: Retained<AnyObject> = msg_send![class!(NSColor), clearColor];
        let _: () = msg_send![&panel, setOpaque: false];
        let _: () = msg_send![&panel, setBackgroundColor: &*clear];
        let _: () = msg_send![&panel, setHasShadow: true];
        let _: () = msg_send![&panel, setFloatingPanel: true];
        let _: () = msg_send![&panel, setLevel: level];
        let _: () = msg_send![&panel, setHidesOnDeactivate: false];
        let _: () = msg_send![&panel, setBecomesKeyOnlyIfNeeded: true];
        let _: () = msg_send![&panel, setCollectionBehavior: collection_behavior];
        Some(panel)
    }
}

pub fn primary_screen_height() -> f64 {
    unsafe {
        let screens: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), screens];
        if let Some(screens) = screens {
            let count: usize = msg_send![&screens, count];
            if count > 0 {
                let first: Retained<AnyObject> = msg_send![&screens, objectAtIndex: 0usize];
                let frame: NSRect = msg_send![&first, frame];
                return frame.size.height;
            }
        }
        900.0
    }
}

pub fn main_or_primary_visible_frame() -> NSRect {
    unsafe {
        let main_screen: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), mainScreen];
        if let Some(screen) = main_screen {
            return msg_send![&screen, visibleFrame];
        }
        let screens: Option<Retained<AnyObject>> = msg_send![class!(NSScreen), screens];
        if let Some(screens) = screens {
            let count: usize = msg_send![&screens, count];
            if count > 0 {
                let first: Retained<AnyObject> = msg_send![&screens, objectAtIndex: 0usize];
                return msg_send![&first, visibleFrame];
            }
        }
        rect(0.0, 0.0, 1440.0, 900.0)
    }
}

/// Gracefully hide `panel`, stop `[NSApp run]`, and post a synthetic event so the loop wakes immediately.
pub fn stop_app_loop(panel: &AnyObject) {
    unsafe {
        let app = shared_app();
        let _: () = msg_send![panel, orderOut: None::<&AnyObject>];
        let _: () = msg_send![&app, stop: None::<&AnyObject>];
        let ev: Option<Retained<AnyObject>> = msg_send![
            class!(NSEvent),
            otherEventWithType: 15usize,
            location: point(0.0, 0.0),
            modifierFlags: 0usize,
            timestamp: 0.0f64,
            windowNumber: 0isize,
            context: None::<&AnyObject>,
            subtype: 0i16,
            data1: 0isize,
            data2: 0isize
        ];
        if let Some(ev) = ev {
            let _: () = msg_send![&app, postEvent: &*ev, atStart: true];
        }
    }
}
