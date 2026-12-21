//! The settings view: general, indexing, tools, storage and info. Every change is saved at once (on a thread) and
//! reaches the indexer for its next run. Only draws and records; searching for the tools and the file dialogs run
//! on threads (see `crate::settings`).

use deepdive_core::config::ThemeChoice;
use deepdive_core::i18n::{Catalog, Lang};
use eframe::egui::{self, RichText};

use super::storage;
use crate::app::App;
use crate::settings::{Edited, INTERVALS, META_WORKERS, PickFor, THUMB_WORKERS, install_hint_key, parse_tile_url};
use deepdive_core::config::TILE_CACHE_MB;

const LABEL_WIDTH: f32 = 220.0;
const MAX_FIELD_WIDTH: f32 = 420.0;
/// Room kept next to a text field for a button ("Browse …") and the grid spacing.
const BESIDE_FIELD: f32 = 110.0;

/// The width of the page area, noted by [`show`] for the widths below.
fn page_width_id() -> egui::Id {
    egui::Id::NULL.with("settings-page-width")
}

fn page_width(ui: &egui::Ui) -> f32 {
    ui.data(|d| d.get_temp::<f32>(page_width_id())).unwrap_or(900.0)
}

/// The width of a text field: at most 420 px, less when the page is narrow.
pub(super) fn field_width(ui: &egui::Ui) -> f32 {
    (page_width(ui) - label_width(ui) - BESIDE_FIELD).clamp(120.0, MAX_FIELD_WIDTH)
}

/// The width of the label column: at most 220 px, less when the page is narrow.
fn label_width(ui: &egui::Ui) -> f32 {
    (page_width(ui) * 0.35).clamp(90.0, LABEL_WIDTH)
}

/// The pages of the settings view, in the order of the list on the left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsPage {
    #[default]
    General,
    Indexing,
    Map,
    Tools,
    Storage,
    Connections,
    Statistics,
    Info,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 8] = [
        Self::General,
        Self::Indexing,
        Self::Map,
        Self::Tools,
        Self::Storage,
        Self::Connections,
        Self::Statistics,
        Self::Info,
    ];

    /// The catalog key of the page's name (list label and page title).
    pub fn key(self) -> &'static str {
        match self {
            Self::General => "settings.general",
            Self::Indexing => "settings.indexing",
            Self::Map => "settings.map",
            Self::Tools => "settings.tools",
            Self::Storage => "settings.storage",
            Self::Connections => "settings.connections",
            Self::Statistics => "settings.statistics",
            Self::Info => "settings.info",
        }
    }
}

/// The list of pages takes a sixth of the width, between these limits.
const LIST_WIDTH: std::ops::RangeInclusive<f32> = 90.0..=160.0;

/// The whole view: the list of pages on the left, the chosen page (scrollable) on the right.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    app.ensure_ui_cjk(ui.ctx());
    let cat = app.cat;
    let height = ui.available_height();
    let list = (ui.available_width() / 6.0).clamp(*LIST_WIDTH.start(), *LIST_WIDTH.end());
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(list, height),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(list);
                for page in SettingsPage::ALL {
                    if ui
                        .selectable_label(app.settings_page == page, cat.tr(page.key()))
                        .clicked()
                    {
                        app.settings_page = page;
                    }
                }
            },
        );
        ui.separator();
        ui.vertical(|ui| {
            let width = ui.available_width();
            ui.data_mut(|d| d.insert_temp(page_width_id(), width));
            egui::ScrollArea::both()
                .id_salt("settings-page")
                .max_height(height)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.set_max_width(width.min(900.0));
                    match app.settings_page {
                        SettingsPage::General => general(app, ui),
                        SettingsPage::Indexing => indexing(app, ui),
                        SettingsPage::Map => map(app, ui),
                        SettingsPage::Tools => tools(app, ui),
                        SettingsPage::Storage => storage::show(app, ui),
                        SettingsPage::Connections => super::connections::show(app, ui),
                        SettingsPage::Statistics => super::statistics::show(app, ui),
                        SettingsPage::Info => info(app, ui),
                    }
                });
        });
    });
}

