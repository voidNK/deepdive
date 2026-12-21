//! The window "Edit IPTC – N files": per text field "unchanged" / "set to …" / "clear", items to add to and remove
//! from keywords, persons and supplemental categories; then the question, the progress "k of N" with Cancel and the
//! summary with the files that failed. It only changes [`crate::editing::batch::BatchEditor`]; the app writes.

use deepdive_core::i18n::Catalog;
use eframe::egui::{self, Button, Id, Key, Label, Modifiers, Order, RichText, Ui};

use super::edit::{FIELD_WIDTH, MAX_HEIGHT_SHARE, label, mark, tab_bar};
use super::filters::combo;
use crate::app::App;
use crate::editing::batch::{BatchEditor, BatchPhase, TextChoice, batch_items};
use crate::editing::{Item, error_text, list_label, text_label};

enum Action {
    Apply,
    Close,
}

/// Draws the window when it is open, above everything else.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let cat = app.cat;
    let hold_writes = app.lib.hold_writes;
    let Some(batch) = app.editing.batch.as_mut() else {
        return;
    };
    let running = batch.phase == BatchPhase::Running;
    let typing = ctx.text_edit_focused();
    let mut open = true;
    let mut action = None;
    let count = batch.items.len().to_string();
    let title = cat.trf("edit.batch_title", &[("count", &count)]);
    let max_height = ctx.content_rect().height() * MAX_HEIGHT_SHARE;
    // the id names this window: nothing typed carries over to the next one
    let shown = egui::Window::new(title)
        .id(Id::unique(("iptc-batch", batch.no)))
        .order(Order::Foreground)
        .collapsible(false)
        .resizable(true)
        .default_width(FIELD_WIDTH + 320.0)
        .open(&mut open)
        .show(ctx, |ui| match batch.phase {
            BatchPhase::Editing => action = editing(ui, &cat, batch, hold_writes, max_height),
            BatchPhase::Confirm => confirm(ui, &cat, batch, hold_writes, &mut action),
            BatchPhase::Running => running_view(ui, &cat, batch),
            BatchPhase::Finished => action = finished(ui, &cat, batch, max_height),
        });
    if let Some(shown) = shown {
        ctx.move_to_top(shown.response.layer_id);
    }
    let escape = !running && !typing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if (!open || escape) && !running {
        action = Some(Action::Close);
    }
    match action {
        Some(Action::Apply) => app.apply_batch(),
        Some(Action::Close) => app.editing.close_batch(),
        None => {}
    }
}

/// The choices: tabs, fields, the hint and "Apply" / "Cancel".
fn editing(ui: &mut Ui, cat: &Catalog, batch: &mut BatchEditor, hold_writes: bool, max_height: f32) -> Option<Action> {
    let mut tab = batch.tab;
    tab_bar(ui, cat, &mut tab, |t| batch.changed_in(t), |t| batch.tab_has_error(t));
    batch.tab = tab;
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt(("iptc-batch-fields", batch.no, batch.tab))
        .max_height(max_height)
        .show(ui, |ui| {
            egui::Grid::new(("iptc-batch-grid", batch.no, batch.tab))
                .num_columns(3)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    for item in batch_items(batch.tab) {
                        match item {
                            Item::Text(_) | Item::Lines(_) => text_row(ui, cat, batch, item),
                            Item::List(_) => list_rows(ui, cat, batch, item),
                            Item::ReadOnly(_) => {}
                        }
                    }
                });
        });
    ui.separator();
    ui.weak(cat.tr("edit.lists_hint"));
    if batch.skipped() > 0 {
        let skipped = batch.skipped().to_string();
        ui.weak(cat.trf("edit.batch_skipped", &[("count", &skipped)]));
    }
    if hold_writes {
        ui.colored_label(ui.visuals().warn_fg_color, cat.tr("edit.moving"));
    }
    let mut action = None;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(batch.can_apply() && !hold_writes, Button::new(cat.tr("edit.apply")))
            .clicked()
        {
            batch.confirm();
        }
        if ui.button(cat.tr("common.cancel")).clicked() {
            action = Some(Action::Close);
        }
    });
    action
}

