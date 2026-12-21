//! The full search form (spec 5.5) above the results, and the small field widgets the left column shares.

use chrono::{Datelike, NaiveDate};
use deepdive_core::i18n::Catalog;
use deepdive_core::model::{MarkColor, TagNs};
use deepdive_core::query::{SortField, TagOp};
use std::cell::Cell;

use eframe::egui::{self, Response, Stroke, StrokeKind};
use egui_extras::DatePickerButton;

use crate::app::App;
use crate::form::{Field, FormError, GpsMode, TagRow};
use crate::library::{Dialog, Library};

const EDIT_WIDTH: f32 = 90.0;
const WIDE_EDIT: f32 = 220.0;
/// Share of the height below the toolbar the open form may take before it scrolls; never less than `MIN_HEIGHT`.
const MAX_HEIGHT_SHARE: f32 = 0.7;
const MIN_HEIGHT: f32 = 340.0;
/// Width one of the side-by-side columns (IPTC, EXIF) needs at least.
const COLUMN_MIN: f32 = 360.0;
/// Share of a column the text fields take; the labels get the rest.
const FIELD_SHARE: f32 = 0.5;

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

/// Draws the form if the user opened it: general fields on top, then IPTC beside EXIF and the file fields (one
/// under the other when the area is narrow), then the tag conditions.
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
        let max_height = (ui.available_height() * MAX_HEIGHT_SHARE).max(MIN_HEIGHT);
        egui::ScrollArea::vertical()
            .id_salt("full_form")
            .max_height(max_height)
            .show(ui, |ui| {
                form_grid(ui, "full_form_top", |ui| top(lib, &cat, &marks, ui));
                ui.add_space(6.0);
                if ui.available_width() >= 2.0 * COLUMN_MIN {
                    ui.columns(2, |cols| {
                        section(&mut cols[0], &marks, "IPTC", |ui| iptc(lib, &cat, &marks, ui));
                        section(&mut cols[1], &marks, "EXIF", |ui| exif(lib, &cat, &marks, ui));
                        cols[1].add_space(6.0);
                        section(&mut cols[1], &marks, cat.tr("tag.ns.file"), |ui| {
                            bottom(lib, &cat, &marks, ui)
                        });
                    });
                } else {
                    section(ui, &marks, "IPTC", |ui| iptc(lib, &cat, &marks, ui));
                    ui.add_space(6.0);
                    section(ui, &marks, "EXIF", |ui| exif(lib, &cat, &marks, ui));
                    ui.add_space(6.0);
                    section(ui, &marks, cat.tr("tag.ns.file"), |ui| bottom(lib, &cat, &marks, ui));
                }
                ui.add_space(6.0);
                tag_rows(lib, &cat, &marks, ui);
            });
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

/// A two-column grid (label, field).
fn form_grid(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([12.0, 6.0]).show(ui, add);
}

/// A heading over the fields of one column; the text fields take a share of the column's width.
fn section(ui: &mut egui::Ui, m: &Marks, heading: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.label(egui::RichText::new(heading).strong().size(15.0));
    ui.add_space(2.0);
    m.width
        .set((ui.available_width() * FIELD_SHARE).clamp(EDIT_WIDTH, WIDE_EDIT));
    add(ui);
    m.width.set(WIDE_EDIT);
}

/// Free text, date and type.
fn top(lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let f = &mut lib.form;
    m.text_row(ui, cat.tr("form.text"), &mut f.text, Field::Text);

    ui.label(cat.tr("form.taken"));
    ui.horizontal(|ui| {
        date_field(ui, cat.tr("filter.date_from"), "full_from", &mut f.taken_from);
        date_field(ui, cat.tr("filter.date_to"), "full_to", &mut f.taken_to);
    });
    ui.end_row();

    ui.label(cat.tr("form.type"));
    ui.horizontal(|ui| {
        ui.checkbox(&mut f.photo, cat.tr("filter.photos"));
        ui.checkbox(&mut f.video, cat.tr("filter.videos"));
        ui.checkbox(&mut f.hide_raw, cat.tr("filter.hide_raw"));
    });
    ui.end_row();
}

