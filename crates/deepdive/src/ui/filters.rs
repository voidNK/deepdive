//! The full search form (spec 5.5) above the results, and the small field widgets the left column shares.

use chrono::{Datelike, NaiveDate};
use deepdive_core::i18n::Catalog;
use deepdive_core::model::{MarkColor, TagNs};
use deepdive_core::query::{SortField, TagOp};
use std::cell::Cell;

use eframe::egui::{self, Response, Stroke, StrokeKind};
use egui_extras::DatePickerButton;

use crate::app::App;
use crate::form::{Field, FormError, FormTab, FormValue, GpsMode, SearchForm, TagRow};
use crate::library::{Dialog, Library};

const EDIT_WIDTH: f32 = 90.0;
const WIDE_EDIT: f32 = 220.0;
/// Share of the height below the toolbar the open form may take before it scrolls; never less than `MIN_HEIGHT`.
const MAX_HEIGHT_SHARE: f32 = 0.7;
const MIN_HEIGHT: f32 = 340.0;
/// Width one column of the form needs at least (1-3 columns).
const COLUMN_MIN: f32 = 360.0;

/// What the field widgets need to mark errors.
struct Marks<'a> {
    cat: &'a Catalog,
    errors: &'a [FormError],
    /// Width of the text fields in the grid being drawn.
    width: Cell<f32>,
}

impl Marks<'_> {
    /// Red outline and the error text as tooltip if `field` is invalid.
    fn mark(&self, ui: &egui::Ui, response: Response, field: Field) -> Response {
        match self.errors.iter().find(|e| e.field == field) {
            Some(e) => {
                ui.painter().rect_stroke(
                    response.rect.expand(1.0),
                    2.0,
                    Stroke::new(1.5, ui.visuals().error_fg_color),
                    StrokeKind::Outside,
                );
                response.on_hover_text(self.cat.tr(e.key))
            }
            None => response,
        }
    }

    fn edit(&self, ui: &mut egui::Ui, label: &Response, value: &mut String, field: Field, width: f32) {
        let r = ui
            .add(egui::TextEdit::singleline(value).desired_width(width))
            .labelled_by(label.id);
        self.mark(ui, r, field);
    }

    /// A labelled text row.
    fn text_row(&self, ui: &mut egui::Ui, label: &str, value: &mut String, field: Field) {
        let l = ui.label(label);
        self.edit(ui, &l, value, field, self.width.get());
        ui.end_row();
    }

    /// A labelled min / max row; both fields are labelled with `label` (the min field comes first).
    fn range_row(&self, ui: &mut egui::Ui, label: &str, min: (&mut String, Field), max: (&mut String, Field)) {
        let l = ui.label(label);
        ui.horizontal(|ui| {
            self.edit(ui, &l, min.0, min.1, EDIT_WIDTH);
            ui.label("–");
            self.edit(ui, &l, max.0, max.1, EDIT_WIDTH);
        });
        ui.end_row();
    }
}

/// A checkbox that switches a date on; with a date picker while on.
pub(super) fn date_field(ui: &mut egui::Ui, label: &str, id: &str, value: &mut Option<NaiveDate>) {
    ui.horizontal(|ui| {
        let mut on = value.is_some();
        if ui.checkbox(&mut on, label).changed() {
            *value = on.then(|| chrono::Local::now().date_naive());
        }
        let Some(date) = value else { return };
        let mut picked = jiff::civil::date(date.year() as i16, date.month() as i8, date.day() as i8);
        if ui
            .add(DatePickerButton::new(&mut picked).id_salt(id).show_icon(false))
            .changed()
            && let Some(d) = NaiveDate::from_ymd_opt(picked.year().into(), picked.month() as u32, picked.day() as u32)
        {
            *value = Some(d);
        }
    });
}

/// The selected keywords as buttons; a click removes one.
pub(super) fn keyword_chips(keywords: &mut Vec<String>, cat: &Catalog, ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        let mut remove = None;
        for (i, k) in keywords.iter().enumerate() {
            if ui
                .small_button(format!("{k} ×"))
                .on_hover_text(cat.tr("filter.remove"))
                .clicked()
            {
                remove = Some(i);
            }
        }
        if let Some(i) = remove {
            keywords.remove(i);
        }
    });
}

