//! The map view: clusters as circles and single files as dots on the tile map (or on a plain ground while the tiles
//! are off). A click on a cluster zooms in, a click on a dot selects the file, shift + drag draws an area that
//! becomes the GPS filter of the search.

use std::time::Instant;

use deepdive_core::i18n::Catalog;
use deepdive_core::model::FileId;
use deepdive_core::query::{GpsFilter, Hit, MapCluster, MapRequest};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Painter, PointerButton, Pos2, Rect, Response, Role, Sense, Stroke,
    StrokeKind, Ui, WidgetInfo, vec2,
};
use walkers::sources::Attribution;
use walkers::{Map, Projector, Tiles, lat_lon};

use super::SettingsPage;
use crate::app::{App, View};
use crate::form::GpsMode;
use crate::library::Library;
use crate::map::{self, Fit, MAX_ZOOM, MapState, WORLD_ZOOM, bbox_from_corners};
use crate::results::group_thousands;
use crate::theme::{self, Palette};

/// Diameter of a cluster of two files and of the biggest ones.
const MIN_DIAMETER: f32 = 22.0;
const MAX_DIAMETER: f32 = 64.0;
/// Radius of the dot of a single file.
const DOT_RADIUS: f32 = 5.0;
/// Smaller rectangles drawn with shift + drag are taken for a click and ignored.
const MIN_DRAG: f32 = 4.0;
/// How many zoom levels a click on a cluster goes in.
const CLICK_ZOOM: f64 = 2.0;
/// Space between the lines of the plain ground, at least.
const GRATICULE_PX: f64 = 80.0;

/// What the user did on the map this frame.
#[derive(Default)]
struct Outcome {
    select: Option<FileId>,
    /// Position of the cluster to zoom in on.
    zoom_to: Option<(f64, f64)>,
    area: Option<GpsFilter>,
    open_url: Option<&'static str>,
    /// The section that is shown now.
    view: Option<MapRequest>,
}

/// What `draw` needs from the app.
struct Scene<'a> {
    cat: &'a Catalog,
    pal: &'static Palette,
    clusters: &'a [MapCluster],
    hits: &'a [Hit],
    selected: Option<FileId>,
    tiles_on: bool,
    attribution: Option<Attribution>,
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let cat = app.cat;
    head(app, ui, &cat);
    if !app.cfg.map_enabled {
        ui.horizontal(|ui| {
            ui.label(cat.tr("map.tiles_off"));
            if ui.button(cat.tr("view.settings")).clicked() {
                app.view = View::Settings;
                app.settings_page = SettingsPage::Map;
            }
        });
    }
    if let Some(error) = &app.lib.map.error {
        ui.colored_label(ui.visuals().error_fg_color, cat.trf("map.error", &[("error", error)]));
    }
    let outcome = canvas(app, ui, &cat);
    apply(app, ui, outcome);
}

/// Hit count, the hint for the area filter and the button that takes the area off again.
fn head(app: &mut App, ui: &mut Ui, cat: &Catalog) {
    ui.horizontal_wrapped(|ui| {
        let text = match app.lib.total() {
            Some(n) => cat.trf(
                "results.count",
                &[("count", &group_thousands(n, cat.tr("num.thousands_sep")))],
            ),
            None => cat.tr("results.searching").to_string(),
        };
        ui.label(text);
        ui.add_space(12.0);
        ui.weak(cat.tr("map.hint"));
        if app.lib.form.gps_mode == GpsMode::BBox && ui.button(cat.tr("map.clear_area")).clicked() {
            app.lib.clear_gps_area();
        }
    });
}

