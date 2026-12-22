//! The lightbox: one hit shown large over the app. The arrows or a click beside the image page through the hits, the
//! mouse wheel zooms at the cursor, dragging moves the zoomed image, a video shows a play button that opens it in
//! the system's program. The full-size image comes from [`crate::viewer`]; until it is there (or when it cannot
//! be loaded) the thumbnail is shown enlarged. The zoom and paging maths are the pure functions at the end.

use deepdive_core::i18n::Catalog;
use deepdive_core::model::{FileKind, Mark, MarkColor};
use deepdive_core::query::Hit;
use eframe::egui::{
    self, Align, Color32, Id, Key, Layout, Modifiers, Order, Pos2, Rect, Response, RichText, Sense, Stroke, Ui,
    UiBuilder, Vec2, pos2, vec2,
};

use super::marks;
use super::results::{placeholder, short_date};
use crate::app::App;
use crate::editing::Availability;
use crate::gallery::Thumb;
use crate::library::Library;
use crate::results::group_thousands;
use crate::viewer::{Full, Picture};

/// Largest zoom, in screen points per image pixel.
const MAX_POINTS_PER_PIXEL: f32 = 8.0;
/// Height of the line with name, position and date below the image.
const FOOTER_H: f32 = 44.0;
/// Room kept free for the click strips beside the fitted image.
const STRIP_MIN: f32 = 60.0;
/// Narrowest click strip that still shows its arrow.
const CHEVRON_ROOM: f32 = 32.0;
/// Space above and below the fitted image.
const IMAGE_MARGIN: f32 = 16.0;
/// Opacity of the black backdrop.
const BACKDROP_ALPHA: u8 = 230;
/// Edge of the close button and its distance from the corner.
const CLOSE_SIZE: f32 = 36.0;
const CLOSE_MARGIN: f32 = 16.0;
/// Height of the stars and the dot in the footer.
const MARK_H: f32 = 16.0;
/// Radius of the play button of a video.
const PLAY_RADIUS: f32 = 44.0;
/// Size of the placeholder symbol of a file without thumbnail.
const PLACEHOLDER: f32 = 320.0;
/// The backdrop is dark in both themes, so are the colours on it.
const TEXT: Color32 = Color32::from_gray(235);
const WEAK: Color32 = Color32::from_gray(165);
const ERROR: Color32 = Color32::from_rgb(255, 130, 120);

/// Where [`ViewState`] lives in egui memory.
fn state_id() -> Id {
    Id::unique("lightbox")
}

/// Draws the lightbox over everything when a file is open in it, and takes its keys. Called last in a frame.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let Some(index) = app.lib.lightbox.and_then(|id| app.lib.results.index_of(id)) else {
        // closed (or its file left the hits): the next opening starts fitted
        app.lib.close_lightbox();
        ctx.data_mut(|d| d.remove::<ViewState>(state_id()));
        return;
    };
    drop_widget_focus(ctx);
    let mut view: ViewState = ctx.data_mut(|d| *d.get_temp_mut_or_default(state_id()));
    // a text field of the edit area below still has the keyboard (Esc leaves it first)
    let keys_now = if ctx.text_edit_focused() {
        Some(index)
    } else {
        keys(ctx, &mut app.lib, index, &mut view, app.cfg.space_stars)
    };
    let index = match keys_now {
        Some(index) => index,
        None => {
            app.lib.close_lightbox();
            ctx.data_mut(|d| d.remove::<ViewState>(state_id()));
            return;
        }
    };
    let hit = app.lib.results.hits[index].clone();
    let edit = app.edit_availability(hit.id);
    // `E` opens the editor (edit mode, not while a text field has the keyboard)
    let mut start_edit = edit == Some(Availability::Ready)
        && !app.editing.is_open()
        && !ctx.text_edit_focused()
        && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::E));
    let (shown_picture, full, hint) = picture(app, &hit);
    let cat = app.cat;
    let screen = ctx.content_rect();
    egui::Area::new(Id::unique("lightbox-layer"))
        .order(Order::Foreground)
        .fixed_pos(screen.min)
        .movable(false)
        .constrain(false)
        .show(ctx, |ui| {
            ui.set_min_size(screen.size());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(BACKDROP_ALPHA));
            let area = Rect::from_min_max(screen.min, pos2(screen.max.x, screen.max.y - FOOTER_H));
            let footer = Rect::from_min_max(pos2(screen.min.x, area.max.y), screen.max);
            let shown = image(ui, area, &hit, shown_picture.as_ref(), full, &mut view);
            strips(ui, &mut app.lib, &cat, strip_rects(area, shown), index, &mut view);
            if hit.kind == FileKind::Video && play_button(ui, area.center(), cat.tr("lightbox.play")).clicked() {
                app.lib.request_open(hit.id);
            }
            let close = Rect::from_min_size(
                pos2(screen.max.x - CLOSE_MARGIN - CLOSE_SIZE, screen.min.y + CLOSE_MARGIN),
                Vec2::splat(CLOSE_SIZE),
            );
            if close_button(ui, close, cat.tr("lightbox.close")).clicked() {
                app.lib.close_lightbox();
            }
            start_edit |= footer_line(ui, &cat, footer, &app.lib, index, hint, edit);
        });
    if start_edit {
        // the editor opens in the edit area below the results
        app.start_edit();
        app.lib.close_lightbox();
    }
    if app.lib.lightbox.is_some() {
        drop_widget_focus(ctx);
        ctx.data_mut(|d| d.insert_temp(state_id(), view));
    } else {
        ctx.data_mut(|d| d.remove::<ViewState>(state_id()));
    }
}

