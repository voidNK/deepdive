//! Screens shown while there is no open index: opening, password dialog, error, and the settings reached from them.

use eframe::egui::{self, Align, Layout};

use super::SettingsPage;
use crate::app::{App, View};
use crate::startup::{REASON_REJECTED, StoreState};

/// Centres a column of content in the window.
fn centered(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default().show(ui, |ui| {
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.add_space(ui.available_height() * 0.25);
            add(ui);
        });
    });
}

pub fn opening(app: &mut App, ui: &mut egui::Ui) {
    centered(ui, |ui| {
        ui.spinner();
        ui.add_space(8.0);
        match app.demo_percent() {
            Some(percent) => ui.label(app.cat.trf("demo.building", &[("percent", &percent.to_string())])),
            None => ui.label(app.cat.tr("store.opening")),
        };
    });
}

pub fn password(app: &mut App, ui: &mut egui::Ui) {
    let StoreState::NeedsPassword { reason, keychain_error } = &app.state else {
        return;
    };
    let rejected = reason == REASON_REJECTED;
    let keychain_error = keychain_error.clone();
    let pg = app.cfg.postgres.clone().unwrap_or_default();
    let mut connect = false;
    let mut use_sqlite = false;
    centered(ui, |ui| {
        ui.heading(app.cat.tr("password.title"));
        ui.add_space(8.0);
        let port = pg.port.to_string();
        ui.label(app.cat.trf(
            "password.prompt",
            &[("user", &pg.user), ("host", &pg.host), ("port", &port)],
        ));
        if rejected {
            ui.colored_label(ui.visuals().error_fg_color, app.cat.tr("password.rejected"));
        }
        ui.add_space(8.0);
        let field = ui.add(
            egui::TextEdit::singleline(&mut app.password_input)
                .password(true)
                .hint_text(app.cat.tr("password.field"))
                .desired_width(280.0),
        );
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            connect = true;
        }
        ui.add_enabled(
            keychain_error.is_none(),
            egui::Checkbox::new(&mut app.save_to_keychain, app.cat.tr("password.save_keychain")),
        );
        if let Some(error) = &keychain_error {
            ui.weak(app.cat.trf("password.keychain_unavailable", &[("error", error)]));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui.button(app.cat.tr("password.connect")).clicked() {
                connect = true;
            }
            if ui.button(app.cat.tr("error.use_sqlite")).clicked() {
                use_sqlite = true;
            }
        });
    });
    if connect {
        app.submit_password();
    } else if use_sqlite {
        app.use_local_sqlite();
    }
}

pub fn failed(app: &mut App, ui: &mut egui::Ui) {
    let StoreState::Failed(message) = &app.state else {
        return;
    };
    let message = message.clone();
    let mut retry = false;
    let mut settings = false;
    let mut use_sqlite = false;
    centered(ui, |ui| {
        ui.heading(app.cat.tr("error.title"));
        ui.add_space(8.0);
        ui.colored_label(ui.visuals().error_fg_color, message);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            retry = ui.button(app.cat.tr("common.retry")).clicked();
            settings = ui.button(app.cat.tr("view.settings")).clicked();
            use_sqlite = ui.button(app.cat.tr("error.use_sqlite")).clicked();
        });
    });
    if retry {
        app.reopen();
    } else if settings {
        app.view = View::Settings;
        app.settings_page = SettingsPage::Storage;
    } else if use_sqlite {
        app.use_local_sqlite();
    }
}

/// The settings reached from the error or password screen: everything but moving the index works here, so another
/// store can be chosen when the configured one cannot be opened.
pub fn settings_without_store(app: &mut App, ui: &mut egui::Ui) {
    let mut back = false;
    egui::CentralPanel::default().show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.heading(app.cat.tr("view.settings"));
            back = ui.button(app.cat.tr("common.close")).clicked();
        });
        ui.separator();
        super::settings::show(app, ui);
    });
    if back {
        app.view = View::Grid;
    }
}
