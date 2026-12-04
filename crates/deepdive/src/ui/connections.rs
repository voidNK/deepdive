//! The Connections page of the settings: mail (SMTP), Ollama and Anthropic. Only draws and records; the keychain
//! and the checks are behind `App` methods (`crate::settings::ConnectionsForm`). Nothing here reaches the network:
//! a check starts only on a click of "Verbindung prüfen".

use eframe::egui::{self, RichText};

use super::settings::{FieldEvents, field_width, rows, section, text_field};
use crate::app::App;
use crate::connections::Model;
use crate::settings::{
    CheckSlot, Edited, MAIL_SECURITIES, SecretKind, SecretSlot, SecretStatus, failure_text, model_missing,
    parse_ollama_url, parse_port, security_key,
};
use deepdive_core::config::MailSecurity;
use deepdive_core::i18n::Catalog;

/// What the user did on the page in one frame; carried out after drawing.
#[derive(Default)]
struct Actions {
    store: Vec<SecretKind>,
    remove: Option<SecretKind>,
    save: bool,
    security: Option<MailSecurity>,
    ollama_model: Option<String>,
    anthropic_model: Option<String>,
    check_mail: bool,
    check_ollama: bool,
    check_anthropic: bool,
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.connections"));
    if app.is_demo() {
        // demo mode: no network and no keychain
        ui.weak(cat.tr("demo.locked"));
        ui.add_enabled_ui(false, |ui| blocks(app, ui));
        return;
    }
    app.connections_shown();
    ui.weak(cat.tr("conn.hint"));
    blocks(app, ui);
}

fn blocks(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    let mut fields = FieldEvents::default();
    let mut act = Actions::default();
    mail(app, ui, &cat, &mut fields, &mut act);
    ollama(app, ui, &cat, &mut fields, &mut act);
    anthropic(app, ui, &cat, &mut act);
    // leaving a field (also by a click on a button of the page) takes everything over first
    fields.send(app, Edited::CONNECTIONS);
    for kind in act.store {
        app.store_secret(kind);
    }
    if act.save {
        app.settings_fields_left();
    }
    if let Some(kind) = act.remove {
        app.remove_secret(kind);
    }
    if let Some(security) = act.security {
        app.set_mail_security(security);
    }
    if let Some(model) = act.ollama_model {
        app.set_ollama_model(model);
    }
    if let Some(model) = act.anthropic_model {
        app.set_anthropic_model(model);
    }
    if act.check_mail {
        app.check_mail();
    }
    if act.check_ollama {
        app.check_ollama();
    }
    if act.check_anthropic {
        app.check_anthropic();
    }
}

fn block_title(ui: &mut egui::Ui, title: &str) {
    ui.add_space(16.0);
    ui.label(RichText::new(title).strong().size(16.0));
    ui.add_space(4.0);
}

fn mail(app: &mut App, ui: &mut egui::Ui, cat: &Catalog, fields: &mut FieldEvents, act: &mut Actions) {
    block_title(ui, cat.tr("conn.mail"));
    let security = app.cfg.mail.security;
    let form = &mut app.settings.connections;
    let port_ok = parse_port(&form.mail_port).is_some();
    rows(ui, "settings-mail", |ui| {
        let label = ui.label(cat.tr("conn.mail.host")).id;
        fields.note(&text_field(ui, &mut form.mail_host, label, ""));
        ui.end_row();

        let label = ui.label(cat.tr("conn.mail.port")).id;
        ui.vertical(|ui| {
            fields.note(&text_field(ui, &mut form.mail_port, label, ""));
            if !port_ok {
                ui.colored_label(ui.visuals().error_fg_color, cat.tr("conn.mail.port_invalid"));
            }
        });
        ui.end_row();

        ui.label(cat.tr("conn.mail.security"));
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                for choice in MAIL_SECURITIES {
                    if ui
                        .selectable_label(security == choice, cat.tr(security_key(choice)))
                        .clicked()
                        && security != choice
                    {
                        act.security = Some(choice);
                    }
                }
            });
            if act.security.unwrap_or(security) == MailSecurity::None {
                ui.colored_label(ui.visuals().warn_fg_color, cat.tr("conn.mail.none_warning"));
            }
        });
        ui.end_row();

        let label = ui.label(cat.tr("conn.mail.user")).id;
        fields.note(&text_field(ui, &mut form.mail_user, label, ""));
        ui.end_row();

        let label = ui.label(cat.tr("conn.mail.password")).id;
        secret_field(ui, cat, &mut form.smtp, label, SecretKind::Smtp, act);
        ui.end_row();

        let label = ui.label(cat.tr("conn.mail.from_address")).id;
        fields.note(&text_field(ui, &mut form.mail_from_address, label, ""));
        ui.end_row();

        let label = ui.label(cat.tr("conn.mail.from_name")).id;
        fields.note(&text_field(ui, &mut form.mail_from_name, label, ""));
        ui.end_row();
    });
    let can_check = port_ok && !form.mail_host.trim().is_empty();
    act.check_mail = buttons(ui, cat, &form.mail_check, can_check, act);
    result_line(ui, cat, &form.mail_check, |_| cat.tr("conn.ok.mail").to_string());
}

