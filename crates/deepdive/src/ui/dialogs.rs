//! The questions of the library view: name of a space, deleting with the list of folders that lose their index
//! entries, name of a saved search.

use deepdive_core::i18n::Catalog;
use eframe::egui::{self, Align2};

use crate::app::App;
use crate::library::Dialog;
use crate::update::{Phase, Step};

enum Outcome {
    Open,
    Confirm,
    Cancel,
}

/// A labelled name field; true if Enter was pressed in it.
fn name_field(ui: &mut egui::Ui, cat: &Catalog, text: &mut String) -> bool {
    let mut entered = false;
    ui.horizontal(|ui| {
        let label = ui.label(cat.tr("dialog.name"));
        let edit = ui
            .add(egui::TextEdit::singleline(text).desired_width(240.0))
            .labelled_by(label.id);
        entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if !edit.has_focus() && !entered {
            edit.request_focus();
        }
    });
    entered
}

fn buttons(ui: &mut egui::Ui, cat: &Catalog, confirm: &str, enabled: bool) -> Outcome {
    let mut outcome = Outcome::Open;
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui.add_enabled(enabled, egui::Button::new(confirm)).clicked() {
            outcome = Outcome::Confirm;
        }
        if ui.button(cat.tr("common.cancel")).clicked() {
            outcome = Outcome::Cancel;
        }
    });
    outcome
}

fn orphan_list(ui: &mut egui::Ui, cat: &Catalog, orphans: &[(i64, String)]) {
    if orphans.is_empty() {
        return;
    }
    ui.add_space(6.0);
    ui.label(cat.tr("dialog.orphans"));
    for (_, path) in orphans {
        ui.label(egui::RichText::new(path).monospace());
    }
}

/// Draws the open dialog (if any) and hands a confirmed one back to the library.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let cat = app.cat;
    let Some(mut dialog) = app.lib.dialog.take() else {
        return;
    };
    let title = match &dialog {
        Dialog::NewSpace(_) => "space.new_title",
        Dialog::RenameSpace { .. } => "space.rename_title",
        Dialog::DeleteSpace { .. } => "space.delete_title",
        Dialog::RemoveFolder { .. } => "folder.remove_title",
        Dialog::SaveSearch(_) => "saved.save_title",
        Dialog::RemoveMissing { .. } => "folder.remove_missing_title",
    };
    let mut outcome = Outcome::Open;
    egui::Window::new(cat.tr(title))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| match &mut dialog {
            Dialog::NewSpace(name) => {
                let entered = name_field(ui, &cat, name);
                outcome = buttons(ui, &cat, cat.tr("common.create"), !name.trim().is_empty());
                if entered && !name.trim().is_empty() {
                    outcome = Outcome::Confirm;
                }
            }
            Dialog::RenameSpace { name, .. } => {
                let entered = name_field(ui, &cat, name);
                outcome = buttons(ui, &cat, cat.tr("common.rename"), !name.trim().is_empty());
                if entered && !name.trim().is_empty() {
                    outcome = Outcome::Confirm;
                }
            }
            Dialog::SaveSearch(name) => {
                let entered = name_field(ui, &cat, name);
                outcome = buttons(ui, &cat, cat.tr("common.save"), !name.trim().is_empty());
                if entered && !name.trim().is_empty() {
                    outcome = Outcome::Confirm;
                }
            }
            Dialog::DeleteSpace { name, orphans, .. } => {
                ui.label(cat.trf("dialog.delete_space", &[("name", name)]));
                orphan_list(ui, &cat, orphans);
                outcome = buttons(ui, &cat, cat.tr("common.delete"), true);
            }
            Dialog::RemoveMissing { label, count, .. } => {
                let count = count.to_string();
                ui.label(cat.trf("dialog.remove_missing", &[("count", &count), ("folder", label)]));
                outcome = buttons(ui, &cat, cat.tr("folder.remove_missing_confirm"), true);
            }
            Dialog::RemoveFolder { label, orphans, .. } => {
                ui.label(cat.trf("dialog.remove_folder", &[("folder", label)]));
                orphan_list(ui, &cat, orphans);
                outcome = buttons(ui, &cat, cat.tr("folder.remove_confirm"), true);
            }
        });
    match outcome {
        Outcome::Open => app.lib.dialog = Some(dialog),
        Outcome::Confirm => app.lib.confirm(dialog),
        Outcome::Cancel => {}
    }
}

const REPO_URL: &str = "https://github.com/voidNK/deepdive";
const KOFI_URL: &str = "https://ko-fi.com/A0A05OS1A";
const PAYPAL_URL: &str = "https://paypal.me/lizo";
const INFO_LOGO_SIZE: f32 = 56.0;
const SUPPORT_ICON_SIZE: f32 = 40.0;

