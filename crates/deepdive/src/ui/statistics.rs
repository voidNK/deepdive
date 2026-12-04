//! The statistics page of the settings: numbers about the index, asked once when the page opens (see
//! `Library::stats_opened`) and again on "Refresh". Only draws.

use deepdive_core::config::Backend;
use deepdive_core::i18n::Catalog;
use deepdive_core::store::IndexStats;
use eframe::egui;

use super::details::{fmt_mtime, fmt_size};
use super::settings::{rows, section};
use super::sidebar::status_key;
use crate::app::App;
use crate::results::group_thousands;

/// Shown where a number is not known.
const DASH: &str = "\u{2013}";

fn num(cat: &Catalog, n: u64) -> String {
    group_thousands(n, cat.tr("num.thousands_sep"))
}

fn size(cat: &Catalog, bytes: Option<u64>) -> String {
    bytes.map_or_else(|| DASH.to_string(), |b| fmt_size(b, cat))
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.statistics"));
    if app.engine.is_none() {
        ui.label(cat.tr("stats.no_index"));
        return;
    }
    let loading = app.lib.stats_loading();
    let mut refresh = false;
    ui.horizontal(|ui| {
        refresh = ui
            .add_enabled(
                !loading && app.engine.is_some(),
                egui::Button::new(cat.tr("stats.refresh")),
            )
            .clicked();
        if loading {
            ui.weak(cat.tr("stats.loading"));
        }
    });
    if app.index.is_running() {
        ui.weak(cat.tr("stats.partial"));
    }
    ui.add_space(6.0);
    match app.lib.stats.clone() {
        Some(Ok(stats)) => numbers(app, ui, &stats),
        Some(Err(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, cat.trf("stats.failed", &[("error", &e)]));
        }
        None => {}
    }
    ui.add_space(10.0);
    by_root(app, ui);
    if refresh {
        app.lib.request_stats();
        app.settings.measure_cache();
    }
}

fn numbers(app: &App, ui: &mut egui::Ui, s: &IndexStats) {
    let cat = &app.cat;
    let kind = match app.cfg.backend {
        Backend::Postgres => "PostgreSQL",
        _ => "SQLite",
    };
    let cache = if app.settings.measuring_cache() && app.settings.cache_bytes.is_none() {
        "\u{2026}".to_string()
    } else {
        size(cat, app.settings.cache_bytes)
    };
    let lines: [(&str, String); 13] = [
        ("stats.database", kind.to_string()),
        ("stats.db_size", size(cat, s.db_bytes)),
        ("stats.files", num(cat, s.files)),
        ("stats.photos", num(cat, s.photos)),
        ("stats.videos", num(cat, s.videos)),
        ("stats.errors", num(cat, s.with_errors)),
        ("stats.meta_pending", num(cat, s.meta_pending)),
        ("stats.gps", num(cat, s.with_gps)),
        ("stats.thumbs", num(cat, s.thumbs)),
        ("stats.thumbs_pending", num(cat, s.thumbs_pending)),
        ("stats.thumb_bytes", size(cat, s.thumb_bytes)),
        ("stats.map_cache", cache),
        ("stats.last_run", last_run(app)),
    ];
    rows(ui, "settings-statistics", |ui| {
        for (key, value) in lines {
            ui.label(cat.tr(key));
            ui.label(value);
            ui.end_row();
        }
    });
}

/// The newest `last_scan_at` of all folders.
fn last_run(app: &App) -> String {
    match app.lib.roots.iter().filter_map(|r| r.last_scan_at).max() {
        Some(t) => fmt_mtime(t),
        None => app.cat.tr("root.never_indexed").to_string(),
    }
}

/// One row per folder (root): name, status, files, last scan.
fn by_root(app: &App, ui: &mut egui::Ui) {
    let cat = &app.cat;
    ui.label(egui::RichText::new(cat.tr("stats.by_root")).strong());
    if app.lib.roots.is_empty() {
        return;
    }
    egui::Grid::new("settings-statistics-roots")
        .num_columns(4)
        .spacing([16.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            for key in [
                "stats.col.name",
                "stats.col.status",
                "stats.col.files",
                "stats.col.scan",
            ] {
                ui.label(egui::RichText::new(cat.tr(key)).weak());
            }
            ui.end_row();
            for root in &app.lib.roots {
                ui.label(&root.label);
                ui.label(cat.tr(status_key(root.status)));
                ui.label(num(cat, root.file_count));
                ui.label(
                    root.last_scan_at
                        .map(fmt_mtime)
                        .unwrap_or_else(|| cat.tr("root.never_indexed").to_string()),
                );
                ui.end_row();
            }
        });
}