/// An optional text (empty = none) in a text field.
fn opt_row(ui: &mut egui::Ui, label: &str, value: &mut Option<String>, width: f32) {
    let l = ui.label(label);
    let mut text = value.clone().unwrap_or_default();
    ui.add(egui::TextEdit::singleline(&mut text).desired_width(width))
        .labelled_by(l.id);
    *value = (!text.is_empty()).then_some(text);
    ui.end_row();
}

/// Catalog key of the name of a mark colour.
pub(super) fn color_key(color: MarkColor) -> &'static str {
    match color {
        MarkColor::Red => "mark.color.red",
        MarkColor::Yellow => "mark.color.yellow",
        MarkColor::Green => "mark.color.green",
        MarkColor::Blue => "mark.color.blue",
        MarkColor::Purple => "mark.color.purple",
    }
}

fn ns_key(ns: TagNs) -> &'static str {
    match ns {
        TagNs::Exif => "tag.ns.exif",
        TagNs::Iptc => "tag.ns.iptc",
        TagNs::Xmp => "tag.ns.xmp",
        TagNs::Ffprobe => "tag.ns.ffprobe",
        TagNs::File => "tag.ns.file",
    }
}

fn op_key(op: TagOp) -> &'static str {
    match op {
        TagOp::Eq => "tag.op.eq",
        TagOp::Ne => "tag.op.ne",
        TagOp::Contains => "tag.op.contains",
        TagOp::Gt => "tag.op.gt",
        TagOp::Lt => "tag.op.lt",
        TagOp::Exists => "tag.op.exists",
    }
}

pub(super) fn sort_key(sort: SortField) -> &'static str {
    match sort {
        SortField::TakenAt => "sort.taken_at",
        SortField::Name => "sort.name",
        SortField::Size => "sort.size",
        SortField::Make => "sort.make",
        SortField::IndexedAt => "sort.indexed_at",
    }
}

fn gps_key(mode: GpsMode) -> &'static str {
    match mode {
        GpsMode::Any => "gps.any",
        GpsMode::Has => "gps.has",
        GpsMode::Missing => "gps.missing",
        GpsMode::Radius => "gps.radius",
        GpsMode::BBox => "gps.bbox",
    }
}

/// A drop-down over `all`, named by the label with id `label`.
pub(super) fn combo<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    (id, label): (impl std::hash::Hash + std::fmt::Debug, egui::Id),
    cat: &Catalog,
    value: &mut T,
    all: &[T],
    key: fn(T) -> &'static str,
) {
    egui::ComboBox::from_id_salt(id)
        .selected_text(cat.tr(key(*value)))
        .show_ui(ui, |ui| {
            for v in all {
                ui.selectable_value(value, *v, cat.tr(key(*v)));
            }
        })
        .response
        .labelled_by(label);
}

/// One entry of a tab of the form.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    /// A text field in a column.
    Text(Field),
    /// A short value (a code, an ID, a number): a narrow text field in a column.
    Narrow(Field),
    /// A long text over the full width, one line.
    Wide(Field),
    /// A long text over the full width, three lines.
    Lines(Field),
    /// A min / max pair, named by its min field.
    Range(Field),
    Taken,
    Type,
    HideRaw,
    /// The keyword list (full width); `any` adds the "any of them" check box.
    Keywords {
        any: bool,
    },
    Make,
    Model,
    Lens,
    Rating,
    MarkStars,
    MarkColor,
    Urgency,
    IptcCreated,
    Gps,
    OnlyErrors,
    Sort,
    /// The free tag conditions (full width).
    Tags,
}

impl Item {
    /// Whether the item takes the full width (the others flow into columns).
    fn is_wide(self) -> bool {
        matches!(
            self,
            Item::Wide(_) | Item::Lines(_) | Item::Keywords { .. } | Item::Tags
        )
    }