/// The descriptive fields: keywords, persons, place, creator and the like.
fn iptc(lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let Library {
        form: f, keyword_input, ..
    } = lib;
    ui.label(cat.tr("filter.keywords"));
    keyword_chips(&mut f.keywords, cat, ui);
    ui.horizontal(|ui| {
        let l = ui.label(cat.tr("form.keyword_new"));
        let edit = ui
            .add(egui::TextEdit::singleline(keyword_input).desired_width(m.width.get()))
            .labelled_by(l.id);
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let word = keyword_input.trim().to_string();
        if (enter || ui.button(cat.tr("form.keyword_add")).clicked()) && !word.is_empty() {
            if !f.keywords.contains(&word) {
                f.keywords.push(word);
            }
            keyword_input.clear();
        }
    });
    ui.checkbox(&mut f.keywords_any, cat.tr("form.keywords_any"));
    ui.add_space(4.0);
    form_grid(ui, "full_form_iptc", |ui| {
        m.text_row(ui, cat.tr("form.persons"), &mut f.persons, Field::Persons);
        m.text_row(ui, cat.tr("form.event"), &mut f.event, Field::Event);
        m.text_row(ui, cat.tr("form.category"), &mut f.category, Field::Category);
        m.text_row(ui, cat.tr("form.sublocation"), &mut f.sublocation, Field::Sublocation);
        m.text_row(ui, cat.tr("form.city"), &mut f.city, Field::City);
        m.text_row(ui, cat.tr("form.region"), &mut f.region, Field::Region);
        m.text_row(ui, cat.tr("form.country"), &mut f.country, Field::Country);
        m.text_row(ui, cat.tr("form.creator"), &mut f.creator, Field::Creator);
        m.text_row(ui, cat.tr("form.credit"), &mut f.credit, Field::Credit);
        m.text_row(ui, cat.tr("form.caption"), &mut f.caption, Field::Caption);
        m.text_row(ui, cat.tr("form.job_id"), &mut f.job_id, Field::JobId);
        let label = ui.label(cat.tr("form.rating"));
        egui::ComboBox::from_id_salt("min_rating")
            .selected_text(
                f.min_rating
                    .map_or_else(|| cat.tr("filter.any").to_string(), |n| format!("{n}+")),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut f.min_rating, None, cat.tr("filter.any"));
                for n in 1..=5u8 {
                    ui.selectable_value(&mut f.min_rating, Some(n), format!("{n}+"));
                }
            })
            .response
            .labelled_by(label.id);
        ui.end_row();

        let label = ui.label(cat.tr("form.mark_stars"));
        egui::ComboBox::from_id_salt("min_mark_stars")
            .selected_text(
                f.min_mark_stars
                    .map_or_else(|| cat.tr("filter.any").to_string(), |n| format!("{n}+")),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut f.min_mark_stars, None, cat.tr("filter.any"));
                for n in 1..=5u8 {
                    ui.selectable_value(&mut f.min_mark_stars, Some(n), format!("{n}+"));
                }
            })
            .response
            .labelled_by(label.id);
        ui.end_row();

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

        // the plain layout for now: the form gets tabs later
        m.text_row(ui, cat.tr("detail.title"), &mut f.title, Field::Title);
        m.text_row(ui, cat.tr("detail.headline"), &mut f.headline, Field::Headline);
        m.text_row(ui, cat.tr("detail.copyright"), &mut f.copyright, Field::Copyright);
        m.text_row(
            ui,
            cat.tr("detail.creator_title"),
            &mut f.creator_title,
            Field::CreatorTitle,
        );
        m.text_row(
            ui,
            cat.tr("detail.instructions"),
            &mut f.instructions,
            Field::Instructions,
        );
        m.text_row(ui, cat.tr("form.country_code"), &mut f.country_code, Field::CountryCode);
        m.text_row(
            ui,
            cat.tr("form.supplemental_category"),
            &mut f.supplemental_category,
            Field::SupplementalCategory,
        );
        m.text_row(
            ui,
            cat.tr("form.description_writer"),
            &mut f.description_writer,
            Field::DescriptionWriter,
        );
        m.text_row(ui, cat.tr("form.usage_terms"), &mut f.usage_terms, Field::UsageTerms);
        m.text_row(
            ui,
            cat.tr("form.copyright_owner"),
            &mut f.copyright_owner,
            Field::CopyrightOwner,
        );
        m.text_row(
            ui,
            cat.tr("form.creator_contact"),
            &mut f.creator_contact,
            Field::CreatorContact,
        );
        m.text_row(ui, cat.tr("form.genre"), &mut f.genre, Field::Genre);
        m.text_row(ui, cat.tr("form.scene_codes"), &mut f.scene_codes, Field::SceneCodes);
        m.text_row(
            ui,
            cat.tr("form.subject_codes"),
            &mut f.subject_codes,
            Field::SubjectCodes,
        );
        m.text_row(
            ui,
            cat.tr("form.organisations"),
            &mut f.organisations,
            Field::Organisations,
        );
        m.text_row(
            ui,
            cat.tr("form.location_shown"),
            &mut f.location_shown,
            Field::LocationShown,
        );
        m.text_row(
            ui,
            cat.tr("form.location_created"),
            &mut f.location_created,
            Field::LocationCreated,
        );
        m.text_row(
            ui,
            cat.tr("form.digital_source_type"),
            &mut f.digital_source_type,
            Field::DigitalSourceType,
        );
        m.text_row(
            ui,
            cat.tr("form.model_release"),
            &mut f.model_release,
            Field::ModelRelease,
        );
        m.text_row(
            ui,
            cat.tr("form.property_release"),
            &mut f.property_release,
            Field::PropertyRelease,
        );

        let label = ui.label(cat.tr("form.urgency_max"));
        egui::ComboBox::from_id_salt("max_urgency")
            .selected_text(
                f.max_urgency
                    .map_or_else(|| cat.tr("filter.any").to_string(), |n| format!("≤ {n}")),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut f.max_urgency, None, cat.tr("filter.any"));
                for n in 1..=8u8 {
                    ui.selectable_value(&mut f.max_urgency, Some(n), format!("≤ {n}"));
                }
            })
            .response
            .labelled_by(label.id);
        ui.end_row();

        ui.label(cat.tr("form.iptc_created"));
        ui.horizontal(|ui| {
            date_field(
                ui,
                cat.tr("filter.date_from"),
                "iptc_created_from",
                &mut f.iptc_created_from,
            );
            date_field(ui, cat.tr("filter.date_to"), "iptc_created_to", &mut f.iptc_created_to);
        });
        ui.end_row();
    });
}