/// The map itself, filling what is left of the centre.
fn canvas(app: &mut App, ui: &mut Ui, cat: &Catalog) -> Outcome {
    let dark = ui.visuals().dark_mode;
    let pal = theme::palette(dark);
    let size = ui.available_size();
    fit_section(&mut app.lib.map, size);
    let Library {
        map, results, selected, ..
    } = &mut app.lib;
    let MapState {
        memory,
        tiles,
        clusters,
        selecting,
        ..
    } = map;
    let tiles_on = tiles.is_some();
    let attribution = tiles.as_ref().map(|t| t.attribution());
    if let Some(t) = tiles.as_mut() {
        // walkers cannot tint tiles; the source darkens them itself
        t.set_dark(dark);
    }
    // never lay out (and fetch) tiles beyond the highest zoom level, not even for one frame
    if memory.zoom() > MAX_ZOOM {
        let _ = memory.set_zoom(MAX_ZOOM);
    }
    let tiles: Option<&mut dyn Tiles> = tiles.as_mut().map(|t| t as &mut dyn Tiles);
    // while shift is held (or a rectangle is being drawn) a drag does not move the map
    let busy = ui.input(|i| i.modifiers.shift) || selecting.is_some();
    let buttons = if busy {
        egui::DragPanButtons::empty()
    } else {
        egui::DragPanButtons::PRIMARY
    };
    let scene = Scene {
        cat,
        pal,
        clusters,
        hits: &results.hits,
        selected: *selected,
        tiles_on,
        attribution,
    };
    let outcome = Map::new(tiles, memory, lat_lon(0.0, 0.0))
        .zoom_with_ctrl(false)
        .drag_pan_buttons(buttons)
        .show(ui, |ui, response, projector, _| {
            draw(ui, response, projector, &scene, selecting)
        })
        .inner;
    if memory.zoom() > MAX_ZOOM {
        let _ = memory.set_zoom(MAX_ZOOM);
    }
    outcome
}

/// Sets the section around the files once the first answer is in.
fn fit_section(map: &mut MapState, size: egui::Vec2) {
    let Fit::Apply(bounds) = map.fit else { return };
    match bounds {
        Some(bounds) => {
            let (center, zoom) = map::fit_view(bounds, (size.x, size.y));
            map.memory.center_at(center);
            let _ = map.memory.set_zoom(zoom);
        }
        None => {
            map.memory.center_at(lat_lon(30.0, 10.0));
            let _ = map.memory.set_zoom(WORLD_ZOOM);
        }
    }
    map.fit = Fit::Done;
}

/// Everything above the tiles: the ground (without tiles), the markers, the rectangle and the attribution.
fn draw(
    ui: &mut Ui,
    response: &Response,
    projector: &Projector,
    scene: &Scene,
    selecting: &mut Option<(Pos2, Pos2)>,
) -> Outcome {
    let rect = response.rect;
    let painter = ui.painter_at(rect);
    let pal = scene.pal;
    response.widget_info(|| WidgetInfo::labeled(Role::Group, true, scene.cat.tr("map.area")));
    if !scene.tiles_on {
        ground(&painter, projector, rect, pal);
    }
    let mut outcome = Outcome {
        view: Some(section(projector, rect)),
        ..Outcome::default()
    };
    markers(ui, &painter, projector, scene, &mut outcome);
    area_selection(ui, response, &painter, projector, scene.pal, selecting, &mut outcome);
    if let Some(a) = &scene.attribution {
        let galley = painter.layout_no_wrap(a.text.to_string(), FontId::proportional(11.0), pal.text);
        let size = galley.size() + vec2(10.0, 4.0);
        let r = Rect::from_min_size(rect.right_bottom() - size, size);
        painter.rect_filled(r, 3.0, pal.surface.gamma_multiply(0.85));
        painter.galley(r.min + vec2(5.0, 2.0), galley, pal.text);
        let link = ui.interact(r, ui.scope_id().with("attribution"), Sense::click());
        link.widget_info(|| WidgetInfo::labeled(Role::Link, true, a.text));
        if link.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if link.clicked() {
            outcome.open_url = Some(a.url);
        }
    }
    outcome
}

/// The section of the map that is on screen, with the cell size of the zoom level.
fn section(projector: &Projector, rect: Rect) -> MapRequest {
    let a = projector.unproject(rect.left_top().to_vec2());
    let b = projector.unproject(rect.right_bottom().to_vec2());
    MapRequest {
        min_lat: a.y().min(b.y()).clamp(-90.0, 90.0),
        min_lon: a.x().min(b.x()).clamp(-180.0, 180.0),
        max_lat: a.y().max(b.y()).clamp(-90.0, 90.0),
        max_lon: a.x().max(b.x()).clamp(-180.0, 180.0),
        cell_deg: map::cell_deg_for_zoom(projector.zoom()),
    }
}

