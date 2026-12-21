//! The details column: preview, name, actions and the metadata of the selected file. What is shown is worked out by
//! pure functions (tested below); drawing only lays it out and records which action the user chose.

use deepdive_core::i18n::Catalog;
use deepdive_core::model::{RawTag, TagNs};
use deepdive_core::query::Hit;
use deepdive_core::store::FileDetail;
use eframe::egui::{self, Button, Frame, Label, Margin, RichText, Sense, Ui, vec2};

use crate::actions::{can_open, full_path, reveal_key};
use crate::app::App;
use crate::editing::Availability;
use crate::form::{Similar, similar};
use crate::gallery::{Gallery, Thumb};

/// Highest preview, so that a portrait picture does not push everything else out of the column.
const PREVIEW_MAX_HEIGHT: f32 = 320.0;
/// Height of the grey area shown while the preview loads.
const PREVIEW_PLACEHOLDER_HEIGHT: f32 = 160.0;
/// Widest a value column gets before its text wraps.
const VALUE_WIDTH: f32 = 190.0;

/// What the user chose among the actions of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Open,
    Reveal,
    CopyPath,
    Similar(Similar),
    /// Open the IPTC editor (edit mode).
    Edit,
}

// ---- formatting (pure) --------------------------------------------------------------------------------------------

/// `v` with up to `decimals` decimals, trailing zeros removed (`2` not `2.0`), always with a decimal point.
fn trim_num(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s
    }
}

/// Exposure time: from one second on as seconds (`2 s`, `1.3 s`), shorter as a fraction (`1/250 s`).
pub fn fmt_exposure(s: f64) -> String {
    if s > 0.0 && s < 1.0 {
        let n = (1.0 / s).round();
        if n > 1.0 {
            return format!("1/{n} s");
        }
    }
    format!("{} s", trim_num(s, 1))
}

/// `f/2.8`.
pub fn fmt_aperture(f: f64) -> String {
    format!("f/{}", trim_num(f, 1))
}

/// `50 mm`, with the 35 mm equivalent `50 mm (75 mm KB)` when known; `equiv` names the equivalent per language.
pub fn fmt_focal(f: f64, f35: Option<f64>, equiv: &str) -> String {
    match f35 {
        Some(e) => format!("{} mm ({} mm {equiv})", trim_num(f, 1), trim_num(e, 0)),
        None => format!("{} mm", trim_num(f, 1)),
    }
}

