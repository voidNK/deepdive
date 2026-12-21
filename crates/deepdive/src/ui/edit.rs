//! The IPTC editor window of edit mode: tabs like the search form (content, location, creator & rights), the index
//! values as text, changed fields marked, invalid ones outlined red. It only edits the state in
//! [`crate::editing::Editor`]; checking and writing the file happen on the edit thread. The window for several files
//! is in [`super::edit_batch`].

use deepdive_core::i18n::Catalog;
use eframe::egui::{self, Button, Id, Key, Label, Modifiers, Order, RichText, Stroke, StrokeKind, Ui};

use crate::app::App;
use crate::editing::{EditTab, Editor, Item, Phase, error_text, list_label, tab_items, text_label};

/// Width of the one-line fields.
pub(super) const FIELD_WIDTH: f32 = 360.0;
/// Share of the window height the fields may take before they scroll.
pub(super) const MAX_HEIGHT_SHARE: f32 = 0.6;

enum Action {
    Save,
    Close,
}

/// Draws the editor when it is open; above everything else, the lightbox included. Called after the lightbox.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let cat = app.cat;
    let hold_writes = app.lib.hold_writes;
    let Some(editor) = app.editing.editor.as_mut() else {
        return;
    };
    let saving = editor.phase == Phase::Saving;
    // before the fields are drawn: Esc in a text field only leaves the field (egui drops its focus on Esc)
    let typing = ctx.text_edit_focused();
    let mut open = true;
    let mut action = None;
    let title = format!("{} – {}", cat.tr("edit.title"), editor.name);
    let max_height = ctx.content_rect().height() * MAX_HEIGHT_SHARE;
    // the id names the file: the fields (and egui's undo of what was typed) never carry over to another file
    let shown = egui::Window::new(title)
        .id(Id::unique(("iptc-editor", editor.id)))
        .order(Order::Foreground)
        .collapsible(false)
        .resizable(true)
        .default_width(FIELD_WIDTH + 220.0)
        .open(&mut open)
        .show(ctx, |ui| {
            let mut tab = editor.tab;
            tab_bar(
                ui,
                &cat,
                &mut tab,
                |t| editor.changed_in(t),
                |t| editor.tab_has_error(t),
            );
            editor.tab = tab;
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt(("iptc-editor-fields", editor.id, editor.tab))
                .max_height(max_height)
                .show(ui, |ui| body(ui, &cat, editor));
            ui.separator();
            ui.weak(cat.tr("edit.lists_hint"));
            if let Phase::Failed(e) = &editor.phase {
                ui.add(Label::new(RichText::new(error_text(&cat, e)).color(ui.visuals().error_fg_color)).wrap());
            }
            if hold_writes {
                ui.colored_label(ui.visuals().warn_fg_color, cat.tr("edit.moving"));
            }
            ui.horizontal(|ui| {
                let save = ui.add_enabled(editor.can_save() && !hold_writes, Button::new(cat.tr("edit.save")));
                if save.clicked() {
                    action = Some(Action::Save);
                }
                if ui.add_enabled(!saving, Button::new(cat.tr("common.cancel"))).clicked() {
                    action = Some(Action::Close);
                }
                if saving {
                    ui.spinner();
                    ui.label(cat.tr("edit.saving"));
                }
            });
        });
    if let Some(shown) = shown {
        // over the lightbox, which is in the same layer order and may have been clicked last
        ctx.move_to_top(shown.response.layer_id);
    }
    let escape = !saving && !typing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if !open || escape {
        action = Some(Action::Close);
    }
    match action {
        Some(Action::Save) => app.save_edit(),
        Some(Action::Close) => app.editing.close(),
        None => {}
    }
}

/// One button per tab, with the number of its changed fields; red when one of them is invalid.
pub(super) fn tab_bar(
    ui: &mut Ui,
    cat: &Catalog,
    current: &mut EditTab,
    changed: impl Fn(EditTab) -> usize,
    has_error: impl Fn(EditTab) -> bool,
) {
    ui.horizontal_wrapped(|ui| {
        for tab in EditTab::ALL {
            let name = cat.tr(tab.key());
            let text = match changed(tab) {
                0 => name.to_string(),
                n => format!("{name} ({n})"),
            };
            let mut text = RichText::new(text);
            if has_error(tab) {
                text = text.color(ui.visuals().error_fg_color);
            }
            if ui.selectable_label(*current == tab, text).clicked() {
                *current = tab;
            }
        }
    });
}

