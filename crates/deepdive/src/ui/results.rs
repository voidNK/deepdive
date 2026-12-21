//! The results in the centre: head with hit count and sort order, error bar, empty hints, the thumbnail grid and
//! the sortable list. Both are virtually scrolled; pages and thumbnails are only asked for what is on screen.

use deepdive_core::i18n::Catalog;
use deepdive_core::model::{FileId, FileKind, Mark};
use deepdive_core::query::{Hit, SortField};
use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use egui_extras::{Column, TableBuilder};

use super::filters::{combo, sort_key};
use super::marks;
use crate::app::{App, View};
use crate::gallery::{Gallery, Thumb};
use crate::library::{Click, Dialog, Library};
use crate::results::{Step, TILE_MAX, TILE_MIN, clamp_tile, group_thousands, move_selection};
use crate::theme;

const CAPTION_GAP: f32 = 4.0;
const SORT_FIELDS: [SortField; 5] = [
    SortField::TakenAt,
    SortField::Name,
    SortField::Size,
    SortField::Make,
    SortField::IndexedAt,
];

pub fn show(app: &mut App, ui: &mut Ui) {
    let cat = app.cat;
    let save_tile = head(app, ui, &cat);
    if save_tile {
        app.save_config();
    }
    error_bar(&mut app.lib, &cat, ui);
    if !empty_hint(&mut app.lib, &cat, ui) {
        let App {
            lib,
            gallery,
            cfg,
            view,
            ..
        } = app;
        match view {
            View::Grid => grid(ui, lib, gallery, clamp_tile(cfg.grid_tile) as f32),
            View::List => list(ui, lib, &cat),
            View::Map | View::Settings => {}
        }
    }
}

/// Hit count, sort order and (in the grid) the tile size. Returns whether the tile size has to be saved.
fn head(app: &mut App, ui: &mut Ui, cat: &Catalog) -> bool {
    let mut save = false;
    ui.horizontal_wrapped(|ui| {
        let text = match app.lib.total() {
            Some(n) => cat.trf(
                "results.count",
                &[("count", &group_thousands(n, cat.tr("num.thousands_sep")))],
            ),
            None => cat.tr("results.searching").to_string(),
        };
        ui.label(text);
        let picked = app.lib.selection_len();
        if picked >= 2 {
            let n = group_thousands(picked as u64, cat.tr("num.thousands_sep"));
            ui.strong(cat.trf("results.selected", &[("count", &n)]));
        }
        ui.add_space(12.0);
        let label = ui.label(cat.tr("form.sort"));
        let form = &mut app.lib.form;
        combo(
            ui,
            ("results_sort", label.id),
            cat,
            &mut form.sort,
            &SORT_FIELDS,
            sort_key,
        );
        ui.checkbox(&mut form.sort_desc, cat.tr("form.sort_desc"));
        if app.view == View::Grid {
            ui.add_space(12.0);
            let mut tile = clamp_tile(app.cfg.grid_tile);
            let r = ui.add(egui::Slider::new(&mut tile, TILE_MIN..=TILE_MAX).text(cat.tr("results.tile_size")));
            if r.changed() {
                app.cfg.grid_tile = tile;
            }
            save = r.drag_stopped() || (r.changed() && !r.dragged());
        }
    });
    save
}

/// The error of the last search with "Retry"; the last hits stay below.
fn error_bar(lib: &mut Library, cat: &Catalog, ui: &mut Ui) {
    let Some(error) = lib.results.error.clone() else {
        return;
    };
    ui.horizontal(|ui| {
        ui.colored_label(
            ui.visuals().error_fg_color,
            cat.trf("results.error", &[("error", &error)]),
        );
        if ui.button(cat.tr("common.retry")).clicked() {
            lib.research();
        }
    });
}

/// A hint instead of the results when there are none. Returns whether it was drawn.
fn empty_hint(lib: &mut Library, cat: &Catalog, ui: &mut Ui) -> bool {
    if lib.total() != Some(0) || lib.results.loading {
        return false;
    }
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        if lib.spaces_known && lib.spaces.is_empty() {
            ui.label(cat.tr("results.empty.no_space"));
            if ui.button(cat.tr("results.empty.add_space")).clicked() {
                lib.dialog = Some(Dialog::NewSpace(String::new()));
            }
        } else {
            ui.label(cat.tr("results.empty.none"));
            if lib.has_filters() && ui.button(cat.tr("results.empty.reset")).clicked() {
                lib.reset_form();
            }
        }
    });
    true
}

