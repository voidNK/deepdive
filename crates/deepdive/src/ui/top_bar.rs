//! The top bar: logo, free-text search, view switcher and the info button.

use eframe::egui::{self, vec2};

use super::index_status;
use crate::app::{App, View};
use crate::update::Phase;

const LOGO_SIZE: f32 = 28.0;
/// Room kept for the view switcher and the info button next to the search field.
const RIGHT_RESERVED: f32 = 410.0;

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.add(
            egui::Image::new(egui::include_image!("../../assets/logo.svg"))
                .fit_to_exact_size(vec2(LOGO_SIZE, LOGO_SIZE)),
        );
        ui.label(egui::RichText::new(app.cat.tr("app.name")).strong().size(18.0));
        if app.is_demo() {
            ui.label(
                egui::RichText::new(app.cat.tr("demo.badge"))
                    .strong()
                    .color(ui.visuals().warn_fg_color),
            );
        }
        if let Some(label) = update_label(app) {
            let button =
                egui::Button::new(egui::RichText::new(label).small().color(ui.visuals().hyperlink_color)).frame(false);
            if ui.add(button).on_hover_text(app.cat.tr("update.title")).clicked() {
                app.updater.open = true;
            }
        }
        ui.add_space(8.0);
        let width = (ui.available_width() - RIGHT_RESERVED - index_status::reserved_width(app)).max(160.0);
        ui.add(
            egui::TextEdit::singleline(&mut app.lib.form.text)
                .hint_text(app.cat.tr("top.search_hint"))
                .desired_width(width),
        );
        ui.add_space(8.0);
        index_status::show(app, ui);
        ui.add_space(8.0);
        ui.selectable_value(&mut app.view, View::Grid, app.cat.tr("view.grid"));
        ui.selectable_value(&mut app.view, View::List, app.cat.tr("view.list"));
        ui.selectable_value(&mut app.view, View::Map, app.cat.tr("view.map"));
        if gear_button(ui, app.view == View::Settings, app.cat.tr("view.settings")) {
            app.view = View::Settings;
        }
        if ui.button("i").on_hover_text(app.cat.tr("top.info")).clicked() {
            app.show_info = !app.show_info;
        }
    });
}

/// Edge length of the gear button.
const GEAR_SIZE: f32 = 26.0;

/// The settings button: a gear drawn with the painter (the stock fonts have no gear glyph). `label` is its accessible
/// name and tooltip. True when it was clicked.
fn gear_button(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(GEAR_SIZE, GEAR_SIZE), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&response, selected);
        let fill = if selected || response.hovered() {
            visuals.weak_bg_fill
        } else {
            egui::Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, visuals.corner_radius, fill);
        paint_gear(ui.painter(), rect.center(), GEAR_SIZE * 0.36, visuals.fg_stroke.color);
    }
    response.on_hover_text(label).clicked()
}

/// A gear: a ring with eight teeth.
fn paint_gear(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: egui::Color32) {
    const TEETH: usize = 8;
    let step = std::f32::consts::TAU / TEETH as f32;
    painter.circle_stroke(center, radius * 0.62, egui::Stroke::new(radius * 0.46, color));
    for i in 0..TEETH {
        let a = i as f32 * step;
        let at = |da: f32, r: f32| center + egui::Vec2::angled(a + da) * radius * r;
        painter.add(egui::Shape::convex_polygon(
            vec![at(-0.2, 0.7), at(-0.13, 1.0), at(0.13, 1.0), at(0.2, 0.7)],
            color,
            egui::Stroke::NONE,
        ));
    }
}

/// The text of the unobtrusive update button; none while no newer version is known.
fn update_label(app: &App) -> Option<String> {
    match &app.updater.phase {
        Phase::None => None,
        Phase::Available(r) | Phase::Installing(r, _) | Phase::Failed(r, _) | Phase::Installed(r) => {
            Some(app.cat.trf("update.available", &[("version", &r.version)]))
        }
    }
}
