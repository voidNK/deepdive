//! The left column: spaces with their folders, quick filters and saved searches.

use chrono::{DateTime, Local};
use deepdive_core::i18n::Catalog;
use deepdive_core::model::{Root, RootId, RootStatus, Space, SpaceFolder, SpaceId};
use deepdive_core::query::{Facet, FolderScope};
use deepdive_core::store::SubFolder;
use eframe::egui::{self, Color32, Sense, vec2};

use super::filters;
use crate::app::App;
use crate::form::GpsMode;
use crate::library::{Dialog, Library, is_within};

pub fn show(app: &mut App, ui: &mut egui::Ui) {
    let cat = app.cat;
    let lib = &mut app.lib;
    let withheld = app.index.withheld().to_vec();
    let show_info = &mut app.show_info;
    // the version at the bottom of the column; a click opens the info window
    ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
        let version = cat.trf("info.version", &[("version", deepdive_core::VERSION)]);
        if ui
            .add(egui::Label::new(egui::RichText::new(version).weak()).sense(Sense::click()))
            .on_hover_text(cat.tr("info.title"))
            .clicked()
        {
            *show_info = true;
        }
        ui.separator();
        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
            if let Some(status) = &lib.status {
                let color = if status.error {
                    ui.visuals().error_fg_color
                } else {
                    ui.visuals().text_color()
                };
                ui.colored_label(color, &status.text);
            }
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                spaces(lib, &cat, &withheld, ui);
                ui.separator();
                quick_filters(lib, &cat, ui);
                ui.separator();
                saved_searches(lib, &cat, ui);
            });
        });
    });
}

fn with_count(name: &str, count: Option<u64>) -> String {
    match count {
        Some(n) => format!("{name} ({n})"),
        None => name.to_string(),
    }
}

fn spaces(lib: &mut Library, cat: &Catalog, withheld: &[(RootId, u64)], ui: &mut egui::Ui) {
    let all = with_count(cat.tr("space.all"), lib.all_count);
    if ui
        .selectable_label(lib.form.space.is_none() && lib.form.folder.is_none(), all)
        .clicked()
    {
        lib.select_space(None);
    }
    for space in lib.spaces.clone() {
        space_row(lib, cat, withheld, ui, &space);
    }
    if ui.button(cat.tr("space.new")).clicked() {
        lib.dialog = Some(Dialog::NewSpace(String::new()));
    }
}

fn space_row(lib: &mut Library, cat: &Catalog, withheld: &[(RootId, u64)], ui: &mut egui::Ui, space: &Space) {
    let id = ui.make_persistent_id(("space", space.id));
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    if lib.open_space == Some(space.id) {
        state.set_open(true);
        lib.open_space = None;
    }
    let text = with_count(&space.name, lib.space_count(space.id));
    let selected = lib.form.space == Some(space.id);
    let header = state.show_header(ui, |ui| ui.selectable_label(selected, text));
    let (_, label, _) = header.body(|ui| {
        for folder in &space.folders {
            folder_row(lib, cat, withheld, ui, space.id, folder);
        }
    });
    let label = label.inner;
    if label.clicked() {
        lib.select_space(Some(space.id));
    }
    label.context_menu(|ui| {
        if ui.button(cat.tr("space.rename")).clicked() {
            lib.dialog = Some(Dialog::RenameSpace {
                id: space.id,
                name: space.name.clone(),
            });
            ui.close();
        }
        if !lib.demo && ui.button(cat.tr("space.add_folder")).clicked() {
            lib.add_folder(space.id);
            ui.close();
        }
        if !lib.demo && ui.button(cat.tr("space.index_now")).clicked() {
            lib.request_index(space.folders.iter().map(|f| f.root_id));
            ui.close();
        }
        if ui.button(cat.tr("space.delete")).clicked() {
            lib.ask_delete_space(space.id);
            ui.close();
        }
    });
}

fn status_color(status: RootStatus, ui: &egui::Ui) -> Color32 {
    match status {
        RootStatus::Online => Color32::from_rgb(0x3c, 0xb0, 0x50),
        RootStatus::Offline => Color32::GRAY,
        RootStatus::Indexing => ui.visuals().hyperlink_color,
        RootStatus::Incomplete => Color32::from_rgb(0xf0, 0x90, 0x20),
        RootStatus::Error => Color32::from_rgb(0xd8, 0x30, 0x30),
    }
}