    /// The values the item edits (for the counters and the error marks of the tabs); the tag rows come from the form.
    fn values(self, form: &SearchForm) -> Vec<FormValue> {
        match self {
            Item::Text(f) | Item::Narrow(f) | Item::Wide(f) | Item::Lines(f) => vec![f.into()],
            Item::Range(min) => vec![min.into(), range_max(min).into()],
            Item::Taken => vec![FormValue::TakenFrom, FormValue::TakenTo],
            Item::Type => vec![FormValue::Type],
            Item::HideRaw => vec![FormValue::HideRaw],
            Item::Keywords { .. } => vec![FormValue::Keywords],
            Item::Make => vec![FormValue::Make],
            Item::Model => vec![FormValue::Model],
            Item::Lens => vec![FormValue::Lens],
            Item::Rating => vec![FormValue::MinRating],
            Item::MarkStars => vec![FormValue::MarkStars],
            Item::MarkColor => vec![FormValue::MarkColor],
            Item::Urgency => vec![FormValue::MaxUrgency],
            Item::IptcCreated => vec![FormValue::IptcCreatedFrom, FormValue::IptcCreatedTo],
            Item::Gps => vec![FormValue::Gps],
            Item::OnlyErrors => vec![FormValue::OnlyErrors],
            Item::Sort => Vec::new(),
            Item::Tags => (0..form.tags.len()).map(FormValue::Tag).collect(),
        }
    }
}

/// What each tab shows (spec 3). The general tab repeats the most common fields of the others: same values.
fn tab_items(tab: FormTab) -> &'static [Item] {
    use Item::*;
    match tab {
        FormTab::General => &[
            Wide(Field::Text),
            Taken,
            Type,
            HideRaw,
            Text(Field::Persons),
            Text(Field::City),
            Text(Field::Country),
            Text(Field::Creator),
            Make,
            Rating,
            MarkStars,
            MarkColor,
            Keywords { any: false },
        ],
        FormTab::Content => &[
            Text(Field::Title),
            Text(Field::Headline),
            Text(Field::DescriptionWriter),
            Text(Field::Persons),
            Text(Field::Organisations),
            Text(Field::Event),
            Text(Field::Category),
            Text(Field::SupplementalCategory),
            Text(Field::Genre),
            Text(Field::SceneCodes),
            Text(Field::SubjectCodes),
            Lines(Field::Caption),
            Keywords { any: true },
        ],
        FormTab::Location => &[
            Text(Field::Sublocation),
            Text(Field::City),
            Text(Field::Region),
            Text(Field::Country),
            Narrow(Field::CountryCode),
            Text(Field::LocationShown),
            Text(Field::LocationCreated),
        ],
        FormTab::Rights => &[
            Text(Field::Creator),
            Text(Field::CreatorTitle),
            Text(Field::Credit),
            Text(Field::Copyright),
            Text(Field::CopyrightOwner),
            Narrow(Field::JobId),
            Urgency,
            IptcCreated,
            Text(Field::DigitalSourceType),
            Text(Field::ModelRelease),
            Text(Field::PropertyRelease),
            Wide(Field::CreatorContact),
            Lines(Field::UsageTerms),
            Lines(Field::Instructions),
        ],
        FormTab::Technical => &[
            Make,
            Model,
            Lens,
            Range(Field::IsoMin),
            Range(Field::FNumberMin),
            Range(Field::ExposureMin),
            Range(Field::FocalMin),
            Narrow(Field::MinMegapixels),
            Range(Field::DurationMin),
            Gps,
        ],
        FormTab::File => &[Text(Field::PathContains), Range(Field::SizeMbMin), OnlyErrors, Sort],
        FormTab::Tags => &[Tags],
    }
}

/// The values a tab edits.
fn tab_values(tab: FormTab, form: &SearchForm) -> Vec<FormValue> {
    tab_items(tab).iter().flat_map(|item| item.values(form)).collect()
}

/// How many filters of the tab are active (a range counts its min and its max).
fn active_count(tab: FormTab, form: &SearchForm) -> usize {
    tab_values(tab, form).into_iter().filter(|v| form.is_active(*v)).count()
}

/// The first error of a field the tab shows.
fn tab_error<'e>(tab: FormTab, form: &SearchForm, errors: &'e [FormError]) -> Option<&'e FormError> {
    let values = tab_values(tab, form);
    errors.iter().find(|e| values.contains(&FormValue::from(e.field)))
}