fn ollama(app: &mut App, ui: &mut egui::Ui, cat: &Catalog, fields: &mut FieldEvents, act: &mut Actions) {
    block_title(ui, cat.tr("conn.ollama"));
    let saved = app.cfg.ollama.model.clone();
    let form = &mut app.settings.connections;
    let url_ok = parse_ollama_url(&form.ollama_url).is_some();
    rows(ui, "settings-ollama", |ui| {
        let label = ui.label(cat.tr("conn.ollama.url")).id;
        ui.vertical(|ui| {
            let edit = egui::TextEdit::singleline(&mut form.ollama_url).desired_width(field_width(ui));
            let edit = if url_ok {
                edit
            } else {
                edit.text_color(ui.visuals().error_fg_color)
            };
            fields.note(&ui.add(edit).labelled_by(label));
            if !url_ok {
                ui.colored_label(ui.visuals().error_fg_color, cat.tr("conn.ollama.url_invalid"));
            }
        });
        ui.end_row();

        let label = ui.label(cat.tr("conn.model")).id;
        act.ollama_model = model_choice(
            ui,
            cat,
            "settings-ollama-model",
            &saved,
            form.ollama_models.as_deref(),
            label,
        );
        ui.end_row();
    });
    act.check_ollama = buttons(ui, cat, &form.ollama_check, url_ok, act);
    result_line(ui, cat, &form.ollama_check, |n| {
        cat.trf("conn.ok.models", &[("count", &n.to_string())])
    });
}

fn anthropic(app: &mut App, ui: &mut egui::Ui, cat: &Catalog, act: &mut Actions) {
    block_title(ui, cat.tr("conn.anthropic"));
    let saved = app.cfg.anthropic.model.clone();
    let form = &mut app.settings.connections;
    rows(ui, "settings-anthropic", |ui| {
        let label = ui.label(cat.tr("conn.anthropic.key")).id;
        secret_field(ui, cat, &mut form.anthropic, label, SecretKind::Anthropic, act);
        ui.end_row();

        let label = ui.label(cat.tr("conn.model")).id;
        act.anthropic_model = model_choice(
            ui,
            cat,
            "settings-anthropic-model",
            &saved,
            form.anthropic_models.as_deref(),
            label,
        );
        ui.end_row();
    });
    act.check_anthropic = buttons(ui, cat, &form.anthropic_check, true, act);
    result_line(ui, cat, &form.anthropic_check, |n| {
        cat.trf("conn.ok.models", &[("count", &n.to_string())])
    });
}

/// The fixed egui id of the hidden field of `kind`. egui keeps the text of a field (and its undo history) in its
/// memory between frames, password fields too; that state is dropped as soon as the field is not being typed in.
pub fn secret_edit_id(kind: SecretKind) -> egui::Id {
    egui::Id::NULL.with(("deepdive-secret-field", kind.account()))
}

/// Drops what egui remembers of the hidden fields (text, undo history), so a typed secret does not stay in memory
/// and "Ersetzen" cannot bring the old one back with undo.
pub(crate) fn forget_secret_edits(ctx: &egui::Context) {
    ctx.data_mut(|d| {
        for kind in [SecretKind::Smtp, SecretKind::Anthropic] {
            d.remove::<egui::text_edit::TextEditState>(secret_edit_id(kind));
        }
    });
}