pub(super) fn status_key(status: RootStatus) -> &'static str {
    match status {
        RootStatus::Online => "root.status.online",
        RootStatus::Offline => "root.status.offline",
        RootStatus::Indexing => "root.status.indexing",
        RootStatus::Incomplete => "root.status.incomplete",
        RootStatus::Error => "root.status.error",
    }
}

fn scanned_at(cat: &Catalog, root: &Root) -> String {
    match root.last_scan_at.and_then(|t| DateTime::from_timestamp(t, 0)) {
        Some(t) => t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string(),
        None => cat.tr("root.never_indexed").to_string(),
    }
}

/// The hover text of a folder: path, status and the last scan. An offline folder that was never indexed has no
/// date to say "since" about.
fn folder_tooltip(cat: &Catalog, path: &str, root: &Root) -> String {
    let key = match (root.status, root.last_scan_at) {
        (RootStatus::Offline, None) => "root.tooltip_offline_never",
        (RootStatus::Offline, Some(_)) => "root.tooltip_offline",
        _ => "root.tooltip",
    };
    cat.trf(
        key,
        &[
            ("path", path),
            ("status", cat.tr(status_key(root.status))),
            ("scanned", &scanned_at(cat, root)),
        ],
    )
}

/// A folder of a space; with an arrow that opens its subfolders when the index has some below it.
fn folder_row(
    lib: &mut Library,
    cat: &Catalog,
    withheld: &[(RootId, u64)],
    ui: &mut egui::Ui,
    space: SpaceId,
    folder: &SpaceFolder,
) {
    let has_subfolders = lib
        .subfolders(folder.root_id, &folder.sub_path)
        .is_some_and(|list| !list.is_empty());
    if !has_subfolders {
        folder_line(lib, cat, withheld, ui, space, folder, true);
        return;
    }
    let id = ui.make_persistent_id(("folder", space, folder.root_id, folder.sub_path.as_str()));
    let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
    reveal(lib, &mut state, space, folder.root_id, &folder.sub_path);
    let name = lib.folder_label(folder);
    let (arrow, _, _) = state
        .show_header(ui, |ui| folder_line(lib, cat, withheld, ui, space, folder, false))
        .body(|ui| subfolder_tree(lib, ui, space, folder.root_id, &folder.sub_path));
    name_arrow(&arrow, &name);
}

/// Room for the arrow of an open-able row, so rows with and without one line up (the arrow takes the indent).
fn arrow_room(ui: &egui::Ui) -> f32 {
    ui.spacing().indent + ui.spacing().item_spacing.x
}

/// Names the arrow of an open-able row after the row (screen readers, tests), as egui does for its own headers.
fn name_arrow(arrow: &egui::Response, name: &str) {
    arrow.widget_info(|| egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, true, name));
}

/// Opens the row of folder `path` when the selected folder lies below it and was set from outside the tree.
fn reveal(
    lib: &Library,
    state: &mut egui::collapsing_header::CollapsingState,
    space: SpaceId,
    root: RootId,
    path: &str,
) {
    if let (true, Some((Some(s), scope))) = (lib.reveal_folder, &lib.form.folder)
        && *s == space
        && scope.root == root
        && scope.sub_path != path
        && is_within(&scope.sub_path, path)
    {
        state.set_open(true);
    }
}

/// The folders below `parent`, read from the index; each opens its own subfolders and can be selected.
fn subfolder_tree(lib: &mut Library, ui: &mut egui::Ui, space: SpaceId, root: RootId, parent: &str) {
    let Some(list) = lib.subfolders(root, parent).map(<[SubFolder]>::to_vec) else {
        ui.weak("…");
        return;
    };
    let room = arrow_room(ui);
    for sub in list {
        let path = if parent.is_empty() {
            sub.name.clone()
        } else {
            format!("{parent}/{}", sub.name)
        };
        let scope = FolderScope::new(root, &path);
        let selected = lib.form.folder.as_ref() == Some(&(Some(space), scope.clone()));
        let text = with_count(&sub.name, Some(sub.files));
        let line = |lib: &mut Library, ui: &mut egui::Ui| {
            if selected {
                lib.reveal_folder = false;
            }
            if ui.selectable_label(selected, text).clicked() {
                lib.select_folder(space, scope);
            }
        };
        if sub.has_subfolders {
            let id = ui.make_persistent_id(("subfolder", space, root, path.as_str()));
            let mut state = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false);
            reveal(lib, &mut state, space, root, &path);
            let (arrow, _, _) = state
                .show_header(ui, |ui| line(lib, ui))
                .body(|ui| subfolder_tree(lib, ui, space, root, &path));
            name_arrow(&arrow, &sub.name);
        } else {
            ui.horizontal(|ui| {
                ui.add_space(room);
                line(lib, ui);
            });
        }
    }
}