/// Catalog key of the label and the text of a text field; `None` for fields that are no plain text.
fn text_of(f: &mut SearchForm, field: Field) -> Option<(&'static str, &mut String)> {
    Some(match field {
        Field::Text => ("form.text", &mut f.text),
        Field::Persons => ("form.persons", &mut f.persons),
        Field::Event => ("form.event", &mut f.event),
        Field::Category => ("form.category", &mut f.category),
        Field::Sublocation => ("form.sublocation", &mut f.sublocation),
        Field::City => ("form.city", &mut f.city),
        Field::Region => ("form.region", &mut f.region),
        Field::Country => ("form.country", &mut f.country),
        Field::Creator => ("form.creator", &mut f.creator),
        Field::Credit => ("form.credit", &mut f.credit),
        Field::Caption => ("form.caption", &mut f.caption),
        Field::JobId => ("form.job_id", &mut f.job_id),
        Field::PathContains => ("form.path", &mut f.path_contains),
        Field::MinMegapixels => ("form.min_mp", &mut f.min_mp),
        Field::Title => ("detail.title", &mut f.title),
        Field::Headline => ("detail.headline", &mut f.headline),
        Field::Copyright => ("detail.copyright", &mut f.copyright),
        Field::CreatorTitle => ("detail.creator_title", &mut f.creator_title),
        Field::Instructions => ("detail.instructions", &mut f.instructions),
        Field::CountryCode => ("form.country_code", &mut f.country_code),
        Field::SupplementalCategory => ("form.supplemental_category", &mut f.supplemental_category),
        Field::DescriptionWriter => ("form.description_writer", &mut f.description_writer),
        Field::UsageTerms => ("form.usage_terms", &mut f.usage_terms),
        Field::CopyrightOwner => ("form.copyright_owner", &mut f.copyright_owner),
        Field::CreatorContact => ("form.creator_contact", &mut f.creator_contact),
        Field::Genre => ("form.genre", &mut f.genre),
        Field::SceneCodes => ("form.scene_codes", &mut f.scene_codes),
        Field::SubjectCodes => ("form.subject_codes", &mut f.subject_codes),
        Field::Organisations => ("form.organisations", &mut f.organisations),
        Field::LocationShown => ("form.location_shown", &mut f.location_shown),
        Field::LocationCreated => ("form.location_created", &mut f.location_created),
        Field::DigitalSourceType => ("form.digital_source_type", &mut f.digital_source_type),
        Field::ModelRelease => ("form.model_release", &mut f.model_release),
        Field::PropertyRelease => ("form.property_release", &mut f.property_release),
        _ => return None,
    })
}

/// The max field that goes with a range's min field.
fn range_max(min: Field) -> Field {
    match min {
        Field::IsoMin => Field::IsoMax,
        Field::FNumberMin => Field::FNumberMax,
        Field::ExposureMin => Field::ExposureMax,
        Field::FocalMin => Field::FocalMax,
        Field::SizeMbMin => Field::SizeMbMax,
        Field::DurationMin => Field::DurationMax,
        other => other,
    }
}

/// Catalog key of the label and both texts of a range, named by its min field.
fn range_of(f: &mut SearchForm, min: Field) -> Option<(&'static str, &mut String, &mut String)> {
    Some(match min {
        Field::IsoMin => ("form.iso", &mut f.iso_min, &mut f.iso_max),
        Field::FNumberMin => ("form.f_number", &mut f.f_min, &mut f.f_max),
        Field::ExposureMin => ("form.exposure", &mut f.exposure_min, &mut f.exposure_max),
        Field::FocalMin => ("form.focal", &mut f.focal_min, &mut f.focal_max),
        Field::SizeMbMin => ("form.size_mb", &mut f.size_mb_min, &mut f.size_mb_max),
        Field::DurationMin => ("form.duration", &mut f.duration_min, &mut f.duration_max),
        _ => return None,
    })
}

/// Draws the form if the user opened it: the tab bar, the chosen tab (short fields in 1-3 columns, long ones over the
/// full width) and the buttons.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    let lib = &mut app.lib;
    if !lib.show_more_filters {
        return;
    }
    let errors = lib.errors().to_vec();
    let marks = Marks {
        cat: &cat,
        errors: &errors,
        width: Cell::new(WIDE_EDIT),
    };
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        tab_bar(lib, &cat, &errors, ui);
        ui.separator();
        let tab = lib.form_tab;
        let max_height = (ui.available_height() * MAX_HEIGHT_SHARE).max(MIN_HEIGHT);
        egui::ScrollArea::vertical()
            .id_salt(("full_form", tab))
            .max_height(max_height)
            .show(ui, |ui| tab_body(tab, lib, &cat, &marks, ui));
        ui.separator();
        ui.horizontal(|ui| {
            if ui.button(cat.tr("form.reset")).clicked() {
                lib.reset_form();
            }
            if ui
                .add_enabled(errors.is_empty(), egui::Button::new(cat.tr("form.save_as")))
                .clicked()
            {
                lib.dialog = Some(Dialog::SaveSearch(String::new()));
            }
        });
    });
}

