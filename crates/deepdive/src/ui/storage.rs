//! The storage section of the settings and the questions of a move ("Überschreiben?", progress, "Alten Speicher
//! löschen?"). Only draws: the move itself is the state machine in `crate::storage_move`, driven by the app.

use deepdive_core::config::Backend;
use eframe::egui::{self, RichText};

use super::settings::{field_width, rows, section, text_field};
use crate::app::App;
use crate::settings::{PickFor, SSL_MODES, ssl_key};
use crate::storage_move::{Move, OldStore, TestOk, sqlite_path};

/// The store in use, as one line.
fn current(app: &App) -> String {
    let cat = &app.cat;
    match (app.cfg.backend, &app.cfg.postgres) {
        (Backend::Postgres, Some(pg)) => {
            let target = format!("{}@{}:{}/{}", pg.user, pg.host, pg.port, pg.dbname);
            cat.trf(
                "storage.current.postgres",
                &[("target", &target), ("schema", &pg.schema)],
            )
        }
        _ => {
            let path = sqlite_path(&app.cfg, &app.dirs.data_dir);
            cat.trf("storage.current.sqlite", &[("path", &path.display().to_string())])
        }
    }
}

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    section(ui, cat.tr("settings.storage"));
    if app.is_demo() {
        // visible, but nothing here may touch the (made-up) index
        ui.weak(cat.tr("demo.locked"));
        ui.add_enabled_ui(false, |ui| controls(app, ui));
    } else {
        ui.label(RichText::new(current(app)).strong());
        ui.add_space(8.0);
        controls(app, ui);
    }
}

fn controls(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    ui.label(RichText::new(cat.tr("storage.other")).strong());
    let busy = app.mover.busy();
    ui.add_enabled_ui(!busy, |ui| target_form(app, ui));
    ui.add_space(6.0);

    let running = app.index.is_running();
    let has_store = app.store().is_some();
    let (mut test, mut move_it, mut switch) = (false, false, false);
    ui.horizontal(|ui| {
        test = ui
            .add_enabled(!busy, egui::Button::new(cat.tr("storage.test")))
            .clicked();
        move_it = ui
            .add_enabled(
                !busy && !running && has_store,
                egui::Button::new(cat.tr("storage.move")),
            )
            .clicked();
        switch = ui
            .add_enabled(!busy && !running, egui::Button::new(cat.tr("storage.switch_only")))
            .clicked();
    });
    if running {
        ui.colored_label(ui.visuals().warn_fg_color, cat.tr("storage.busy_indexing"));
    }
    status(app, ui);
    let delete_old = old_store_row(app, ui, busy);
    if delete_old {
        app.ask_delete_old();
    }
    if test {
        app.test_connection();
    } else if move_it {
        app.start_move();
    } else if switch {
        app.switch_only();
    }
}

/// The store the index was moved away from, while it is still there, with "Alten Speicher löschen ...". True when
/// the button was pressed.
fn old_store_row(app: &App, ui: &mut egui::Ui, busy: bool) -> bool {
    let Some(old) = app.old_store_offer() else { return false };
    let cat = app.cat;
    let target = match &old {
        OldStore::Sqlite(path) => path.display().to_string(),
        OldStore::Postgres(pg) => format!("{}@{}:{}/{} ({})", pg.user, pg.host, pg.port, pg.dbname, pg.schema),
    };
    ui.add_space(8.0);
    ui.label(cat.trf("storage.old_store", &[("target", &target)]));
    ui.add_enabled(!busy, egui::Button::new(cat.tr("storage.delete_old")))
        .clicked()
}

/// The fields of the other store: a SQLite file or a PostgreSQL server.
fn target_form(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    let form = &mut app.settings;
    ui.horizontal(|ui| {
        ui.selectable_value(&mut form.target_pg, false, cat.tr("storage.kind.sqlite"));
        ui.selectable_value(&mut form.target_pg, true, cat.tr("storage.kind.postgres"));
    });
    let mut browse = false;
    rows(ui, "settings-storage", |ui| {
        if !form.target_pg {
            let label = ui.label(cat.tr("storage.sqlite_path")).id;
            ui.horizontal(|ui| {
                text_field(ui, &mut form.sqlite_path, label, "");
                browse = ui.button(cat.tr("common.browse")).clicked();
            });
            ui.end_row();
            return;
        }
        for (key, text) in [
            ("storage.host", &mut form.pg_host),
            ("storage.port", &mut form.pg_port),
            ("storage.dbname", &mut form.pg_dbname),
            ("storage.user", &mut form.pg_user),
        ] {
            let label = ui.label(cat.tr(key)).id;
            text_field(ui, text, label, "");
            ui.end_row();
        }
        let label = ui.label(cat.tr("storage.password")).id;
        ui.add(
            egui::TextEdit::singleline(&mut form.pg_password)
                .password(true)
                .desired_width(field_width(ui)),
        )
        .labelled_by(label);
        ui.end_row();
        let label = ui.label(cat.tr("storage.sslmode")).id;
        egui::ComboBox::from_id_salt("settings-sslmode")
            .selected_text(cat.tr(ssl_key(form.pg_sslmode)))
            .show_ui(ui, |ui| {
                for mode in SSL_MODES {
                    ui.selectable_value(&mut form.pg_sslmode, mode, cat.tr(ssl_key(mode)));
                }
            })
            .response
            .labelled_by(label);
        ui.end_row();
        let label = ui.label(cat.tr("storage.schema")).id;
        text_field(ui, &mut form.pg_schema, label, "");
        ui.end_row();
    });
    if form.target_pg {
        ui.weak(cat.tr("storage.password_hint"));
    }
    if browse {
        form.pick(PickFor::SqliteFolder);
    }
}