/// The row of a space's folder: status dot, name with count, the warning for files that seem gone, its menu.
/// `pad`: leave room for the arrow other rows have.
fn folder_line(
    lib: &mut Library,
    cat: &Catalog,
    withheld: &[(RootId, u64)],
    ui: &mut egui::Ui,
    space: SpaceId,
    folder: &SpaceFolder,
    pad: bool,
) {
    let root = lib.root(folder.root_id).cloned();
    let missing = withheld.iter().find(|(r, _)| *r == folder.root_id).map(|(_, n)| *n);
    ui.horizontal(|ui| {
        if pad {
            ui.add_space(arrow_room(ui));
        }
        let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
        let color = root.as_ref().map_or(Color32::GRAY, |r| status_color(r.status, ui));
        ui.painter().circle_filled(rect.center(), 4.0, color);
        let name = match (&root, folder.sub_path.is_empty()) {
            (Some(r), true) => r.label.clone(),
            (Some(r), false) => format!("{}/{}", r.label, folder.sub_path),
            (None, _) => folder.root_id.to_string(),
        };
        let text = with_count(&name, lib.folder_count(folder.root_id, &folder.sub_path));
        if let Some(count) = missing {
            warning_sign(ui, &cat.trf("folder.withheld_tip", &[("count", &count.to_string())]));
        }
        let scope = FolderScope::new(folder.root_id, &folder.sub_path);
        let selected = lib.form.folder == Some((Some(space), scope.clone()));
        if selected {
            lib.reveal_folder = false;
        }
        let mut label = ui.selectable_label(selected, text);
        if label.clicked() {
            lib.select_folder(space, scope);
        }
        if let Some(r) = &root {
            label = label.on_hover_text(folder_tooltip(cat, &lib.folder_label(folder), r));
        }
        label.context_menu(|ui| {
            if !lib.demo && ui.button(cat.tr("folder.index_now")).clicked() {
                lib.request_index([folder.root_id]);
                ui.close();
            }
            if let Some(count) = missing
                && ui.button(cat.tr("folder.remove_missing")).clicked()
            {
                lib.ask_remove_missing(folder.root_id, count);
                ui.close();
            }
            if !lib.demo && ui.button(cat.tr("folder.relocate")).clicked() {
                lib.relocate(folder.root_id);
                ui.close();
            }
            if ui.button(cat.tr("folder.remove")).clicked() {
                lib.ask_remove_folder(space, folder);
                ui.close();
            }
        });
    });
}

/// A drop-down with the values of a facet and their counts; returns the chosen value.
fn facet_choice(
    ui: &mut egui::Ui,
    (id, label): (&str, egui::Id),
    selected: &str,
    values: &[(String, u64)],
    skip: &[String],
) -> Option<String> {
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .width(160.0)
        .show_ui(ui, |ui| {
            for (value, n) in values.iter().filter(|(v, _)| !skip.contains(v)) {
                if ui
                    .selectable_label(selected == value, format!("{value} ({n})"))
                    .clicked()
                {
                    chosen = Some(value.clone());
                }
            }
        })
        .response
        .labelled_by(label);
    chosen
}