/// One button per tab, with the number of its active filters; red (with the error as tooltip) when one of its fields
/// is invalid.
fn tab_bar(lib: &mut Library, cat: &Catalog, errors: &[FormError], ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        for tab in FormTab::ALL {
            let name = cat.tr(tab.key());
            let text = match active_count(tab, &lib.form) {
                0 => name.to_string(),
                n => format!("{name} ({n})"),
            };
            let error = tab_error(tab, &lib.form, errors);
            let mut text = egui::RichText::new(text);
            if error.is_some() {
                text = text.color(ui.visuals().error_fg_color);
            }
            let mut response = ui.selectable_label(lib.form_tab == tab, text);
            if let Some(e) = error {
                response = response.on_hover_text(cat.tr(e.key));
            }
            if response.clicked() {
                lib.form_tab = tab;
            }
        }
    });
}

/// The items of a tab: runs of short items in columns, the wide ones between them over the full width.
fn tab_body(tab: FormTab, lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let items = tab_items(tab);
    let mut start = 0;
    for (i, item) in items.iter().enumerate() {
        if item.is_wide() {
            if start < i {
                columns(&items[start..i], (tab, i), lib, cat, m, ui);
                ui.add_space(6.0);
            }
            draw_wide(*item, lib, cat, m, ui);
            ui.add_space(6.0);
            start = i + 1;
        }
    }
    columns(&items[start..], (tab, items.len()), lib, cat, m, ui);
}

/// Catalog key of the label in front of a short item (`None`: no label).
fn label_key(item: Item, f: &mut SearchForm) -> Option<&'static str> {
    match item {
        Item::Text(field) | Item::Narrow(field) => text_of(f, field).map(|(key, _)| key),
        Item::Range(min) => range_of(f, min).map(|(key, ..)| key),
        Item::Taken => Some("form.taken"),
        Item::Type => Some("form.type"),
        Item::Make => Some("filter.camera"),
        Item::Model => Some("form.model"),
        Item::Lens => Some("form.lens"),
        Item::Rating => Some("form.rating"),
        Item::MarkStars => Some("form.mark_stars"),
        Item::MarkColor => Some("form.mark_color"),
        Item::Urgency => Some("form.urgency_max"),
        Item::IptcCreated => Some("form.iptc_created"),
        // the position fields of a radius or a box have their own (short) labels
        Item::Gps => Some("form.gps"),
        Item::Sort => Some("form.sort"),
        Item::HideRaw | Item::OnlyErrors | Item::Wide(_) | Item::Lines(_) | Item::Keywords { .. } | Item::Tags => None,
    }
}

/// Short items in as many columns as fit (1-3, at least `COLUMN_MIN` each), filled one column after the other. The
/// text fields take what the longest label of their column leaves.
fn columns(items: &[Item], id: (FormTab, usize), lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    if items.is_empty() {
        return;
    }
    let fit = ((ui.available_width() / COLUMN_MIN) as usize).clamp(1, 3);
    let per = items.len().div_ceil(fit.min(items.len()));
    let n = items.len().div_ceil(per);
    let spacing = 12.0;
    ui.columns(n, |cols| {
        for (c, (col, chunk)) in cols.iter_mut().zip(items.chunks(per)).enumerate() {
            let label = chunk
                .iter()
                .filter_map(|item| label_key(*item, &mut lib.form))
                .map(|key| {
                    egui::WidgetText::from(cat.tr(key))
                        .into_galley(
                            col,
                            Some(egui::TextWrapMode::Extend),
                            f32::INFINITY,
                            egui::TextStyle::Body,
                        )
                        .size()
                        .x
                })
                .fold(0.0, f32::max);
            m.width
                .set((col.available_width() - label - spacing).clamp(EDIT_WIDTH, WIDE_EDIT));
            egui::Grid::new(("full_form_grid", id, c))
                .num_columns(2)
                .spacing([spacing, 6.0])
                .show(col, |ui| {
                    for item in chunk {
                        draw(*item, lib, cat, m, ui);
                    }
                });
        }
    });
    m.width.set(WIDE_EDIT);
}