/// Neutral ground with a coarse grid of latitude and longitude lines (the map without tiles).
fn ground(painter: &Painter, projector: &Projector, rect: Rect, pal: &Palette) {
    painter.rect_filled(rect, 0.0, pal.page);
    let corner = |lat: f64, lon: f64| projector.project(lat_lon(lat, lon)).to_pos2();
    let world = Rect::from_two_pos(corner(85.0511, -180.0), corner(-85.0511, 180.0)).intersect(rect);
    if world.is_negative() {
        return;
    }
    painter.rect_filled(world, 0.0, pal.surface);
    let stroke = Stroke::new(1.0, pal.border);
    let degrees_per_px = 360.0 / (256.0 * 2f64.powf(projector.zoom()));
    let step = [
        90.0, 45.0, 30.0, 15.0, 10.0, 5.0, 2.0, 1.0, 0.5, 0.2, 0.1, 0.05, 0.02, 0.01,
    ]
    .into_iter()
    .rev()
    .find(|s| s / degrees_per_px >= GRATICULE_PX)
    .unwrap_or(90.0);
    let (a, b) = (
        projector.unproject(rect.left_top().to_vec2()),
        projector.unproject(rect.right_bottom().to_vec2()),
    );
    let lons = (a.x().max(-180.0), b.x().min(180.0));
    let lats = (b.y().max(-85.0), a.y().min(85.0));
    let mut lon = (lons.0 / step).ceil() * step;
    for _ in 0..200 {
        if lon > lons.1 {
            break;
        }
        let x = projector.project(lat_lon(0.0, lon)).x;
        painter.line_segment([Pos2::new(x, world.top()), Pos2::new(x, world.bottom())], stroke);
        lon += step;
    }
    let mut lat = (lats.0 / step).ceil() * step;
    for _ in 0..200 {
        if lat > lats.1 {
            break;
        }
        let y = projector.project(lat_lon(lat, 0.0)).y;
        painter.line_segment([Pos2::new(world.left(), y), Pos2::new(world.right(), y)], stroke);
        lat += step;
    }
}

/// Diameter of the circle of a cluster: grows with the logarithm of the number of files.
fn diameter(count: u64) -> f32 {
    (MIN_DIAMETER - 5.0 + 7.0 * (count.max(1) as f32).ln()).clamp(MIN_DIAMETER, MAX_DIAMETER)
}

/// Size of the number inside a cluster (long numbers get smaller, so they stay inside the circle).
fn count_font(count: u64) -> f32 {
    match count {
        0..1000 => 12.0,
        1000..100_000 => 10.0,
        _ => 8.0,
    }
}

/// The text of a marker: for screen readers and as tooltip.
fn marker_label(scene: &Scene, cluster: &MapCluster) -> String {
    match cluster.file_id {
        Some(id) if cluster.count == 1 => match scene.hits.iter().find(|h| h.id == id) {
            Some(hit) => scene.cat.trf("map.point", &[("name", &hit.name)]),
            None => scene.cat.tr("map.point_unknown").to_string(),
        },
        _ => scene.cat.trf("map.cluster", &[("count", &cluster.count.to_string())]),
    }
}