/// `m:ss`, from one hour on `h:mm:ss`.
pub fn fmt_duration(s: f64) -> String {
    let total = s.max(0.0).round() as u64;
    let (h, m, sec) = (total / 3600, total / 60 % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

/// B, KB, MB, GB (1024 based) with one decimal and the language's decimal separator.
pub fn fmt_size(bytes: u64, cat: &Catalog) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    format!("{value:.1} {}", UNITS[unit]).replace('.', cat.tr("num.decimal_sep"))
}

/// A number with the language's decimal separator.
fn localized(v: f64, decimals: usize, cat: &Catalog) -> String {
    trim_num(v, decimals).replace('.', cat.tr("num.decimal_sep"))
}

/// The modification time (seconds since 1970) in local time as `2024-05-17 14:03`.
pub fn fmt_mtime(mtime: i64) -> String {
    chrono::DateTime::from_timestamp(mtime, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

// ---- what is shown (pure) -----------------------------------------------------------------------------------------

/// One line: the catalog key of its label and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub label: &'static str,
    pub value: String,
}

/// A titled block of lines; `keywords` are shown as chips below.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub title: &'static str,
    pub rows: Vec<Row>,
    pub keywords: Vec<String>,
}

fn text(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn push(rows: &mut Vec<Row>, label: &'static str, value: Option<String>) {
    if let Some(value) = value {
        rows.push(Row { label, value });
    }
}

fn joined(values: &[String]) -> Option<String> {
    let v: Vec<&str> = values.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    (!v.is_empty()).then(|| v.join(", "))
}

/// Camera as "Make Model" (the make is not repeated when the model already starts with it).
pub fn camera(make: Option<String>, model: Option<String>) -> Option<String> {
    match (make, model) {
        (Some(make), Some(model)) => {
            if model.to_lowercase().starts_with(&make.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (a, b) => a.or(b),
    }
}

/// The groups "Aufnahme", "Ort", "IPTC" and "Video" of a file; only values that exist, groups without any are left out.
pub fn groups(d: &FileDetail, cat: &Catalog) -> Vec<Group> {
    let m = &d.meta;
    let mut capture = Vec::new();
    push(
        &mut capture,
        "sort.taken_at",
        text(&m.taken_at).map(|s| s.replacen('T', " ", 1)),
    );
    push(&mut capture, "filter.camera", camera(text(&m.make), text(&m.model)));
    push(&mut capture, "form.lens", text(&m.lens));
    push(&mut capture, "form.iso", m.iso.map(|v| v.to_string()));
    push(&mut capture, "detail.aperture", m.f_number.map(fmt_aperture));
    push(&mut capture, "detail.exposure", m.exposure_s.map(fmt_exposure));
    push(
        &mut capture,
        "detail.focal",
        m.focal_mm
            .map(|f| fmt_focal(f, m.focal35_mm, cat.tr("detail.focal_equiv"))),
    );
    push(
        &mut capture,
        "detail.flash",
        m.flash.map(|on| {
            cat.tr(if on { "detail.flash_fired" } else { "detail.flash_off" })
                .to_string()
        }),
    );
    if let (Some(w), Some(h)) = (m.width, m.height) {
        let mp = f64::from(w) * f64::from(h) / 1_000_000.0;
        let value = format!("{w} × {h} ({} MP)", localized(mp, 1, cat));
        capture.push(Row {
            label: "detail.dimensions",
            value,
        });
    }

    let mut place = Vec::new();
    if let (Some(lat), Some(lon)) = (m.lat, m.lon) {
        place.push(Row {
            label: "detail.coords",
            value: format!("{lat:.5}, {lon:.5}"),
        });
    }
    push(
        &mut place,
        "detail.altitude",
        m.alt.map(|v| format!("{} m", trim_num(v, 1))),
    );
    push(
        &mut place,
        "detail.direction",
        m.direction.map(|v| format!("{}°", trim_num(v, 0))),
    );
    push(&mut place, "form.sublocation", text(&m.sublocation));
    push(&mut place, "form.city", text(&m.city));
    push(&mut place, "form.region", text(&m.region));
    let country = match (text(&m.country), text(&m.country_code)) {
        (Some(name), Some(code)) => Some(format!("{name} ({code})")),
        (a, b) => a.or(b),
    };
    push(&mut place, "form.country", country);

    let mut iptc = Vec::new();
    push(&mut iptc, "detail.title", text(&m.title));
    push(&mut iptc, "detail.headline", text(&m.headline));
    push(&mut iptc, "detail.description", text(&m.description));
    push(&mut iptc, "form.creator", text(&m.creator));
    push(&mut iptc, "detail.creator_title", text(&m.creator_title));
    push(&mut iptc, "detail.copyright", text(&m.copyright));
    push(&mut iptc, "detail.credit", text(&m.credit));
    push(&mut iptc, "detail.source", text(&m.source));
    push(&mut iptc, "form.category", text(&m.category));
    push(&mut iptc, "detail.instructions", text(&m.instructions));
    push(&mut iptc, "form.description_writer", text(&m.description_writer));
    push(&mut iptc, "form.usage_terms", text(&m.usage_terms));
    push(&mut iptc, "form.copyright_owner", text(&m.copyright_owner));
    push(&mut iptc, "form.creator_contact", text(&m.creator_contact));
    push(&mut iptc, "form.genre", text(&m.genre));
    push(&mut iptc, "form.scene_codes", text(&m.scene_codes));
    push(&mut iptc, "form.subject_codes", text(&m.subject_codes));
    push(&mut iptc, "form.organisations", text(&m.organisations));
    push(&mut iptc, "form.location_shown", text(&m.location_shown));
    push(&mut iptc, "form.location_created", text(&m.location_created));
    push(&mut iptc, "form.digital_source_type", text(&m.digital_source_type));
    push(&mut iptc, "form.model_release", text(&m.model_release));
    push(&mut iptc, "form.property_release", text(&m.property_release));
    push(&mut iptc, "form.job_id", text(&m.job_id));
    push(&mut iptc, "detail.urgency", m.urgency.map(|v| v.to_string()));
    push(&mut iptc, "detail.iptc_created", text(&m.iptc_created));
    push(&mut iptc, "form.rating", m.rating.map(|v| v.to_string()));
    push(&mut iptc, "form.event", text(&m.event));
    push(&mut iptc, "detail.persons", joined(&d.persons));
    push(&mut iptc, "detail.categories", joined(&d.categories));
    let keywords: Vec<String> = d
        .keywords
        .iter()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .collect();

    let mut video = Vec::new();
    push(&mut video, "detail.duration", m.duration_s.map(fmt_duration));
    push(&mut video, "detail.codec", text(&m.video_codec));
    push(
        &mut video,
        "detail.fps",
        m.fps.map(|v| format!("{} fps", localized(v, 2, cat))),
    );

    [
        ("detail.group.capture", capture, Vec::new()),
        ("detail.group.place", place, Vec::new()),
        ("detail.group.iptc", iptc, keywords),
        ("detail.group.video", video, Vec::new()),
    ]
    .into_iter()
    .filter(|(_, rows, keywords)| !rows.is_empty() || !keywords.is_empty())
    .map(|(title, rows, keywords)| Group { title, rows, keywords })
    .collect()
}

/// How far above the raw fields the details scroll to when they are unfolded for a screenshot.
const RAW_LEAD_IN: f32 = 330.0;

/// Catalog key of a tag namespace's name.
fn ns_key(ns: TagNs) -> &'static str {
    match ns {
        TagNs::Exif => "tag.ns.exif",
        TagNs::Iptc => "tag.ns.iptc",
        TagNs::Xmp => "tag.ns.xmp",
        TagNs::Ffprobe => "tag.ns.ffprobe",
        TagNs::File => "tag.ns.file",
    }
}

/// The indices of the raw tags grouped by namespace (EXIF, IPTC, XMP, ffprobe, file), sorted by key; `filter` keeps
/// the tags whose key or value contains it (case-insensitive). Empty groups are left out.
pub fn raw_groups(tags: &[RawTag], filter: &str) -> Vec<(TagNs, Vec<usize>)> {
    let needle = filter.trim().to_lowercase();
    [TagNs::Exif, TagNs::Iptc, TagNs::Xmp, TagNs::Ffprobe, TagNs::File]
        .into_iter()
        .filter_map(|ns| {
            let mut list: Vec<usize> = (0..tags.len())
                .filter(|&i| tags[i].ns == ns)
                .filter(|&i| {
                    needle.is_empty()
                        || tags[i].key.to_lowercase().contains(&needle)
                        || tags[i].val_text.to_lowercase().contains(&needle)
                })
                .collect();
            list.sort_by(|&a, &b| {
                tags[a]
                    .key
                    .cmp(&tags[b].key)
                    .then_with(|| tags[a].val_text.cmp(&tags[b].val_text))
            });
            (!list.is_empty()).then_some((ns, list))
        })
        .collect()
}

/// One line of the raw field list: a namespace title or a tag (index into the file's tags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawRow {
    Title(TagNs),
    Tag(usize),
}

/// The sorted, filtered raw field list of the selected file, kept until the file or the filter changes (a file can
/// have thousands of tags; sorting them every frame would stall the UI).
#[derive(Default)]
pub struct RawCache {
    file: Option<deepdive_core::model::FileId>,
    filter: String,
    rows: Vec<RawRow>,
    computed: usize,
    /// Identity of the tag slice the rows index into (address and length): a reloaded detail is a new slice.
    tags_stamp: (usize, usize),
}

impl RawCache {
    /// How often the list was built (for tests).
    #[cfg(test)]
    pub fn computed(&self) -> usize {
        self.computed
    }

    /// Forgets everything (no detail is shown, or the index changed): the rows index into tags that are gone.
    pub fn reset(&mut self) {
        self.file = None;
        self.rows.clear();
        self.filter.clear();
    }

    /// Notes the shown file; the filter text does not follow the selection, so it is cleared on a change.
    pub fn select(&mut self, file: deepdive_core::model::FileId, filter: &mut String) {
        if self.file != Some(file) {
            self.file = Some(file);
            filter.clear();
            self.rows.clear();
            self.filter = "\u{0}".into(); // never equal to a typed filter: forces the build
        }
    }

    /// The lines for `file` and `filter`; built only when either differs from the last call.
    pub fn rows(&mut self, file: deepdive_core::model::FileId, filter: &mut String, tags: &[RawTag]) -> &[RawRow] {
        self.select(file, filter);
        let stamp = (tags.as_ptr() as usize, tags.len());
        if self.tags_stamp != stamp {
            self.tags_stamp = stamp;
            self.filter = "\u{0}".into();
        }
        if self.filter != *filter {
            self.filter.clone_from(filter);
            self.computed += 1;
            self.rows.clear();
            for (ns, list) in raw_groups(tags, filter) {
                self.rows.push(RawRow::Title(ns));
                self.rows.extend(list.into_iter().map(RawRow::Tag));
            }
        }
        &self.rows
    }
}

/// Height of one line of the raw field list and how many lines show before it scrolls.
const RAW_ROW_HEIGHT: f32 = 18.0;
const RAW_VISIBLE_ROWS: f32 = 16.0;
/// Width of the key column of the raw field list.
const RAW_KEY_WIDTH: f32 = 90.0;

/// One raw tag on one line: key and value, cut off at the column width (the whole value is in the tooltip).
fn raw_line(ui: &mut Ui, cat: &Catalog, t: &RawTag) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [RAW_KEY_WIDTH, RAW_ROW_HEIGHT],
            Label::new(RichText::new(&t.key).weak()).truncate(),
        );
        let text = raw_value(t);
        let response = ui.add(Label::new(&text).truncate().sense(Sense::click()));
        response.clone().on_hover_text(&text);
        response.context_menu(|ui| {
            if ui.button(cat.tr("detail.copy_value")).clicked() {
                ui.ctx().copy_text(text.clone());
                ui.close();
            }
        });
    });
}