/// A full-width item: the label above the field(s).
fn draw_wide(item: Item, lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let (field, rows) = match item {
        Item::Wide(field) => (field, 1),
        Item::Lines(field) => (field, 3),
        Item::Keywords { any } => return keywords(lib, cat, any, ui),
        Item::Tags => return tag_rows(lib, cat, m, ui),
        _ => return,
    };
    let Some((key, value)) = text_of(&mut lib.form, field) else {
        return;
    };
    let label = ui.label(cat.tr(key));
    let edit = if rows == 1 {
        egui::TextEdit::singleline(value)
    } else {
        egui::TextEdit::multiline(value).desired_rows(rows)
    };
    let response = ui.add(edit.desired_width(f32::INFINITY)).labelled_by(label.id);
    m.mark(ui, response, field);
}

/// The keywords: a field to add one, the chosen ones as buttons (a click removes one), with `any` the "any of them"
/// check box.
fn keywords(lib: &mut Library, cat: &Catalog, any: bool, ui: &mut egui::Ui) {
    let Library {
        form: f, keyword_input, ..
    } = lib;
    let label = ui.label(cat.tr("filter.keywords"));
    ui.horizontal_wrapped(|ui| {
        let edit = ui
            .add(
                egui::TextEdit::singleline(keyword_input)
                    .hint_text(cat.tr("form.keyword_new"))
                    .desired_width(WIDE_EDIT),
            )
            .labelled_by(label.id);
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let word = keyword_input.trim().to_string();
        if (enter || ui.button(cat.tr("form.keyword_add")).clicked()) && !word.is_empty() {
            if !f.keywords.contains(&word) {
                f.keywords.push(word);
            }
            keyword_input.clear();
        }
        if any {
            ui.add_space(12.0);
            ui.checkbox(&mut f.keywords_any, cat.tr("form.keywords_any"));
        }
    });
    keyword_chips(&mut f.keywords, cat, ui);
}

/// A drop-down "any / at least n" (or "at most n") over `range`.
fn number_combo(
    ui: &mut egui::Ui,
    cat: &Catalog,
    label: &str,
    id: &str,
    value: &mut Option<u8>,
    range: std::ops::RangeInclusive<u8>,
    text: fn(u8) -> String,
) {
    let label = ui.label(label);
    egui::ComboBox::from_id_salt(id)
        .selected_text(value.map_or_else(|| cat.tr("filter.any").to_string(), text))
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, cat.tr("filter.any"));
            for n in range {
                ui.selectable_value(value, Some(n), text(n));
            }
        })
        .response
        .labelled_by(label.id);
    ui.end_row();
}