/// While the lightbox is open no widget keeps the keyboard focus except a text field: a focused button (after Tab)
/// would take Space and Enter instead of the lightbox, and it may sit under the backdrop. Done at the start and the
/// end of every frame, so the widgets of the next frame never see the focus.
fn drop_widget_focus(ctx: &egui::Context) {
    if ctx.text_edit_focused() {
        return;
    }
    if let Some(id) = ctx.memory(|m| m.focused()) {
        ctx.memory_mut(|m| m.surrender_focus(id));
    }
}

/// The keys of the open lightbox (not while a text field has the keyboard): ← / → page, `F` fits, Esc closes, Space
/// sets `space_stars` stars, `1` to `5` stars, `6`, `7`, `8`, `9`, `0` the colours. The same value again takes a mark
/// off. Returns the index shown now, `None` when the lightbox was closed.
fn keys(ctx: &egui::Context, lib: &mut Library, index: usize, view: &mut ViewState, space_stars: u8) -> Option<usize> {
    if ctx.text_edit_focused() {
        return Some(index);
    }
    let [left, right, fit, close, space] = ctx.input_mut(|i| {
        [Key::ArrowLeft, Key::ArrowRight, Key::F, Key::Escape, Key::Space]
            .map(|key| i.consume_key(Modifiers::NONE, key))
    });
    if close {
        return None;
    }
    let id = lib.results.hits[index].id;
    if space {
        lib.toggle_stars(id, space_stars.clamp(1, 5));
    }
    let star_keys = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5];
    for (n, key) in (1u8..).zip(star_keys) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
            lib.toggle_stars(id, n);
        }
    }
    let color_keys = [Key::Num6, Key::Num7, Key::Num8, Key::Num9, Key::Num0];
    for (color, key) in MarkColor::ALL.into_iter().zip(color_keys) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
            lib.toggle_color(id, color);
        }
    }
    if fit {
        *view = ViewState::default();
    }
    let mut index = index;
    for (pressed, delta) in [(left, -1), (right, 1)] {
        if pressed && let Some(next) = page(lib, index, delta) {
            index = next;
            *view = ViewState::default();
            ctx.request_repaint();
        }
    }
    Some(index)
}

/// Moves `delta` hits from `index`: the new hit is shown, selected and scrolled to. Past the last loaded hit while
/// more exist, the results scroll to the end so the next page is asked for; `None` then and at both ends.
fn page(lib: &mut Library, index: usize, delta: isize) -> Option<usize> {
    let loaded = lib.results.hits.len();
    let Some(next) = step(index, delta, loaded) else {
        if delta > 0 && (loaded as u64) < lib.results.total {
            lib.scroll_to = loaded.checked_sub(1);
        }
        return None;
    };
    let id = lib.results.hits[next].id;
    lib.lightbox = Some(id);
    lib.selected = Some(id);
    lib.scroll_to = Some(next);
    Some(next)
}