/// Clusters as circles with their number, single files as dots; the selected file in the highlight colour.
fn markers(ui: &mut Ui, painter: &Painter, projector: &Projector, scene: &Scene, outcome: &mut Outcome) {
    let visible = painter.clip_rect().expand(MAX_DIAMETER);
    let pal = scene.pal;
    // the store answers the biggest cells first: they are drawn (and hit) first, so the small ones stay on top
    for (i, cluster) in scene.clusters.iter().enumerate() {
        let at = projector.project(lat_lon(cluster.lat, cluster.lon)).to_pos2();
        if !visible.contains(at) {
            continue;
        }
        let single = cluster.file_id.filter(|_| cluster.count == 1);
        let size = match single {
            Some(_) => 2.0 * DOT_RADIUS,
            None => diameter(cluster.count),
        };
        let hit_area = Rect::from_center_size(at, vec2(size.max(16.0), size.max(16.0)));
        let response = ui.interact(hit_area, ui.scope_id().with(("marker", i)), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, true, marker_label(scene, cluster)));
        if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        match single {
            Some(id) => {
                let selected = scene.selected == Some(id);
                let (radius, fill) = if selected {
                    (DOT_RADIUS + 3.0, pal.highlight)
                } else {
                    (DOT_RADIUS, pal.accent)
                };
                painter.circle(at, radius, fill, Stroke::new(1.5, Color32::WHITE));
                if response.clicked() {
                    outcome.select = Some(id);
                }
            }
            None => {
                painter.circle(
                    at,
                    size / 2.0,
                    pal.accent.gamma_multiply(0.85),
                    Stroke::new(1.5, Color32::WHITE),
                );
                painter.text(
                    at,
                    Align2::CENTER_CENTER,
                    cluster.count.to_string(),
                    FontId::proportional(count_font(cluster.count)),
                    Color32::WHITE,
                );
                if response.clicked() {
                    outcome.zoom_to = Some((cluster.lat, cluster.lon));
                }
            }
        }
        if response.hovered() {
            response.on_hover_text(marker_label(scene, cluster));
        }
    }
}

/// Shift + drag draws a rectangle; on release it becomes the area filter.
fn area_selection(
    ui: &mut Ui,
    response: &Response,
    painter: &Painter,
    projector: &Projector,
    pal: &Palette,
    selecting: &mut Option<(Pos2, Pos2)>,
    outcome: &mut Outcome,
) {
    if response.drag_started_by(PointerButton::Primary)
        && ui.input(|i| i.modifiers.shift)
        && let Some(origin) = ui.input(|i| i.pointer.press_origin())
    {
        *selecting = Some((origin, origin));
    }
    let Some((start, before)) = *selecting else { return };
    let current = ui.input(|i| i.pointer.latest_pos()).unwrap_or(before);
    if response.drag_stopped() {
        *selecting = None;
        if (current - start).abs().max_elem() >= MIN_DRAG {
            // raw positions: a drag beyond the date line keeps its true extent
            let (a, b) = (
                projector.unproject(start.to_vec2()),
                projector.unproject(current.to_vec2()),
            );
            outcome.area = Some(bbox_from_corners((a.y(), a.x()), (b.y(), b.x())));
        }
    } else if response.dragged() {
        *selecting = Some((start, current));
        let r = Rect::from_two_pos(start, current);
        painter.rect(
            r,
            0.0,
            pal.highlight.gamma_multiply(0.2),
            Stroke::new(1.5, pal.highlight),
            StrokeKind::Inside,
        );
    } else {
        *selecting = None;
    }
}

/// Takes over what the user did: zoom, selection, area, link, and asks for the clusters of the section.
fn apply(app: &mut App, ui: &mut Ui, outcome: Outcome) {
    if let Some((lat, lon)) = outcome.zoom_to {
        let memory = &mut app.lib.map.memory;
        memory.center_at(lat_lon(lat, lon));
        let _ = memory.set_zoom((memory.zoom() + CLICK_ZOOM).min(MAX_ZOOM));
    }
    if let Some(id) = outcome.select {
        app.lib.selected = Some(id);
        // the details are in the right column: show it
        app.right_open = true;
    }
    if let Some(area) = &outcome.area {
        app.lib.set_gps_area(area);
    }
    if let Some(url) = outcome.open_url {
        app.actions.open_url(url);
    }
    if let Some(view) = outcome.view
        && let Some(wait) = app.lib.map_tick(view, Instant::now())
    {
        ui.ctx().request_repaint_after(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diameter_grows_with_the_count_and_is_bounded() {
        let sizes: Vec<f32> = [1, 2, 10, 100, 1000, 100_000].into_iter().map(diameter).collect();
        assert!(sizes.windows(2).all(|w| w[0] <= w[1]), "{sizes:?}");
        assert!(sizes[1] > MIN_DIAMETER - 1.0 && sizes[1] < 30.0, "{sizes:?}");
        assert_eq!(sizes[5], MAX_DIAMETER);
        assert_eq!(sizes[0], MIN_DIAMETER);
    }

    #[test]
    fn long_counts_get_a_smaller_font() {
        assert!(count_font(7) > count_font(9_999));
        assert!(count_font(9_999) > count_font(1_000_000));
    }
}