/// Moves the selection with the arrow keys (not while a text field has the keyboard). `cols` is the number of
/// tiles per row, 1 in the list.
fn arrow_keys(ui: &Ui, lib: &mut Library, cols: usize) {
    // The open lightbox pages with the arrows itself; the open editor keeps its file.
    if lib.lightbox.is_some() || lib.editor_open {
        return;
    }
    // Only when no widget (text field, slider, combo box) has the keyboard.
    if ui.memory(|m| m.focused().is_some()) {
        return;
    }
    let steps = [
        (Key::ArrowLeft, Step::Left),
        (Key::ArrowRight, Step::Right),
        (Key::ArrowUp, Step::Up),
        (Key::ArrowDown, Step::Down),
    ];
    let pressed = ui.input_mut(|i| {
        steps
            .iter()
            .find(|(key, _)| i.consume_key(Modifiers::NONE, *key))
            .map(|(_, step)| *step)
    });
    let Some(step) = pressed else { return };
    if cols == 1 && matches!(step, Step::Left | Step::Right) {
        return;
    }
    let hits = &lib.results.hits;
    let current = lib.selected.and_then(|id| lib.results.index_of(id));
    if let Some(next) = move_selection(current, step, cols, hits.len()) {
        lib.select_one(hits[next].id);
        lib.scroll_to = Some(next);
    }
}

/// Ctrl+A selects every hit of the search, Esc goes back to the current file alone; not while a text field has the
/// keyboard, the lightbox or an edit window is open (they take Esc themselves) or a dialog asks something.
fn selection_keys(ui: &Ui, lib: &mut Library) {
    if lib.lightbox.is_some() || lib.editor_open || lib.dialog.is_some() || ui.ctx().text_edit_focused() {
        return;
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
        lib.select_all();
    }
    if lib.selection_len() >= 2 && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        lib.clear_selection();
    }
}

/// How a click picks hits: Ctrl (Cmd on macOS) adds or removes one, Shift selects a range, else only the clicked.
fn click_kind(modifiers: Modifiers) -> Click {
    if modifiers.shift {
        Click::Range { add: modifiers.command }
    } else if modifiers.command {
        Click::Toggle
    } else {
        Click::Plain
    }
}

/// A date as the results show it: `2024-05-17 14:03`.
pub(super) fn short_date(taken_at: &str) -> String {
    taken_at.replace('T', " ").chars().take(16).collect()
}

fn select(lib: &mut Library, id: FileId, response: &Response, modifiers: Modifiers) {
    if response.double_clicked() {
        lib.click(id, Click::Plain);
        lib.open_lightbox(id);
    } else if response.clicked() {
        lib.click(id, click_kind(modifiers));
    }
}

// ---- grid ---------------------------------------------------------------------------------------------------

fn grid(ui: &mut Ui, lib: &mut Library, gallery: &mut Gallery, tile: f32) {
    let spacing = ui.spacing().item_spacing;
    let caption_h = ui.text_style_height(&egui::TextStyle::Small) + CAPTION_GAP;
    let row_h = tile + caption_h;
    let width = ui.available_width() - ui.spacing().scroll.allocated_width();
    let cols = (((width + spacing.x) / (tile + spacing.x)).floor() as usize).max(1);
    let len = lib.results.hits.len();
    let rows = len.div_ceil(cols);
    arrow_keys(ui, lib, cols);
    selection_keys(ui, lib);
    let modifiers = ui.input(|i| i.modifiers);

    let mut area = egui::ScrollArea::vertical().id_salt("grid").auto_shrink([false, false]);
    let mut reveal = None;
    if let Some(idx) = lib.scroll_to.take() {
        let row = idx / cols;
        if lib.visible_rows.contains(&row) {
            reveal = Some(idx);
        } else {
            area = area.vertical_scroll_offset(row as f32 * (row_h + spacing.y));
        }
    }
    let highlight = theme::palette(ui.visuals().dark_mode).highlight;
    let out = area.show_rows(ui, row_h, rows, |ui, range| {
        for row in range.clone() {
            ui.horizontal(|ui| {
                for idx in row * cols..((row + 1) * cols).min(len) {
                    let hit = &lib.results.hits[idx];
                    let id = hit.id;
                    let thumb = gallery.thumb(hit);
                    let selected = lib.is_selected(hit.id);
                    let response = tile_widget(ui, hit, &thumb, tile, caption_h, selected, highlight);
                    if reveal == Some(idx) {
                        ui.scroll_to_rect(response.rect, None);
                    }
                    select(lib, id, &response, modifiers);
                }
            });
        }
        range
    });
    lib.visible_rows = out.inner.clone();
    let last = (out.inner.end * cols).min(len).saturating_sub(1);
    lib.request_more(last);
}

