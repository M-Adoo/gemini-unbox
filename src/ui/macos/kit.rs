//! Layer 3: Shared AppKit / QuartzCore UI primitives on macOS (`objc2` + `objc2-foundation`).
//!
//! Provides Sequoia HUD `NSVisualEffectView` obsidian glass shells, `CAGradientLayer` prism badges,
//! continuous squircle corner curves, `SF Symbols` with graceful Unicode fallback, `NSTrackingArea`
//! focus-safe hover tracking, and CoreAnimation micro-interaction helpers.

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{class, msg_send, sel};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, ns_string};

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {}

pub const ALIGN_LEFT: usize = 0;
pub const ALIGN_CENTER: usize = 1;
pub const ALIGN_RIGHT: usize = 2;

pub const LINE_BREAK_WORD_WRAP: usize = 0;
pub const LINE_BREAK_TRUNCATE_TAIL: usize = 4;
pub const LINE_BREAK_TRUNCATE_MIDDLE: usize = 5;

/// `NSViewWidthSizable (2) | NSViewHeightSizable (16)`
pub const AUTORESIZE_FILL: usize = 2 | 16;
/// `NSViewWidthSizable (2) | NSViewMinYMargin (8)` (pinned to top edge in BottomUp view)
pub const AUTORESIZE_TOP_BAR: usize = 2 | 8;

#[repr(C)]
pub struct OpaqueCGColor {
    _priv: [u8; 0],
}

unsafe impl RefEncode for OpaqueCGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

pub type CGColorPtr = *mut OpaqueCGColor;
pub type Rgba = (f64, f64, f64, f64);

/// Strong Objective-C reference (`Retained<AnyObject>`) stored inside single-threaded AppKit
/// main-loop globals so cached views, layers, and timers never dangle across UI rebuilds.
#[derive(Clone)]
pub struct MainObj(Retained<AnyObject>);

// SAFETY: `companion` and `toast` execute all UI construction, mouse events, and NSTimer
// callbacks exclusively on the AppKit main thread inside `[NSApp run]`.
unsafe impl Send for MainObj {}
unsafe impl Sync for MainObj {}

impl MainObj {
    #[inline]
    pub fn new(obj: &Retained<AnyObject>) -> Self {
        Self(obj.clone())
    }