/// One item in a column's grid: label and field(s), then the end of the row.
fn draw(item: Item, lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let f = &mut lib.form;
    match item {
        Item::Text(field) => {
            if let Some((key, value)) = text_of(f, field) {
                m.text_row(ui, cat.tr(key), value, field);
            }
        }
        Item::Narrow(field) => {
            if let Some((key, value)) = text_of(f, field) {
                let l = ui.label(cat.tr(key));
                m.edit(ui, &l, value, field, EDIT_WIDTH);
                ui.end_row();
            }
        }
        Item::Range(min) => {
            if let Some((key, lo, hi)) = range_of(f, min) {
                m.range_row(ui, cat.tr(key), (lo, min), (hi, range_max(min)));
            }
        }
        Item::Wide(_) | Item::Lines(_) | Item::Keywords { .. } | Item::Tags => {}
        Item::Taken => {
            ui.label(cat.tr("form.taken"));
            ui.vertical(|ui| {
                date_field(ui, cat.tr("filter.date_from"), "full_from", &mut f.taken_from);
                date_field(ui, cat.tr("filter.date_to"), "full_to", &mut f.taken_to);
            });
            ui.end_row();
        }
        Item::Type => {
            ui.label(cat.tr("form.type"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut f.photo, cat.tr("filter.photos"));
                ui.checkbox(&mut f.video, cat.tr("filter.videos"));
            });
            ui.end_row();
        }
        Item::HideRaw => {
            ui.label("");
            ui.checkbox(&mut f.hide_raw, cat.tr("filter.hide_raw"));
            ui.end_row();
        }
        Item::Make => opt_row(ui, cat.tr("filter.camera"), &mut f.make, m.width.get()),
        Item::Model => opt_row(ui, cat.tr("form.model"), &mut f.model, m.width.get()),
        Item::Lens => opt_row(ui, cat.tr("form.lens"), &mut f.lens, m.width.get()),
        Item::Rating => number_combo(
            ui,
            cat,
            cat.tr("form.rating"),
            "min_rating",
            &mut f.min_rating,
            1..=5,
            |n| format!("{n}+"),
        ),
        Item::MarkStars => number_combo(
            ui,
            cat,
            cat.tr("form.mark_stars"),
            "min_mark_stars",
            &mut f.min_mark_stars,
            1..=5,
            |n| format!("{n}+"),
        ),
        Item::Urgency => number_combo(
            ui,
            cat,
            cat.tr("form.urgency_max"),
            "max_urgency",
            &mut f.max_urgency,
            1..=8,
            |n| format!("≤ {n}"),
        ),
        Item::MarkColor => {
            let label = ui.label(cat.tr("form.mark_color"));
            egui::ComboBox::from_id_salt("mark_color")
                .selected_text(
                    f.mark_color
                        .map_or_else(|| cat.tr("filter.any"), |c| cat.tr(color_key(c))),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut f.mark_color, None, cat.tr("filter.any"));
                    for c in MarkColor::ALL {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                            super::marks::paint_color_dot(ui.painter(), rect.center(), 5.5, c);
                            ui.selectable_value(&mut f.mark_color, Some(c), cat.tr(color_key(c)));
                        });
                    }
                })
                .response
                .labelled_by(label.id);
            ui.end_row();
        }
        Item::IptcCreated => {
            ui.label(cat.tr("form.iptc_created"));
            ui.vertical(|ui| {
                date_field(
                    ui,
                    cat.tr("filter.date_from"),
                    "iptc_created_from",
                    &mut f.iptc_created_from,
                );
                date_field(ui, cat.tr("filter.date_to"), "iptc_created_to", &mut f.iptc_created_to);
            });
            ui.end_row();
        }
        Item::Gps => gps_rows(f, cat, m, ui),
        Item::OnlyErrors => {
            ui.label("");
            ui.checkbox(&mut f.only_errors, cat.tr("form.only_errors"));
            ui.end_row();
        }
        Item::Sort => {
            let label = ui.label(cat.tr("form.sort"));
            ui.horizontal(|ui| {
                combo(
                    ui,
                    ("sort_field", label.id),
                    cat,
                    &mut f.sort,
                    &[
                        SortField::TakenAt,
                        SortField::Name,
                        SortField::Size,
                        SortField::Make,
                        SortField::IndexedAt,
                    ],
                    sort_key,
                );
                ui.checkbox(&mut f.sort_desc, cat.tr("form.sort_desc"));
            });
            ui.end_row();
        }
    }
}

/// The GPS mode and, for a radius or a box, its position fields.
fn gps_rows(f: &mut SearchForm, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let label = ui.label(cat.tr("form.gps"));
    combo(
        ui,
        ("gps_mode", label.id),
        cat,
        &mut f.gps_mode,
        &[
            GpsMode::Any,
            GpsMode::Has,
            GpsMode::Missing,
            GpsMode::Radius,
            GpsMode::BBox,
        ],
        gps_key,
    );
    ui.end_row();
    match f.gps_mode {
        GpsMode::Radius => {
            m.text_row(ui, cat.tr("form.lat"), &mut f.lat, Field::Lat);
            m.text_row(ui, cat.tr("form.lon"), &mut f.lon, Field::Lon);
            m.text_row(ui, cat.tr("form.radius_km"), &mut f.radius_km, Field::RadiusKm);
        }
        GpsMode::BBox => {
            m.range_row(
                ui,
                cat.tr("form.box_lat"),
                (&mut f.bbox_min_lat, Field::BoxMinLat),
                (&mut f.bbox_max_lat, Field::BoxMaxLat),
            );
            m.range_row(
                ui,
                cat.tr("form.box_lon"),
                (&mut f.bbox_min_lon, Field::BoxMinLon),
                (&mut f.bbox_max_lon, Field::BoxMaxLon),
            );
        }
        _ => {}
    }
}