fn raw_value(t: &RawTag) -> String {
    match (t.val_text.is_empty(), t.val_num) {
        (true, Some(n)) => trim_num(n, 6),
        _ => t.val_text.clone(),
    }
}

// ---- drawing ------------------------------------------------------------------------------------------------------

/// The content of the right column: the details of the selected file, or a hint.
pub fn show(app: &mut App, ui: &mut Ui) {
    let cat = app.cat;
    if app.lib.selected.is_none() {
        ui.weak(cat.tr("detail.none"));
        return;
    }
    if several(ui, &cat, app.lib.selection_len(), app.batch_availability()) {
        app.start_batch();
    }
    let mut intent = None;
    let demo = app.is_demo();
    let edit = app.lib.detail.as_ref().and_then(|d| app.edit_availability(d.id));
    {
        let App {
            lib,
            gallery,
            raw_filter,
            raw_cache,
            raw_open,
            ..
        } = app;
        let root = lib.detail.as_ref().and_then(|d| lib.root(d.root_id));
        // in demo mode the files do not exist: "Open" and "Show" stay disabled and say why
        let (enabled, hint) = if demo {
            (false, "demo.data_hint")
        } else {
            (root.is_some_and(can_open), "action.offline")
        };
        let path = lib.detail.as_ref().map(|d| {
            root.map_or_else(
                || d.rel_path.clone(),
                |r| full_path(r, &d.rel_path).display().to_string(),
            )
        });
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if let Some(error) = lib.detail.as_ref().and_then(|d| d.error.as_deref()) {
                ui.add(Label::new(RichText::new(error).color(ui.visuals().error_fg_color)).wrap());
                ui.add_space(4.0);
            }
            if let Some(hit) = lib.selected_hit() {
                preview(ui, gallery, hit);
            }
            if lib.detail.is_none() {
                raw_cache.reset(); // its rows index into tags that are gone
            }
            match (&lib.detail, &lib.detail_error) {
                (Some(d), _) => {
                    let space = lib.form.space;
                    body(
                        ui,
                        &cat,
                        d,
                        path.as_deref().unwrap_or_default(),
                        (enabled, hint),
                        edit,
                        space,
                        (raw_filter, raw_cache),
                        *raw_open,
                        &mut intent,
                    );
                }
                (None, Some(e)) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        cat.trf("detail.load_failed", &[("error", e)]),
                    );
                }
                (None, None) => {
                    if let Some(hit) = lib.selected_hit() {
                        ui.add(Label::new(RichText::new(&hit.name).strong()).wrap());
                    }
                    ui.weak(cat.tr("detail.loading"));
                }
            }
        });
    }
    if let Some(intent) = intent {
        app.run_intent(intent, ui.ctx());
    }
}