/// A section title with some room above it.
pub(super) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.heading(title);
    ui.separator();
}

/// A grid of label / control rows.
pub(super) fn rows(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .min_col_width(label_width(ui))
        .spacing([12.0, 8.0])
        .show(ui, add);
}

/// Which text fields were edited, and whether one was left, during one frame of a settings section.
#[derive(Default)]
pub(super) struct FieldEvents {
    edited: bool,
    left: bool,
}

impl FieldEvents {
    /// Takes note of what the user did with the field `response`.
    pub(super) fn note(&mut self, response: &egui::Response) {
        self.edited |= response.changed();
        self.left |= response.lost_focus();
    }

    /// Passes the events on: edits wait for the quiet time, leaving a field saves everything pending at once.
    pub(super) fn send(self, app: &mut App, what: Edited) {
        if self.edited {
            app.settings_text_edited(what, std::time::Instant::now());
        }
        if self.left {
            app.settings_fields_left();
        }
    }
}

/// A one-line text field named by the label `label` (for screen readers and tests).
pub(super) fn text_field(ui: &mut egui::Ui, text: &mut String, label: egui::Id, hint: &str) -> egui::Response {
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(hint)
            .desired_width(field_width(ui)),
    )
    .labelled_by(label)
}

fn general(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.general"));
    let current = app.cfg.language.as_deref().and_then(Lang::from_code);
    let mut language: Option<Option<Lang>> = None;
    let mut theme = app.cfg.theme;
    let mut changed = false;
    rows(ui, "settings-general", |ui| {
        let label = ui.label(cat.tr("settings.language")).id;
        let shown = current.map_or_else(
            || cat.tr("language.system").to_string(),
            |l| l.native_name().to_string(),
        );
        egui::ComboBox::from_id_salt("settings-language")
            .selected_text(shown)
            .width(240.0)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(current.is_none(), cat.tr("language.system"))
                    .clicked()
                {
                    language = Some(None);
                }
                for lang in Lang::ALL {
                    if ui.selectable_label(current == Some(lang), lang.native_name()).clicked() {
                        language = Some(Some(lang));
                    }
                }
            })
            .response
            .labelled_by(label);
        ui.end_row();

        ui.label(cat.tr("settings.theme"));
        ui.horizontal(|ui| {
            ui.selectable_value(&mut theme, ThemeChoice::System, cat.tr("theme.system"));
            ui.selectable_value(&mut theme, ThemeChoice::Light, cat.tr("theme.light"));
            ui.selectable_value(&mut theme, ThemeChoice::Dark, cat.tr("theme.dark"));
        });
        ui.end_row();

        let label = ui.label(cat.tr("settings.check_updates")).id;
        changed |= ui.checkbox(&mut app.cfg.check_updates, "").labelled_by(label).changed();
        ui.end_row();

        let label = ui.label(cat.tr("settings.edit_mode")).id;
        ui.vertical(|ui| {
            changed |= ui.checkbox(&mut app.cfg.edit_mode, "").labelled_by(label).changed();
            ui.add(egui::Label::new(egui::RichText::new(cat.tr("settings.edit_mode_hint")).weak()).wrap());
        });
        ui.end_row();

        let label = ui.label(cat.tr("settings.space_stars")).id;
        egui::ComboBox::from_id_salt("settings-space-stars")
            .selected_text(app.cfg.space_stars.to_string())
            .width(80.0)
            .show_ui(ui, |ui| {
                for n in 1..=5u8 {
                    changed |= ui
                        .selectable_value(&mut app.cfg.space_stars, n, n.to_string())
                        .changed();
                }
            })
            .response
            .labelled_by(label);
        ui.end_row();
    });
    let ctx = ui.ctx().clone();
    if let Some(choice) = language
        && choice != current
    {
        app.set_language(choice.map(|l| l.code().to_string()), &ctx);
    }
    if theme != app.cfg.theme {
        app.set_theme(theme, &ctx);
    } else if changed {
        app.save_config();
    }
}