/// What is shown for `hit`: the picture (`None`: nothing yet, or no thumbnail), whether it is the full image, and
/// the catalog key of the hint when the full image is unavailable: only the preview, or (without a thumbnail) no
/// image at all.
fn picture(app: &mut App, hit: &Hit) -> (Option<Picture>, bool, Option<&'static str>) {
    let full = match hit.kind {
        FileKind::Image => app.viewer.full(hit.id),
        // a video shows its still; the viewer is never asked for it
        FileKind::Video => Full::Loading,
    };
    match full {
        Full::Ready(picture) => (Some(picture), true, None),
        other => {
            let thumb = app.gallery.thumb(hit);
            let hint = match (&other, &thumb) {
                (Full::Unavailable, Thumb::Missing) => Some("lightbox.unavailable"),
                (Full::Unavailable, _) => Some("lightbox.preview_only"),
                _ => None,
            };
            let thumb = match thumb {
                Thumb::Ready(texture) => Some(Picture {
                    full: texture,
                    screen: None,
                }),
                Thumb::Loading | Thumb::Missing => None,
            };
            (thumb, false, hint)
        }
    }
}

/// A size that can be divided by: both edges positive and finite.
fn usable(size: Vec2) -> bool {
    size.x > 0.0 && size.y > 0.0 && size.is_finite()
}

/// The image area: draws the picture, takes wheel (zoom), drag (pan) and double click (fit). Returns where the
/// picture is shown (may reach beyond the area when zoomed); without a picture, where the placeholder symbol is.
fn image(ui: &mut Ui, area: Rect, hit: &Hit, picture: Option<&Picture>, full: bool, view: &mut ViewState) -> Rect {
    let response = ui.interact(area, ui.scope_id().with("image"), Sense::click_and_drag());
    let painter = ui.painter_at(area);
    // also stands for a picture that is not there yet, so a click there does not page
    let edge = PLACEHOLDER
        .min(area.height())
        .min(area.width() - 2.0 * STRIP_MIN)
        .max(0.0);
    let symbol = Rect::from_center_size(area.center(), Vec2::splat(edge));
    let size = picture.map(|p| p.full.size_vec2());
    let (Some(picture), Some(size)) = (picture, size.filter(|s| usable(*s))) else {
        if picture.is_none() && hit.has_thumb {
            return symbol; // the thumbnail is on its way: a quiet backdrop
        }
        placeholder(&painter, symbol, hit.kind, WEAK);
        return symbol;
    };
    // fitted between the click strips; zoomed, it may use the whole area
    let fit = area.shrink2(vec2(STRIP_MIN, IMAGE_MARGIN)).size();
    if !usable(area.size()) || !usable(fit) {
        return symbol;
    }
    // the full image is never enlarged to fit, the small thumbnail is
    let base = if full {
        fit_scale(size, fit)
    } else {
        (fit / size).min_elem()
    };
    let max = if full {
        max_zoom(size, fit)
    } else {
        (MAX_POINTS_PER_PIXEL / base).max(1.0)
    };
    if ui.rect_contains_pointer(area) {
        let scroll = ui.input_mut(|i| std::mem::take(&mut i.smooth_scroll_delta));
        if scroll.y != 0.0
            && let Some(pointer) = ui.input(|i| i.pointer.hover_pos())
        {
            zoom_at(view, (scroll.y / 200.0).exp(), pointer - area.center(), max);
        }
    }
    if response.dragged() {
        view.pan += response.drag_delta();
    }
    if response.double_clicked() {
        *view = ViewState::default();
    }
    let shown = size * base * view.zoom;
    clamp_pan(view, shown, area.size());
    let rect = Rect::from_center_size(area.center() + view.pan, shown);
    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
    // without mipmaps a strongly shrunk texture aliases: the screen copy as long as it is not enlarged
    let texture = picture.texture_for(rect.width() * ui.ctx().pixels_per_point());
    painter.image(texture.id(), rect, uv, Color32::WHITE);
    rect
}

/// The click strips left and right of the shown picture (from [`strip_rects`]); a click pages. A strip the zoomed
/// picture covers completely is left out.
fn strips(ui: &mut Ui, lib: &mut Library, cat: &Catalog, rects: [Rect; 2], index: usize, view: &mut ViewState) {
    let loaded = lib.results.hits.len();
    let more = index + 1 < loaded || (loaded as u64) < lib.results.total;
    for ((delta, key, enabled), rect) in [(-1, "lightbox.previous", index > 0), (1, "lightbox.next", more)]
        .into_iter()
        .zip(rects)
    {
        if rect.width() < 1.0 {
            continue;
        }
        let response = ui.interact(rect, ui.scope_id().with(key), Sense::click());
        let label = cat.tr(key);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
        if enabled && rect.width() >= CHEVRON_ROOM {
            chevron(ui, rect.center(), delta < 0, response.hovered());
        }
        if enabled && response.on_hover_text(label).clicked() && page(lib, index, delta).is_some() {
            *view = ViewState::default();
            ui.ctx().request_repaint();
        }
    }
}