/// The preview scaled to the column width (from the cached thumbnail; the gallery loads it when missing).
fn preview(ui: &mut Ui, gallery: &mut Gallery, hit: &Hit) {
    let width = ui.available_width();
    match gallery.thumb(hit) {
        Thumb::Ready(texture) => {
            let size = texture.size_vec2();
            let scale = (width / size.x).min(PREVIEW_MAX_HEIGHT / size.y);
            ui.add(egui::Image::new(egui::load::SizedTexture::new(
                texture.id(),
                size * scale,
            )));
            ui.add_space(6.0);
        }
        Thumb::Loading => {
            let (rect, _) = ui.allocate_exact_size(vec2(width, PREVIEW_PLACEHOLDER_HEIGHT), Sense::hover());
            ui.painter()
                .rect_filled(rect, 4.0, ui.visuals().widgets.noninteractive.weak_bg_fill);
            ui.add_space(6.0);
        }
        Thumb::Missing => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn body(
    ui: &mut Ui,
    cat: &Catalog,
    d: &FileDetail,
    path: &str,
    (can_open, hint): (bool, &str),
    edit: Option<Availability>,
    space: Option<deepdive_core::model::SpaceId>,
    (raw_filter, raw_cache): (&mut String, &mut RawCache),
    open_raw: bool,
    intent: &mut Option<Intent>,
) {
    ui.add(Label::new(RichText::new(&d.name).strong().size(15.0)).wrap());
    ui.add_space(4.0);
    rows(
        ui,
        cat,
        "file",
        &[
            Row {
                label: "results.col.path",
                value: path.to_string(),
            },
            Row {
                label: "sort.size",
                value: fmt_size(d.size, cat),
            },
            Row {
                label: "detail.modified",
                value: fmt_mtime(d.mtime),
            },
        ],
    );
    ui.add_space(6.0);
    actions(ui, cat, d, (can_open, hint), edit, space, intent);
    for group in groups(d, cat) {
        ui.add_space(8.0);
        ui.strong(cat.tr(group.title));
        ui.separator();
        rows(ui, cat, group.title, &group.rows);
        if !group.keywords.is_empty() {
            ui.add_space(2.0);
            ui.weak(cat.tr("filter.keywords"));
            chips(ui, &group.keywords);
        }
    }
    ui.add_space(8.0);
    raw_cache.select(d.id, raw_filter);
    let raw_header = egui::CollapsingHeader::new(cat.tr("detail.raw"))
        .open(open_raw.then_some(true))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(raw_filter)
                    .hint_text(cat.tr("detail.raw_filter"))
                    .desired_width(f32::INFINITY),
            );
            let rows = raw_cache.rows(d.id, raw_filter, &d.tags);
            if rows.is_empty() {
                ui.weak(cat.tr("detail.raw_none"));
            }
            let lines = |ui: &mut Ui, range: std::ops::Range<usize>| {
                for row in &rows[range] {
                    match *row {
                        RawRow::Title(ns) => {
                            ui.strong(cat.tr(ns_key(ns)));
                        }
                        RawRow::Tag(i) => {
                            if let Some(t) = d.tags.get(i) {
                                raw_line(ui, cat, t);
                            }
                        }
                    }
                }
            };
            if open_raw {
                // screenshots scroll the whole column to the raw fields: a nested scroll area, whose height depends
                // on where the outer one is, would keep that scrolling from ever arriving
                lines(ui, 0..rows.len());
            } else {
                // only the visible lines are laid out, however many tags the file has
                egui::ScrollArea::vertical()
                    .id_salt("raw-fields")
                    .max_height(RAW_ROW_HEIGHT * RAW_VISIBLE_ROWS)
                    .auto_shrink([false, true])
                    .show_rows(ui, RAW_ROW_HEIGHT, rows.len(), lines);
            }
        });
    if open_raw {
        // screenshots: show the end of the main fields and the start of the raw ones
        let rect = raw_header.header_response.rect;
        let from = rect.min - egui::vec2(0.0, RAW_LEAD_IN);
        ui.scroll_to_rect(egui::Rect::from_min_max(from, rect.max), Some(egui::Align::TOP));
    }
}