fn map(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.map"));
    let mut changed = false;
    let mut url = FieldEvents::default();
    let mut clear = false;
    let invalid = parse_tile_url(&app.settings.tile_url).is_none();
    let clearing = app.settings.clearing();
    // demo mode never fetches tiles: the map section is shown but locked
    ui.add_enabled_ui(!app.is_demo(), |ui| {
        rows(ui, "settings-map", |ui| {
            let label = ui.label(cat.tr("settings.map.enabled")).id;
            changed |= ui.checkbox(&mut app.cfg.map_enabled, "").labelled_by(label).changed();
            ui.end_row();

            let label = ui.label(cat.tr("settings.map.tile_url")).id;
            ui.vertical(|ui| {
                let edit = egui::TextEdit::singleline(&mut app.settings.tile_url).desired_width(field_width(ui));
                let edit = if invalid {
                    edit.text_color(ui.visuals().error_fg_color)
                } else {
                    edit
                };
                url.note(&ui.add(edit).labelled_by(label));
                if invalid {
                    ui.colored_label(ui.visuals().error_fg_color, cat.tr("settings.map.tile_url_invalid"));
                }
            });
            ui.end_row();

            let label = ui.label(cat.tr("settings.map.cache_mb")).id;
            let before = app.cfg.tile_cache_mb;
            ui.add(
                egui::DragValue::new(&mut app.cfg.tile_cache_mb)
                    .range(TILE_CACHE_MB)
                    .suffix(" MB"),
            )
            .labelled_by(label);
            app.cfg.tile_cache_mb = app
                .cfg
                .tile_cache_mb
                .clamp(*TILE_CACHE_MB.start(), *TILE_CACHE_MB.end());
            changed |= app.cfg.tile_cache_mb != before;
            ui.end_row();

            ui.label("");
            clear = ui
                .add_enabled(!clearing, egui::Button::new(cat.tr("settings.map.clear")))
                .clicked();
            ui.end_row();
        });
    });
    ui.weak(cat.tr("settings.map.hint"));
    if let Some(error) = &app.settings.clear_error {
        ui.colored_label(
            ui.visuals().error_fg_color,
            cat.trf("action.failed", &[("error", error)]),
        );
    }
    if clear {
        app.settings.clear_tile_cache();
    }
    url.send(app, Edited::TILE_URL);
    if changed {
        app.settings_changed();
    }
}

fn interval_text(cat: &Catalog, hours: Option<u32>) -> String {
    match hours {
        None => cat.tr("settings.interval.off").to_string(),
        Some(h) => cat.trf("settings.interval.hours", &[("hours", &h.to_string())]),
    }
}