/// The technical fields: camera, exposure, size, duration and GPS.
fn exif(lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let f = &mut lib.form;
    form_grid(ui, "full_form_exif", |ui| {
        opt_row(ui, cat.tr("filter.camera"), &mut f.make, m.width.get());
        opt_row(ui, cat.tr("form.model"), &mut f.model, m.width.get());
        opt_row(ui, cat.tr("form.lens"), &mut f.lens, m.width.get());
        m.range_row(
            ui,
            cat.tr("form.iso"),
            (&mut f.iso_min, Field::IsoMin),
            (&mut f.iso_max, Field::IsoMax),
        );
        m.range_row(
            ui,
            cat.tr("form.f_number"),
            (&mut f.f_min, Field::FNumberMin),
            (&mut f.f_max, Field::FNumberMax),
        );
        m.range_row(
            ui,
            cat.tr("form.exposure"),
            (&mut f.exposure_min, Field::ExposureMin),
            (&mut f.exposure_max, Field::ExposureMax),
        );
        m.range_row(
            ui,
            cat.tr("form.focal"),
            (&mut f.focal_min, Field::FocalMin),
            (&mut f.focal_max, Field::FocalMax),
        );
        m.range_row(
            ui,
            cat.tr("form.size_mb"),
            (&mut f.size_mb_min, Field::SizeMbMin),
            (&mut f.size_mb_max, Field::SizeMbMax),
        );
        m.text_row(ui, cat.tr("form.min_mp"), &mut f.min_mp, Field::MinMegapixels);
        m.range_row(
            ui,
            cat.tr("form.duration"),
            (&mut f.duration_min, Field::DurationMin),
            (&mut f.duration_max, Field::DurationMax),
        );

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
    });
}

/// Path, errors only and the sort order.
fn bottom(lib: &mut Library, cat: &Catalog, m: &Marks, ui: &mut egui::Ui) {
    let f = &mut lib.form;
    form_grid(ui, "full_form_file", |ui| {
        m.text_row(ui, cat.tr("form.path"), &mut f.path_contains, Field::PathContains);

        ui.label("");
        ui.checkbox(&mut f.only_errors, cat.tr("form.only_errors"));
        ui.end_row();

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
    });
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
