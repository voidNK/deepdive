//! The user interface. Code in here only draws and records what the user did; it never touches the index store,
//! the file system or the network (enforced by a source test in `tests/ui.rs`).

mod connections;
pub use connections::secret_edit_id;
pub(crate) mod details;
mod dialogs;
mod edit;
mod edit_batch;
mod filters;
mod index_status;
mod lightbox;
mod map;
mod marks;
mod results;
mod screens;
mod settings;
pub(crate) use settings::SettingsPage;
mod sidebar;
mod statistics;
mod storage;
mod top_bar;

use eframe::egui::{self, Frame, Margin};

use crate::app::{App, View};
use crate::startup::StoreState;

const LEFT_WIDTH: f32 = 280.0;
const RIGHT_WIDTH: f32 = 340.0;
const COLLAPSED_WIDTH: f32 = 30.0;

/// Draws one frame: the library layout once the index is open, otherwise the screen for its state.
pub fn show(app: &mut App, ui: &mut egui::Ui) {
    if !(app.view == View::Settings && app.settings_page == SettingsPage::Connections) {
        // left the page (also while typing in a hidden field): egui forgets what was typed there
        connections::forget_secret_edits(ui.ctx());
        app.settings.connections.smtp.input.clear();
        app.settings.connections.anthropic.input.clear();
        app.settings.connections.forget_unavailable();
    }
    match &app.state {
        StoreState::Ready(_) => library(app, ui),
        _ if app.view == View::Settings => screens::settings_without_store(app, ui),
        StoreState::Opening => screens::opening(app, ui),
        StoreState::NeedsPassword { .. } => screens::password(app, ui),
        StoreState::Failed(_) => screens::failed(app, ui),
    }
    dialogs::info(app, ui.ctx());
    dialogs::update(app, ui.ctx());
    storage::dialogs(app, ui.ctx());
    if matches!(app.state, StoreState::Ready(_)) {
        index_status::details_window(app, ui.ctx());
    }
    if matches!(app.state, StoreState::Ready(_)) {
        dialogs::show(app, ui.ctx());
    }
    if matches!(app.state, StoreState::Ready(_)) {
        lightbox::show(app, ui.ctx());
    }
    if matches!(app.state, StoreState::Ready(_)) {
        edit::show(app, ui.ctx());
        edit_batch::show(app, ui.ctx());
    }
}

/// Layout "Bibliothek": top bar, collapsible left and right columns, results in the centre.
fn library(app: &mut App, ui: &mut egui::Ui) {
    egui::Panel::top("top").show(ui, |ui| top_bar::show(app, ui));

    if app.left_open {
        egui::Panel::left("left")
            .exact_size(LEFT_WIDTH)
            .resizable(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(app.cat.tr("panel.left.title"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if arrow_button(ui, true, app.cat.tr("panel.left.collapse")).clicked() {
                            app.left_open = false;
                        }
                    });
                });
                ui.separator();
                sidebar::show(app, ui);
            });
    } else {
        egui::Panel::left("left_collapsed")
            .exact_size(COLLAPSED_WIDTH)
            .resizable(false)
            .show(ui, |ui| {
                if arrow_button(ui, false, app.cat.tr("panel.left.expand")).clicked() {
                    app.left_open = true;
                }
            });
    }

    if app.right_open {
        egui::Panel::right("details")
            .exact_size(RIGHT_WIDTH)
            .resizable(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if arrow_button(ui, false, app.cat.tr("panel.right.collapse")).clicked() {
                        app.right_open = false;
                    }
                    ui.heading(app.cat.tr("panel.right.title"));
                });
                ui.separator();
                details::show(app, ui);
            });
    } else {
        egui::Panel::right("details_collapsed")
            .exact_size(COLLAPSED_WIDTH)
            .resizable(false)
            .show(ui, |ui| {
                if arrow_button(ui, true, app.cat.tr("panel.right.expand")).clicked() {
                    app.right_open = true;
                }
            });
    }

    egui::CentralPanel::default()
        .frame(Frame::central_panel(ui.style()).inner_margin(Margin::same(12)))
        .show(ui, |ui| {
            let title = match app.view {
                View::Settings => "view.settings",
                View::Map => "view.map",
                View::Grid | View::List => "panel.center.title",
            };
            ui.heading(app.cat.tr(title));
            ui.separator();
            if app.view == View::Settings {
                settings::show(app, ui);
            } else if app.view == View::Map {
                map::show(app, ui);
            } else {
                filters::show(app, ui);
                results::show(app, ui);
            }
        });
}

/// A small button with a triangle pointing left or right. Drawn with the painter because the default fonts have
/// no ◀ ▶ glyphs; the localised `label` is both the accessible name and the tooltip.
fn arrow_button(ui: &mut egui::Ui, points_left: bool, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let visuals = ui.style().interact(&response);
    ui.painter().rect(
        rect,
        visuals.corner_radius,
        visuals.weak_bg_fill,
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let (tip, base) = if points_left { (-4.0, 4.0) } else { (4.0, -4.0) };
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            c + egui::vec2(tip, 0.0),
            c + egui::vec2(base, -6.0),
            c + egui::vec2(base, 6.0),
        ],
        visuals.fg_stroke.color,
        egui::Stroke::NONE,
    ));
    response.on_hover_text(label)
}
