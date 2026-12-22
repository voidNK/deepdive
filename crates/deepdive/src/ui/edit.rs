//! The IPTC edit area of edit mode, below the results: tabs like the search form (content, location, creator &
//! rights), the index values as text, changed fields marked, invalid ones outlined red. It is no window: the grid
//! above stays usable, and the editor follows the selection while it has no changes. It only edits the state in
//! [`crate::editing::Editor`]; checking and writing the file happen on the edit thread, "Find place" on the
//! geocoder's. The area for several files is in [`super::edit_batch`].

use deepdive_core::i18n::Catalog;
use eframe::egui::{self, Button, Frame, Key, Label, Modifiers, RichText, Stroke, StrokeKind, Ui};

use crate::app::App;
use crate::editing::{
    Availability, EditTab, Editor, Item, Phase, ReadOnly, error_text, list_label, tab_items, text_label,
};

/// Width of the one-line fields.
pub(super) const FIELD_WIDTH: f32 = 360.0;
/// Height of the edit area at first (the user drags its top edge).
pub(super) const DOCK_HEIGHT: f32 = 340.0;
/// The edit area is never lower than this.
pub(super) const DOCK_MIN: f32 = 140.0;
/// Share of the centre the edit area may take at most.
const DOCK_MAX_SHARE: f32 = 0.7;

enum Action {
    Save,
    Close,
    Locate,
}

/// The edit area below the results, while it is shown: the editor of one file, of several, or why the selected
/// file cannot be edited.
pub fn dock(app: &mut App, ui: &mut Ui) {
    egui::Panel::bottom("iptc-edit-area")
        .resizable(true)
        .default_size(DOCK_HEIGHT)
        .min_size(DOCK_MIN)
        // the results keep at least a third of the height
        .max_size((ui.available_height() * DOCK_MAX_SHARE).max(DOCK_MIN))
        .frame(Frame::NONE.inner_margin(egui::Margin::symmetric(0, 6)))
        .show(ui, |ui| {
            if app.editing.batch.is_some() {
                super::edit_batch::show(app, ui);
            } else if app.editing.editor.is_some() {
                single(app, ui);
            } else {
                placeholder(app, ui);
            }
        });
}

/// Esc closes the area: not while a text field has the keyboard (Esc leaves the field) or the lightbox is open
/// (Esc closes that).
pub(super) fn escape(app: &App, ui: &Ui) -> bool {
    app.lib.lightbox.is_none()
        && !ui.ctx().text_edit_focused()
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
}

/// The head of the area: its title, and "Close" on the right.
pub(super) fn head(ui: &mut Ui, cat: &Catalog, title: &str, can_close: bool) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.strong(title);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            close = ui.add_enabled(can_close, Button::new(cat.tr("common.close"))).clicked();
        });
    });
    ui.separator();
    close
}

/// The area without an editor: why the selected file does not open in it (or that a file is to be selected).
fn placeholder(app: &mut App, ui: &mut Ui) {
    let cat = app.cat;
    let close = head(ui, &cat, cat.tr("edit.title"), true);
    let edit = app.lib.detail.as_ref().and_then(|d| app.edit_availability(d.id));
    if app.lib.selection_len() >= 2 {
        let n = app.lib.selection_len().to_string();
        ui.weak(cat.trf("edit.dock_several", &[("count", &n)]));
    } else {
        match edit {
            Some(Availability::Checking) | Some(Availability::Ready) => {
                ui.spinner();
            }
            Some(Availability::Disabled(key)) => {
                ui.add(Label::new(RichText::new(cat.tr(key)).color(ui.visuals().warn_fg_color)).wrap());
            }
            None => {
                ui.weak(cat.tr("edit.dock_empty"));
            }
        }
    }
    if close || escape(app, ui) {
        app.editing.undock();
    }
}

/// The editor of one file.
fn single(app: &mut App, ui: &mut Ui) {
    let cat = app.cat;
    let hold_writes = app.lib.hold_writes;
    let demo = app.is_demo();
    let geocoder_busy = app.geocoder.busy();
    let esc = escape(app, ui);
    let Some(editor) = app.editing.editor.as_mut() else {
        return;
    };
    let saving = editor.phase == Phase::Saving;
    let mut action = None;
    let title = format!("{} – {}", cat.tr("edit.title"), editor.name);
    if head(ui, &cat, &title, !saving) {
        action = Some(Action::Close);
    }
    // the buttons stay at the bottom; the fields scroll above them
    egui::Panel::bottom(("iptc-editor-foot", editor.id))
        .resizable(false)
        .frame(Frame::NONE.inner_margin(egui::Margin::symmetric(0, 4)))
        .show(ui, |ui| {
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
    // the ids name the file: the fields (and egui's undo of what was typed) never carry over to another file
    ui.push_id(("iptc-editor", editor.id), |ui| {
        egui::ScrollArea::vertical()
            .id_salt(("iptc-editor-fields", editor.tab))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if editor.tab == EditTab::Location && locate_row(ui, &cat, editor, demo || geocoder_busy) {
                    action = Some(Action::Locate);
                }
                body(ui, &cat, editor);
            });
    });
    if esc && !saving {
        action = Some(Action::Close);
    }
    match action {
        Some(Action::Save) => app.save_edit(),
        Some(Action::Close) => app.editing.close(),
        Some(Action::Locate) => app.locate_place(),
        None => {}
    }
}

/// "Find place" above the location fields: fills city, region, country … from the GPS position (asks
/// geo.praeviso.de). Without a position it says so. `true` when it was clicked.
fn locate_row(ui: &mut Ui, cat: &Catalog, editor: &Editor, busy: bool) -> bool {
    let mut clicked = false;
    ui.horizontal_wrapped(|ui| match editor.gps {
        Some((lat, lon)) => {
            let position = format!("{lat:.5}, {lon:.5}");
            let button = Button::new(cat.tr("edit.place_find"));
            clicked = ui
                .add_enabled(!busy && !editor.locating, button)
                .on_hover_text(cat.trf("edit.place_hint", &[("position", &position)]))
                .clicked();
            if editor.locating {
                ui.spinner();
            }
            ui.weak(position);
        }
        None => {
            ui.weak(cat.tr("edit.place_no_gps"));
        }
    });
    if let Some((key, details)) = &editor.place_note {
        let text = match details {
            Some(d) => format!("{} ({d})", cat.tr(key)),
            None => cat.tr(key).to_string(),
        };
        ui.add(Label::new(RichText::new(text).color(ui.visuals().warn_fg_color)).wrap());
    }
    ui.add_space(4.0);
    clicked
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
            read_only(ui, cat, editor, r);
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

fn read_only(ui: &mut Ui, cat: &Catalog, editor: &Editor, r: ReadOnly) {
    ui.add_enabled(false, Label::new(cat.tr(r.key())));
    let value = editor.read_only(r);
    let shown = if value.is_empty() { "–" } else { value };
    ui.add_enabled(false, Label::new(shown).wrap());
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