fn quick_filters(lib: &mut Library, cat: &Catalog, ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.checkbox(&mut lib.form.photo, cat.tr("filter.photos"));
        ui.checkbox(&mut lib.form.video, cat.tr("filter.videos"));
    });
    ui.checkbox(&mut lib.form.hide_raw, cat.tr("filter.hide_raw"));
    filters::date_field(ui, cat.tr("filter.date_from"), "quick_from", &mut lib.form.taken_from);
    filters::date_field(ui, cat.tr("filter.date_to"), "quick_to", &mut lib.form.taken_to);

    ui.horizontal(|ui| {
        let label = ui.label(cat.tr("filter.camera"));
        let current = lib.form.make.clone();
        let shown = current.as_deref().unwrap_or(cat.tr("filter.any"));
        if let Some(v) = facet_choice(ui, ("quick_make", label.id), shown, lib.facet_values(Facet::Make), &[]) {
            lib.form.make = Some(v);
        }
        if current.is_some() && ui.small_button(cat.tr("filter.clear")).clicked() {
            lib.form.make = None;
        }
    });

    let label = ui.label(cat.tr("filter.keywords"));
    filters::keyword_chips(&mut lib.form.keywords, cat, ui);
    let chosen = facet_choice(
        ui,
        ("quick_keyword", label.id),
        cat.tr("filter.add_keyword"),
        lib.facet_values(Facet::Keyword),
        &lib.form.keywords,
    );
    if let Some(k) = chosen {
        lib.form.keywords.push(k);
    }

    let mut has_gps = lib.form.gps_mode == GpsMode::Has;
    if ui.checkbox(&mut has_gps, cat.tr("filter.has_gps")).changed() {
        lib.form.gps_mode = if has_gps { GpsMode::Has } else { GpsMode::Any };
    }

    let more = if lib.show_more_filters {
        "filter.fewer"
    } else {
        "filter.more"
    };
    if ui.button(cat.tr(more)).clicked() {
        lib.show_more_filters = !lib.show_more_filters;
    }
}

fn saved_searches(lib: &mut Library, cat: &Catalog, ui: &mut egui::Ui) {
    egui::CollapsingHeader::new(cat.tr("saved.title"))
        .default_open(true)
        .show(ui, |ui| {
            if lib.saved.is_empty() {
                ui.weak(cat.tr("saved.none"));
            }
            for (id, name, query) in lib.saved.clone() {
                let label = ui.selectable_label(false, &name);
                if label.clicked() {
                    lib.load_saved(&query);
                }
                label.context_menu(|ui| {
                    if ui.button(cat.tr("saved.delete")).clicked() {
                        lib.delete_saved(id);
                        ui.close();
                    }
                });
            }
        });
}

/// A small orange triangle with an exclamation mark. Drawn with the painter (the default fonts have no ⚠); `tip` is
/// both the tooltip and the accessible name.
fn warning_sign(ui: &mut egui::Ui, tip: &str) {
    let (rect, response) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, tip));
    let orange = Color32::from_rgb(0xf0, 0x90, 0x20);
    let c = rect.center();
    let painter = ui.painter();
    painter.add(egui::Shape::convex_polygon(
        vec![c + vec2(0.0, -6.0), c + vec2(6.5, 5.5), c + vec2(-6.5, 5.5)],
        orange,
        egui::Stroke::NONE,
    ));
    let mark = egui::Stroke::new(1.5, Color32::BLACK);
    painter.line_segment([c + vec2(0.0, -2.0), c + vec2(0.0, 1.5)], mark);
    painter.circle_filled(c + vec2(0.0, 3.8), 0.9, Color32::BLACK);
    response.on_hover_text(tip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::i18n::Lang;

    fn root(status: RootStatus, last_scan_at: Option<i64>) -> Root {
        Root {
            id: 1,
            uuid: "u".into(),
            path: "Z:/photos".into(),
            label: "photos".into(),
            status,
            last_scan_at,
            file_count: 0,
        }
    }

    #[test]
    fn offline_tooltip_without_a_scan_says_never_indexed() {
        let en = Catalog::load(Lang::En);
        let never = folder_tooltip(&en, "Z:/photos", &root(RootStatus::Offline, None));
        assert!(never.contains("never indexed"), "{never}");
        assert!(!never.contains("since"), "no \"since ...\" without a date: {never}");
        assert!(!never.contains("not indexed yet"), "{never}");
        let known = folder_tooltip(&en, "Z:/photos", &root(RootStatus::Offline, Some(1_700_000_000)));
        assert!(known.contains("since 20"), "{known}");
        let online = folder_tooltip(&en, "Z:/photos", &root(RootStatus::Online, None));
        assert!(online.contains("not indexed yet"), "{online}");
    }
}
