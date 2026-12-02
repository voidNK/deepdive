//! Indexing in the top bar: compact progress with "Abbrechen" and "Jetzt indizieren", and the detail window with
//! the latest scan reports.

use deepdive_core::i18n::Catalog;
use eframe::egui::{self, Sense};

use crate::app::App;
use crate::engine::indexer::{IndexStatus, Phase};

/// Width kept in the top bar for the progress text while a job runs.
pub const PROGRESS_WIDTH: f32 = 330.0;
/// Width of the "Jetzt indizieren" button, kept free next to the search field.
pub const BUTTON_RESERVED: f32 = 130.0;

/// `3:07` or `1:02:03`.
fn clock(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// One line for the top bar: phase, `done/total` (with "≥" while the total still grows), files per second and the
/// estimated time left. `None` when nothing runs.
pub fn progress_text(cat: &Catalog, s: &IndexStatus) -> Option<String> {
    let base = match s.phase {
        Phase::Idle => return None,
        Phase::Cancelling => return Some(cat.tr("index.cancelling").to_string()),
        Phase::Scanning { seen } => cat.trf("index.scanning", &[("seen", &seen.to_string())]),
        Phase::Extracting => cat.trf(
            "index.extracting",
            &[("done", &s.done.to_string()), ("total", &s.total.to_string())],
        ),
        Phase::Thumbnails => cat.trf("index.thumbnails", &[("done", &s.done.to_string())]),
    };
    let mut parts = vec![base];
    if s.per_sec >= 0.1 {
        let rate = if s.per_sec >= 10.0 {
            format!("{:.0}", s.per_sec)
        } else {
            format!("{:.1}", s.per_sec)
        };
        parts.push(cat.trf("index.rate", &[("rate", &rate)]));
        if s.phase == Phase::Extracting && s.total > s.done {
            let left = ((s.total - s.done) as f64 / s.per_sec).ceil() as u64;
            parts.push(cat.trf("index.eta", &[("time", &clock(left))]));
        }
    }
    Some(parts.join(" · "))
}

/// Width of the "last run" summary shown while nothing runs.
const LAST_RUN_WIDTH: f32 = 300.0;

/// Summary of the finished run (counts of its scan reports), and whether something went wrong. `None` while a job
/// runs or before the first run.
fn last_run_text(app: &App, cat: &Catalog) -> Option<(String, bool)> {
    let s = app.index.status()?;
    if s.phase != Phase::Idle {
        return None;
    }
    if let Some(e) = &s.last_error {
        return Some((cat.trf("index.failed", &[("error", e)]), true));
    }
    if s.reports.is_empty() {
        return None;
    }
    let sum = |f: fn(&deepdive_core::index::ScanReport) -> u64| s.reports.iter().map(f).sum::<u64>().to_string();
    let errors = sum(|r| r.errors.len() as u64);
    let text = cat.trf(
        "index.last_run",
        &[
            ("new", &sum(|r| r.new)),
            ("changed", &sum(|r| r.changed)),
            ("deleted", &sum(|r| r.deleted)),
            ("errors", &errors),
        ],
    );
    Some((text, errors != "0"))
}

/// Pixels the top bar keeps free on the right for the indexing controls.
pub fn reserved_width(app: &App) -> f32 {
    if app.is_demo() {
        return 0.0;
    }
    BUTTON_RESERVED
        + if app.index.is_running() {
            PROGRESS_WIDTH + 80.0
        } else {
            if last_run_text(app, &app.cat).is_some() {
                LAST_RUN_WIDTH + 20.0
            } else {
                0.0
            }
        }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    if let Some(text) = app.index.status().and_then(|s| progress_text(&cat, s)) {
        ui.scope(|ui| {
            ui.set_max_width(PROGRESS_WIDTH);
            let label = ui.add(egui::Label::new(text).truncate().sense(Sense::click()));
            if label.on_hover_text(cat.tr("index.details_hint")).clicked() {
                {
                    let open = app.index.details_open();
                    app.index.set_details(!open);
                }
            }
        });
        if ui.button(cat.tr("common.cancel")).clicked() {
            app.index.cancel();
        }
    }
    if let Some((text, failed)) = last_run_text(app, &cat) {
        let color = if failed {
            ui.visuals().error_fg_color
        } else {
            ui.visuals().text_color()
        };
        ui.scope(|ui| {
            ui.set_max_width(LAST_RUN_WIDTH);
            let label = ui.add(
                egui::Label::new(egui::RichText::new(text).color(color))
                    .truncate()
                    .sense(Sense::click()),
            );
            if label.on_hover_text(cat.tr("index.details_hint")).clicked() {
                {
                    let open = app.index.details_open();
                    app.index.set_details(!open);
                }
            }
        });
    }
    if !app.is_demo() && ui.button(cat.tr("index.now")).clicked() {
        app.index.request_all = true;
    }
}

/// The window with the latest scan reports (opened by a click on the progress text).
pub fn details_window(app: &mut App, ctx: &egui::Context) {
    if !app.index.details_open() {
        return;
    }
    let cat = app.cat;
    let mut open = true;
    let mut close = false;
    egui::Window::new(cat.tr("index.details_title"))
        .open(&mut open)
        .default_width(420.0)
        .show(ctx, |ui| {
            let Some(status) = app.index.status() else { return };
            if let Some(e) = &status.last_error {
                ui.colored_label(ui.visuals().error_fg_color, cat.trf("index.failed", &[("error", e)]));
            }
            if status.history.is_empty() {
                ui.weak(cat.tr("index.no_reports"));
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for report in status.history.iter().rev() {
                    let name = app
                        .lib
                        .root(report.root)
                        .map_or_else(|| report.root.to_string(), |r| r.label.clone());
                    ui.label(egui::RichText::new(name).strong());
                    if !report.reachable {
                        ui.label(cat.tr("index.unreachable"));
                        continue;
                    }
                    ui.label(cat.trf(
                        "index.report",
                        &[
                            ("new", &report.new.to_string()),
                            ("changed", &report.changed.to_string()),
                            ("deleted", &report.deleted.to_string()),
                            ("errors", &report.errors.len().to_string()),
                        ],
                    ));
                    if report.deletions_withheld > 0 {
                        let count = report.deletions_withheld.to_string();
                        ui.label(cat.trf("index.report_withheld", &[("count", &count)]));
                    }
                    if !report.errors.is_empty() {
                        ui.collapsing(cat.tr("index.errors_title"), |ui| {
                            for path in &report.errors {
                                ui.label(egui::RichText::new(path).monospace());
                            }
                        });
                    }
                    ui.add_space(4.0);
                }
            });
            if ui.button(cat.tr("common.close")).clicked() {
                close = true;
            }
        });
    app.index.set_details(open && !close);
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::i18n::Lang;

    fn status(phase: Phase, done: u64, total: u64, per_sec: f64) -> IndexStatus {
        IndexStatus {
            phase,
            done,
            total,
            per_sec,
            started: None,
            withheld: Vec::new(),
            last_error: None,
            reports: Vec::new(),
            history: Vec::new(),
        }
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(7), "0:07");
        assert_eq!(clock(187), "3:07");
        assert_eq!(clock(3723), "1:02:03");
    }

    #[test]
    fn extracting_shows_a_lower_bound_rate_and_time_left() {
        let cat = Catalog::load(Lang::En);
        let text = progress_text(&cat, &status(Phase::Extracting, 100, 600, 50.0)).unwrap();
        assert!(text.contains("100 / ≥ 600"), "{text}");
        assert!(text.contains("50"), "{text}");
        assert!(text.contains("0:10"), "10 s left: {text}");
        assert!(progress_text(&cat, &status(Phase::Idle, 0, 0, 0.0)).is_none());
    }
}
