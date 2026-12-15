//! The top bar: logo, free-text search, and view switcher.

use eframe::egui::{self, vec2};

use super::index_status;
use crate::app::{App, View};
use crate::update::Phase;

const LOGO_SIZE: f32 = 28.0;
/// The search field never gets narrower than this.
const MIN_SEARCH_WIDTH: f32 = 160.0;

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
        // Right to left: the settings button hugs the right edge, the search field takes whatever is left. Widgets are
        // added in reverse, so that they read search, indexing, grid, list, map, settings from left to right.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if gear_button(ui, app.view == View::Settings, app.cat.tr("view.settings")) {
                app.view = View::Settings;
            }
            ui.selectable_value(&mut app.view, View::Map, app.cat.tr("view.map"));
            ui.selectable_value(&mut app.view, View::List, app.cat.tr("view.list"));
            ui.selectable_value(&mut app.view, View::Grid, app.cat.tr("view.grid"));
            ui.add_space(8.0);
            // the indexing controls keep their own left-to-right order
            ui.horizontal(|ui| index_status::show(app, ui));
            ui.add_space(8.0);
            ui.add(
                egui::TextEdit::singleline(&mut app.lib.form.text)
                    .hint_text(app.cat.tr("top.search_hint"))
                    .desired_width(ui.available_width().max(MIN_SEARCH_WIDTH)),
            );
        });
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

/// The gear's proportions, as shares of its outer radius: the ring's centre line and width, where the teeth start
/// (inside the ring, so they join it) and their half widths in radians at foot and tip.
const RING_RADIUS: f32 = 0.5;
const RING_WIDTH: f32 = 0.36;
const TOOTH_FOOT: f32 = 0.6;
const TOOTH_FOOT_HALF: f32 = 0.3;
const TOOTH_TIP_HALF: f32 = 0.2;
const TEETH: usize = 8;

/// A gear: a ring with eight teeth that stand well clear of it, so they still read as teeth at 26 points.
fn paint_gear(painter: &egui::Painter, center: egui::Pos2, radius: f32, color: egui::Color32) {
    painter.circle_stroke(
        center,
        radius * RING_RADIUS,
        egui::Stroke::new(radius * RING_WIDTH, color),
    );
    for tooth in gear_teeth(center, radius) {
        painter.add(egui::Shape::convex_polygon(tooth.to_vec(), color, egui::Stroke::NONE));
    }
}

/// The corners of the gear's teeth, from the foot inside the ring out to the tip at `radius`.
fn gear_teeth(center: egui::Pos2, radius: f32) -> impl Iterator<Item = [egui::Pos2; 4]> {
    let step = std::f32::consts::TAU / TEETH as f32;
    (0..TEETH).map(move |i| {
        let a = i as f32 * step;
        let at = |da: f32, r: f32| center + egui::Vec2::angled(a + da) * radius * r;
        [
            at(-TOOTH_FOOT_HALF, TOOTH_FOOT),
            at(-TOOTH_TIP_HALF, 1.0),
            at(TOOTH_TIP_HALF, 1.0),
            at(TOOTH_FOOT_HALF, TOOTH_FOOT),
        ]
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gear_teeth_stand_clear_of_the_ring_and_join_it() {
        let ring_outer = RING_RADIUS + RING_WIDTH / 2.0;
        let ring_inner = RING_RADIUS - RING_WIDTH / 2.0;
        // a quarter of the radius out: at the button's 9 points that is over 2 points of tooth
        assert!(1.0 - ring_outer >= 0.25, "the teeth would vanish into the ring");
        assert!(
            TOOTH_FOOT > ring_inner && TOOTH_FOOT < ring_outer,
            "the teeth would float off the ring"
        );
        let gap = std::f32::consts::TAU / TEETH as f32 - 2.0 * TOOTH_TIP_HALF;
        assert!(gap >= 2.0 * TOOTH_TIP_HALF * 0.75, "the tips would run together");

        let center = egui::pos2(10.0, 10.0);
        let teeth: Vec<_> = gear_teeth(center, 9.0).collect();
        assert_eq!(teeth.len(), TEETH);
        for tooth in teeth {
            let reach = tooth.iter().map(|p| p.distance(center)).fold(0.0, f32::max);
            assert!((reach - 9.0).abs() < 1e-3, "every tip reaches the full radius");
        }
    }
}