/// The arrow in a click strip; brighter while the pointer is on the strip.
fn chevron(ui: &Ui, c: Pos2, points_left: bool, hovered: bool) {
    let color = if hovered { TEXT } else { WEAK.gamma_multiply(0.6) };
    let dx = if points_left { 8.0 } else { -8.0 };
    ui.painter().line(
        vec![c + vec2(dx, -16.0), c + vec2(-dx, 0.0), c + vec2(dx, 16.0)],
        Stroke::new(3.0, color),
    );
}

/// The large round play button on the still of a video.
fn play_button(ui: &mut Ui, c: Pos2, label: &str) -> Response {
    let rect = Rect::from_center_size(c, Vec2::splat(PLAY_RADIUS * 2.0));
    let response = ui.interact(rect, ui.scope_id().with("play"), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let alpha = if response.hovered() { 210 } else { 160 };
    let painter = ui.painter();
    painter.circle(c, PLAY_RADIUS, Color32::from_black_alpha(alpha), Stroke::new(2.0, TEXT));
    let u = PLAY_RADIUS * 0.4;
    painter.add(egui::Shape::convex_polygon(
        vec![c + vec2(-u * 0.7, -u), c + vec2(-u * 0.7, u), c + vec2(u, 0.0)],
        TEXT,
        Stroke::NONE,
    ));
    response.on_hover_text(label)
}

/// The ✕ in the top right corner, drawn with two lines (the default fonts have no ✕ glyph).
fn close_button(ui: &mut Ui, rect: Rect, label: &str) -> Response {
    let response = ui.interact(rect, ui.scope_id().with("close"), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let fill = if response.hovered() { 90 } else { 50 };
    let painter = ui.painter();
    painter.circle_filled(rect.center(), CLOSE_SIZE / 2.0, Color32::from_white_alpha(fill));
    let d = CLOSE_SIZE * 0.2;
    let stroke = Stroke::new(2.5, TEXT);
    let c = rect.center();
    painter.line_segment([c + vec2(-d, -d), c + vec2(d, d)], stroke);
    painter.line_segment([c + vec2(-d, d), c + vec2(d, -d)], stroke);
    response.on_hover_text(label)
}

/// Name, position ("12 / 5,000"), date taken and the marks (stars, colour dot) when set; on the right the hint when
/// the original cannot be shown and the library's message (e.g. why the play button could not open a video: the left
/// column is behind the backdrop). In edit mode the "Edit" button sits at the right end; returns whether it was clicked.
fn footer_line(
    ui: &mut Ui,
    cat: &Catalog,
    rect: Rect,
    lib: &Library,
    index: usize,
    hint: Option<&str>,
    edit: Option<Availability>,
) -> bool {
    let mut clicked = false;
    let hit = &lib.results.hits[index];
    let sep = cat.tr("num.thousands_sep");
    let position = cat.trf(
        "lightbox.position",
        &[
            ("pos", &group_thousands(index as u64 + 1, sep)),
            ("total", &group_thousands(lib.results.total, sep)),
        ],
    );
    let label = |ui: &mut Ui, text: RichText| {
        ui.add(egui::Label::new(text).selectable(false).truncate());
    };
    let inner = rect.shrink2(vec2(CLOSE_MARGIN, 0.0));
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            label(ui, RichText::new(&hit.name).color(TEXT).strong());
            ui.add_space(16.0);
            label(ui, RichText::new(position).color(WEAK));
            if let Some(date) = hit.taken_at.as_deref() {
                ui.add_space(16.0);
                label(ui, RichText::new(short_date(date)).color(WEAK));
            }
            if hit.mark != Mark::default() {
                ui.add_space(16.0);
                let (rect, _) =
                    ui.allocate_exact_size(vec2(marks::mark_width(hit.mark, MARK_H), MARK_H), Sense::hover());
                marks::paint_mark(ui.painter(), rect.left_center(), hit.mark, MARK_H);
            }
        },
    );
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            if let Some(edit) = edit {
                clicked = super::details::edit_button(ui, cat, edit);
                ui.add_space(16.0);
            }
            if let Some(key) = hint {
                label(ui, RichText::new(cat.tr(key)).color(WEAK));
                ui.add_space(16.0);
            }
            if let Some(status) = &lib.status {
                let color = if status.error { ERROR } else { TEXT };
                label(ui, RichText::new(&status.text).color(color));
            }
        },
    );
    clicked
}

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
pub(crate) fn fit_scale(image: Vec2, area: Vec2) -> f32 {
    (area.x / image.x).min(area.y / image.y).min(1.0)
}