/// The fields of the shown tab: the short ones in a grid, the long texts over the full width below.
fn body(ui: &mut Ui, cat: &Catalog, editor: &mut Editor) {
    let items = tab_items(editor.tab);
    egui::Grid::new(("iptc-editor-grid", editor.id, editor.tab))
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            for item in items.iter().filter(|i| !matches!(i, Item::Lines(_))) {
                row(ui, cat, editor, *item);
                ui.end_row();
            }
        });
    for item in items.iter().filter(|i| matches!(i, Item::Lines(_))) {
        ui.add_space(6.0);
        lines(ui, cat, editor, *item);
    }
}

/// The label of a field; changed ones stand out (with a tooltip saying so).
pub(super) fn label(ui: &mut Ui, cat: &Catalog, text: &str, changed: bool) -> egui::Response {
    let mut text = RichText::new(text);
    if changed {
        text = text.color(ui.visuals().warn_fg_color).strong();
    }
    let response = ui.label(text);
    if changed {
        response.on_hover_text(cat.tr("edit.changed"))
    } else {
        response
    }
}

/// Red outline and the error as tooltip when the field's value is invalid.
pub(super) fn mark(ui: &Ui, cat: &Catalog, response: egui::Response, error: Option<&str>) {
    if let Some(key) = error {
        ui.painter().rect_stroke(
            response.rect.expand(1.0),
            2.0,
            Stroke::new(1.5, ui.visuals().error_fg_color),
            StrokeKind::Outside,
        );
        response.on_hover_text(cat.tr(key));
    }
}

/// A labelled one-line field (a text or a comma-separated list), or a read-only value in grey.
fn row(ui: &mut Ui, cat: &Catalog, editor: &mut Editor, item: Item) {
    if let Item::Text(f) = item
        && editor.is_cut(f)
    {
        ui.add_enabled(false, Label::new(cat.tr(text_label(f))));
        too_long(ui, cat, editor.text(f));
        return;
    }
    let changed = editor.item_changed(item);
    let (key, value) = match item {
        Item::Text(f) => (text_label(f), editor.text_mut(f)),
        Item::List(f) => (list_label(f), editor.list_mut(f)),
        Item::ReadOnly(r) => {
            ui.add_enabled(false, Label::new(cat.tr(r.key())));
            let value = editor.read_only(r);
            let shown = if value.is_empty() { "–" } else { value };
            ui.add_enabled(false, Label::new(shown).wrap());
            return;
        }
        Item::Lines(_) => return,
    };
    let l = label(ui, cat, cat.tr(key), changed);
    let response = ui
        .add(
            egui::TextEdit::singleline(value)
                .id_salt(("iptc-editor-field", key))
                .desired_width(FIELD_WIDTH),
        )
        .labelled_by(l.id);
    mark(ui, cat, response, editor.error(item));
}

/// A long text: the label above a field of several lines over the full width.
fn lines(ui: &mut Ui, cat: &Catalog, editor: &mut Editor, item: Item) {
    let Item::Lines(f) = item else { return };
    if editor.is_cut(f) {
        ui.add_enabled(false, Label::new(cat.tr(text_label(f))));
        too_long(ui, cat, editor.text(f));
        return;
    }
    let changed = editor.item_changed(item);
    let l = label(ui, cat, cat.tr(text_label(f)), changed);
    let response = ui
        .add(
            egui::TextEdit::multiline(editor.text_mut(f))
                .id_salt(("iptc-editor-field", text_label(f)))
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(l.id);
    mark(ui, cat, response, editor.error(item));
}

/// A text too long to be edited here (the index may hold only its beginning): its value read-only, and why.
fn too_long(ui: &mut Ui, cat: &Catalog, value: &str) {
    ui.vertical(|ui| {
        ui.add_enabled(false, Label::new(value).wrap());
        ui.weak(cat.tr("edit.too_long"));
    });
}