/// A large donation button: icon and name side by side.
fn support_button(ui: &mut egui::Ui, icon: egui::ImageSource<'static>, name: &str) -> egui::Response {
    let image = egui::Image::new(icon).fit_to_exact_size(egui::vec2(SUPPORT_ICON_SIZE, SUPPORT_ICON_SIZE));
    ui.add(
        egui::Button::image_and_text(image, egui::RichText::new(name).size(18.0).strong())
            .min_size(egui::vec2(140.0, SUPPORT_ICON_SIZE + 12.0)),
    )
}

/// The "about" window behind the "i" button: version, purpose, license, donation links and the log file. A link is
/// opened only on a click, through the app's URL opener.
pub fn info(app: &mut App, ctx: &egui::Context) {
    if !app.show_info {
        return;
    }
    let cat = app.cat;
    let log = app.dirs.data_dir.join("deepdive.log");
    let mut open = true;
    let mut close = false;
    let mut url = None;
    let mut open_log_folder = false;
    egui::Window::new(cat.tr("info.title"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_max_width(420.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::Image::new(egui::include_image!("../../assets/logo.svg"))
                        .fit_to_exact_size(egui::vec2(INFO_LOGO_SIZE, INFO_LOGO_SIZE)),
                );
                ui.vertical(|ui| {
                    ui.label(egui::RichText::new(cat.tr("app.name")).strong().size(22.0));
                    ui.label(cat.trf("info.version", &[("version", deepdive_core::VERSION)]));
                });
            });
            ui.add_space(6.0);
            ui.label(cat.tr("info.purpose"));
            ui.add_space(6.0);
            ui.label(cat.tr("info.license"));
            ui.horizontal(|ui| {
                ui.label(cat.tr("info.repository"));
                if ui.link(REPO_URL).clicked() {
                    url = Some(REPO_URL);
                }
            });
            ui.separator();
            ui.heading(cat.tr("info.support"));
            ui.label(cat.tr("info.support_text"));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let kofi = egui::include_image!("../../assets/kofi.svg");
                let paypal = egui::include_image!("../../assets/paypal.svg");
                if support_button(ui, kofi, "Ko-fi").clicked() {
                    url = Some(KOFI_URL);
                }
                ui.add_space(8.0);
                if support_button(ui, paypal, "PayPal").clicked() {
                    url = Some(PAYPAL_URL);
                }
            });
            ui.add_space(4.0);
            ui.separator();
            ui.label(cat.tr("info.ffmpeg"));
            ui.add_space(4.0);
            ui.label(cat.trf("info.log_file", &[("path", &log.display().to_string())]));
            if ui.button(cat.tr("info.open_folder")).clicked() {
                open_log_folder = true;
            }
            ui.add_space(6.0);
            if ui.button(cat.tr("common.close")).clicked() {
                close = true;
            }
        });
    if let Some(url) = url {
        app.actions.open_url(url);
    }
    if open_log_folder && let Some(dir) = log.parent() {
        app.actions.open(dir.to_path_buf());
    }
    app.show_info = open && !close;
}

/// The window behind the update button: what is new, and the buttons that install it or put it off. The install
/// starts only from the click here; errors are shown in the window and the app keeps running.
pub fn update(app: &mut App, ctx: &egui::Context) {
    if !app.updater.open {
        return;
    }
    let cat = app.cat;
    let phase = app.updater.phase.clone();
    // restarting would abort a running index move
    let moving = app.mover.working();
    let (mut install, mut close) = (false, matches!(phase, Phase::None));
    egui::Window::new(cat.tr("update.title"))
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| match &phase {
            Phase::None => {}
            Phase::Available(release) | Phase::Failed(release, _) => {
                ui.heading(cat.trf("update.heading", &[("version", &release.version)]));
                if let Phase::Failed(_, error) = &phase {
                    ui.add_space(4.0);
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        cat.trf("update.failed", &[("error", error)]),
                    );
                }
                ui.add_space(6.0);
                ui.label(egui::RichText::new(cat.tr("update.notes")).strong());
                egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                    ui.set_min_width(380.0);
                    if release.notes.is_empty() {
                        ui.label(cat.tr("update.no_notes"));
                    } else {
                        ui.label(&release.notes);
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    install = ui
                        .add_enabled(!moving, egui::Button::new(cat.tr("update.install")))
                        .clicked();
                    close = ui.button(cat.tr("update.later")).clicked();
                });
                if moving {
                    ui.label(cat.tr("update.wait_move"));
                }
            }
            Phase::Installing(_, step) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(cat.tr(match step {
                        Step::Download => "update.step_download",
                        Step::Verify => "update.step_verify",
                        Step::Unpack => "update.step_unpack",
                        Step::Replace => "update.step_replace",
                    }));
                });
            }
            Phase::Installed(_) => {
                ui.label(cat.tr("update.restarting"));
            }
        });
    if install {
        app.updater.start_install();
    }
    if close {
        app.updater.open = false;
    }
}