fn tile_widget(
    ui: &mut Ui,
    hit: &Hit,
    thumb: &Thumb,
    size: f32,
    caption_h: f32,
    selected: bool,
    highlight: Color32,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size + caption_h), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &hit.name));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let image_rect = Rect::from_min_size(rect.min, vec2(size, size));
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(image_rect, 4.0, visuals.extreme_bg_color);
    match thumb {
        Thumb::Ready(texture) => {
            let tex = texture.size_vec2();
            let scale = (size / tex.x).min(size / tex.y);
            let fitted = Rect::from_center_size(image_rect.center(), tex * scale);
            let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            painter.image(texture.id(), fitted, uv, Color32::WHITE);
        }
        Thumb::Loading => {}
        Thumb::Missing => placeholder(&painter, image_rect, hit.kind, visuals.weak_text_color()),
    }
    if hit.kind == FileKind::Video {
        video_badge(&painter, image_rect);
    }
    tile_marks(&painter, image_rect, hit.mark);
    if selected {
        painter.rect_stroke(
            image_rect.expand(1.0),
            4.0,
            Stroke::new(3.0, highlight),
            StrokeKind::Outside,
        );
    } else if response.hovered() {
        painter.rect_stroke(image_rect, 4.0, visuals.widgets.hovered.bg_stroke, StrokeKind::Inside);
    }
    let mut job = egui::text::LayoutJob::simple_singleline(
        hit.name.clone(),
        egui::TextStyle::Small.resolve(ui.style()),
        visuals.text_color(),
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(size);
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    painter.galley(
        rect.min + vec2(0.0, size + CAPTION_GAP / 2.0),
        galley,
        visuals.text_color(),
    );
    response
}

/// The marks on a tile: the colour dot in the top right corner, the stars in a dark pill in the bottom right one.
fn tile_marks(painter: &egui::Painter, image_rect: Rect, mark: Mark) {
    if let Some(color) = mark.color {
        let c = image_rect.right_top() + vec2(-13.0, 13.0);
        painter.circle_filled(c, 9.0, Color32::from_black_alpha(150));
        marks::paint_color_dot(painter, c, 6.5, color);
    }
    if let Some(n) = mark.stars {
        // smaller stars on a small tile, so the pill stays clear of the play symbol at the bottom left
        let room = image_rect.width() - 30.0 - 10.0;
        let h = (room / marks::stars_width(n, 1.0)).clamp(6.0, 12.0);
        let pill = Rect::from_min_size(
            image_rect.right_bottom() - vec2(marks::stars_width(n, h) + 14.0, h + 12.0),
            vec2(marks::stars_width(n, h) + 10.0, h + 6.0),
        );
        painter.rect_filled(pill, pill.height() / 2.0, Color32::from_black_alpha(150));
        marks::paint_mark(
            painter,
            pill.left_center() + vec2(5.0, 0.0),
            Mark { color: None, ..mark },
            h,
        );
    }
}

/// The small play symbol in the corner of a video tile.
fn video_badge(painter: &egui::Painter, image_rect: Rect) {
    let c = image_rect.left_bottom() + vec2(14.0, -14.0);
    painter.circle_filled(c, 10.0, Color32::from_black_alpha(170));
    painter.add(egui::Shape::convex_polygon(
        vec![c + vec2(-3.0, -5.0), c + vec2(-3.0, 5.0), c + vec2(5.0, 0.0)],
        Color32::WHITE,
        Stroke::NONE,
    ));
}

/// The symbol of a file without thumbnail: a landscape for photos, a film frame with a triangle for videos.
pub(super) fn placeholder(painter: &egui::Painter, rect: Rect, kind: FileKind, color: Color32) {
    let c = rect.center();
    let u = rect.width().min(rect.height()) * 0.18;
    let stroke = Stroke::new(2.0, color);
    let frame = Rect::from_center_size(c, vec2(u * 2.6, u * 2.0));
    painter.rect_stroke(frame, 3.0, stroke, StrokeKind::Middle);
    match kind {
        FileKind::Image => {
            painter.circle_filled(frame.left_top() + vec2(u * 0.7, u * 0.6), u * 0.22, color);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    frame.left_bottom() + vec2(u * 0.2, -u * 0.2),
                    frame.left_bottom() + vec2(u * 0.9, -u * 1.0),
                    frame.left_bottom() + vec2(u * 1.5, -u * 0.2),
                ],
                color,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    frame.left_bottom() + vec2(u * 1.1, -u * 0.2),
                    frame.left_bottom() + vec2(u * 1.7, -u * 0.8),
                    frame.left_bottom() + vec2(u * 2.4, -u * 0.2),
                ],
                color,
                Stroke::NONE,
            ));
        }
        FileKind::Video => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + vec2(-u * 0.35, -u * 0.55),
                    c + vec2(-u * 0.35, u * 0.55),
                    c + vec2(u * 0.6, 0.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
    }
}