fn indexing(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.indexing"));
    let mut changed = false;
    let mut fields = FieldEvents::default();
    rows(ui, "settings-indexing", |ui| {
        let label = ui.label(cat.tr("settings.scan_on_start")).id;
        changed |= ui.checkbox(&mut app.cfg.scan_on_start, "").labelled_by(label).changed();
        ui.end_row();

        let label = ui.label(cat.tr("settings.interval")).id;
        let mut hours = app.cfg.scan_interval_hours;
        egui::ComboBox::from_id_salt("settings-interval")
            .selected_text(interval_text(&cat, hours))
            .show_ui(ui, |ui| {
                for choice in INTERVALS {
                    ui.selectable_value(&mut hours, choice, interval_text(&cat, choice));
                }
            })
            .response
            .labelled_by(label);
        if hours != app.cfg.scan_interval_hours {
            app.cfg.scan_interval_hours = hours;
            changed = true;
        }
        ui.end_row();

        let label = ui.label(cat.tr("settings.meta_workers")).id;
        changed |= ui
            .add(egui::Slider::new(&mut app.cfg.meta_workers, META_WORKERS))
            .labelled_by(label)
            .changed();
        ui.end_row();

        let label = ui.label(cat.tr("settings.thumb_workers")).id;
        changed |= ui
            .add(egui::Slider::new(&mut app.cfg.thumb_workers, THUMB_WORKERS))
            .labelled_by(label)
            .changed();
        ui.end_row();

        let hint = cat.tr("settings.exts_hint");
        let label = ui.label(cat.tr("settings.image_exts")).id;
        fields.note(&text_field(ui, &mut app.settings.image_exts, label, hint));
        ui.end_row();

        let label = ui.label(cat.tr("settings.video_exts")).id;
        fields.note(&text_field(ui, &mut app.settings.video_exts, label, hint));
        ui.end_row();

        let label = ui.label(cat.tr("settings.excludes")).id;
        fields.note(
            &ui.add(
                egui::TextEdit::multiline(&mut app.settings.excludes)
                    .desired_rows(4)
                    .desired_width(field_width(ui)),
            )
            .labelled_by(label),
        );
        ui.end_row();
    });
    ui.weak(cat.tr("settings.next_run"));
    fields.send(app, Edited::INDEXING);
    if changed {
        app.settings_changed();
    }
}

fn tools(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.tools"));
    let mut edited = FieldEvents::default();
    let mut pick = None;
    let found = app.settings.tools.clone();
    let detecting = app.settings.detecting();
    rows(ui, "settings-tools", |ui| {
        for (what, key) in [
            (PickFor::Ffprobe, "settings.ffprobe"),
            (PickFor::Ffmpeg, "settings.ffmpeg"),
        ] {
            let label = ui.label(cat.tr(key)).id;
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let text = if what == PickFor::Ffprobe {
                        &mut app.settings.ffprobe
                    } else {
                        &mut app.settings.ffmpeg
                    };
                    edited.note(&text_field(ui, text, label, cat.tr("settings.path_auto")));
                    if ui.button(cat.tr("common.browse")).clicked() {
                        pick = Some(what);
                    }
                });
                let path = found.as_ref().and_then(|f| {
                    if what == PickFor::Ffprobe {
                        f.ffprobe.clone()
                    } else {
                        f.ffmpeg.clone()
                    }
                });
                if detecting {
                    ui.weak(cat.tr("settings.detecting"));
                } else if let Some(path) = path {
                    ui.label(cat.trf("settings.found", &[("path", &path.display().to_string())]));
                } else if found.is_some() {
                    ui.colored_label(ui.visuals().warn_fg_color, cat.tr("settings.not_found"));
                }
            });
            ui.end_row();
        }
    });
    let mut detect = false;
    ui.horizontal(|ui| {
        detect = ui
            .add_enabled(!detecting, egui::Button::new(cat.tr("settings.detect")))
            .clicked();
        let ffmpeg_found = found.as_ref().is_some_and(|f| f.ffmpeg.is_some());
        if ffmpeg_found
            && ui
                .add_enabled(app.engine.is_some(), egui::Button::new(cat.tr("settings.requeue")))
                .clicked()
        {
            app.requeue_thumbs();
        }
    });
    if found
        .as_ref()
        .is_some_and(|f| f.ffprobe.is_none() || f.ffmpeg.is_none())
    {
        ui.label(cat.tr(install_hint_key()));
    }
    ui.weak(cat.tr("settings.ffmpeg_license"));
    if let Some(what) = pick {
        app.settings.pick(what);
    }
    edited.send(app, Edited::TOOLS);
    if detect {
        app.tools_changed();
    }
}

fn info(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.info"));
    ui.label(RichText::new(cat.trf("info.version", &[("version", deepdive_core::VERSION)])).strong());
    ui.label(cat.tr("settings.license"));
    if ui.button(cat.tr("settings.about")).clicked() {
        app.show_info = true;
    }
}