    #[inline]
    pub fn as_ref(&self) -> &AnyObject {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrismPalette {
    Brand,
    Success,
    Warning,
}

#[inline]
pub const fn point(x: f64, y: f64) -> NSPoint {
    NSPoint::new(x, y)
}

#[inline]
pub const fn size(width: f64, height: f64) -> NSSize {
    NSSize::new(width, height)
}

#[inline]
pub const fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

pub fn shared_app() -> Retained<AnyObject> {
    unsafe { msg_send![class!(NSApplication), sharedApplication] }
}

pub fn set_accessory_activation_policy(app: &AnyObject) {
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

/// Apply corner radius with Apple's continuous squircle curve (`kCACornerCurveContinuous`).
pub fn set_layer_corner_radius(layer: &AnyObject, radius: f64) {
    unsafe {
        let _: () = msg_send![layer, setCornerRadius: radius];
        let curve = ns_string!("continuous");
        let ok: Bool = msg_send![layer, respondsToSelector: sel!(setCornerCurve:)];
        if ok.as_bool() {
            let _: () = msg_send![layer, setCornerCurve: curve];
        }
    }
}

pub fn set_layer_shadow(
    layer: &AnyObject,
    rgba: Rgba,
    opacity: f32,
    radius: f64,
    offset_x: f64,
    offset_y: f64,
) {
    let ns_color = srgb(rgba);
    unsafe {
        let cg: CGColorPtr = msg_send![&ns_color, CGColor];
        let _: () = msg_send![layer, setShadowColor: cg];
        let _: () = msg_send![layer, setShadowOpacity: opacity];
        let _: () = msg_send![layer, setShadowRadius: radius];
        let _: () = msg_send![layer, setShadowOffset: size(offset_x, offset_y)];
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

pub fn set_autoresizing(view: &AnyObject, mask: usize) {
    unsafe {
        let _: () = msg_send![view, setAutoresizingMask: mask];
    }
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

/// Attach a focus-safe hover tracking area (`MouseEnteredAndExited | ActiveAlways | InVisibleRect`)
/// so `NonActivatingPanel` controls receive `mouseEntered:` / `mouseExited:` without stealing focus.
pub fn attach_hover_tracking(view: &AnyObject) {
    unsafe {
        let options: usize = 0x01 | 0x80 | 0x200;
        let alloc: Allocated<AnyObject> = msg_send![class!(NSTrackingArea), alloc];
        let ta: Retained<AnyObject> = msg_send![
            alloc,
            initWithRect: rect(0.0, 0.0, 0.0, 0.0),
            options: options,
            owner: view,
            userInfo: None::<&AnyObject>
        ];
        let _: () = msg_send![view, addTrackingArea: &*ta];
    }
}

pub fn make_gradient_layer(
    frame: NSRect,
    stops: &[Rgba],
    start: NSPoint,
    end: NSPoint,
    radius: f64,
) -> Retained<AnyObject> {
    unsafe {
        let grad: Retained<AnyObject> = msg_send![class!(CAGradientLayer), layer];
        let _: () = msg_send![&grad, setFrame: frame];
        let colors: Retained<AnyObject> =
            msg_send![class!(NSMutableArray), arrayWithCapacity: stops.len()];
        for &rgba in stops {
            let ns_c = srgb(rgba);
            let cg: CGColorPtr = msg_send![&ns_c, CGColor];
            if !cg.is_null() {
                let cg_obj = cg as *const AnyObject;
                let _: () = msg_send![&colors, addObject: &*cg_obj];
            }
        }
        let _: () = msg_send![&grad, setColors: &*colors];
        let _: () = msg_send![&grad, setStartPoint: start];
        let _: () = msg_send![&grad, setEndPoint: end];
        if radius > 0.0 {
            set_layer_corner_radius(&grad, radius);
        }
        grad
    }
}

/// Build the signature Dynamic Prism Island glass backdrop (`NSVisualEffectView` active behind-window
/// vibrancy + obsidian/crystal tint overlay + outer border + 1pt top specular rim highlight).
pub fn make_prism_glass_shell(
    frame: NSRect,
    dark: bool,
    radius: f64,
) -> (Retained<AnyObject>, Retained<AnyObject>) {
    let w = frame.size.width;
    let h = frame.size.height;

    let shell = make_layer_view(class!(NSView), frame);
    set_autoresizing(&shell, AUTORESIZE_FILL);
    if let Some(sh_layer) = view_layer(&shell) {
        set_layer_corner_radius(&sh_layer, radius);
        unsafe {
            let _: () = msg_send![&sh_layer, setMasksToBounds: true];
        }
    }

    let fx = alloc_init_frame(class!(NSVisualEffectView), rect(0.0, 0.0, w, h));
    set_autoresizing(&fx, AUTORESIZE_FILL);
    unsafe {
        // 13 = NSVisualEffectMaterialHUDWindow (deep obsidian blur), 6 = Popover (airy light blur)
        let material: isize = if dark { 13 } else { 6 };
        let _: () = msg_send![&fx, setMaterial: material];
        // 0 = NSVisualEffectBlendingModeBehindWindow
        let _: () = msg_send![&fx, setBlendingMode: 0isize];
        // 1 = NSVisualEffectStateActive (stay blurred even inside NonActivatingPanel!)
        let _: () = msg_send![&fx, setState: 1isize];
    }
    add_subview(&shell, &fx);

    let tint = make_layer_view(class!(NSView), rect(0.0, 0.0, w, h));
    set_autoresizing(&tint, AUTORESIZE_FILL);
    if let Some(t_layer) = view_layer(&tint) {
        set_layer_corner_radius(&t_layer, radius);
        let (bg, border) = if dark {
            ((0.056, 0.074, 0.136, 0.68), (0.580, 0.720, 1.0, 0.36))
        } else {
            ((0.976, 0.984, 1.0, 0.66), (0.080, 0.130, 0.260, 0.18))
        };
        set_layer_bg(&t_layer, bg);
        set_layer_border(&t_layer, 1.0, border);
    }
    add_subview(&shell, &tint);

    // Specular 1pt rim highlight along top glass edge
    let inset_x = (radius * 0.75).clamp(10.0, 24.0);
    let spec_w = (w - inset_x * 2.0).max(12.0);
    let spec = make_layer_view(class!(NSView), rect(inset_x, h - 1.2, spec_w, 1.0));
    set_autoresizing(&spec, AUTORESIZE_TOP_BAR);
    if let Some(s_layer) = view_layer(&spec) {
        set_layer_corner_radius(&s_layer, 0.5);
        set_layer_bg(
            &s_layer,
            if dark {
                (0.820, 0.900, 1.0, 0.46)
            } else {
                (1.0, 1.0, 1.0, 0.90)
            },
        );
    }
    add_subview(&shell, &spec);

    (shell, tint)
}

/// Build the 3D gradient Prism Gem badge (`◆` / `✓` / `!`) with optional breathing halo pulse.
pub fn make_prism_badge(
    frame: NSRect,
    radius: f64,
    glyph: &str,
    glyph_pt: f64,
    pulsing: bool,
    palette: PrismPalette,
) -> Retained<AnyObject> {
    let w = frame.size.width;
    let h = frame.size.height;
    let wrap = make_layer_view(class!(NSView), frame);
    if let Some(w_layer) = view_layer(&wrap) {
        unsafe {
            let _: () = msg_send![&w_layer, setMasksToBounds: false];
        }

        let (stops, glow_rgba) = match palette {
            PrismPalette::Brand => (
                [
                    (0.231, 0.510, 0.965, 1.0),
                    (0.545, 0.361, 0.965, 1.0),
                    (0.925, 0.282, 0.600, 1.0),
                ],
                (0.380, 0.420, 0.980, 1.0),
            ),
            PrismPalette::Success => (
                [
                    (0.063, 0.725, 0.506, 1.0),
                    (0.020, 0.588, 0.412, 1.0),
                    (0.204, 0.827, 0.600, 1.0),
                ],
                (0.125, 0.800, 0.560, 1.0),
            ),
            PrismPalette::Warning => (
                [
                    (0.976, 0.451, 0.086, 1.0),
                    (0.937, 0.267, 0.267, 1.0),
                    (0.984, 0.443, 0.522, 1.0),
                ],
                (0.960, 0.360, 0.240, 1.0),
            ),
        };

        if pulsing {
            unsafe {
                let halo: Retained<AnyObject> = msg_send![class!(CALayer), layer];
                let pad = 3.5;
                let _: () =
                    msg_send![&halo, setBounds: rect(0.0, 0.0, w + pad * 2.0, h + pad * 2.0)];
                let _: () = msg_send![&halo, setPosition: point(w * 0.5, h * 0.5)];
                set_layer_corner_radius(&halo, radius + pad);
                set_layer_border(&halo, 1.5, (0.420, 0.660, 1.0, 0.92));

                let scale_anim: Retained<AnyObject> = msg_send![
                    class!(CABasicAnimation),
                    animationWithKeyPath: ns_string!("transform.scale")
                ];
                let s_from: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 0.90f64];
                let s_to: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 1.38f64];
                let _: () = msg_send![&scale_anim, setFromValue: &*s_from];
                let _: () = msg_send![&scale_anim, setToValue: &*s_to];

                let op_anim: Retained<AnyObject> = msg_send![
                    class!(CABasicAnimation),
                    animationWithKeyPath: ns_string!("opacity")
                ];
                let o_from: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 0.88f64];
                let o_to: Retained<AnyObject> =
                    msg_send![class!(NSNumber), numberWithDouble: 0.0f64];
                let _: () = msg_send![&op_anim, setFromValue: &*o_from];
                let _: () = msg_send![&op_anim, setToValue: &*o_to];

                let group: Retained<AnyObject> = msg_send![class!(CAAnimationGroup), animation];
                let arr: Retained<AnyObject> =
                    msg_send![class!(NSMutableArray), arrayWithCapacity: 2usize];
                let _: () = msg_send![&arr, addObject: &*scale_anim];
                let _: () = msg_send![&arr, addObject: &*op_anim];
                let _: () = msg_send![&group, setAnimations: &*arr];
                let _: () = msg_send![&group, setDuration: 1.15f64];
                let _: () = msg_send![&group, setRepeatCount: f32::INFINITY];
                let _: () = msg_send![&group, setRemovedOnCompletion: false];
                let _: () =
                    msg_send![&halo, addAnimation: &*group, forKey: ns_string!("prismPulse")];
                let _: () = msg_send![&w_layer, addSublayer: &*halo];
            }
        }

        set_layer_shadow(&w_layer, glow_rgba, 0.42, 6.0, 0.0, -1.0);
        let grad = make_gradient_layer(
            rect(0.0, 0.0, w, h),
            &stops,
            point(0.0, 1.0),
            point(1.0, 0.0),
            radius,
        );
        set_layer_border(&grad, 0.5, (1.0, 1.0, 1.0, 0.32));
        unsafe {
            let _: () = msg_send![&w_layer, addSublayer: &*grad];
        }
    }

    let white = srgb((1.0, 1.0, 1.0, 1.0));
    let f_glyph = sys_font(glyph_pt, 0.45);
    let lbl_h = (glyph_pt + 5.0).min(h);
    let lbl = make_label(
        rect(0.0, ((h - lbl_h) * 0.5).floor(), w, lbl_h),
        glyph,
        &f_glyph,
        &white,
        ALIGN_CENTER,
        true,
        LINE_BREAK_TRUNCATE_TAIL,
    );
    add_subview(&wrap, &lbl);
    wrap
}

/// Animate horizontal slide on a layer (`position.x`) using native `CASpringAnimation`.
pub fn animate_layer_slide_x(layer: &AnyObject, delta_x: f64, duration: f64) {
    if delta_x.abs() < 0.5 {
        return;
    }
    unsafe {
        let cur_pos: NSPoint = msg_send![layer, position];
        let anim: Retained<AnyObject> = msg_send![
            class!(CASpringAnimation),
            animationWithKeyPath: ns_string!("position.x")
        ];
        let from_n: Retained<AnyObject> =
            msg_send![class!(NSNumber), numberWithDouble: cur_pos.x - delta_x];
        let to_n: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: cur_pos.x];
        let _: () = msg_send![&anim, setFromValue: &*from_n];
        let _: () = msg_send![&anim, setToValue: &*to_n];
        let _: () = msg_send![&anim, setStiffness: 320.0f64];
        let _: () = msg_send![&anim, setDamping: 22.0f64];
        let _: () = msg_send![&anim, setDuration: duration.max(0.28)];
        let _: () = msg_send![layer, addAnimation: &*anim, forKey: ns_string!("slideX")];
    }
}

/// Run a 120Hz GPU CoreAnimation spring transition anchored cleanly to the bottom-right `(w, 0)`
/// corner with zero `NSPanel` resize IPC or CPU main-thread timer jitter.
#[allow(clippy::too_many_arguments)]
pub fn animate_island_spring_transition(
    layer: &AnyObject,
    w: f64,
    h: f64,
    from_scale: f64,
    from_opacity: f64,
    stiffness: f64,
    damping: f64,
    duration: f64,
) {
    unsafe {
        let cur_pos: NSPoint = msg_send![layer, position];
        let anchor: NSPoint = msg_send![layer, anchorPoint];
        let from_x = cur_pos.x + (1.0 - anchor.x) * w * (1.0 - from_scale);
        let from_y = cur_pos.y - anchor.y * h * (1.0 - from_scale);

        let make_spring = |key_path: &NSString, from_v: f64, to_v: f64| -> Retained<AnyObject> {
            let sp: Retained<AnyObject> =
                msg_send![class!(CASpringAnimation), animationWithKeyPath: key_path];
            let f_num: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: from_v];
            let t_num: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: to_v];
            let _: () = msg_send![&sp, setFromValue: &*f_num];
            let _: () = msg_send![&sp, setToValue: &*t_num];
            let _: () = msg_send![&sp, setMass: 1.0f64];
            let _: () = msg_send![&sp, setStiffness: stiffness];
            let _: () = msg_send![&sp, setDamping: damping];
            let _: () = msg_send![&sp, setInitialVelocity: 5.0f64];
            let _: () = msg_send![&sp, setDuration: duration];
            sp
        };

        let sp_scale = make_spring(ns_string!("transform.scale"), from_scale, 1.0);
        let sp_x = make_spring(ns_string!("position.x"), from_x, cur_pos.x);
        let sp_y = make_spring(ns_string!("position.y"), from_y, cur_pos.y);

        let fade: Retained<AnyObject> = msg_send![
            class!(CABasicAnimation),
            animationWithKeyPath: ns_string!("opacity")
        ];
        let op_from: Retained<AnyObject> =
            msg_send![class!(NSNumber), numberWithDouble: from_opacity];
        let op_to: Retained<AnyObject> = msg_send![class!(NSNumber), numberWithDouble: 1.0f64];
        let _: () = msg_send![&fade, setFromValue: &*op_from];
        let _: () = msg_send![&fade, setToValue: &*op_to];
        let _: () = msg_send![&fade, setDuration: 0.14f64];

        let group: Retained<AnyObject> = msg_send![class!(CAAnimationGroup), animation];
        let arr: Retained<AnyObject> = msg_send![class!(NSMutableArray), arrayWithCapacity: 4usize];
        let _: () = msg_send![&arr, addObject: &*sp_scale];
        let _: () = msg_send![&arr, addObject: &*sp_x];
        let _: () = msg_send![&arr, addObject: &*sp_y];
        let _: () = msg_send![&arr, addObject: &*fade];
        let _: () = msg_send![&group, setAnimations: &*arr];
        let _: () = msg_send![&group, setDuration: duration];
        let _: () = msg_send![layer, addAnimation: &*group, forKey: ns_string!("islandSpring")];
    }
}

