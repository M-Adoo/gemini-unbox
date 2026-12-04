//! Layer 3: Pure cross-platform window geometry, occlusion detection, bottom-right
//! anchoring, drag clamping, and Gemini Desktop App window matching.
//!
//! Zero OS FFI dependencies — shared identically by macOS (`AppKit` bottom-up Y)
//! and Windows (`Win32` top-down Y).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelMode {
    Collapsed,
    Expanded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginYAxis {
    /// macOS AppKit screen coordinates (`y` grows upward from bottom-left).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    BottomUp,
    /// Windows Win32 screen coordinates (`y` grows downward from top-left).
    #[cfg_attr(not(windows), allow(dead_code))]
    TopDown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl LogicalRect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f64 {
        self.x + self.w
    }

    pub fn far_y(self) -> f64 {
        self.y + self.h
    }

    pub fn area(self) -> f64 {
        (self.w.max(0.0)) * (self.h.max(0.0))
    }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct PanelSizing {
    pub collapsed_w: f64,
    pub collapsed_update_extra_w: f64,
    pub collapsed_h: f64,
    pub expanded_w: f64,
    pub expanded_h: f64,
    pub expanded_update_extra_h: f64,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PanelSizing {
    pub const fn size_for(self, mode: PanelMode, has_update: bool) -> (f64, f64) {
        match mode {
            PanelMode::Collapsed => (
                if has_update {
                    self.collapsed_w + self.collapsed_update_extra_w
                } else {
                    self.collapsed_w
                },
                self.collapsed_h,
            ),
            PanelMode::Expanded => (
                self.expanded_w,
                if has_update {
                    self.expanded_h + self.expanded_update_extra_h
                } else {
                    self.expanded_h
                },
            ),
        }
    }
}

pub fn intersection_area(a: LogicalRect, b: LogicalRect) -> f64 {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = a.right().min(b.right());
    let y2 = a.far_y().min(b.far_y());
    if x2 > x1 && y2 > y1 {
        (x2 - x1) * (y2 - y1)
    } else {
        0.0
    }
}

/// Hide the companion capsule whenever a foreground window overlaps >16pt² of the capsule
/// OR covers >55% of Gemini Desktop App's window.
pub fn is_occluded_by_front_windows(
    panel_rect: LogicalRect,
    gemini_rect: LogicalRect,
    above_rects: &[LogicalRect],
) -> bool {
    let gem_area = gemini_rect.area().max(1.0);
    above_rects.iter().any(|r| {
        intersection_area(*r, panel_rect) > 16.0
            || intersection_area(*r, gemini_rect) > gem_area * 0.55
    })
}

/// Compute the anchored capsule rectangle inside `gemini_rect` (clamped with a `margin` inset),
/// or fall back to `(fallback_x, fallback_y)` when Gemini is not on screen.
#[allow(clippy::too_many_arguments)]
pub fn compute_anchored_rect(
    axis: OriginYAxis,
    w: f64,
    h: f64,
    right_inset: f64,
    bottom_offset: f64,
    margin: f64,
    gemini_rect: Option<LogicalRect>,
    fallback_xy: (f64, f64),
) -> LogicalRect {
    if let Some(g) = gemini_rect {
        let raw_x = g.right() - right_inset - w;
        let raw_y = match axis {
            OriginYAxis::BottomUp => g.y + bottom_offset,
            OriginYAxis::TopDown => g.far_y() - bottom_offset - h,
        };
        let min_x = g.x + margin;
        let max_x = (g.right() - w - margin).max(min_x);
        let min_y = g.y + margin;
        let max_y = (g.far_y() - h - margin).max(min_y);
        return LogicalRect::new(
            raw_x.clamp(min_x, max_x).round(),
            raw_y.clamp(min_y, max_y).round(),
            w,
            h,
        );
    }
    LogicalRect::new(fallback_xy.0, fallback_xy.1, w, h)
}

/// Clamp a dragged window origin inside `gemini_rect` and compute updated `(right_inset, bottom_offset)`.
#[allow(clippy::too_many_arguments)]
pub fn clamp_drag_and_compute_offsets(
    axis: OriginYAxis,
    proposed_x: f64,
    proposed_y: f64,
    w: f64,
    h: f64,
    margin: f64,
    min_inset: f64,
    gemini_rect: LogicalRect,
) -> ((f64, f64), (f64, f64)) {
    let min_x = gemini_rect.x + margin;
    let max_x = (gemini_rect.right() - w - margin).max(min_x);
    let min_y = gemini_rect.y + margin;
    let max_y = (gemini_rect.far_y() - h - margin).max(min_y);

    let nx = proposed_x.clamp(min_x, max_x).round();
    let ny = proposed_y.clamp(min_y, max_y).round();

    let right_inset = (gemini_rect.right() - (nx + w)).max(min_inset);
    let bottom_offset = match axis {
        OriginYAxis::BottomUp => (ny - gemini_rect.y).max(min_inset),
        OriginYAxis::TopDown => (gemini_rect.far_y() - (ny + h)).max(min_inset),
    };
    ((nx, ny), (right_inset, bottom_offset))
}

/// Cross-platform window owner / title / executable matcher for Gemini Desktop App
/// (excluding `gemini-unbox` itself).
#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
pub fn is_gemini_window_label(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("gemini") && !lower.contains("unbox")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occlusion_and_anchoring_work_for_both_coordinate_axes() {
        let gem = LogicalRect::new(100.0, 100.0, 1000.0, 700.0);

        let mac_r = compute_anchored_rect(
            OriginYAxis::BottomUp,
            112.0,
            30.0,
            20.0,
            116.0,
            12.0,
            Some(gem),
            (0.0, 0.0),
        );
        assert_eq!(mac_r.x, 968.0);
        assert_eq!(mac_r.y, 216.0);

        let win_r = compute_anchored_rect(
            OriginYAxis::TopDown,
            120.0,
            32.0,
            20.0,
            116.0,
            12.0,
            Some(gem),
            (0.0, 0.0),
        );
        assert_eq!(win_r.x, 960.0);
        assert_eq!(win_r.y, 652.0);

        assert!(!is_occluded_by_front_windows(mac_r, gem, &[]));
        assert!(is_occluded_by_front_windows(
            mac_r,
            gem,
            &[LogicalRect::new(960.0, 210.0, 80.0, 40.0)]
        ));
        assert!(is_gemini_window_label("Google Gemini"));
        assert!(!is_gemini_window_label("gemini-unbox"));
    }
}