/// Room the button of the "find similar" menu keeps for its painted arrow.
const ARROW_SIZE: egui::Vec2 = egui::vec2(10.0, 6.0);

/// A small filled triangle pointing down (▾), painted because the stock fonts have no such glyph.
fn paint_down_arrow(painter: &egui::Painter, center: egui::Pos2, color: egui::Color32) {
    let half = ARROW_SIZE / 2.0;
    painter.add(egui::Shape::convex_polygon(
        vec![
            center + vec2(-half.x, -half.y),
            center + vec2(half.x, -half.y),
            center + vec2(0.0, half.y),
        ],
        color,
        egui::Stroke::NONE,
    ));
}

/// "Öffnen", "Im Explorer zeigen", "Pfad kopieren" and "Ähnliche suchen"; the first two need a reachable folder.
fn actions(
    ui: &mut Ui,
    cat: &Catalog,
    d: &FileDetail,
    (can_open, hint): (bool, &str),
    edit: Option<Availability>,
    space: Option<deepdive_core::model::SpaceId>,
    intent: &mut Option<Intent>,
) {
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(can_open, Button::new(cat.tr("action.open"))).clicked() {
            *intent = Some(Intent::Open);
        }
        if ui.add_enabled(can_open, Button::new(cat.tr(reveal_key()))).clicked() {
            *intent = Some(Intent::Reveal);
        }
        if ui.button(cat.tr("action.copy_path")).clicked() {
            *intent = Some(Intent::CopyPath);
        }
        let options = [
            (Similar::Camera, "action.similar.camera"),
            (Similar::Day, "action.similar.day"),
            (Similar::Place, "action.similar.place"),
        ];
        let any = options.iter().any(|(by, _)| similar(d, *by, space).is_some());
        ui.add_enabled_ui(any, |ui| {
            // the arrow is painted (the stock fonts have no ▾); the space for it is part of the button's text line
            let button = Button::new((
                cat.tr("action.similar"),
                egui::Atom::custom(egui::IdSalt::new("similar-arrow"), ARROW_SIZE),
            ));
            let (response, _) = egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
                for (by, key) in options {
                    if ui
                        .add_enabled(similar(d, by, space).is_some(), Button::new(cat.tr(key)))
                        .clicked()
                    {
                        *intent = Some(Intent::Similar(by));
                        ui.close();
                    }
                }
            });
            let pad = ui.spacing().button_padding.x;
            let center = egui::pos2(
                response.rect.right() - pad - ARROW_SIZE.x / 2.0,
                response.rect.center().y,
            );
            paint_down_arrow(ui.painter(), center, ui.style().interact(&response).fg_stroke.color);
        });
        if let Some(edit) = edit
            && edit_button(ui, cat, edit)
        {
            *intent = Some(Intent::Edit);
        }
    });
    if !can_open {
        ui.colored_label(ui.visuals().warn_fg_color, cat.tr(hint));
    }
    // the reason why "Edit" is disabled, unless it is the one just shown
    if let Some(Availability::Disabled(key)) = edit
        && (can_open || key != hint)
    {
        ui.colored_label(ui.visuals().warn_fg_color, cat.tr(key));
    }
}