fn tag_rows(lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let heading = ui.strong(cat.tr("form.tags"));
    let rows = &mut lib.form.tags;
    let mut remove = None;
    for (i, row) in rows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            combo(
                ui,
                (("tag_ns", i), heading.id),
                cat,
                &mut row.ns,
                &[TagNs::Exif, TagNs::Iptc, TagNs::Xmp, TagNs::Ffprobe, TagNs::File],
                ns_key,
            );
            let key = ui.add(egui::TextEdit::singleline(&mut row.key).desired_width(EDIT_WIDTH * 1.5));
            m.mark(ui, key, Field::Tag(i));
            combo(
                ui,
                (("tag_op", i), heading.id),
                cat,
                &mut row.op,
                &[
                    TagOp::Eq,
                    TagOp::Ne,
                    TagOp::Contains,
                    TagOp::Gt,
                    TagOp::Lt,
                    TagOp::Exists,
                ],
                op_key,
            );
            if row.op != TagOp::Exists {
                let value = ui.add(egui::TextEdit::singleline(&mut row.value).desired_width(EDIT_WIDTH * 1.5));
                m.mark(ui, value, Field::Tag(i));
            }
            if ui.small_button(cat.tr("form.tag_remove")).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        rows.remove(i);
    }
    if ui.button(cat.tr("form.tag_add")).clicked() {
        rows.push(TagRow {
            ns: TagNs::Exif,
            key: String::new(),
            op: TagOp::Contains,
            value: String::new(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_count_shared_fields_in_every_tab_and_ranges_twice() {
        let mut f = SearchForm::default();
        for tab in FormTab::ALL {
            assert_eq!(active_count(tab, &f), 0, "{tab:?}");
        }
        f.city = "Berlin".into();
        assert_eq!(active_count(FormTab::General, &f), 1);
        assert_eq!(active_count(FormTab::Location, &f), 1);
        assert_eq!(active_count(FormTab::Content, &f), 0);
        f.iso_min = "100".into();
        f.iso_max = "800".into();
        f.make = Some("Canon".into());
        assert_eq!(
            active_count(FormTab::Technical, &f),
            3,
            "min and max count apart, the camera too"
        );
        assert_eq!(
            active_count(FormTab::General, &f),
            2,
            "the camera is in General as well"
        );
        f.sort_desc = true;
        assert_eq!(active_count(FormTab::File, &f), 0, "the sort is no filter");
        f.tags.push(TagRow {
            ns: TagNs::Exif,
            key: "Make".into(),
            op: TagOp::Exists,
            value: String::new(),
        });
        assert_eq!(active_count(FormTab::Tags, &f), 1);
    }

    #[test]
    fn errors_mark_the_tabs_that_show_the_field() {
        let mut f = SearchForm::default();
        f.tags.push(TagRow {
            ns: TagNs::Exif,
            key: String::new(),
            op: TagOp::Eq,
            value: String::new(),
        });
        let marked = |field: Field| -> Vec<FormTab> {
            let errors = [FormError {
                field,
                key: "form.err.number",
            }];
            FormTab::ALL
                .into_iter()
                .filter(|t| tab_error(*t, &f, &errors).is_some())
                .collect()
        };
        assert_eq!(marked(Field::IsoMax), [FormTab::Technical]);
        assert_eq!(marked(Field::RadiusKm), [FormTab::Technical]);
        assert_eq!(marked(Field::City), [FormTab::General, FormTab::Location]);
        assert_eq!(marked(Field::Tag(0)), [FormTab::Tags]);
        assert_eq!(marked(Field::TakenTo), [FormTab::General]);
    }

    #[test]
    fn every_item_has_its_field() {
        let mut f = SearchForm::default();
        for tab in FormTab::ALL {
            for item in tab_items(tab) {
                match *item {
                    Item::Text(field) | Item::Narrow(field) | Item::Wide(field) | Item::Lines(field) => {
                        assert!(text_of(&mut f, field).is_some(), "{field:?}")
                    }
                    Item::Range(min) => {
                        assert!(range_of(&mut f, min).is_some(), "{min:?}");
                        assert_ne!(range_max(min), min);
                    }
                    _ => {}
                }
            }
        }
    }
}
