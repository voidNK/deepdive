//! The lightbox: zoom and paging maths. Pure functions, no drawing and no I/O.

use eframe::egui::Vec2;

/// Largest zoom, in screen points per image pixel.
const MAX_POINTS_PER_PIXEL: f32 = 8.0;

/// Zoom and pan of the shown image; lives in egui memory under the id `"lightbox"`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ViewState {
    /// 1.0 = fitted to the area.
    pub zoom: f32,
    /// Offset of the image centre from the area centre, in screen points.
    pub pan: Vec2,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan: Vec2::ZERO,
        }
    }
}

/// Screen points per image pixel when the image is fitted into the area; never enlarges small images.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn fit_scale(image: Vec2, area: Vec2) -> f32 {
    (area.x / image.x).min(area.y / image.y).min(1.0)
}

/// Largest zoom factor: 8 screen points per image pixel, at least 1.0.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn max_zoom(image: Vec2, area: Vec2) -> f32 {
    (MAX_POINTS_PER_PIXEL / fit_scale(image, area)).max(1.0)
}

/// Zooms by `factor` around `cursor` (relative to the area centre) so the image point under it stays put.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn zoom_at(state: &mut ViewState, factor: f32, cursor: Vec2, max: f32) {
    let old = state.zoom;
    let new = (old * factor).clamp(1.0, max.max(1.0));
    state.zoom = new;
    state.pan = if new <= 1.0 {
        Vec2::ZERO
    } else {
        cursor - (cursor - state.pan) * (new / old)
    };
}

/// Keeps the image from being pushed out of the area: `|pan| <= max(0, (shown - area) / 2)` per axis.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn clamp_pan(state: &mut ViewState, shown: Vec2, area: Vec2) {
    let limit = ((shown - area) / 2.0).max(Vec2::ZERO);
    state.pan = state.pan.clamp(-limit, limit);
}

/// The index `delta` steps from `current`, or `None` outside `0..loaded`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn step(current: usize, delta: isize, loaded: usize) -> Option<usize> {
    current.checked_add_signed(delta).filter(|&i| i < loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::vec2;

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn fit_scale_fits_and_never_enlarges() {
        assert!(near(fit_scale(vec2(4000.0, 2000.0), vec2(1000.0, 1000.0)), 0.25));
        assert!(near(fit_scale(vec2(100.0, 50.0), vec2(1000.0, 1000.0)), 1.0));
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let mut s = ViewState::default();
        let cursor = vec2(100.0, 50.0);
        let before = (cursor - s.pan) / s.zoom;
        zoom_at(&mut s, 2.0, cursor, 32.0);
        assert!(near(s.zoom, 2.0));
        assert!(near(s.pan.x, -100.0) && near(s.pan.y, -50.0));
        let after = (cursor - s.pan) / s.zoom;
        assert!(near(before.x, after.x) && near(before.y, after.y));
    }

    #[test]
    fn zoom_is_clamped() {
        let mut s = ViewState::default();
        zoom_at(&mut s, 1000.0, vec2(10.0, 10.0), 32.0);
        assert!(near(s.zoom, 32.0));
        zoom_at(&mut s, 0.001, vec2(10.0, 10.0), 32.0);
        assert!(near(s.zoom, 1.0));
        assert_eq!(s.pan, Vec2::ZERO);
    }

    #[test]
    fn max_zoom_is_eight_screen_points_per_pixel() {
        assert!(near(max_zoom(vec2(4000.0, 2000.0), vec2(1000.0, 1000.0)), 32.0));
        assert!(near(max_zoom(vec2(100.0, 50.0), vec2(1000.0, 1000.0)), 8.0));
    }

    #[test]
    fn pan_stays_inside() {
        let mut s = ViewState {
            zoom: 2.0,
            pan: vec2(900.0, 300.0),
        };
        clamp_pan(&mut s, vec2(2000.0, 1000.0), vec2(1000.0, 1000.0));
        assert!(near(s.pan.x, 500.0) && near(s.pan.y, 0.0));
    }

    #[test]
    fn step_stops_at_the_ends() {
        assert_eq!(step(0, -1, 3), None);
        assert_eq!(step(2, 1, 3), None);
        assert_eq!(step(1, 1, 3), Some(2));
    }
}