/// The "Edit" button of edit mode: disabled with the reason as tooltip, with a spinner while the file is checked.
/// Returns whether it was clicked.
pub(super) fn edit_button(ui: &mut Ui, cat: &Catalog, edit: Availability) -> bool {
    let label = cat.tr("edit.button");
    match edit {
        Availability::Ready => ui.button(label).clicked(),
        Availability::Checking => {
            ui.add_enabled(false, Button::new(label))
                .on_disabled_hover_text(cat.tr("edit.checking"));
            ui.spinner();
            false
        }
        Availability::Disabled(key) => {
            ui.add_enabled(false, Button::new(label))
                .on_disabled_hover_text(cat.tr(key));
            false
        }
    }
}

/// With several files selected: how many, and in edit mode "Edit N files" (disabled with the reason). Returns
/// whether that was clicked.
fn several(ui: &mut Ui, cat: &Catalog, count: usize, batch: Option<Availability>) -> bool {
    if count < 2 {
        return false;
    }
    let n = count.to_string();
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| {
        ui.strong(cat.trf("results.selected", &[("count", &n)]));
        if let Some(batch) = batch {
            let button = Button::new(cat.trf("edit.batch_button", &[("count", &n)]));
            clicked = match batch {
                Availability::Disabled(key) => {
                    ui.add_enabled(false, button).on_disabled_hover_text(cat.tr(key));
                    false
                }
                _ => ui.add(button).clicked(),
            };
        }
    });
    if let Some(Availability::Disabled(key)) = batch {
        ui.colored_label(ui.visuals().warn_fg_color, cat.tr(key));
    }
    ui.separator();
    clicked
}

/// Label and value lines in two columns.
fn rows(ui: &mut Ui, cat: &Catalog, id: &str, rows: &[Row]) {
    egui::Grid::new(("rows", id))
        .num_columns(2)
        .spacing([8.0, 3.0])
        .max_col_width(VALUE_WIDTH)
        .show(ui, |ui| {
            for row in rows {
                ui.add(Label::new(RichText::new(cat.tr(row.label)).weak()).wrap());
                value(ui, cat, &row.value);
                ui.end_row();
            }
        });
}

/// A value; a right click offers to copy it.
fn value(ui: &mut Ui, cat: &Catalog, text: &str) {
    let response = ui.add(Label::new(text).wrap().sense(Sense::click()));
    response.context_menu(|ui| {
        if ui.button(cat.tr("detail.copy_value")).clicked() {
            ui.ctx().copy_text(text.to_string());
            ui.close();
        }
    });
}