// ---- list ---------------------------------------------------------------------------------------------------

fn list(ui: &mut Ui, lib: &mut Library, cat: &Catalog) {
    arrow_keys(ui, lib, 1);
    selection_keys(ui, lib);
    let modifiers = ui.input(|i| i.modifiers);
    let row_h = ui.text_style_height(&egui::TextStyle::Body) + 8.0;
    let len = lib.results.hits.len();
    let mut table = TableBuilder::new(ui)
        .id_salt("list")
        .striped(true)
        .sense(Sense::click())
        .resizable(true)
        .auto_shrink([false, false])
        .column(Column::initial(90.0).at_least(40.0).clip(true))
        .column(Column::initial(240.0).at_least(80.0).clip(true))
        .column(Column::initial(150.0).at_least(80.0).clip(true))
        .column(Column::initial(160.0).at_least(80.0).clip(true))
        .column(Column::initial(320.0).at_least(80.0).clip(true))
        .column(Column::remainder().at_least(60.0).clip(true));
    if let Some(idx) = lib.scroll_to.take() {
        table = table.scroll_to_row(idx, None);
    }
    let mut sort_click = None;
    let (sort, desc) = (lib.form.sort, lib.form.sort_desc);
    let (mut first_seen, mut end_seen) = (usize::MAX, 0);
    let mut last_seen = 0;
    let mut chosen: Vec<(Hit, bool)> = Vec::new();
    table
        .header(row_h, |mut header| {
            for (title, field) in [
                ("results.col.mark", None),
                ("sort.name", Some(SortField::Name)),
                ("sort.taken_at", Some(SortField::TakenAt)),
                ("sort.make", Some(SortField::Make)),
                ("results.col.path", None),
                ("results.col.type", None),
            ] {
                header.col(|ui| match field {
                    Some(f) => {
                        if sort_header(ui, cat.tr(title), (f == sort).then_some(desc)).clicked() {
                            sort_click = Some(f);
                        }
                    }
                    None => {
                        ui.strong(cat.tr(title));
                    }
                });
            }
        })
        .body(|body| {
            body.rows(row_h, len, |mut row| {
                let idx = row.index();
                last_seen = last_seen.max(idx);
                first_seen = first_seen.min(idx);
                end_seen = end_seen.max(idx + 1);
                let hit = &lib.results.hits[idx];
                row.set_selected(lib.is_selected(hit.id));
                let date = hit.taken_at.as_deref().map(short_date);
                let camera = super::details::camera(hit.make.clone(), hit.model.clone()).unwrap_or_default();
                let kind = match hit.kind {
                    FileKind::Image => "filter.photos",
                    FileKind::Video => "filter.videos",
                };
                let mark = hit.mark;
                row.col(|ui| {
                    if mark != Mark::default() {
                        let h = 12.0;
                        let cell = ui.max_rect();
                        marks::paint_mark(ui.painter(), pos2(cell.min.x, cell.center().y), mark, h);
                    }
                });
                for text in [
                    hit.name.as_str(),
                    date.as_deref().unwrap_or(""),
                    camera.as_str(),
                    hit.rel_path.as_str(),
                    cat.tr(kind),
                ] {
                    row.col(|ui| {
                        ui.add(egui::Label::new(text).truncate().selectable(false));
                    });
                }
                let response = row.response();
                if response.clicked() || response.double_clicked() {
                    chosen.push((hit.clone(), response.double_clicked()));
                }
            });
        });
    for (hit, double) in chosen {
        if double {
            lib.click(hit.id, Click::Plain);
            lib.open_lightbox(hit.id);
        } else {
            lib.click(hit.id, click_kind(modifiers));
        }
    }
    if let Some(f) = sort_click {
        lib.sort_by(f);
    }
    lib.visible_rows = if end_seen > 0 { first_seen..end_seen } else { 0..0 };
    lib.request_more(last_seen);
}

/// A column title that sorts when clicked; a small triangle shows the active direction.
fn sort_header(ui: &mut Ui, title: &str, active_desc: Option<bool>) -> Response {
    ui.horizontal(|ui| {
        let response = ui.add(egui::Button::new(egui::RichText::new(title).strong()).frame(false));
        if let Some(desc) = active_desc {
            let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            let c = rect.center();
            let dy = if desc { 3.0 } else { -3.0 };
            ui.painter().add(egui::Shape::convex_polygon(
                vec![c + vec2(-4.0, -dy), c + vec2(4.0, -dy), c + vec2(0.0, dy)],
                ui.visuals().text_color(),
                Stroke::NONE,
            ));
        }
        response
    })
    .inner
}
