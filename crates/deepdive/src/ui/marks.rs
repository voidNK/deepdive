//! Drawing of the marks (stars and colour dot) of a hit, shared by the lightbox, the tiles and the list. Everything
//! is painted as shapes: the default fonts have no star glyph.

use deepdive_core::model::{Mark, MarkColor};
use eframe::egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

/// Gold of the stars.
const STAR: Color32 = Color32::from_rgb(250, 195, 40);
/// Thin dark rim: keeps the shapes readable on light and dark ground alike.
const RIM: Color32 = Color32::from_black_alpha(150);
/// Space between two stars, and between the stars and the dot (in fractions of the star height).
const GAP: f32 = 0.15;
const GROUP_GAP: f32 = 0.5;

/// The colour a mark colour is drawn in.
pub fn color32(color: MarkColor) -> Color32 {
    match color {
        MarkColor::Red => Color32::from_rgb(226, 58, 52),
        MarkColor::Yellow => Color32::from_rgb(244, 208, 40),
        MarkColor::Green => Color32::from_rgb(54, 176, 84),
        MarkColor::Blue => Color32::from_rgb(52, 128, 232),
        MarkColor::Purple => Color32::from_rgb(160, 84, 214),
    }
}

/// Width of `n` stars of height `h`.
pub fn stars_width(n: u8, h: f32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    f32::from(n) * h + f32::from(n - 1) * h * GAP
}

/// Width of the whole mark (stars, then the dot of diameter `h`); 0 for an empty mark.
pub fn mark_width(mark: Mark, h: f32) -> f32 {
    let stars = mark.stars.map_or(0.0, |n| stars_width(n, h));
    let dot = if mark.color.is_some() { h } else { 0.0 };
    let gap = if stars > 0.0 && dot > 0.0 { h * GROUP_GAP } else { 0.0 };
    stars + gap + dot
}

/// `n` filled stars side by side in `rect` (left aligned, each as high as the rect).
pub fn paint_stars(painter: &Painter, rect: Rect, n: u8, color: Color32) {
    let h = rect.height();
    for i in 0..n {
        let x = rect.min.x + f32::from(i) * h * (1.0 + GAP);
        star(painter, pos2(x + h / 2.0, rect.center().y), h / 2.0, color);
    }
}

/// A filled circle in the mark colour with a thin rim.
pub fn paint_color_dot(painter: &Painter, center: Pos2, r: f32, color: MarkColor) {
    painter.circle(center, r, color32(color), Stroke::new(1.0, RIM));
}

/// The whole mark, left aligned and vertically centred on `left_center`, `h` high; returns its width.
pub fn paint_mark(painter: &Painter, left_center: Pos2, mark: Mark, h: f32) -> f32 {
    let mut x = left_center.x;
    if let Some(n) = mark.stars {
        let rect = Rect::from_min_size(pos2(x, left_center.y - h / 2.0), vec2(stars_width(n, h), h));
        paint_stars(painter, rect, n, STAR);
        x += rect.width() + h * GROUP_GAP;
    }
    if let Some(color) = mark.color {
        paint_color_dot(painter, pos2(x + h / 2.0, left_center.y), h / 2.0 - 0.5, color);
    }
    mark_width(mark, h)
}

/// A five pointed star of outer radius `r`, filled as a fan from its centre (the shape is star-shaped, not convex).
fn star(painter: &Painter, c: Pos2, r: f32, color: Color32) {
    let points: Vec<Pos2> = (0..10)
        .map(|i| {
            let angle = std::f32::consts::PI * (i as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
            let radius = if i % 2 == 0 { r } else { r * 0.45 };
            c + vec2(angle.cos(), angle.sin()) * radius
        })
        .collect();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(c, color);
    for p in &points {
        mesh.colored_vertex(*p, color);
    }
    for i in 0..10u32 {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
    }
    painter.add(Shape::mesh(mesh));
    painter.add(Shape::closed_line(points, Stroke::new(0.8, RIM)));
}