/// A text field: its label, what happens to it, and the value when it is set.
fn text_row(ui: &mut Ui, cat: &Catalog, batch: &mut BatchEditor, item: Item) {
    let (Item::Text(f) | Item::Lines(f)) = item else { return };
    let l = label(ui, cat, cat.tr(text_label(f)), batch.item_changed(item));
    combo(
        ui,
        (("iptc-batch-choice", text_label(f)), l.id),
        cat,
        batch.choice_mut(f),
        &TextChoice::ALL,
        TextChoice::key,
    );
    let enabled = batch.choice(f) != TextChoice::Clear;
    let before = batch.choice(f);
    let response = ui
        .add_enabled(
            enabled,
            egui::TextEdit::singleline(batch.value_mut(f))
                .id_salt(("iptc-batch-value", text_label(f)))
                .desired_width(FIELD_WIDTH),
        )
        .labelled_by(l.id);
    // typing a value means "set to"
    if response.changed() && before == TextChoice::Unchanged {
        *batch.choice_mut(f) = TextChoice::Set;
    }
    mark(ui, cat, response, batch.error(item));
    ui.end_row();
}

/// A list: one row with the items to add, one with those to remove.
fn list_rows(ui: &mut Ui, cat: &Catalog, batch: &mut BatchEditor, item: Item) {
    let Item::List(f) = item else { return };
    let name = cat.tr(list_label(f));
    let changed = batch.item_changed(item);
    let error = batch.error(item);
    for (key, add) in [("edit.list_add", true), ("edit.list_remove", false)] {
        let l = label(ui, cat, &cat.trf(key, &[("field", name)]), changed);
        ui.label("");
        let value = if add { batch.add_mut(f) } else { batch.remove_mut(f) };
        let Some(value) = value else { return };
        let response = ui
            .add(
                egui::TextEdit::singleline(value)
                    .id_salt(("iptc-batch-list", list_label(f), add))
                    .desired_width(FIELD_WIDTH),
            )
            .labelled_by(l.id);
        mark(ui, cat, response, if add { error } else { None });
        ui.end_row();
    }
}

/// "Change N files? (M of them skipped …)" with Yes / No.
fn confirm(ui: &mut Ui, cat: &Catalog, batch: &mut BatchEditor, hold_writes: bool, action: &mut Option<Action>) {
    let (count, skipped) = (batch.items.len().to_string(), batch.skipped().to_string());
    let question = cat.trf("edit.confirm", &[("count", &count), ("skipped", &skipped)]);
    ui.add(Label::new(RichText::new(question).strong()).wrap());
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!hold_writes, Button::new(cat.tr("common.yes")))
            .clicked()
        {
            *action = Some(Action::Apply);
        }
        if ui.button(cat.tr("common.no")).clicked() {
            batch.back();
        }
    });
}

/// "k of N" with Cancel (stops after the file being written).
fn running_view(ui: &mut Ui, cat: &Catalog, batch: &mut BatchEditor) {
    let (done, total) = batch.progress();
    let (done, total) = (done.to_string(), total.to_string());
    ui.horizontal(|ui| {
        ui.spinner();
        ui.label(cat.trf("edit.progress", &[("done", &done), ("total", &total)]));
    });
    ui.horizontal(|ui| {
        let cancelling = batch.cancelling();
        if ui
            .add_enabled(!cancelling, Button::new(cat.tr("common.cancel")))
            .clicked()
        {
            batch.cancel();
        }
        if cancelling {
            ui.weak(cat.tr("edit.stopping"));
        }
    });
}

/// "k changed, u unchanged, s skipped, f failed", the files that failed and why, and Close.
fn finished(ui: &mut Ui, cat: &Catalog, batch: &BatchEditor, max_height: f32) -> Option<Action> {
    let s = &batch.summary;
    let (changed, unchanged) = (s.changed.to_string(), s.unchanged.to_string());
    let (skipped, failed) = (s.skipped.to_string(), s.failed.len().to_string());
    let text = cat.trf(
        "edit.summary",
        &[
            ("changed", &changed),
            ("unchanged", &unchanged),
            ("skipped", &skipped),
            ("failed", &failed),
        ],
    );
    ui.add(Label::new(RichText::new(text).strong()).wrap());
    if s.not_reread > 0 {
        let n = s.not_reread.to_string();
        ui.add(Label::new(cat.trf("edit.batch_not_reread", &[("count", &n)])).wrap());
    }
    if !s.failed.is_empty() {
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt(("iptc-batch-errors", batch.no))
            .max_height(max_height)
            .show(ui, |ui| {
                for (name, e) in &s.failed {
                    let line = format!("{name}: {}", error_text(cat, e));
                    ui.add(Label::new(RichText::new(line).color(ui.visuals().error_fg_color)).wrap());
                }
            });
    }
    ui.separator();
    ui.button(cat.tr("common.close")).clicked().then_some(Action::Close)
}