/// The result of the last test, the running step and the last message.
fn status(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    let error = ui.visuals().error_fg_color;
    match app.mover.state() {
        Move::Testing => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(cat.tr("storage.testing"));
            });
        }
        Move::Failed(text) => {
            ui.colored_label(error, text);
        }
        _ => {}
    }
    if matches!(app.mover.state(), Move::Idle | Move::Failed(_)) {
        match &app.mover.test {
            Some(Ok(found)) => {
                let key = match found {
                    TestOk::Empty => "storage.test_ok_empty",
                    TestOk::NotEmpty => "storage.test_ok_not_empty",
                    TestOk::WillCreate => "storage.test_will_create",
                };
                ui.label(cat.tr(key));
            }
            Some(Err(e)) => {
                ui.colored_label(error, cat.trf("storage.test_failed", &[("error", e)]));
            }
            None => {}
        }
    }
    if let Some((text, is_error)) = &app.storage_note {
        if *is_error {
            ui.colored_label(error, text);
        } else {
            ui.label(text);
        }
    }
}

enum Answer {
    None,
    Yes,
    No,
}

/// A modal question: the rest of the app cannot be used while it is open (a change made during a copy could be
/// lost when the app switches to the copy).
fn question(ctx: &egui::Context, title: &str, add: impl FnOnce(&mut egui::Ui) -> Answer) -> Answer {
    egui::Modal::new(egui::Id::unique("storage-move"))
        .show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading(title);
            ui.add_space(6.0);
            add(ui)
        })
        .inner
}

/// The questions and the progress of a move; shown in every view (a move goes on when the user looks elsewhere).
pub fn dialogs(app: &mut App, ctx: &egui::Context) {
    let cat = app.cat;
    let title = cat.tr("storage.dialog_title");
    let answer = match *app.mover.state() {
        Move::Confirm { target_empty } => question(ctx, title, |ui| {
            let (text, yes) = if target_empty {
                ("storage.confirm_empty", "storage.start_move")
            } else {
                ("storage.confirm_overwrite", "storage.overwrite")
            };
            ui.label(cat.tr(text));
            ui.add_space(8.0);
            let mut answer = Answer::None;
            ui.horizontal(|ui| {
                if ui.button(cat.tr(yes)).clicked() {
                    answer = Answer::Yes;
                }
                if ui.button(cat.tr("common.cancel")).clicked() {
                    answer = Answer::No;
                }
            });
            answer
        }),
        Move::Copying { table, done, total } => question(ctx, title, |ui| {
            if table.is_empty() {
                ui.label(cat.tr("storage.copy_preparing"));
                ui.spinner();
            } else {
                let (d, t) = (done.to_string(), total.to_string());
                ui.label(cat.trf("storage.copying", &[("table", table), ("done", &d), ("total", &t)]));
                let fraction = if total == 0 { 1.0 } else { done as f32 / total as f32 };
                ui.add(egui::ProgressBar::new(fraction).desired_width(400.0));
            }
            ui.add_space(8.0);
            if ui.button(cat.tr("common.cancel")).clicked() {
                Answer::No
            } else {
                Answer::None
            }
        }),
        Move::Done { .. } => {
            let deleting = app.mover.deleting;
            question(ctx, cat.tr("storage.delete_title"), |ui| {
                ui.label(cat.tr("storage.delete_question"));
                ui.add_space(8.0);
                let mut answer = Answer::None;
                if deleting {
                    ui.spinner();
                    return answer;
                }
                ui.horizontal(|ui| {
                    if ui.button(cat.tr("storage.keep")).clicked() {
                        answer = Answer::No;
                    }
                    if ui.button(cat.tr("common.delete")).clicked() {
                        answer = Answer::Yes;
                    }
                });
                answer
            })
        }
        Move::Idle | Move::Testing | Move::Failed(_) => Answer::None,
    };
    match (app.mover.state(), answer) {
        (_, Answer::None) => {}
        (Move::Confirm { .. }, Answer::Yes) => app.confirm_move(),
        (Move::Done { .. }, Answer::Yes) => app.delete_old_store(),
        (Move::Done { .. }, Answer::No) => app.mover.keep_old(),
        (_, _) => app.mover.cancel(),
    }
}