/// The hidden field of a password or key. A stored secret is never shown again: only "gespeichert" with
/// "Ersetzen" and "Entfernen". Without a usable keychain the field is locked and says why.
fn secret_field(
    ui: &mut egui::Ui,
    cat: &Catalog,
    slot: &mut SecretSlot,
    label: egui::Id,
    kind: SecretKind,
    act: &mut Actions,
) {
    let id = secret_edit_id(kind);
    let mut typing = false;
    match &slot.status {
        SecretStatus::Unknown => {
            ui.weak(cat.tr("conn.secret.loading"));
        }
        status @ (SecretStatus::Unavailable(_) | SecretStatus::NotRemoved) => {
            let message = match status {
                SecretStatus::Unavailable(error) => cat.trf("conn.secret.unavailable", &[("error", error)]),
                _ => cat.tr("conn.secret.not_removed").to_string(),
            };
            ui.vertical(|ui| {
                ui.add_enabled(
                    false,
                    egui::TextEdit::singleline(&mut slot.input)
                        .id(id)
                        .password(true)
                        .desired_width(field_width(ui)),
                )
                .labelled_by(label);
                ui.colored_label(ui.visuals().error_fg_color, message);
            });
        }
        SecretStatus::Stored if !slot.replacing => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(cat.tr("conn.secret.stored")).strong());
                if ui.button(cat.tr("conn.secret.replace")).clicked() {
                    slot.replacing = true;
                }
                if ui.button(cat.tr("conn.secret.remove")).clicked() {
                    act.remove = Some(kind);
                }
            });
        }
        SecretStatus::Stored | SecretStatus::Missing => {
            let response = ui
                .add(
                    egui::TextEdit::singleline(&mut slot.input)
                        .id(id)
                        .password(true)
                        .desired_width(field_width(ui)),
                )
                .labelled_by(label);
            if response.lost_focus() {
                act.store.push(kind);
            }
            typing = response.has_focus();
        }
    }
    if !typing {
        ui.ctx().data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id));
    }
}

/// The model choice: the saved model stays selected even when the last check did not list it (then marked
/// "nicht gefunden"); the list comes only from a check. The chosen model id when it was changed.
fn model_choice(
    ui: &mut egui::Ui,
    cat: &Catalog,
    id: &str,
    saved: &str,
    models: Option<&[Model]>,
    label: egui::Id,
) -> Option<String> {
    let mut chosen = None;
    let shown = models
        .and_then(|list| list.iter().find(|m| m.id == saved))
        .map_or(saved, |m| m.name.as_str());
    let shown = if shown.is_empty() {
        cat.tr("conn.model.none")
    } else {
        shown
    };
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt(id)
            .selected_text(shown)
            .width(field_width(ui).min(300.0))
            .show_ui(ui, |ui| match models {
                Some(list) if !list.is_empty() => {
                    for m in list {
                        if ui.selectable_label(m.id == saved, &m.name).clicked() && m.id != saved {
                            chosen = Some(m.id.clone());
                        }
                    }
                }
                Some(_) => {
                    ui.weak(cat.tr("conn.model.empty"));
                }
                None => {
                    ui.weak(cat.tr("conn.model.check_first"));
                }
            })
            .response
            .labelled_by(label);
        if model_missing(saved, models) {
            ui.colored_label(ui.visuals().warn_fg_color, cat.tr("conn.model.not_found"));
        }
    });
    chosen
}

/// "Speichern" and "Verbindung prüfen" (locked while the check runs); true when the check was clicked.
fn buttons(ui: &mut egui::Ui, cat: &Catalog, check: &CheckSlot, can_check: bool, act: &mut Actions) -> bool {
    let mut clicked = false;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if ui.button(cat.tr("conn.save")).clicked() {
            act.save = true;
        }
        clicked = ui
            .add_enabled(can_check && !check.running(), egui::Button::new(cat.tr("conn.check")))
            .clicked();
    });
    clicked
}

/// The outcome of the last check as one coloured line, or that it is running.
fn result_line(ui: &mut egui::Ui, cat: &Catalog, check: &CheckSlot, ok: impl Fn(usize) -> String) {
    if check.running() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(cat.tr("conn.checking"));
        });
        return;
    }
    match &check.result {
        Some(Ok(n)) => {
            let good = crate::theme::palette(ui.visuals().dark_mode).good;
            ui.colored_label(good, ok(*n));
        }
        Some(Err(failure)) => {
            ui.colored_label(ui.visuals().error_fg_color, failure_text(cat, failure));
        }
        None => {}
    }
}