/// Largest zoom factor: 8 screen points per image pixel, at least 1.0.
pub(crate) fn max_zoom(image: Vec2, area: Vec2) -> f32 {
    (MAX_POINTS_PER_PIXEL / fit_scale(image, area)).max(1.0)
}

/// Zooms by `factor` around `cursor` (relative to the area centre) so the image point under it stays put.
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
pub(crate) fn clamp_pan(state: &mut ViewState, shown: Vec2, area: Vec2) {
    let limit = ((shown - area) / 2.0).max(Vec2::ZERO);
    state.pan = state.pan.clamp(-limit, limit);
}

/// The click strips: the parts of `area` left and right of `shown` (the picture or the placeholder symbol on
/// screen), so a click on the picture never pages. A fitted picture leaves at least [`STRIP_MIN`] on both sides; a
/// zoomed one may cover a strip partly or completely (it is then empty).
pub(crate) fn strip_rects(area: Rect, shown: Rect) -> [Rect; 2] {
    let left = shown.min.x.clamp(area.min.x, area.max.x);
    let right = shown.max.x.clamp(left, area.max.x);
    [
        Rect::from_min_max(area.min, pos2(left, area.max.y)),
        Rect::from_min_max(pos2(right, area.min.y), area.max),
    ]
}

/// The index `delta` steps from `current`, or `None` outside `0..loaded`.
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

    /// The image area of a 1440 x 900 window.
    fn area() -> Rect {
        Rect::from_min_max(Pos2::ZERO, pos2(1440.0, 856.0))
    }

    fn pages(strips: [Rect; 2], p: Pos2) -> bool {
        strips.iter().any(|s| s.width() > 0.0 && s.contains(p))
    }

    #[test]
    fn strips_lie_beside_the_fitted_picture() {
        // a portrait photo fitted into a landscape window
        let shown = Rect::from_center_size(area().center(), vec2(550.0, 824.0));
        let s = strip_rects(area(), shown);
        assert!(near(s[0].width(), 445.0) && near(s[1].width(), 445.0));
        assert!(!pages(s, area().center()), "a click on the picture");
        assert!(
            !pages(s, shown.left_center() + vec2(1.0, 0.0)),
            "a click on its left edge"
        );
        assert!(
            pages(s, pos2(100.0, 400.0)) && pages(s, pos2(1340.0, 400.0)),
            "a click beside it"
        );
    }

    #[test]
    fn a_zoomed_picture_covers_the_strips() {
        // zoomed in far: the picture covers the whole area, no click on it pages
        let shown = Rect::from_center_size(area().center(), vec2(4400.0, 6600.0));
        let s = strip_rects(area(), shown);
        assert!(near(s[0].width(), 0.0) && near(s[1].width(), 0.0));
        for x in [0.0, 30.0, 720.0, 1410.0, 1440.0] {
            assert!(!pages(s, pos2(x, 400.0)), "x = {x}");
        }
        // zoomed in and panned to the right: only the free part on the left pages
        let shown = Rect::from_min_size(pos2(300.0, -500.0), vec2(2000.0, 2000.0));
        let s = strip_rects(area(), shown);
        assert!(near(s[0].width(), 300.0) && near(s[1].width(), 0.0));
        assert!(pages(s, pos2(100.0, 400.0)));
        assert!(!pages(s, pos2(310.0, 400.0)) && !pages(s, pos2(1420.0, 400.0)));
    }

    #[test]
    fn step_stops_at_the_ends() {
        assert_eq!(step(0, -1, 3), None);
        assert_eq!(step(2, 1, 3), None);
        assert_eq!(step(1, 1, 3), Some(2));
    }
}