/// Keywords as little rounded tags.
fn chips(ui: &mut Ui, keywords: &[String]) {
    ui.horizontal_wrapped(|ui| {
        for keyword in keywords {
            Frame::new()
                .fill(ui.visuals().widgets.inactive.weak_bg_fill)
                .corner_radius(8.0)
                .inner_margin(Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    ui.label(keyword);
                });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::i18n::Lang;
    use deepdive_core::model::{FileKind, MediaMeta};

    #[test]
    fn fmt_exposure_cases() {
        assert_eq!(fmt_exposure(0.004), "1/250 s");
        assert_eq!(fmt_exposure(0.5), "1/2 s");
        assert_eq!(fmt_exposure(1.3), "1.3 s");
        assert_eq!(fmt_exposure(2.0), "2 s");
        assert_eq!(fmt_exposure(1.0), "1 s");
        assert_eq!(fmt_exposure(30.0), "30 s");
        assert_eq!(fmt_exposure(0.9), "0.9 s", "no 1/1 s");
    }

    #[test]
    fn fmt_aperture_cases() {
        assert_eq!(fmt_aperture(2.8), "f/2.8");
        assert_eq!(fmt_aperture(8.0), "f/8");
        assert_eq!(fmt_aperture(1.75), "f/1.8");
    }

    #[test]
    fn fmt_focal_with_and_without_35() {
        assert_eq!(fmt_focal(50.0, None, "KB"), "50 mm");
        assert_eq!(fmt_focal(50.0, Some(75.0), "KB"), "50 mm (75 mm KB)");
        assert_eq!(
            fmt_focal(4.3, Some(26.0), "35 mm equiv."),
            "4.3 mm (26 mm 35 mm equiv.)"
        );
    }

    #[test]
    fn fmt_duration_cases() {
        assert_eq!(fmt_duration(59.4), "0:59");
        assert_eq!(fmt_duration(3725.0), "1:02:05");
        assert_eq!(fmt_duration(0.0), "0:00");
        assert_eq!(fmt_duration(600.0), "10:00");
    }

    #[test]
    fn fmt_size_uses_language_separator() {
        let de = Catalog::load(Lang::De);
        let en = Catalog::load(Lang::En);
        let mb = 1_572_864; // 1.5 MB
        assert_eq!(fmt_size(mb, &de), "1,5 MB");
        assert_eq!(fmt_size(mb, &en), "1.5 MB");
        assert_eq!(fmt_size(0, &en), "0 B");
        assert_eq!(fmt_size(1023, &en), "1023 B");
        assert_eq!(fmt_size(2048, &en), "2.0 KB");
        assert_eq!(fmt_size(3 * 1024 * 1024 * 1024, &de), "3,0 GB");
    }

    fn detail(meta: MediaMeta) -> FileDetail {
        FileDetail {
            id: 1,
            root_id: 1,
            rel_path: "a.jpg".into(),
            name: "a.jpg".into(),
            kind: FileKind::Image,
            size: 10,
            mtime: 0,
            meta,
            keywords: Vec::new(),
            persons: Vec::new(),
            categories: Vec::new(),
            tags: Vec::new(),
            error: None,
            extracted: true,
        }
    }

    fn tag(ns: TagNs, key: &str, val: &str) -> RawTag {
        RawTag {
            ns,
            key: key.into(),
            val_text: val.into(),
            val_num: None,
        }
    }

    #[test]
    fn groups_show_only_existing_values() {
        let en = Catalog::load(Lang::En);
        assert!(groups(&detail(MediaMeta::default()), &en).is_empty());

        let mut d = detail(MediaMeta {
            taken_at: Some("2024-05-17T14:03:00".into()),
            make: Some("Canon".into()),
            model: Some("Canon EOS R5".into()),
            iso: Some(200),
            f_number: Some(2.8),
            exposure_s: Some(0.004),
            focal_mm: Some(50.0),
            focal35_mm: Some(75.0),
            flash: Some(false),
            width: Some(6000),
            height: Some(4000),
            lat: Some(52.52),
            lon: Some(13.405),
            city: Some("Berlin".into()),
            country: Some("Deutschland".into()),
            country_code: Some("DE".into()),
            title: Some("  ".into()),
            creator: Some("Ada".into()),
            ..MediaMeta::default()
        });
        d.keywords = vec!["Urlaub".into(), " ".into()];
        d.persons = vec!["Ada".into(), "Bob".into()];
        let g = groups(&d, &en);
        assert_eq!(
            g.iter().map(|g| g.title).collect::<Vec<_>>(),
            ["detail.group.capture", "detail.group.place", "detail.group.iptc"]
        );
        let value = |g: &Group, label: &str| g.rows.iter().find(|r| r.label == label).map(|r| r.value.clone());
        assert_eq!(value(&g[0], "filter.camera").as_deref(), Some("Canon EOS R5"));
        assert_eq!(value(&g[0], "detail.aperture").as_deref(), Some("f/2.8"));
        assert_eq!(value(&g[0], "detail.exposure").as_deref(), Some("1/250 s"));
        assert_eq!(
            value(&g[0], "detail.focal").as_deref(),
            Some("50 mm (75 mm 35 mm equiv.)")
        );
        assert_eq!(
            value(&g[0], "detail.dimensions").as_deref(),
            Some("6000 × 4000 (24 MP)")
        );
        assert_eq!(value(&g[0], "form.lens"), None);
        assert_eq!(value(&g[1], "detail.coords").as_deref(), Some("52.52000, 13.40500"));
        assert_eq!(value(&g[1], "form.country").as_deref(), Some("Deutschland (DE)"));
        assert_eq!(value(&g[2], "detail.title"), None, "blank values are left out");
        assert_eq!(value(&g[2], "detail.persons").as_deref(), Some("Ada, Bob"));
        assert_eq!(g[2].keywords, ["Urlaub"]);
    }

    #[test]
    fn video_group_has_duration_codec_and_fps() {
        let en = Catalog::load(Lang::En);
        let d = detail(MediaMeta {
            duration_s: Some(3725.0),
            video_codec: Some("h264".into()),
            fps: Some(29.97),
            ..MediaMeta::default()
        });
        let g = groups(&d, &en);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].title, "detail.group.video");
        let values: Vec<&str> = g[0].rows.iter().map(|r| r.value.as_str()).collect();
        assert_eq!(values, ["1:02:05", "h264", "29.97 fps"]);
    }

    #[test]
    fn raw_groups_sort_group_and_filter() {
        let tags = vec![
            tag(TagNs::Xmp, "dc:title", "Hallo"),
            tag(TagNs::Exif, "Model", "R5"),
            tag(TagNs::Exif, "Make", "Canon"),
            tag(TagNs::File, "size", "10"),
        ];
        let all = raw_groups(&tags, "");
        assert_eq!(
            all.iter().map(|(ns, _)| *ns).collect::<Vec<_>>(),
            [TagNs::Exif, TagNs::Xmp, TagNs::File]
        );
        assert_eq!(
            all[0].1.iter().map(|&i| tags[i].key.as_str()).collect::<Vec<_>>(),
            ["Make", "Model"]
        );
        let found = raw_groups(&tags, " CANON ");
        assert_eq!(found.len(), 1);
        assert_eq!(tags[found[0].1[0]].key, "Make");
        assert!(raw_groups(&tags, "nothing").is_empty());
    }

    #[test]
    fn raw_fields_cached_per_file_and_filter() {
        let tags = vec![
            tag(TagNs::Xmp, "dc:title", "Hallo"),
            tag(TagNs::Exif, "Model", "R5"),
            tag(TagNs::Exif, "Make", "Canon"),
            tag(TagNs::File, "size", "10"),
        ];
        let mut cache = RawCache::default();
        let mut filter = String::new();
        // 3 headers + 4 tags, sorted
        assert_eq!(cache.rows(1, &mut filter, &tags).len(), 7);
        assert_eq!(cache.computed(), 1);
        assert_eq!(cache.rows(1, &mut filter, &tags).len(), 7);
        assert_eq!(cache.computed(), 1, "same file and filter: nothing is worked out again");
        filter = "canon".into();
        assert_eq!(cache.rows(1, &mut filter, &tags).len(), 2, "one header and one tag");
        assert_eq!(cache.computed(), 2);
        cache.rows(1, &mut filter, &tags);
        assert_eq!(cache.computed(), 2);
        // another file: the filter is cleared and the list is built again
        assert_eq!(cache.rows(2, &mut filter, &tags).len(), 7);
        assert!(filter.is_empty(), "the filter does not follow the selection");
        assert_eq!(cache.computed(), 3);
    }

    #[test]
    fn cjk_in_detail_texts_is_noticed() {
        let plain = detail(MediaMeta::default());
        assert!(!crate::fonts::detail_has_cjk(&plain));
        let city = detail(MediaMeta {
            city: Some("東京".into()),
            ..MediaMeta::default()
        });
        assert!(crate::fonts::detail_has_cjk(&city));
        let mut keyword = detail(MediaMeta::default());
        keyword.keywords = vec!["旅行".into()];
        assert!(crate::fonts::detail_has_cjk(&keyword));
        let mut raw = detail(MediaMeta::default());
        raw.tags = vec![tag(TagNs::Xmp, "dc:title", "日本")];
        assert!(crate::fonts::detail_has_cjk(&raw));
    }

    #[test]
    fn raw_cache_survives_changed_tags_of_the_same_file() {
        let long = vec![
            tag(TagNs::Exif, "A", "1"),
            tag(TagNs::Exif, "B", "2"),
            tag(TagNs::Exif, "C", "3"),
        ];
        let short = vec![tag(TagNs::Exif, "A", "1")];
        let mut cache = RawCache::default();
        let mut filter = String::new();
        assert_eq!(cache.rows(7, &mut filter, &long).len(), 4);
        // the file was indexed again and now has fewer tags: no stale index may remain
        let rows = cache.rows(7, &mut filter, &short).to_vec();
        assert_eq!(rows, [RawRow::Title(TagNs::Exif), RawRow::Tag(0)]);
        // deselecting forgets the rows even for an identical slice
        cache.reset();
        let before = cache.computed();
        cache.rows(7, &mut filter, &short);
        assert_eq!(cache.computed(), before + 1);
    }
}