/// Flash a brief electric-blue celebration glow on a badge layer when a command is promoted.
pub fn animate_badge_flash(layer: &AnyObject, resting_rgba: Rgba) {
    let flash_ns = srgb((0.231, 0.510, 0.965, 0.92));
    let rest_ns = srgb(resting_rgba);
    unsafe {
        let from_cg: CGColorPtr = msg_send![&flash_ns, CGColor];
        let to_cg: CGColorPtr = msg_send![&rest_ns, CGColor];
        if !from_cg.is_null() && !to_cg.is_null() {
            let anim: Retained<AnyObject> = msg_send![
                class!(CABasicAnimation),
                animationWithKeyPath: ns_string!("backgroundColor")
            ];
            let _: () = msg_send![&anim, setFromValue: &*(from_cg as *const AnyObject)];
            let _: () = msg_send![&anim, setToValue: &*(to_cg as *const AnyObject)];
            let _: () = msg_send![&anim, setDuration: 0.48f64];
            let _: () = msg_send![layer, addAnimation: &*anim, forKey: ns_string!("badgeFlash")];
        }
    }
}

/// Render a native macOS `SF Symbol` (`NSImageView`) tinted with `color`, falling back cleanly to `make_label`.
pub fn make_symbol_or_label(
    frame: NSRect,
    symbol_name: &str,
    fallback_glyph: &str,
    pt_size: f64,
    weight: f64,
    color: &AnyObject,
) -> Retained<AnyObject> {
    unsafe {
        let can_sym: Bool = msg_send![
            class!(NSImage),
            respondsToSelector: sel!(imageWithSystemSymbolName:accessibilityDescription:)
        ];
        if can_sym.as_bool() {
            let ns_sym = NSString::from_str(symbol_name);
            let raw_img: Option<Retained<AnyObject>> = msg_send![
                class!(NSImage),
                imageWithSystemSymbolName: &*ns_sym,
                accessibilityDescription: None::<&NSString>
            ];
            if let Some(img) = raw_img {
                let final_img = {
                    let can_cfg: Bool = msg_send![
                        class!(NSImageSymbolConfiguration),
                        respondsToSelector: sel!(configurationWithPointSize:weight:)
                    ];
                    if can_cfg.as_bool() {
                        let cfg: Option<Retained<AnyObject>> = msg_send![
                            class!(NSImageSymbolConfiguration),
                            configurationWithPointSize: pt_size,
                            weight: weight
                        ];
                        if let Some(cfg) = cfg {
                            let configured: Option<Retained<AnyObject>> =
                                msg_send![&img, imageWithSymbolConfiguration: &*cfg];
                            configured.unwrap_or(img)
                        } else {
                            img
                        }
                    } else {
                        img
                    }
                };
                let iv: Retained<AnyObject> =
                    msg_send![class!(NSImageView), imageViewWithImage: &*final_img];
                let _: () = msg_send![&iv, setFrame: frame];
                let ok_tint: Bool = msg_send![&iv, respondsToSelector: sel!(setContentTintColor:)];
                if ok_tint.as_bool() {
                    let _: () = msg_send![&iv, setContentTintColor: color];
                }
                return iv;
            }
        }
    }
    let f = sys_font(pt_size, weight);
    make_label(
        frame,
        fallback_glyph,
        &f,
        color,
        ALIGN_CENTER,
        true,
        LINE_BREAK_TRUNCATE_TAIL,
    )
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

/// Query AppKit's exact `NSTextFieldCell` intrinsic width via `sizeToFit` so labels never truncate.
pub fn fitting_width(view: &AnyObject) -> f64 {
    unsafe {
        let _: () = msg_send![view, sizeToFit];
        let f: NSRect = msg_send![view, frame];
        f.size.width.ceil()
    }
}

/// Measure the exact single-line `NSTextField` width (including internal AppKit cell padding).
pub fn measure_label_width(text: &str, font: &AnyObject) -> f64 {
    let probe = make_label(
        rect(0.0, 0.0, 480.0, 24.0),
        text,
        font,
        &srgb((1.0, 1.0, 1.0, 1.0)),
        ALIGN_LEFT,
        true,
        LINE_BREAK_TRUNCATE_TAIL,
    );
    fitting_width(&probe) + 2.0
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

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::rc::autoreleasepool;

    #[test]
    fn appkit_label_measurement_and_gpu_spring_helpers_match_objc_signatures() {
        autoreleasepool(|_| {
            let _app = shared_app();
            let f = sys_font(13.0, 0.44);
            let w_unbox = measure_label_width("Unbox", &f);
            assert!((42.0..=80.0).contains(&w_unbox), "w_unbox={}", w_unbox);

            let (shell, _tint) = make_prism_glass_shell(rect(0.0, 0.0, 120.0, 34.0), true, 17.0);
            let _badge = make_prism_badge(
                rect(8.0, 7.0, 20.0, 20.0),
                6.5,
                "◆",
                11.0,
                true,
                PrismPalette::Brand,
            );
            if let Some(layer) = view_layer(&shell) {
                animate_island_spring_transition(
                    &layer, 120.0, 34.0, 0.85, 0.15, 450.0, 38.0, 0.26,
                );
                animate_layer_slide_x(&layer, 12.0, 0.22);
                animate_badge_flash(&layer, (0.2, 0.3, 0.5, 0.5));
            }
        });
    }
}
