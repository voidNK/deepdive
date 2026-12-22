use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deepdive::app::App;
use deepdive::dirs::Dirs;
use deepdive::form::Field;
use deepdive::picker::FixedPicker;
use deepdive_core::config::Config;
use deepdive_core::model::FileKind;
use deepdive_core::store::{FolderAdded, ScannedFile};
use eframe::egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

const LEFT: &str = "Spaces and filters";
const CENTER: &str = "Results";
const RIGHT: &str = "Details";

fn harness(base: &Path) -> Harness<'static, App> {
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(base), cfg);
    Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app)
}

/// Steps the harness until `done` holds; the store opens on a background thread.
fn step_until(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&Harness<'static, App>) -> bool) {
    let start = Instant::now();
    while !done(h) {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timed out waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
}

/// Steps for at least `ms` so that the 300 ms quiet time of the live search passes.
fn wait_ms(h: &mut Harness<'static, App>, ms: u64) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(ms) {
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
}

/// The (first) text field named `label`, one line or several.
fn text_field<'h>(h: &'h Harness<'static, App>, label: &'h str) -> egui_kittest::Node<'h> {
    h.get_all_by_label(label)
        .find(|n| matches!(n.accesskit_node().role(), Role::TextInput | Role::MultilineTextInput))
        .unwrap_or_else(|| panic!("no text field {label}"))
}

/// Focuses the (first) text field named `label` and types `text` into it.
fn type_into(h: &mut Harness<'static, App>, label: &str, text: &str) {
    text_field(h, label).focus();
    h.run();
    text_field(h, label).type_text(text);
    h.run();
}

#[test]
fn shows_three_columns_and_collapses_both_sides() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    step_until(&mut h, "the three columns", |h| h.query_by_label(LEFT).is_some());
    h.run();
    assert!(h.query_by_label(CENTER).is_some());
    assert!(h.query_by_label(RIGHT).is_some());

    h.get_by_label("Collapse left column").click();
    h.run();
    assert!(h.query_by_label(LEFT).is_none(), "left column must be gone");
    assert!(h.query_by_label(CENTER).is_some());
    h.get_by_label("Expand left column").click();
    h.run();
    assert!(h.query_by_label(LEFT).is_some(), "left column must be back");

    h.get_by_label("Collapse right column").click();
    h.run();
    assert!(h.query_by_label(RIGHT).is_none(), "right column must be gone");
    h.get_by_label("Expand right column").click();
    h.run();
    assert!(h.query_by_label(RIGHT).is_some(), "right column must be back");
}

/// A folder with three JPEGs; returns its path.
fn sample_dir(base: &Path) -> PathBuf {
    let dir = base.join("Fotos");
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..3 {
        std::fs::write(dir.join(format!("bild{i}.jpg")), deepdive_testkit::jpeg_image(32, 24)).unwrap();
    }
    dir
}

fn ready(h: &mut Harness<'static, App>) {
    step_until(h, "the library", |h| h.query_by_label(LEFT).is_some());
    h.run();
}

/// A harness whose folder dialog returns `folder`.
fn harness_picking(base: &Path, folder: &Path) -> Harness<'static, App> {
    let mut h = harness(base);
    h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(folder)));
    ready(&mut h);
    h
}

/// Puts a space "Familie" with the sample folder and its three files straight into the store.
fn seed(h: &mut Harness<'static, App>, dir: &Path) {
    let store = h.state().store().unwrap().clone();
    let space = store.create_space("Familie").unwrap();
    let FolderAdded::NewRoot(root) = store.add_folder(space, dir).unwrap() else {
        panic!("expected a new root");
    };
    let files: Vec<ScannedFile> = (0..3)
        .map(|i| ScannedFile {
            rel_path: format!("bild{i}.jpg"),
            name: format!("bild{i}.jpg"),
            ext: "jpg".into(),
            kind: FileKind::Image,
            size: 100,
            mtime: 1_700_000_000 + i,
        })
        .collect();
    store.upsert_scanned(root, &files).unwrap();
    store.update_root_count(root).unwrap();
    h.state_mut().refresh_library();
    step_until(h, "three files", |h| {
        h.query_by_label("Hits: 3").is_some() && h.query_by_label("Familie (3)").is_some()
    });
}

#[test]
fn create_rename_delete_space() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);

    h.get_by_label("+ New space").click();
    h.run();
    h.get_by_label("Name").type_text("Urlaub");
    h.run();
    h.get_by_label("Create").click();
    step_until(&mut h, "the new space", |h| h.query_by_label("Urlaub (0)").is_some());

    h.get_by_label("Urlaub (0)").click_secondary();
    h.run();
    h.get_by_label("Rename …").click();
    h.run();
    h.get_by_label("Name").type_text("2");
    h.run();
    h.get_by_label("Rename").click();
    step_until(&mut h, "the renamed space", |h| {
        h.query_by_label("Urlaub2 (0)").is_some()
    });

    h.get_by_label("Urlaub2 (0)").click_secondary();
    h.run();
    h.get_by_label("Delete …").click();
    h.run();
    h.get_by_label("Delete").click();
    step_until(&mut h, "the space gone", |h| h.query_by_label("Urlaub2 (0)").is_none());
    assert!(h.state().store().unwrap().list_spaces().unwrap().is_empty());
}

#[test]
fn add_folder_via_injected_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    h.state().store().unwrap().create_space("Familie").unwrap();
    h.state_mut().refresh_library();
    step_until(&mut h, "the space", |h| h.query_by_label("Familie (0)").is_some());

    h.get_by_label("Familie (0)").click_secondary();
    h.run();
    h.get_by_label("Add folder …").click();
    step_until(&mut h, "the folder under the space", |h| {
        h.query_by_label_contains("Fotos").is_some()
    });
    let spaces = h.state().store().unwrap().list_spaces().unwrap();
    assert_eq!(spaces[0].folders.len(), 1);
    assert!(
        h.query_by_label_contains("new folder").is_some(),
        "the result is announced"
    );
}

#[test]
fn deleting_last_space_of_root_asks_before_removing_index_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);

    h.get_by_label("Familie (3)").click_secondary();
    h.run();
    h.get_by_label("Delete …").click();
    h.run();
    assert!(
        h.query_by_label_contains(&dir.to_string_lossy()).is_some(),
        "the question names the folder"
    );
    h.get_by_label("Cancel").click();
    h.run();
    let store = h.state().store().unwrap().clone();
    assert_eq!(store.list_spaces().unwrap().len(), 1);
    assert_eq!(store.roots().unwrap().len(), 1);
    assert!(h.query_by_label("Familie (3)").is_some());

    h.get_by_label("Familie (3)").click_secondary();
    h.run();
    h.get_by_label("Delete …").click();
    h.run();
    h.get_by_label("Delete").click();
    step_until(&mut h, "root removed", |_| store.roots().unwrap().is_empty());
    assert!(store.list_spaces().unwrap().is_empty());
}

#[test]
fn invalid_filter_shows_error_and_keeps_results() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);

    h.get_by_label("+ more filters …").click();
    h.run();
    h.get_by_label("Technical").click();
    h.run();
    type_into(&mut h, "ISO", "abc");
    wait_ms(&mut h, 600);
    assert!(h.state().lib.errors().iter().any(|e| e.field == Field::IsoMin));
    assert!(h.query_by_label("Hits: 3").is_some(), "the last valid search stays");

    // A valid change searches again after the quiet time.
    h.state_mut().lib.form.iso_min.clear();
    h.state_mut().lib.form.iso_max = "100".into();
    wait_ms(&mut h, 600);
    assert!(h.state().lib.errors().is_empty());
    step_until(&mut h, "the new search", |h| h.query_by_label("Hits: 0").is_some());
}

#[test]
fn saved_search_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);

    h.get_by_label("+ more filters …").click();
    h.run();
    type_into(&mut h, "City", "Berlin");
    wait_ms(&mut h, 600);
    h.get_by_label("Save as …").click();
    h.run();
    h.get_by_label("Name").type_text("Weihnachten");
    h.run();
    h.get_by_label("Save").click();
    step_until(&mut h, "the saved search", |h| {
        h.query_by_label("Weihnachten").is_some()
    });

    h.get_by_label("Reset").click();
    h.run();
    assert_eq!(h.state().lib.form.city, "");
    h.get_by_label("Weihnachten").click();
    h.run();
    assert_eq!(h.state().lib.form.city, "Berlin");
}

/// A space with the sample folder but no known files yet; returns the root.
fn seed_empty(h: &mut Harness<'static, App>, dir: &Path) -> i64 {
    let store = h.state().store().unwrap().clone();
    let space = store.create_space("Familie").unwrap();
    let FolderAdded::NewRoot(root) = store.add_folder(space, dir).unwrap() else {
        panic!("expected a new root");
    };
    h.state_mut().refresh_library();
    step_until(h, "the folder", |h| h.query_by_label("Familie (0)").is_some());
    root
}

#[test]
fn index_now_shows_progress_and_refreshes_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_empty(&mut h, &dir);
    assert!(h.query_by_label("All files (0)").is_some());

    h.get_by_label("Index now").click();
    step_until(&mut h, "all files indexed", |h| {
        h.query_by_label("All files (3)").is_some()
    });
    step_until(&mut h, "the run to end", |h| !h.state().index.is_running());
    // the summary of the finished run opens the details
    step_until(&mut h, "the last run summary", |h| {
        h.query_by_label("Last run: 3 new, 0 changed, 0 deleted, 0 errors")
            .is_some()
    });
    h.get_by_label("Last run: 3 new, 0 changed, 0 deleted, 0 errors")
        .click();
    h.run();
    assert!(h.query_by_label("3 new, 0 changed, 0 deleted, 0 errors").is_some());
    let store = h.state().store().unwrap().clone();
    let page = store
        .search(
            &deepdive_core::query::Query::default(),
            deepdive_core::query::Page { offset: 0, limit: 10 },
        )
        .unwrap();
    for hit in page.hits {
        assert!(store.thumbnail(hit.id).unwrap().is_some(), "thumbnail of {}", hit.id);
    }
}

#[test]
fn missing_files_are_only_removed_after_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Laufwerk");
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = harness_picking(tmp.path(), &dir);
    let root = seed_empty(&mut h, &dir);
    // 120 files are known, only 20 are on the disk (the share is "not mounted")
    let store = h.state().store().unwrap().clone();
    let known: Vec<ScannedFile> = (0..120)
        .map(|i| ScannedFile {
            rel_path: format!("b{i}.jpg"),
            name: format!("b{i}.jpg"),
            ext: "jpg".into(),
            kind: FileKind::Image,
            size: 1,
            mtime: 5,
        })
        .collect();
    store.upsert_scanned(root, &known).unwrap();
    store.update_root_count(root).unwrap();
    for f in &known[..20] {
        std::fs::write(dir.join(&f.rel_path), deepdive_testkit::jpeg_image(16, 16)).unwrap();
    }
    h.state_mut().refresh_library();

    let space = h.state().lib.spaces[0].id;
    h.state_mut().lib.open_space = Some(space);
    h.get_by_label("Index now").click();
    let warning = "100 files in this folder are missing. Nothing is removed until you confirm.";
    step_until(&mut h, "the warning", |h| h.query_by_label(warning).is_some());
    step_until(&mut h, "the run to end", |h| !h.state().index.is_running());
    assert_eq!(store.roots().unwrap()[0].file_count, 120, "nothing was deleted");

    let label = h.state().lib.roots[0].label.clone();
    h.get_by_label(&format!("{label} (120)")).click_secondary();
    h.run();
    h.get_by_label("Really remove missing files …").click();
    h.run();
    assert!(
        h.query_by_label_contains("Removing only deletes index entries, not files.")
            .is_some()
    );
    h.get_by_label("Remove entries").click();
    step_until(&mut h, "the entries to go", |_| {
        store.roots().unwrap()[0].file_count == 20
    });
    step_until(&mut h, "the warning to go", |h| h.query_by_label(warning).is_none());
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rs_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn ui_code_never_touches_the_store() {
    const FORBIDDEN: [&str; 11] = [
        ".search(",
        ".facet(",
        ".file_detail(",
        ".thumbnail(",
        "open_store(",
        "run_index(",
        "run_thumbs(",
        "copy_store(",
        "std::fs::",
        ".map_clusters(",
        "read_instance_id(",
    ];
    let mut files = Vec::new();
    rs_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui"), &mut files);
    assert!(!files.is_empty());
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for word in FORBIDDEN {
            assert!(!text.contains(word), "{} contains {word}", file.display());
        }
    }
}

// ---- results: grid and list ---------------------------------------------------------------------------------

/// A space with one folder and `n` files named `foto0000.jpg` ... in the store (no thumbnails).
fn seed_many(h: &mut Harness<'static, App>, dir: &Path, n: usize) {
    let store = h.state().store().unwrap().clone();
    let space = store.create_space("Viele").unwrap();
    let FolderAdded::NewRoot(root) = store.add_folder(space, dir).unwrap() else {
        panic!("expected a new root");
    };
    let files: Vec<ScannedFile> = (0..n)
        .map(|i| ScannedFile {
            rel_path: format!("foto{i:04}.jpg"),
            name: format!("foto{i:04}.jpg"),
            ext: "jpg".into(),
            kind: FileKind::Image,
            size: 100,
            mtime: 1_700_000_000 + i as i64,
        })
        .collect();
    store.upsert_scanned(root, &files).unwrap();
    store.update_root_count(root).unwrap();
    h.state_mut().refresh_library();
}

fn loaded(h: &Harness<'static, App>) -> usize {
    h.state().lib.results.hits.len()
}

#[test]
fn grid_shows_hits_and_selects() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.run();
    for i in 0..3 {
        let name = format!("bild{i}.jpg");
        assert!(h.query_by_role_and_label(Role::Button, &name).is_some(), "tile {name}");
    }
    // Nothing selected: the name only appears on the tile.
    assert_eq!(h.query_all_by_label("bild1.jpg").count(), 1);
    h.get_by_role_and_label(Role::Button, "bild1.jpg").click();
    h.run();
    assert_eq!(
        h.query_all_by_label("bild1.jpg").count(),
        2,
        "the details column shows the name"
    );
    assert_eq!(h.query_all_by_label("bild0.jpg").count(), 1);
}

#[test]
fn arrow_keys_move_the_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.run();
    let selected = |h: &Harness<'static, App>| h.state().lib.selected_hit().map(|x| x.name.clone());
    assert_eq!(selected(&h), None);
    h.key_press(eframe::egui::Key::ArrowRight);
    h.run();
    let first = selected(&h).expect("the first arrow selects the first hit");
    h.key_press(eframe::egui::Key::ArrowRight);
    h.run();
    let second = selected(&h).unwrap();
    assert_ne!(first, second);
    h.key_press(eframe::egui::Key::ArrowLeft);
    h.run();
    assert_eq!(selected(&h), Some(first));
}

#[test]
fn arrow_keys_work_after_a_click_but_not_with_a_focused_slider() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.run();
    h.get_by_role_and_label(Role::Button, "bild0.jpg").click();
    h.run();
    let before = h.state().lib.selected;
    h.key_press(eframe::egui::Key::ArrowRight);
    h.run();
    assert_ne!(
        h.state().lib.selected,
        before,
        "arrows move the selection after a click on a tile"
    );
    // A focused slider keeps the arrows for itself.
    h.get_by_role_and_label(Role::SpinButton, "Tile size").focus();
    h.run();
    let before = h.state().lib.selected;
    h.key_press(eframe::egui::Key::ArrowRight);
    h.run();
    assert_eq!(h.state().lib.selected, before);
}

/// The names of the selected files, in the order of the hits.
fn selected_names(h: &Harness<'static, App>) -> Vec<String> {
    let lib = &h.state().lib;
    lib.selected_ids()
        .into_iter()
        .map(|id| lib.results.hits.iter().find(|x| x.id == id).unwrap().name.clone())
        .collect()
}

fn hit_name(h: &Harness<'static, App>, index: usize) -> String {
    h.state().lib.results.hits[index].name.clone()
}

#[test]
fn ctrl_and_shift_clicks_select_several_tiles_and_escape_clears() {
    use eframe::egui::{Key, Modifiers};
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.run();
    let names: Vec<String> = (0..3).map(|i| hit_name(&h, i)).collect();
    h.get_by_role_and_label(Role::Button, &names[0]).click();
    h.run();
    h.get_by_role_and_label(Role::Button, &names[2])
        .click_modifiers(Modifiers::COMMAND);
    h.run();
    assert_eq!(selected_names(&h), [names[0].clone(), names[2].clone()]);
    assert!(h.query_all_by_label("2 selected").count() > 0, "the count is shown");
    h.get_by_role_and_label(Role::Button, &names[1])
        .click_modifiers(Modifiers::SHIFT);
    h.run();
    assert_eq!(
        selected_names(&h),
        [names[1].clone(), names[2].clone()],
        "a range from the anchor (the last Ctrl click) to the clicked tile"
    );
    h.get_by_role_and_label(Role::Button, &names[0])
        .click_modifiers(Modifiers::SHIFT);
    h.run();
    assert_eq!(selected_names(&h), names, "the whole range");
    h.key_press(Key::Escape);
    h.run();
    assert_eq!(h.state().lib.selection_len(), 1, "Esc leaves the current file");
    assert_eq!(h.state().lib.selected_hit().unwrap().name, names[0]);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run();
    assert_eq!(selected_names(&h), names, "Ctrl+A selects every hit");
    assert!(h.query_all_by_label("3 selected").count() > 0);
    h.get_by_role_and_label(Role::Button, &names[1]).click();
    h.run();
    assert_eq!(selected_names(&h), [names[1].clone()], "a plain click selects one");
}

#[test]
fn ctrl_a_leaves_a_focused_text_field_alone() {
    use eframe::egui::{Key, Modifiers};
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.run();
    h.get_by_role_and_label(Role::Button, "bild0.jpg").click();
    h.run();
    h.get_all_by_role(Role::TextInput).next().unwrap().focus();
    h.run();
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run();
    assert_eq!(h.state().lib.selection_len(), 1);
}

#[test]
fn ctrl_clicks_select_several_rows_of_the_list() {
    use eframe::egui::Modifiers;
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.get_by_label("List").click();
    h.run();
    let names: Vec<String> = (0..3).map(|i| hit_name(&h, i)).collect();
    h.get_all_by_label(&names[0]).next().unwrap().click();
    h.run();
    h.get_all_by_label(&names[1])
        .next()
        .unwrap()
        .click_modifiers(Modifiers::COMMAND);
    h.run();
    assert_eq!(selected_names(&h), [names[0].clone(), names[1].clone()]);
}

#[test]
fn list_sort_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.get_by_label("List").click();
    h.run();
    let y = |h: &Harness<'static, App>, name: &str| h.get_all_by_label(name).next().unwrap().rect().min.y;
    h.get_by_role_and_label(Role::Button, "Name").click();
    wait_ms(&mut h, 500);
    assert!(y(&h, "bild0.jpg") < y(&h, "bild1.jpg") && y(&h, "bild1.jpg") < y(&h, "bild2.jpg"));
    h.get_by_role_and_label(Role::Button, "Name").click();
    wait_ms(&mut h, 500);
    assert!(y(&h, "bild2.jpg") < y(&h, "bild1.jpg") && y(&h, "bild1.jpg") < y(&h, "bild0.jpg"));
    // Column titles of the list.
    for title in ["Date taken", "Camera", "Path", "Type"] {
        assert!(h.query_all_by_label(title).count() > 0, "column {title}");
    }
}

#[test]
fn thousand_hits_load_lazily() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_many(&mut h, &dir, 1000);
    step_until(&mut h, "the first page", |h| h.query_by_label("Hits: 1,000").is_some());
    h.run();
    assert_eq!(loaded(&h), 200, "only the first page at the start");
    // Scroll down to about hit 190: the next page is asked for.
    h.event(eframe::egui::Event::PointerMoved(eframe::egui::pos2(700.0, 500.0)));
    h.event(eframe::egui::Event::MouseWheel {
        unit: eframe::egui::MouseWheelUnit::Point,
        delta: eframe::egui::vec2(0.0, -8000.0),
        phase: eframe::egui::TouchPhase::Move,
        source: eframe::egui::MouseWheelSource::Unknown,
        modifiers: Default::default(),
    });
    step_until(&mut h, "the second page", |h| loaded(h) >= 400);
    wait_ms(&mut h, 300);
    assert_eq!(
        loaded(&h),
        400,
        "one page at a time, nothing beyond what scrolling asked for"
    );
}

#[test]
fn empty_results_explain_themselves() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    step_until(&mut h, "the hint", |h| {
        h.query_by_label("Create a space and add a folder.").is_some()
    });
    h.get_by_role_and_label(Role::Button, "Create space").click();
    h.run();
    assert!(
        h.state().lib.dialog.is_some(),
        "the button starts the new-space question"
    );
}

// ---- details and actions ------------------------------------------------------------------------------------

use deepdive::actions::RecordingLauncher;
use deepdive_core::model::{Extracted, MediaMeta, RootStatus};

/// Seeds the sample folder, gives `bild1.jpg` a camera, GPS and a day, and installs a recording launcher.
fn seed_with_camera(h: &mut Harness<'static, App>, dir: &Path) -> Arc<RecordingLauncher> {
    seed(h, dir);
    let launcher = Arc::new(RecordingLauncher::default());
    h.state_mut().set_launcher(launcher.clone());
    let id = h
        .state()
        .lib
        .results
        .hits
        .iter()
        .find(|x| x.name == "bild1.jpg")
        .unwrap()
        .id;
    let extracted = Extracted {
        meta: MediaMeta {
            taken_at: Some("2024-05-17T14:03:00".into()),
            make: Some("Canon".into()),
            model: Some("EOS R5".into()),
            lat: Some(52.52),
            lon: Some(13.405),
            ..MediaMeta::default()
        },
        ..Extracted::default()
    };
    h.state()
        .store()
        .unwrap()
        .save_extracted(&[(id, Ok(extracted))])
        .unwrap();
    h.run();
    launcher
}

fn select_and_wait_for_detail(h: &mut Harness<'static, App>, name: &str) {
    h.get_by_role_and_label(Role::Button, name).click();
    step_until(h, "the details", |h| h.state().lib.detail.is_some());
    h.run();
}

#[test]
fn similar_menu_sets_form() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_with_camera(&mut h, &dir);
    select_and_wait_for_detail(&mut h, "bild1.jpg");
    assert!(h.query_by_label("Canon EOS R5").is_some(), "the camera is shown");
    h.get_by_label("Find similar").click();
    h.run();
    h.get_by_label("Same camera").click();
    h.run();
    let form = &h.state().lib.form;
    assert_eq!(form.make.as_deref(), Some("Canon"));
    assert_eq!(form.model.as_deref(), Some("EOS R5"));
}

#[test]
fn files_without_metadata_cannot_be_searched_for_similar() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_with_camera(&mut h, &dir);
    select_and_wait_for_detail(&mut h, "bild0.jpg");
    // Nothing to search by: the whole menu is disabled.
    assert!(h.get_by_label("Find similar").accesskit_node().is_disabled());
}

#[test]
fn open_calls_the_launcher_with_the_full_path() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    let launcher = seed_with_camera(&mut h, &dir);
    select_and_wait_for_detail(&mut h, "bild1.jpg");
    assert!(h.query_by_label("Folder not reachable").is_none());
    h.get_by_role_and_label(Role::Button, "Open").click();
    step_until(&mut h, "the launcher call", |_| !launcher.calls().is_empty());
    assert_eq!(launcher.calls(), [("open", dir.join("bild1.jpg"))]);
    // The details column offers to reveal the file as well.
    let reveal = if cfg!(target_os = "windows") {
        "Show in Explorer"
    } else if cfg!(target_os = "macos") {
        "Show in Finder"
    } else {
        "Show in file manager"
    };
    h.get_by_role_and_label(Role::Button, reveal).click();
    step_until(&mut h, "the reveal call", |_| launcher.calls().len() == 2);
    assert_eq!(launcher.calls()[1], ("reveal", dir.join("bild1.jpg")));
}

#[test]
fn open_is_disabled_for_offline_root() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    let launcher = seed_with_camera(&mut h, &dir);
    let store = h.state().store().unwrap().clone();
    let root = store.roots().unwrap()[0].id;
    store.set_root_status(root, RootStatus::Offline, None).unwrap();
    h.state_mut().refresh_library();
    step_until(&mut h, "the offline root", |h| {
        h.state()
            .lib
            .root(root)
            .is_some_and(|r| r.status == RootStatus::Offline)
    });
    select_and_wait_for_detail(&mut h, "bild1.jpg");
    assert!(
        h.get_by_role_and_label(Role::Button, "Open")
            .accesskit_node()
            .is_disabled()
    );
    assert!(h.query_by_label("Folder not reachable").is_some(), "the hint is shown");
    assert_eq!(h.query_all_by_label("bild0.jpg").count(), 1, "the hits stay visible");
    // A double click on a hit does not launch anything either, it only says why.
    let selected = h.state().lib.selected.unwrap();
    h.state_mut().lib.request_open(selected);
    h.run();
    h.run();
    assert!(launcher.calls().is_empty());
    assert_eq!(
        h.state().lib.status.as_ref().map(|s| s.text.as_str()),
        Some("Folder not reachable")
    );
}

/// `request_open` (the "Open" button and the play button of a video) opens the file in the system's program.
#[test]
fn request_open_opens_the_file_externally() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    let launcher = seed_with_camera(&mut h, &dir);
    let id = h
        .state()
        .lib
        .results
        .hits
        .iter()
        .find(|x| x.name == "bild2.jpg")
        .unwrap()
        .id;
    h.state_mut().lib.request_open(id);
    step_until(&mut h, "the launcher call", |_| !launcher.calls().is_empty());
    assert_eq!(launcher.calls(), [("open", dir.join("bild2.jpg"))]);
}

#[test]
fn launcher_errors_come_back_as_a_message() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    h.state_mut()
        .set_launcher(Arc::new(RecordingLauncher::failing("no program")));
    select_and_wait_for_detail(&mut h, "bild1.jpg");
    h.get_by_role_and_label(Role::Button, "Open").click();
    step_until(&mut h, "the message", |h| h.state().lib.status.is_some());
    assert_eq!(h.state().lib.status.as_ref().unwrap().text, "Action failed: no program");
}

// ---- lightbox ---------------------------------------------------------------------------------------------------

mod lightbox {
    use super::*;
    use deepdive::viewer::Full;
    use eframe::egui::Key;

    /// Two clicks in one frame, so egui counts the second one as a double click (`Node::click` takes three frames
    /// of 0.25 s each, too slow for a double click).
    fn double_click(h: &mut Harness<'static, App>, label: &str) {
        let pos = h.get_by_role_and_label(Role::Button, label).rect().center();
        clicks_at(h, pos, 2);
    }

    /// `n` clicks at `pos` in one frame (two make a double click).
    fn clicks_at(h: &mut Harness<'static, App>, pos: eframe::egui::Pos2, n: usize) {
        let input = h.input_mut();
        input.events.push(eframe::egui::Event::PointerMoved(pos));
        for pressed in [true, false].repeat(n) {
            input.events.push(eframe::egui::Event::PointerButton {
                pos,
                button: eframe::egui::PointerButton::Primary,
                pressed,
                modifiers: eframe::egui::Modifiers::NONE,
            });
        }
        h.run();
    }

    fn key(h: &mut Harness<'static, App>, key: Key) {
        h.key_press(key);
        h.run();
    }

    fn id_at(h: &Harness<'static, App>, index: usize) -> i64 {
        h.state().lib.results.hits[index].id
    }

    fn id_of(h: &Harness<'static, App>, name: &str) -> i64 {
        h.state().lib.results.hits.iter().find(|x| x.name == name).unwrap().id
    }

    /// The sample folder seeded, the lightbox open on the hit at `index`.
    fn open_at(h: &mut Harness<'static, App>, index: usize) {
        let id = id_at(h, index);
        h.state_mut().lib.open_lightbox(id);
        h.run();
    }

    fn mark_of(h: &Harness<'static, App>, index: usize) -> deepdive_core::model::Mark {
        h.state().lib.results.hits[index].mark
    }

    #[test]
    fn space_sets_the_default_stars_and_again_clears_them() {
        use deepdive_core::model::Mark;
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        key(&mut h, Key::Space);
        assert_eq!(mark_of(&h, 0).stars, Some(5), "the default is five stars");
        key(&mut h, Key::Space);
        assert_eq!(mark_of(&h, 0), Mark::default());
    }

    #[test]
    fn space_uses_the_configured_stars() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let cfg = Config {
            language: Some("en".into()),
            scan_on_start: false,
            space_stars: 2,
            ..Config::default()
        };
        let app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
        let mut h = Harness::builder()
            .with_size([1440.0, 900.0])
            .with_context_setup(egui_extras::install_image_loaders)
            .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
        h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(&dir)));
        ready(&mut h);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        key(&mut h, Key::Space);
        assert_eq!(mark_of(&h, 0).stars, Some(2));
    }

    #[test]
    fn number_keys_set_stars_and_colours() {
        use deepdive_core::model::MarkColor;
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        key(&mut h, Key::Num3);
        assert_eq!(mark_of(&h, 0).stars, Some(3));
        key(&mut h, Key::Num8);
        assert_eq!(mark_of(&h, 0).color, Some(MarkColor::Green));
        key(&mut h, Key::Num8);
        let mark = mark_of(&h, 0);
        assert_eq!((mark.stars, mark.color), (Some(3), None), "the stars stay");
        key(&mut h, Key::Num0);
        assert_eq!(mark_of(&h, 0).color, Some(MarkColor::Purple));
        for (k, c) in [
            (Key::Num6, MarkColor::Red),
            (Key::Num7, MarkColor::Yellow),
            (Key::Num9, MarkColor::Blue),
        ] {
            key(&mut h, k);
            assert_eq!(mark_of(&h, 0).color, Some(c));
        }
        // only the shown picture is marked
        assert_eq!(mark_of(&h, 1), Default::default());
    }

    #[test]
    fn f_fits_the_picture_and_zero_no_longer_does() {
        use deepdive_core::model::MarkColor;
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        let id = id_at(&h, 0);
        step_until(&mut h, "the full-size image", |h| full_ready(h, id).is_some());
        h.run();
        let strip = |h: &Harness<'static, App>| h.get_by_role_and_label(Role::Button, "Next image").rect().width();
        let fitted = strip(&h);
        // wheel zoom on the picture
        h.input_mut().events.push(eframe::egui::Event::PointerMoved(ON_PICTURE));
        h.input_mut().events.push(eframe::egui::Event::MouseWheel {
            unit: eframe::egui::MouseWheelUnit::Point,
            delta: eframe::egui::vec2(0.0, 200.0),
            modifiers: eframe::egui::Modifiers::NONE,
            phase: eframe::egui::TouchPhase::Move,
            source: eframe::egui::MouseWheelSource::Unknown,
        });
        h.run();
        let zoomed = strip(&h);
        assert!(zoomed < fitted, "zoomed in: {zoomed} vs {fitted}");
        key(&mut h, Key::Num0);
        assert_eq!(strip(&h), zoomed, "0 does not fit any more");
        assert_eq!(mark_of(&h, 0).color, Some(MarkColor::Purple));
        key(&mut h, Key::F);
        assert_eq!(strip(&h), fitted, "F fits");
    }

    #[test]
    fn a_focused_widget_does_not_take_the_keys_of_the_lightbox() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        key(&mut h, Key::Tab);
        key(&mut h, Key::Tab);
        key(&mut h, Key::Space);
        assert_eq!(mark_of(&h, 0).stars, Some(5), "Space marks the picture");
        assert_eq!(h.state().lib.lightbox, Some(id_at(&h, 0)), "still open");
        assert_eq!(
            h.state().lib.selected,
            Some(id_at(&h, 0)),
            "nothing under the backdrop was clicked"
        );
        key(&mut h, Key::Num3);
        assert_eq!(mark_of(&h, 0).stars, Some(3));
        key(&mut h, Key::Tab);
        key(&mut h, Key::Escape);
        assert_eq!(h.state().lib.lightbox, None, "Esc closes");
    }
    #[test]
    fn marks_wait_for_a_text_field() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        h.get_by_label("+ more filters …").click();
        h.run();
        let id = id_of(&h, "bild1.jpg");
        h.get_all_by_role_and_label(Role::TextInput, "Text")
            .next()
            .unwrap()
            .focus();
        h.run();
        h.state_mut().lib.open_lightbox(id);
        h.run();
        for k in [Key::Space, Key::Num3, Key::Num6] {
            key(&mut h, k);
        }
        assert_eq!(h.state().lib.results.hits[1].mark, Default::default());
    }

    #[test]
    fn marks_reach_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        let id = id_at(&h, 0);
        key(&mut h, Key::Num4);
        key(&mut h, Key::Num7);
        let store = h.state().store().unwrap().clone();
        step_until(&mut h, "the stored mark", |_| {
            let page = store
                .search(
                    &deepdive_core::query::Query::default(),
                    deepdive_core::query::Page { offset: 0, limit: 10 },
                )
                .unwrap();
            page.hits.iter().any(|x| {
                x.id == id && x.mark.stars == Some(4) && x.mark.color == Some(deepdive_core::model::MarkColor::Yellow)
            })
        });
    }

    #[test]
    fn the_colour_filter_keeps_only_the_marked_hits() {
        use deepdive_core::model::{Mark, MarkColor};
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        let store = h.state().store().unwrap().clone();
        store
            .set_mark(
                id_at(&h, 0),
                Mark {
                    stars: Some(2),
                    color: Some(MarkColor::Red),
                },
            )
            .unwrap();
        store
            .set_mark(
                id_at(&h, 1),
                Mark {
                    stars: Some(5),
                    color: Some(MarkColor::Blue),
                },
            )
            .unwrap();
        h.get_by_label("+ more filters …").click();
        h.run();
        h.get_all_by_role_and_label(Role::ComboBox, "Mark colour")
            .next()
            .unwrap()
            .click();
        h.run();
        h.get_by_label("Red").click();
        step_until(&mut h, "only the red hit", |h| h.query_by_label("Hits: 1").is_some());
        assert_eq!(h.state().lib.results.hits[0].mark.color, Some(MarkColor::Red));
        assert_eq!(h.state().lib.form.mark_color, Some(MarkColor::Red));
    }

    #[test]
    fn the_stars_filter_keeps_hits_with_at_least_that_many() {
        use deepdive_core::model::{Mark, MarkColor};
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        let store = h.state().store().unwrap().clone();
        for (i, stars) in [(0, 2u8), (1, 4)] {
            store
                .set_mark(
                    id_at(&h, i),
                    Mark {
                        stars: Some(stars),
                        color: Some(MarkColor::Red),
                    },
                )
                .unwrap();
        }
        h.get_by_label("+ more filters …").click();
        h.run();
        h.get_all_by_role_and_label(Role::ComboBox, "Mark stars")
            .next()
            .unwrap()
            .click();
        h.run();
        h.get_by_label("3+").click();
        step_until(&mut h, "one hit with three stars or more", |h| {
            h.query_by_label("Hits: 1").is_some()
        });
        assert_eq!(h.state().lib.results.hits[0].mark.stars, Some(4));
    }

    #[test]
    fn double_click_opens_the_lightbox() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        let launcher = seed_with_camera(&mut h, &dir);
        assert_eq!(id_at(&h, 1), id_of(&h, "bild1.jpg"), "bild1.jpg is the middle hit");
        double_click(&mut h, "bild1.jpg");
        assert!(h.query_by_label("2 / 3").is_some(), "the position is shown");
        assert!(h.query_by_role_and_label(Role::Button, "Close").is_some());
        assert_eq!(h.state().lib.lightbox, Some(id_of(&h, "bild1.jpg")));
        h.run();
        assert!(launcher.calls().is_empty(), "nothing is opened externally");
    }

    #[test]
    fn arrows_page_in_the_lightbox_and_move_the_selection_once() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        assert!(h.query_by_label("1 / 3").is_some());
        key(&mut h, Key::ArrowRight);
        assert!(h.query_by_label("2 / 3").is_some());
        let second = h.state().lib.results.hits[1].name.clone();
        assert_eq!(
            h.state().lib.selected_hit().map(|x| x.name.clone()),
            Some(second),
            "the selection moved once, not twice"
        );
        key(&mut h, Key::ArrowRight);
        key(&mut h, Key::ArrowRight);
        assert!(h.query_by_label("3 / 3").is_some(), "stops at the end");
        key(&mut h, Key::ArrowLeft);
        assert!(h.query_by_label("2 / 3").is_some());
    }

    #[test]
    fn clicking_beside_the_image_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        h.get_by_role_and_label(Role::Button, "Next image").click();
        h.run();
        assert!(h.query_by_label("2 / 3").is_some());
        h.get_by_role_and_label(Role::Button, "Previous image").click();
        h.run();
        assert!(h.query_by_label("1 / 3").is_some());
    }

    /// The centre of the image area of the 1440 x 900 window (above the 44 points of the footer), and a point
    /// beside the picture on the left.
    const ON_PICTURE: eframe::egui::Pos2 = eframe::egui::pos2(720.0, 428.0);
    const BESIDE: eframe::egui::Pos2 = eframe::egui::pos2(100.0, 428.0);

    fn full_ready(h: &Harness<'static, App>, id: i64) -> Option<[usize; 2]> {
        match h.state().viewer().full(id) {
            Full::Ready(picture) => Some(picture.full.size()),
            _ => None,
        }
    }

    #[test]
    fn the_original_is_loaded_for_the_shown_image() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 1);
        let id = id_at(&h, 1);
        step_until(&mut h, "the full-size image", |h| full_ready(h, id).is_some());
        assert_eq!(full_ready(&h, id), Some([32, 24]), "the sample JPEG at its own size");
        h.run();
        assert!(h.query_by_label("Preview only – original not available").is_none());
    }

    #[test]
    fn a_click_on_the_picture_does_not_page() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        let id = id_at(&h, 0);
        step_until(&mut h, "the full-size image", |h| full_ready(h, id).is_some());
        h.run();
        clicks_at(&mut h, ON_PICTURE, 1);
        clicks_at(&mut h, ON_PICTURE, 2);
        h.run();
        assert!(h.query_by_label("1 / 3").is_some(), "still on the first hit");
        clicks_at(&mut h, BESIDE + eframe::egui::vec2(1240.0, 0.0), 1);
        h.run();
        assert!(h.query_by_label("2 / 3").is_some(), "a click beside the picture pages");
    }

    #[test]
    fn a_click_on_the_placeholder_does_not_page() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        // offline: no original and no thumbnail, only the placeholder symbol
        std::fs::rename(&dir, tmp.path().join("Fotos-weg")).unwrap();
        open_at(&mut h, 1);
        step_until(&mut h, "the unavailable original", |h| {
            matches!(h.state().viewer().full(id_at(h, 1)), Full::Unavailable)
        });
        h.run();
        clicks_at(&mut h, ON_PICTURE, 2);
        h.run();
        assert!(
            h.query_by_label("2 / 3").is_some(),
            "a double click on the placeholder does not page"
        );
        clicks_at(&mut h, BESIDE, 1);
        h.run();
        assert!(h.query_by_label("1 / 3").is_some(), "a click beside it pages");
    }

    #[test]
    fn the_close_button_closes_the_lightbox() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        h.get_by_role_and_label(Role::Button, "Close").click();
        h.run();
        assert_eq!(h.state().lib.lightbox, None);
        assert!(h.query_by_role_and_label(Role::Button, "Close").is_none());
        assert!(h.query_by_label("1 / 3").is_none());
    }

    #[test]
    fn escape_closes_the_lightbox() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        open_at(&mut h, 0);
        key(&mut h, Key::ArrowRight);
        let shown = id_at(&h, 1);
        key(&mut h, Key::Escape);
        assert!(h.query_by_role_and_label(Role::Button, "Close").is_none());
        assert_eq!(h.state().lib.lightbox, None);
        assert_eq!(h.state().lib.selected, Some(shown), "the last shown hit stays selected");
    }

    #[test]
    fn a_new_search_that_drops_the_file_closes_the_lightbox() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        h.get_by_label("+ more filters …").click();
        h.run();
        let id = id_of(&h, "bild1.jpg");
        h.state_mut().lib.open_lightbox(id);
        h.run();
        type_into(&mut h, "Text", "bild0");
        step_until(&mut h, "the new results", |h| h.query_by_label("Hits: 1").is_some());
        h.run();
        assert_eq!(h.state().lib.lightbox, None);
        assert!(h.query_by_role_and_label(Role::Button, "Close").is_none());
    }

    #[test]
    fn paging_past_the_loaded_hits_loads_more() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed_many(&mut h, &dir, 1000);
        step_until(&mut h, "the first page", |h| h.query_by_label("Hits: 1,000").is_some());
        h.run();
        assert_eq!(loaded(&h), 200);
        open_at(&mut h, 199);
        assert!(h.query_by_label("200 / 1,000").is_some());
        // the results scroll to the end (animated, many frames), which asks for the next page
        h.key_press(Key::ArrowRight);
        step_until(&mut h, "the next page", |h| loaded(h) > 200);
        assert!(
            h.query_by_label("200 / 1,000").is_some(),
            "still on the last loaded hit"
        );
        h.key_press(Key::ArrowRight);
        step_until(&mut h, "paging goes on", |h| h.query_by_label("201 / 1,000").is_some());
    }

    #[test]
    fn video_play_opens_the_external_player() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Videos");
        std::fs::create_dir_all(&dir).unwrap();
        let mut h = harness_picking(tmp.path(), &dir);
        let store = h.state().store().unwrap().clone();
        let space = store.create_space("Filme").unwrap();
        let FolderAdded::NewRoot(root) = store.add_folder(space, &dir).unwrap() else {
            panic!("expected a new root");
        };
        let clip = ScannedFile {
            rel_path: "clip.mov".into(),
            name: "clip.mov".into(),
            ext: "mov".into(),
            kind: FileKind::Video,
            size: 100,
            mtime: 1_700_000_000,
        };
        store.upsert_scanned(root, &[clip]).unwrap();
        store.update_root_count(root).unwrap();
        h.state_mut().refresh_library();
        step_until(&mut h, "the clip", |h| h.query_by_label("Hits: 1").is_some());
        let launcher = Arc::new(RecordingLauncher::default());
        h.state_mut().set_launcher(launcher.clone());
        open_at(&mut h, 0);
        h.get_by_role_and_label(Role::Button, "Play video").click();
        step_until(&mut h, "the launcher call", |_| !launcher.calls().is_empty());
        assert_eq!(launcher.calls(), [("open", dir.join("clip.mov"))]);
        // offline: nothing is launched, and the reason shows in the lightbox (the left column is behind it)
        store.set_root_status(root, RootStatus::Offline, None).unwrap();
        h.state_mut().refresh_library();
        step_until(&mut h, "the offline root", |h| {
            h.state()
                .lib
                .root(root)
                .is_some_and(|r| r.status == RootStatus::Offline)
        });
        h.get_by_role_and_label(Role::Button, "Play video").click();
        // the footer is the bottom 44 points of the 900 high window
        step_until(&mut h, "the notice in the footer", |h| {
            h.query_all_by_label("Folder not reachable")
                .any(|n| n.rect().min.y > 850.0)
        });
        assert_eq!(launcher.calls().len(), 1);
    }

    #[test]
    fn offline_folder_shows_the_preview_hint() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir);
        seed_thumbnails(&mut h);
        std::fs::rename(&dir, tmp.path().join("Fotos-weg")).unwrap();
        open_at(&mut h, 0);
        let hint = "Preview only – original not available";
        step_until(&mut h, "the preview hint", |h| h.query_by_label(hint).is_some());
        wait_ms(&mut h, 500);
        assert!(h.query_by_label(hint).is_some(), "the hint stays");
        assert!(h.query_by_label("Image not available").is_none());
    }

    #[test]
    fn without_original_and_thumbnail_the_image_is_not_available() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = sample_dir(tmp.path());
        let mut h = harness_picking(tmp.path(), &dir);
        seed(&mut h, &dir); // no thumbnails
        std::fs::rename(&dir, tmp.path().join("Fotos-weg")).unwrap();
        open_at(&mut h, 0);
        step_until(&mut h, "the hint", |h| {
            h.query_by_label("Image not available").is_some()
        });
        assert!(h.query_by_label("Preview only – original not available").is_none());
    }

    /// Stores a small thumbnail for every seeded file and waits until the hits know it.
    fn seed_thumbnails(h: &mut Harness<'static, App>) {
        let store = h.state().store().unwrap().clone();
        // thumbnails are only made once the metadata is read
        let read: Vec<_> = h
            .state()
            .lib
            .results
            .hits
            .iter()
            .map(|x| (x.id, Ok(Extracted::default())))
            .collect();
        store.save_extracted(&read).unwrap();
        let pending = store.pending_thumbs(0, 100, None).unwrap();
        assert!(!pending.is_empty());
        let results: Vec<_> = pending
            .iter()
            .map(|p| deepdive_core::store::ThumbResult {
                id: p.id,
                size: p.size,
                mtime: p.mtime,
                thumb: Some(deepdive_core::model::Thumb {
                    jpeg: deepdive_testkit::jpeg_image(32, 24),
                    width: 32,
                    height: 24,
                    source: deepdive_core::model::ThumbSource::Decoded,
                }),
            })
            .collect();
        store.save_thumbs(&results).unwrap();
        h.state_mut().refresh_library();
        step_until(h, "hits with thumbnails", |h| {
            let hits = &h.state().lib.results.hits;
            !hits.is_empty() && hits.iter().all(|x| x.has_thumb)
        });
    }
}

// ---- settings ---------------------------------------------------------------------------------------------------

fn harness_in(base: &Path, language: &str) -> Harness<'static, App> {
    let cfg = Config {
        language: Some(language.into()),
        scan_on_start: false,
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(base), cfg);
    Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app)
}

/// Opens a page of the settings: the entry of the list is the lowest button of that name (a view switcher of the
/// same name sits in the bar above it).
fn settings_page(h: &mut Harness<'static, App>, label: &str) {
    h.get_all_by_role_and_label(Role::Button, label)
        .max_by(|a, b| {
            let y = |n: &egui_kittest::Node| n.accesskit_node().bounding_box().map_or(0.0, |r| r.y0);
            y(a).total_cmp(&y(b))
        })
        .unwrap_or_else(|| panic!("no settings page {label}"))
        .click();
    h.run();
}

/// Waits until the saved config satisfies `check`.
fn saved_config(h: &mut Harness<'static, App>, base: &Path, check: impl Fn(&Config) -> bool) {
    let file = Dirs::in_dir(base).config_file;
    step_until(h, "the saved config", |_| Config::load(&file).is_ok_and(|c| check(&c)));
}

#[test]
fn language_switch_applies_immediately() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness_in(tmp.path(), "de");
    step_until(&mut h, "the library", |h| {
        h.query_by_label("Spaces und Filter").is_some()
    });
    h.get_by_label("Einstellungen").click();
    h.run();
    h.get_all_by_role(Role::ComboBox)
        .find(|n| n.value().as_deref() == Some("Deutsch"))
        .expect("the language box")
        .click();
    h.run();
    h.get_by_label("English").click();
    h.run();
    assert!(h.query_by_label(LEFT).is_some(), "the left column is English at once");
    assert!(h.query_by_label("Spaces und Filter").is_none());
    saved_config(&mut h, tmp.path(), |c| c.language.as_deref() == Some("en"));
}

#[test]
fn theme_switch_applies_immediately() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    h.get_by_label("Light").click();
    h.run();
    assert!(!h.ctx.global_style().visuals.dark_mode);
    h.get_by_label("Dark").click();
    h.run();
    assert!(h.ctx.global_style().visuals.dark_mode);
    saved_config(&mut h, tmp.path(), |c| {
        c.theme == deepdive_core::config::ThemeChoice::Dark
    });
}

#[test]
fn settings_pages_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    // the General page is the first one
    assert!(
        h.query_by_role_and_label(Role::ComboBox, "Language").is_some(),
        "the language box on the General page"
    );
    assert!(h.query_by_label("SQLite file").is_none(), "no storage content yet");
    settings_page(&mut h, "Storage");
    assert!(h.query_by_label("SQLite file").is_some(), "the storage page");
    assert!(
        !h.query_by_role_and_label(Role::ComboBox, "Language").is_some(),
        "the language box is gone"
    );
}

#[test]
fn settings_page_survives_view_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Map");
    assert!(h.query_by_label("Load map tiles from the internet").is_some());
    h.get_by_label("Grid").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    assert!(
        h.query_by_label("Load map tiles from the internet").is_some(),
        "still the Map page"
    );
}

/// A folder dialog that stays open until the test lets it answer.
struct GatedPicker {
    open: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    folder: PathBuf,
}

impl deepdive::picker::FolderPicker for GatedPicker {
    fn pick_folder(&self) -> Option<PathBuf> {
        let _ = self.open.lock().unwrap().recv();
        Some(self.folder.clone())
    }

    fn pick_file(&self) -> Option<PathBuf> {
        None
    }
}

#[test]
fn running_settings_work_continues_across_page_switches() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    let (release, gate) = std::sync::mpsc::channel();
    h.state_mut().set_folder_picker(Arc::new(GatedPicker {
        open: std::sync::Mutex::new(gate),
        folder: other.clone(),
    }));
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Storage");
    h.get_by_label("SQLite file").click();
    h.run();
    h.get_by_label("Browse …").click();
    h.run();
    // the dialog is open: leave the page and come back
    settings_page(&mut h, "General");
    assert!(h.query_by_label("SQLite file").is_none());
    wait_ms(&mut h, 100);
    settings_page(&mut h, "Storage");
    release.send(()).unwrap();
    let shown = other.join("deepdive.sqlite").display().to_string();
    step_until(&mut h, "the picked folder", |h| {
        // egui exposes the hint as no label
        h.get_all_by_role(Role::TextInput)
            .any(|n| n.value().as_deref() == Some(shown.as_str()))
    });
}

#[test]
fn settings_fit_a_narrower_window() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let mut h = harness_picking(tmp.path(), &other);
    h.set_size(eframe::egui::vec2(1100.0, 900.0));
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    // the details column (340 px) and the collapsed margins stay to the right of the page
    let page_right = 1100.0 - 340.0;
    let right_edge = |n: &egui_kittest::Node| n.accesskit_node().bounding_box().map_or(f64::MAX, |r| r.x1);
    settings_page(&mut h, "Map");
    let url = right_edge(&h.get_by_role_and_label(Role::TextInput, "Tile URL"));
    assert!(url <= page_right, "tile URL field reaches {url}");
    settings_page(&mut h, "Storage");
    h.get_by_label("SQLite file").click();
    h.run();
    let browse = right_edge(&h.get_by_label("Browse …"));
    assert!(browse <= page_right, "Browse button reaches {browse}");
    h.get_by_label("Browse …").click();
    let shown = other.join("deepdive.sqlite").display().to_string();
    step_until(&mut h, "the picked folder", |h| {
        // egui exposes the hint as no label
        h.get_all_by_role(Role::TextInput)
            .any(|n| n.value().as_deref() == Some(shown.as_str()))
    });
}

#[test]
fn map_setting_is_off_by_default_and_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    h.set_size(eframe::egui::vec2(1440.0, 2000.0));
    h.run();
    assert!(
        !Config::load(&Dirs::in_dir(tmp.path()).config_file).is_ok_and(|c| c.map_enabled),
        "off by default"
    );
    settings_page(&mut h, "Map");
    h.get_by_label("Load map tiles from the internet").click();
    h.run();
    saved_config(&mut h, tmp.path(), |c| c.map_enabled);
    settings_page(&mut h, "General");
    h.get_by_label("Check for updates at startup").click();
    h.run();
    saved_config(&mut h, tmp.path(), |c| !c.check_updates);
}

#[test]
fn move_index_to_another_sqlite_file_and_keep_the_old_one() {
    let tmp = tempfile::tempdir().unwrap();
    let other = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let mut h = harness_picking(tmp.path(), &other);
    let dir = sample_dir(tmp.path());
    seed(&mut h, &dir);
    h.get_by_label("Settings").click();
    h.run();
    // tall enough that the whole settings page is visible
    h.set_size(eframe::egui::vec2(1440.0, 2000.0));
    settings_page(&mut h, "Storage");
    h.get_by_label("SQLite file").click();
    h.run();
    h.get_by_label("Browse …").click();
    let target = other.join("deepdive.sqlite");
    let shown = target.display().to_string();
    step_until(&mut h, "the picked folder", |h| {
        // egui exposes the hint as no label
        h.get_all_by_role(Role::TextInput)
            .any(|n| n.value().as_deref() == Some(shown.as_str()))
    });
    h.get_by_label("Move the index there").click();
    step_until(&mut h, "the question", |h| h.query_by_label("Move").is_some());
    h.get_by_label("Move").click();
    step_until(&mut h, "the end of the copy", |h| h.query_by_label("Keep").is_some());
    h.get_by_label("Keep").click();
    h.run();
    assert!(h.query_by_label("Keep").is_none());
    let store = h.state().store().unwrap().clone();
    assert_eq!(
        store.list_spaces().unwrap()[0].name,
        "Familie",
        "the new store has the data"
    );
    assert!(
        Dirs::in_dir(tmp.path()).data_dir.join("deepdive.sqlite").exists(),
        "the old store stays"
    );
    saved_config(&mut h, tmp.path(), |c| {
        c.sqlite_path.as_deref() == Some(target.as_path())
    });
    // the library still works on the new store
    h.get_by_label("Grid").click();
    step_until(&mut h, "the hits", |h| h.query_by_label("Hits: 3").is_some());
}

/// A harness `width` points wide.
fn harness_width(base: &Path, width: f32) -> Harness<'static, App> {
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(base), cfg);
    Harness::builder()
        .with_size([width, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app)
}

#[test]
fn top_bar_has_no_info_button() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    assert!(h.query_by_role_and_label(Role::Button, "i").is_none());
}

#[test]
fn search_field_grows_with_the_window() {
    let width_at = |w: f32| {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = harness_width(tmp.path(), w);
        ready(&mut h);
        h.run();
        h.get_all_by_role(Role::TextInput).next().unwrap().rect().width()
    };
    let (narrow, wide) = (width_at(1000.0), width_at(1600.0));
    assert!(wide >= narrow + 400.0, "search field: {narrow} at 1000, {wide} at 1600");
}

#[test]
fn top_bar_buttons_sit_at_the_right_edge() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness_width(tmp.path(), 1600.0);
    ready(&mut h);
    h.run();
    let right = h.get_by_role_and_label(Role::Button, "Settings").rect().right();
    assert!((1600.0 - 16.0..=1600.0).contains(&right), "gear ends at {right}");
}

// ---- info dialog and fixed texts ----------------------------------------------------------------------------

#[test]
fn info_dialog_shows_version_and_donation_links() {
    use deepdive::actions::RecordingUrlOpener;
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    let opener = Arc::new(RecordingUrlOpener::default());
    h.state_mut().set_url_opener(opener.clone());
    let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
    // at the bottom of the left column; a click there opens the info window too
    assert_eq!(h.query_all_by_label(&version).count(), 1);
    assert!(h.query_by_role_and_label(Role::Button, "PayPal").is_none());
    h.get_by_label(&version).click();
    h.run();
    h.get_by_role_and_label(Role::Button, "PayPal");
    h.get_by_role_and_label(Role::Button, "Close").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    h.get_by_label("Info").click();
    h.run();
    h.get_by_role_and_label(Role::Button, "About deepdive …").click();
    h.run();
    assert_eq!(
        h.query_all_by_label(&version).count(),
        3,
        "left column, Info page and info window"
    );
    h.get_by_role_and_label(Role::Button, "PayPal");
    // Nothing is opened before a click.
    assert!(opener.urls().is_empty());
    h.get_by_role_and_label(Role::Button, "Ko-fi").click();
    step_until(&mut h, "the opener call", |_| !opener.urls().is_empty());
    assert_eq!(opener.urls(), ["https://ko-fi.com/A0A05OS1A"]);
    h.get_by_role_and_label(Role::Button, "PayPal").click();
    step_until(&mut h, "the second call", |_| opener.urls().len() == 2);
    assert_eq!(opener.urls()[1], "https://paypal.me/lizo");
}

/// Texts shown to the user come from the catalogs; a literal with a space and a lower-case letter in a widget
/// call is almost certainly prose. Proper names are allowed.
#[test]
fn no_hardcoded_ui_text() {
    const CALLS: [&str; 8] = [
        "label(",
        "button(",
        "RichText::new(",
        "heading(",
        "small_button(",
        "hyperlink_to(",
        "on_hover_text(",
        "selectable_label(",
    ];
    const ALLOWED: [&str; 5] = ["deepdive", "PostgreSQL", "SQLite", "Ko-fi", "PayPal"];
    let mut files = Vec::new();
    rs_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui"), &mut files);
    let mut found = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        // Unit tests inside the file are not user interface.
        let code = text.split("#[cfg(test)]").next().unwrap();
        for call in CALLS {
            for (at, _) in code.match_indices(call) {
                let rest = &code[at + call.len()..];
                // Only a literal directly as (first) argument: `label("..")` or `label(format!(..` is not matched.
                let Some(rest) = rest.trim_start().strip_prefix('"') else {
                    continue;
                };
                let Some(end) = rest.find('"') else { continue };
                let literal = &rest[..end];
                let mut stripped = literal.to_string();
                for name in ALLOWED {
                    stripped = stripped.replace(name, "");
                }
                if stripped.contains(' ') && stripped.chars().any(char::is_lowercase) {
                    found.push(format!("{}: {call}\"{literal}\"", file.display()));
                }
            }
        }
    }
    assert!(found.is_empty(), "hard-coded UI text:\n{}", found.join("\n"));
}

/// The text of a startup thread that ended unexpectedly comes from the catalog.
#[test]
fn startup_failure_text_is_translated() {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app.rs")).unwrap();
    assert!(!src.contains("ended unexpectedly"));
}

// ---- map -----------------------------------------------------------------------------------------------------

use deepdive::form::GpsMode;
use deepdive::map::Fetch;
use eframe::egui::{Event, Modifiers, PointerButton, pos2};
use walkers::{MercatorProjection, Projection, lat_lon};

/// Counts every request instead of reaching the internet.
#[derive(Default)]
struct CountingFetch(std::sync::atomic::AtomicUsize);

impl Fetch for CountingFetch {
    fn get(&self, _url: &str, _user_agent: &str) -> Result<Vec<u8>, String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err("offline".into())
    }
}

/// `bild0.jpg` and `bild1.jpg` are two files close to each other in Berlin (Canon, Sony), `bild2.jpg` is in Munich
/// (Canon).
fn seed_gps(h: &mut Harness<'static, App>, dir: &Path) {
    seed(h, dir);
    let spots = [
        ("bild0.jpg", 52.52, 13.405, "Canon"),
        ("bild1.jpg", 52.5205, 13.406, "Sony"),
        ("bild2.jpg", 48.137, 11.575, "Canon"),
    ];
    let store = h.state().store().unwrap().clone();
    for (name, lat, lon, make) in spots {
        let id = h.state().lib.results.hits.iter().find(|x| x.name == name).unwrap().id;
        let extracted = Extracted {
            meta: MediaMeta {
                make: Some(make.into()),
                lat: Some(lat),
                lon: Some(lon),
                ..MediaMeta::default()
            },
            ..Extracted::default()
        };
        store.save_extracted(&[(id, Ok(extracted))]).unwrap();
    }
}

/// The map view, with the section fitted around the files and the clusters of that section shown.
fn open_map(h: &mut Harness<'static, App>) {
    h.get_by_label("Map").click();
    step_until(h, "the fitted map", |h| {
        h.state().lib.map.fitted() && h.query_by_label("Cluster: 2 files").is_some()
    });
    h.run();
}

#[test]
fn map_view_shows_clusters_without_tiles() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);

    // two cells: the two Berlin files are one cluster, the Munich file a single point
    assert!(h.query_by_label("Cluster: 2 files").is_some());
    assert!(h.query_by_label("File: bild2.jpg").is_some());
    assert_eq!(h.state().lib.map.clusters.len(), 2);
    assert!(h.query_by_label_contains("Map tiles are off").is_some());
    assert_eq!(
        h.get_all_by_label("Settings").count(),
        2,
        "the notice has a button to the settings next to the view switcher"
    );
    assert!(h.state().lib.map.tiles.is_none(), "no tile source, so no network");
    assert!(
        h.query_by_label_contains("OpenStreetMap").is_none(),
        "no attribution without tiles"
    );
}

#[test]
fn map_notice_settings_button_opens_the_map_page() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);
    // the notice's button comes after the view switcher's
    h.get_all_by_label("Settings").last().unwrap().click();
    h.run();
    h.set_size(eframe::egui::vec2(1440.0, 2000.0));
    h.run();
    assert!(h.query_by_label("Load map tiles from the internet").is_some());
}

#[test]
fn click_single_point_selects_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);

    h.get_by_label("File: bild2.jpg").click();
    step_until(&mut h, "the details", |h| h.state().lib.detail.is_some());
    h.run();
    assert!(h.query_by_label("bild2.jpg").is_some(), "the details show the name");
    assert_eq!(h.state().lib.selected, h.state().lib.detail.as_ref().map(|d| d.id));
}

#[test]
fn click_cluster_zooms_in() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);

    let before = h.state().lib.map.memory.zoom();
    h.get_by_label("Cluster: 2 files").click();
    h.run();
    let after = h.state().lib.map.memory.zoom();
    assert!((after - (before + 2.0)).abs() < 1e-9, "{before} -> {after}");
    let at = h.state().lib.map.memory.detached().unwrap();
    assert!(
        (at.y() - 52.52).abs() < 0.01 && (at.x() - 13.405).abs() < 0.01,
        "centred on the cluster: {at:?}"
    );
}

#[test]
fn shift_drag_sets_gps_filter() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);

    // a fixed section, so that screen positions can be computed
    {
        let memory = &mut h.state_mut().lib.map.memory;
        memory.center_at(lat_lon(50.5, 12.5));
        memory.set_zoom(6.0).unwrap();
    }
    h.run();
    let rect = h.get_by_label("Map area").rect();
    let center = MercatorProjection.project(lat_lon(50.5, 12.5), 6.0);
    let at = |lat: f64, lon: f64| {
        let p = MercatorProjection.project(lat_lon(lat, lon), 6.0);
        pos2(
            rect.center().x + (p.x() - center.x()) as f32,
            rect.center().y + (p.y() - center.y()) as f32,
        )
    };
    // a box around Berlin only
    let (a, b) = (at(53.5, 11.0), at(51.5, 15.0));
    let mid = pos2((a.x + b.x) / 2.0, (a.y + b.y) / 2.0);
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::SHIFT,
    };
    h.event(Event::ModifiersChanged(Modifiers::SHIFT));
    h.step();
    h.event(Event::PointerMoved(a));
    h.step();
    h.event(button(a, true));
    h.step();
    h.event(Event::PointerMoved(mid));
    h.step();
    h.event(Event::PointerMoved(b));
    h.step();
    h.event(button(b, false));
    h.step();
    h.event(Event::ModifiersChanged(Modifiers::NONE));
    h.step();

    assert_eq!(h.state().lib.form.gps_mode, GpsMode::BBox);
    let memory = &h.state().lib.map.memory;
    let at = memory.detached().unwrap();
    assert!(
        memory.zoom() == 6.0 && (at.y() - 50.5).abs() < 1e-9 && (at.x() - 12.5).abs() < 1e-9,
        "the section did not move while selecting: {at:?}"
    );
    step_until(&mut h, "the two Berlin files", |h| {
        h.query_by_label("Hits: 2").is_some()
    });
    // the map follows the new search: the Munich file is gone
    step_until(&mut h, "the map without Munich", |h| {
        h.query_by_label("File: bild2.jpg").is_none()
    });
    // and the area can be taken off again
    h.get_by_label("Clear area").click();
    step_until(&mut h, "all three files", |h| h.query_by_label("Hits: 3").is_some());
    assert_eq!(h.state().lib.form.gps_mode, GpsMode::Any);
}

#[test]
fn map_honours_search_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);

    h.state_mut().lib.form.make = Some("Canon".into());
    wait_ms(&mut h, 600);
    // Canon: one Berlin file and the Munich file, so no cluster any more
    step_until(&mut h, "fewer points", |h| {
        h.query_by_label("Cluster: 2 files").is_none()
    });
    step_until(&mut h, "both points", |h| {
        h.query_by_label("File: bild0.jpg").is_some() && h.query_by_label("File: bild2.jpg").is_some()
    });
    assert!(h.query_by_label("File: bild1.jpg").is_none());
}

#[test]
fn map_tiles_follow_the_settings_and_only_exist_when_on() {
    use std::sync::atomic::Ordering;
    let tmp = tempfile::tempdir().unwrap();
    let fetch = Arc::new(CountingFetch::default());
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        ..Config::default()
    };
    let mut app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
    app.set_tile_fetch(fetch.clone());
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    ready(&mut h);

    // off: the map view never asks for tiles
    h.get_by_label("Map").click();
    wait_ms(&mut h, 300);
    assert!(h.state().lib.map.tiles.is_none());
    assert_eq!(fetch.0.load(Ordering::SeqCst), 0);

    // on in the settings: a tile source with its attribution
    h.get_by_label("Grid").click();
    h.run();
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Map");
    h.get_by_role_and_label(Role::CheckBox, "Load map tiles from the internet")
        .click();
    h.run();
    // the view switcher is the highest "Map" button (the settings list has one too)
    h.get_all_by_role_and_label(Role::Button, "Map")
        .min_by(|a, b| {
            let y = |n: &egui_kittest::Node| n.accesskit_node().bounding_box().map_or(0.0, |r| r.y0);
            y(a).total_cmp(&y(b))
        })
        .unwrap()
        .click();
    h.run();
    assert!(h.state().lib.map.tiles.is_some());
    assert!(h.query_by_label_contains("OpenStreetMap contributors").is_some());
    assert!(h.query_by_label_contains("Map tiles are off").is_none());
    step_until(&mut h, "a tile request", |_| fetch.0.load(Ordering::SeqCst) > 0);

    // off again: the tile source is dropped
    h.get_by_label("Settings").click();
    h.run();
    h.get_by_role_and_label(Role::CheckBox, "Load map tiles from the internet")
        .click();
    h.run();
    assert!(h.state().lib.map.tiles.is_none());
}

#[test]
fn small_marker_on_a_big_cluster_still_gets_the_click() {
    use deepdive_core::query::MapCluster;
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_gps(&mut h, &dir);
    open_map(&mut h);
    wait_ms(&mut h, 400);

    // the store answers biggest first: a big cluster, and a single dot a few pixels beside its centre
    let id = h
        .state()
        .lib
        .results
        .hits
        .iter()
        .find(|x| x.name == "bild2.jpg")
        .unwrap()
        .id;
    let (zoom, center) = {
        let m = &h.state().lib.map.memory;
        (m.zoom(), m.detached().unwrap())
    };
    let p = MercatorProjection.project(center, zoom);
    let beside = MercatorProjection.unproject(walkers::Position::new(p.x() + 6.0, p.y()), zoom);
    h.state_mut().lib.map.clusters = vec![
        MapCluster {
            lat: center.y(),
            lon: center.x(),
            count: 50,
            file_id: None,
        },
        MapCluster {
            lat: beside.y(),
            lon: beside.x(),
            count: 1,
            file_id: Some(id),
        },
    ];
    h.run();
    h.get_by_label("File: bild2.jpg").click();
    h.run();
    assert_eq!(h.state().lib.selected, Some(id), "the dot is on top of the cluster");
}

// ---- statistics -------------------------------------------------------------------------------------------------

/// Groups the digits of `n` in threes with `sep`.
fn grouped(n: u64, sep: &str) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push_str(sep);
        }
        out.push(c);
    }
    out
}

fn open_statistics(h: &mut Harness<'static, App>, page: &str) {
    step_until(h, "the demo index", |h| h.state().lib.all_count.is_some());
    h.get_by_label("Settings").click();
    h.run();
    settings_page(h, page);
    step_until(h, "the statistics", |h| h.state().lib.stats.is_some());
}

#[test]
fn statistics_page_shows_numbers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 1500);
    open_statistics(&mut h, "Statistics");
    h.run();
    let stats = h.state().lib.stats.clone().unwrap().unwrap();
    assert!(stats.files >= 1000, "the demo has thousands of files: {}", stats.files);
    for (label, n) in [
        ("Files", stats.files),
        ("Photos", stats.photos),
        ("Videos", stats.videos),
    ] {
        assert!(h.query_all_by_label(label).next().is_some(), "row {label}");
        let text = grouped(n, ",");
        assert!(h.query_all_by_label(&text).next().is_some(), "{label} shown as {text}");
    }
    // the table of folders: one row per root, with its name and file count
    let roots = h.state().lib.roots.clone();
    assert!(!roots.is_empty());
    for root in roots {
        assert!(
            h.query_all_by_label(&root.label).next().is_some(),
            "row of {}",
            root.label
        );
        let text = grouped(root.file_count, ",");
        assert!(
            h.query_all_by_label(&text).next().is_some(),
            "{text} files of {}",
            root.label
        );
    }
    assert!(h.query_by_label("Refresh").is_some());
}

#[test]
fn statistics_numbers_follow_the_language() {
    let tmp = tempfile::tempdir().unwrap();
    let app = App::for_demo(
        Dirs::in_dir(tmp.path()),
        deepdive_core::i18n::Lang::De,
        1500,
        Arc::new(|| {}),
    );
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    step_until(&mut h, "the demo index", |h| h.state().lib.all_count.is_some());
    h.get_by_label("Einstellungen").click();
    h.run();
    settings_page(&mut h, "Statistik");
    step_until(&mut h, "the statistics", |h| h.state().lib.stats.is_some());
    h.run();
    let files = h.state().lib.stats.clone().unwrap().unwrap().files;
    let text = grouped(files, ".");
    assert!(h.query_all_by_label(&text).next().is_some(), "{text}");
}

#[test]
fn statistics_missing_size_shows_dash() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    open_statistics(&mut h, "Statistics");
    h.state_mut().lib.stats = Some(Ok(deepdive_core::store::IndexStats {
        db_bytes: None,
        thumb_bytes: None,
        files: 7,
        ..Default::default()
    }));
    h.run();
    assert!(
        h.query_all_by_label("\u{2013}").count() >= 2,
        "database and thumbnail size are dashes"
    );
}

// ---- demo mode --------------------------------------------------------------------------------------------------

fn demo_harness(base: &Path, files: usize) -> Harness<'static, App> {
    let app = App::for_demo(
        Dirs::in_dir(base),
        deepdive_core::i18n::Lang::En,
        files,
        Arc::new(|| {}),
    );
    Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app)
}

/// Every file and folder below `dir`.
fn everything_below(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(everything_below(&path));
        }
        found.push(path);
    }
    found
}

#[test]
fn demo_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    ready(&mut h);
    assert!(h.state().is_demo());
    wait_ms(&mut h, 400);
    // search, a setting, the map view and the settings view: all in memory only
    h.state_mut().lib.form.text = "IMG".into();
    wait_ms(&mut h, 400);
    h.get_by_label("Map").click();
    h.run();
    h.get_all_by_label("Settings").next().unwrap().click();
    h.run();
    h.get_by_label("Dark").click();
    h.run();
    assert!(h.ctx.global_style().visuals.dark_mode, "the setting took effect");
    wait_ms(&mut h, 400);
    h.state_mut().shutdown();
    assert_eq!(
        everything_below(tmp.path()),
        Vec::<PathBuf>::new(),
        "demo mode wrote files"
    );
    assert!(!h.state().index.is_running(), "no indexing in demo mode");
    assert!(h.state().index.status().is_none(), "no indexer in demo mode");
    assert!(
        h.state().lib.index_requests.is_empty(),
        "no index requests in demo mode"
    );
}

#[test]
fn demo_title_and_disabled_open() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    ready(&mut h);
    assert!(h.query_by_label("Demo").is_some(), "the demo marker is shown");
    assert!(h.query_by_label("Index now").is_none(), "no indexing in demo mode");
    step_until(&mut h, "hits", |h| !h.state().lib.results.hits.is_empty());
    let name = h.state().lib.results.hits[0].name.clone();
    select_and_wait_for_detail(&mut h, &name);
    for label in ["Open", "Show in Explorer", "Show in Finder", "Show in file manager"] {
        if let Some(button) = h.query_by_role_and_label(Role::Button, label) {
            assert!(button.accesskit_node().is_disabled(), "{label} must be disabled");
        }
    }
    assert!(h.query_by_role_and_label(Role::Button, "Open").is_some());
    assert!(h.query_by_label("Demo data").is_some(), "the hint says why");
    h.get_by_label("Settings").click();
    h.run();
    h.set_size(eframe::egui::vec2(1440.0, 2400.0));
    h.run();
    settings_page(&mut h, "Storage");
    assert!(h.query_by_label("Not available in demo mode").is_some());
    assert!(
        h.get_by_role_and_label(Role::Button, "Test connection")
            .accesskit_node()
            .is_disabled()
    );
}

/// `cargo test -p deepdive --release --test ui -- --ignored --nocapture demo_100k_timing`
#[test]
#[ignore = "timing with 100 000 demo files; run by hand in release mode"]
fn demo_100k_timing() {
    use eframe::egui;
    let tmp = tempfile::tempdir().unwrap();
    let built = Instant::now();
    let mut h = demo_harness(tmp.path(), 100_000);
    step_until(&mut h, "the demo library", |h| h.query_by_label(LEFT).is_some());
    println!("build + first frame: {:.1?}", built.elapsed());
    step_until(&mut h, "hits", |h| !h.state().lib.results.hits.is_empty());
    // typing: the time from the new text to the new result page
    for text in ["I", "IM", "Canon", "beach"] {
        h.state_mut().lib.form.text = text.into();
        let start = Instant::now();
        let before = h.state().lib.results.gen_no;
        let mut worst = Duration::ZERO;
        step_until(&mut h, "the search", |h| h.state().lib.results.gen_no != before);
        wait_ms(&mut h, 300);
        for _ in 0..5 {
            let t = Instant::now();
            h.step();
            worst = worst.max(t.elapsed());
        }
        println!(
            "search {text:?}: {:.0?} until results ({} hits), worst frame after {:.1?}",
            start.elapsed(),
            h.state().lib.results.total,
            worst
        );
    }
    h.state_mut().lib.form.text.clear();
    wait_ms(&mut h, 800);
    // scrolling the grid
    h.event(egui::Event::PointerMoved(egui::pos2(700.0, 450.0)));
    let mut worst = Duration::ZERO;
    let mut sum = Duration::ZERO;
    for _ in 0..120 {
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -400.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        });
        let t = Instant::now();
        h.step();
        let d = t.elapsed();
        worst = worst.max(d);
        sum += d;
        std::thread::sleep(Duration::from_millis(10));
    }
    println!(
        "scrolling: mean frame {:.1?}, worst {:.1?} over 120 frames",
        sum / 120,
        worst
    );
}

#[test]
fn demo_makes_no_network_access() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    let fetch = Arc::new(CountingFetch::default());
    h.state_mut().set_tile_fetch(fetch.clone());
    ready(&mut h);
    // the map setting is locked; clicking it changes nothing
    h.get_all_by_label("Settings").next().unwrap().click();
    h.run();
    h.set_size(eframe::egui::vec2(1440.0, 2400.0));
    h.run();
    settings_page(&mut h, "Map");
    h.get_by_label("Load map tiles from the internet").click();
    h.run();
    h.get_all_by_label("Map").next().unwrap().click();
    wait_ms(&mut h, 600);
    assert_eq!(
        fetch.0.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "demo mode fetched a tile"
    );
    assert!(h.state().lib.map.tiles.is_none());
}

#[test]
fn scene_setup_selects_a_rich_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    ready(&mut h);
    step_until(&mut h, "hits", |h| !h.state().lib.results.hits.is_empty());
    let scene = deepdive::screenshots::scenes()
        .into_iter()
        .find(|s| s.name == "details")
        .expect("a details scene");
    (scene.setup)(h.state_mut());
    assert!(h.state().lib.selected.is_some(), "a file is selected");
    step_until(&mut h, "the details", |h| h.state().lib.detail.is_some());
    let tags = h.state().lib.detail.as_ref().unwrap().tags.len();
    assert!(tags >= 20, "only {tags} raw fields");
    h.run();
    // the raw fields are unfolded
    assert!(
        h.get_all_by_label("EXIF").next().is_some(),
        "the raw EXIF group is shown"
    );
}

#[test]
fn demo_settings_do_not_search_the_machine_for_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 100);
    ready(&mut h);
    h.get_all_by_label("Settings").next().unwrap().click();
    h.run();
    settings_page(&mut h, "Tools");
    wait_ms(&mut h, 600);
    // a screenshot must not show paths of the machine it is taken on
    assert!(h.query_by_label_contains("Found:").is_none());
}

// ---- updates ----------------------------------------------------------------------------------------------------

/// GitHub and the download, answered from memory; counts what was asked.
struct FakeGithub {
    release: String,
    download: Vec<u8>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl deepdive::update::Http for FakeGithub {
    fn get(&self, url: &str, _limit: u64) -> anyhow::Result<Vec<u8>> {
        self.asked.lock().unwrap().push(url.to_string());
        if url == deepdive::update::LATEST {
            Ok(self.release.clone().into_bytes())
        } else if url == "https://example.org/download" {
            Ok(self.download.clone())
        } else {
            anyhow::bail!("no route for {url}")
        }
    }
}

impl FakeGithub {
    fn downloads(&self) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|u| u.contains("example.org"))
            .count()
    }
}

/// A fake release 99.0.0 for this platform whose archive holds `program`; `digest` is what GitHub "reports".
fn fake_github(program: &[u8], good_digest: bool) -> Arc<FakeGithub> {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    let platform = deepdive::update::PLATFORM.expect("a supported platform");
    let (name, bytes) = if platform.starts_with("windows") {
        let name = format!("deepdive-v99.0.0-{platform}.zip");
        let mut zipped = Vec::new();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zipped));
        zip.start_file(
            format!("deepdive-v99.0.0-{platform}/deepdive.exe"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(program).unwrap();
        zip.finish().unwrap();
        (name, zipped)
    } else {
        let name = format!("deepdive-v99.0.0-{platform}.tar.gz");
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(program.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, format!("deepdive-v99.0.0-{platform}/deepdive"), program)
            .unwrap();
        (name, tar.into_inner().unwrap().finish().unwrap())
    };
    let hex: String = Sha256::digest(if good_digest { &bytes[..] } else { b"other" })
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let release = format!(
        r#"{{"tag_name":"v99.0.0","body":"**Faster** search and a map.","assets":[{{"name":"{name}","browser_download_url":"https://example.org/download","digest":"sha256:{hex}"}}]}}"#
    );
    Arc::new(FakeGithub {
        release,
        download: bytes,
        asked: Default::default(),
    })
}

fn updater_for(github: &Arc<FakeGithub>, dir: &Path, target: &Path) -> deepdive::update::Updater {
    let target = target.to_path_buf();
    let installer = deepdive::update::Installer {
        http: github.clone(),
        limit: deepdive::update::MAX_DOWNLOAD,
        staged: Some(dir.join("deepdive.update")),
        replace: Arc::new(move |staged| {
            std::fs::copy(staged, &target)?;
            Ok(())
        }),
    };
    deepdive::update::Updater::with(github.clone(), installer, Arc::new(|| {}))
}

#[test]
fn update_button_opens_dialog_and_install_needs_click() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("program");
    std::fs::write(&target, b"old").unwrap();
    let github = fake_github(b"new program", true);
    let mut h = harness(tmp.path());
    ready(&mut h);
    assert!(
        h.query_by_label_contains("available").is_none(),
        "no button before the check"
    );
    h.state_mut().set_updater(updater_for(&github, tmp.path(), &target));
    assert!(h.state_mut().start_update_check());
    step_until(&mut h, "the update button", |h| {
        h.query_by_label("Version 99.0.0 available").is_some()
    });
    assert!(
        h.query_by_label("Update").is_none(),
        "the dialog is closed until the button is clicked"
    );
    h.get_by_label("Version 99.0.0 available").click();
    h.run();
    assert!(h.query_by_label("Update").is_some(), "the dialog is open");
    assert!(
        h.query_by_label_contains("Faster search and a map.").is_some(),
        "release notes are shown as text"
    );
    // "Later" closes the dialog but keeps the button; nothing was downloaded
    h.get_by_label("Later").click();
    h.run();
    assert!(h.query_by_label("Update").is_none());
    assert!(h.query_by_label("Version 99.0.0 available").is_some());
    h.get_by_label("Version 99.0.0 available").click();
    h.run();
    wait_ms(&mut h, 200);
    assert_eq!(
        github.downloads(),
        0,
        "nothing is downloaded without the click on install"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert!(!h.state().restart_pending());
    h.get_by_label("Install and restart").click();
    step_until(&mut h, "the restart", |h| h.state().restart_pending());
    assert_eq!(github.downloads(), 1);
    assert_eq!(std::fs::read(&target).unwrap(), b"new program");
}

#[test]
fn failed_install_is_shown_and_the_app_keeps_running() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("program");
    std::fs::write(&target, b"old").unwrap();
    let github = fake_github(b"evil program", false);
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.state_mut().set_updater(updater_for(&github, tmp.path(), &target));
    assert!(h.state_mut().start_update_check());
    step_until(&mut h, "the update button", |h| {
        h.query_by_label("Version 99.0.0 available").is_some()
    });
    h.get_by_label("Version 99.0.0 available").click();
    h.run();
    h.get_by_label("Install and restart").click();
    step_until(&mut h, "the error", |h| {
        h.query_by_label_contains("could not be installed").is_some()
    });
    assert!(h.query_by_label_contains("checksum").is_some(), "the reason is shown");
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert!(!h.state().restart_pending(), "the app keeps running");
    assert!(
        h.query_by_label("Install and restart").is_some(),
        "another try is possible"
    );
}

#[test]
fn no_update_check_when_disabled_or_in_demo() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("program");
    let github = fake_github(b"x", true);
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        check_updates: false,
        ..Config::default()
    };
    let mut app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
    app.set_updater(updater_for(&github, tmp.path(), &target));
    assert!(!app.start_update_check());
    let mut demo = App::for_demo(
        Dirs::in_dir(tmp.path()),
        deepdive_core::i18n::Lang::En,
        10,
        Arc::new(|| {}),
    );
    demo.set_updater(updater_for(&github, tmp.path(), &target));
    assert!(!demo.start_update_check());
    std::thread::sleep(Duration::from_millis(150));
    assert!(github.asked.lock().unwrap().is_empty(), "no request was made");
}

#[test]
fn restart_uses_the_path_taken_at_start() {
    let tmp = tempfile::tempdir().unwrap();
    let h = harness(tmp.path());
    assert_eq!(h.state().exe_path(), std::env::current_exe().ok().as_deref());
}

// ---- interface polish (plan 3 leftovers) --------------------------------------------------------------------------

/// A harness whose context gets `fonts` installed (the test harness panics on a glyph no font has).
fn harness_with_fonts(base: &Path, language: &str, fonts: fn(&eframe::egui::Context)) -> Harness<'static, App> {
    let cfg = Config {
        language: Some(language.into()),
        scan_on_start: false,
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(base), cfg);
    Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(move |ctx| {
            egui_extras::install_image_loaders(ctx);
            fonts(ctx);
        })
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app)
}

#[test]
fn icons_have_accessible_labels() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed_with_camera(&mut h, &dir);
    // the gear is painted, but screen readers and tests find it by the catalog's name
    let gear = h.get_by_label("Settings");
    assert_eq!(gear.accesskit_node().role(), Role::Button, "the gear is a button");
    select_and_wait_for_detail(&mut h, "bild1.jpg");
    // "Find similar" has a painted arrow instead of a glyph and an ellipsis in the text
    let similar = h.get_by_label("Find similar");
    assert!(!similar.accesskit_node().is_disabled());
    assert!(h.query_by_label("Find similar …").is_none());
    assert!(
        h.query_by_label_contains("▾").is_none(),
        "the arrow is painted, not a glyph in the text"
    );
    h.get_by_label("Find similar").click();
    h.run();
    assert!(h.query_by_label("Same camera").is_some(), "the menu still opens");
}

#[test]
fn cjk_in_sidebar_triggers_font_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_with_fonts(tmp.path(), "en", deepdive::fonts::install_ui_cjk);
    h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(&dir)));
    ready(&mut h);
    wait_ms(&mut h, 100);
    assert_eq!(h.state().cjk_loads(), 0, "plain text needs no system font");
    // a space with a Japanese name, no hit with CJK in it
    let store = h.state().store().unwrap().clone();
    store.create_space("設定").unwrap();
    h.state_mut().refresh_library();
    step_until(&mut h, "the system font load", |h| h.state().cjk_loads() == 1);
    wait_ms(&mut h, 200);
    store.create_space("検索").unwrap();
    h.state_mut().refresh_library();
    wait_ms(&mut h, 200);
    assert_eq!(h.state().cjk_loads(), 1, "loaded once, not once per CJK text");
}

#[test]
fn french_thousands_render_without_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_in(tmp.path(), "fr");
    step_until(&mut h, "the library", |h| h.state().store().is_some());
    h.run();
    seed_many(&mut h, &dir, 12_345);
    step_until(&mut h, "12 345 hits", |h| h.state().lib.results.total == 12_345);
    h.run();
    assert!(
        h.query_all_by_label_contains("12\u{202f}345").count() > 0,
        "the hit count is shown with the narrow no-break space"
    );
}

#[test]
fn settings_text_fields_save_while_still_focused() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Indexing");
    type_into(&mut h, "Image extensions", ", zzz");
    // typing only: the field keeps focus, nothing is written before the quiet time
    let file = Dirs::in_dir(tmp.path()).config_file;
    assert!(
        !Config::load(&file).is_ok_and(|c| c.image_exts.last().is_some_and(|e| e == "zzz")),
        "not saved on every keystroke"
    );
    wait_ms(&mut h, 700);
    saved_config(&mut h, tmp.path(), |c| c.image_exts.last().is_some_and(|e| e == "zzz"));
}

#[test]
fn settings_offer_to_delete_the_old_store_later() {
    use deepdive_core::config::OldStore;
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("old.sqlite");
    drop(deepdive_core::store::SqliteStore::open(&old).unwrap()); // a real (empty) index file
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        old_store: Some(OldStore::Sqlite(old.clone())),
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
    let mut h = Harness::builder()
        .with_size([1440.0, 2000.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Storage");
    assert!(
        h.query_by_label("Delete old storage …").is_some(),
        "offered while the old store is known"
    );
    h.get_by_label("Delete old storage …").click();
    step_until(&mut h, "the question", |h| {
        h.query_by_label("Delete the old storage?").is_some()
    });
    h.get_by_label("Delete").click();
    step_until(&mut h, "the deletion", |_| !old.exists());
    step_until(&mut h, "the button to go", |h| {
        h.query_by_label("Delete old storage …").is_none()
    });
    saved_config(&mut h, tmp.path(), |c| c.old_store.is_none());
}

#[test]
fn clicking_a_folder_selects_it() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    let label = h.state().lib.roots[0].label.clone();
    let space = h.state().lib.spaces[0].id;
    h.state_mut().lib.open_space = Some(space);
    h.run();
    let folder = format!("{label} (3)");
    step_until(&mut h, "the folder row with its count", |h| {
        h.query_by_label(&folder).is_some()
    });
    h.get_by_label(&folder).click();
    step_until(&mut h, "the folder to be selected", |h| {
        h.state().lib.form.folder.is_some()
    });
    wait_ms(&mut h, 500);
    let lib = &h.state().lib;
    assert_eq!(lib.form.space, None, "the space is not selected any more");
    let (under, scope) = lib.form.folder.clone().unwrap();
    assert_eq!((under, scope.sub_path.as_str()), (Some(space), ""));
    let all_files = h.get_by_label_contains("All files");
    assert!(
        all_files.accesskit_node().toggled() != Some(Toggled::True),
        "\"All files\" is not highlighted"
    );
    assert!(h.get_by_label(&folder).accesskit_node().toggled() == Some(Toggled::True));
    assert!(h.get_by_label("Familie (3)").accesskit_node().toggled() != Some(Toggled::True));
    assert_eq!(h.state().lib.total(), Some(3), "the hits are the folder's files");
    // the space click selects the space again and drops the folder
    h.get_by_label("Familie (3)").click();
    wait_ms(&mut h, 500);
    assert_eq!(h.state().lib.form.folder, None);
    assert_eq!(h.state().lib.form.space, Some(space));
    assert!(h.get_by_label(&folder).accesskit_node().toggled() != Some(Toggled::True));
}

/// A space "Reisen" with one folder whose files lie in subfolders: `2024/Italien` (2), `2024` (1), `2023` (1)
/// and one file at the top. Returns the root id.
fn seed_tree(h: &mut Harness<'static, App>, dir: &Path) -> i64 {
    let store = h.state().store().unwrap().clone();
    let space = store.create_space("Reisen").unwrap();
    let FolderAdded::NewRoot(root) = store.add_folder(space, dir).unwrap() else {
        panic!("expected a new root");
    };
    let files: Vec<ScannedFile> = [
        "top.jpg",
        "2024/Italien/a.jpg",
        "2024/Italien/b.jpg",
        "2024/c.jpg",
        "2023/d.jpg",
    ]
    .iter()
    .enumerate()
    .map(|(i, rel)| ScannedFile {
        rel_path: rel.to_string(),
        name: rel.rsplit('/').next().unwrap().into(),
        ext: "jpg".into(),
        kind: FileKind::Image,
        size: 100,
        mtime: 1_700_000_000 + i as i64,
    })
    .collect();
    store.upsert_scanned(root, &files).unwrap();
    store.update_root_count(root).unwrap();
    h.state_mut().refresh_library();
    step_until(h, "five files", |h| h.query_by_label("Reisen (5)").is_some());
    root
}

#[test]
fn subfolders_open_in_the_tree_and_can_be_selected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Reisen");
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    let root = seed_tree(&mut h, &dir);
    let label = h.state().lib.roots[0].label.clone();
    let space = h.state().lib.spaces[0].id;
    h.state_mut().lib.open_space = Some(space);
    // the folder gets an arrow once the index said it has subfolders; they show when it is opened
    let folder_path = h.state().lib.roots[0].path.clone();
    step_until(&mut h, "the folder's arrow", |h| {
        h.query_by_role_and_label(Role::DisclosureTriangle, &folder_path)
            .is_some()
    });
    assert!(h.query_by_label("2024 (3)").is_none(), "closed at first");
    h.get_by_role_and_label(Role::DisclosureTriangle, &folder_path).click();
    step_until(&mut h, "the first level", |h| {
        h.query_by_label("2024 (3)").is_some() && h.query_by_label("2023 (1)").is_some()
    });
    h.get_by_role_and_label(Role::DisclosureTriangle, "2024").click();
    step_until(&mut h, "the second level", |h| {
        h.query_by_label("Italien (2)").is_some()
    });
    assert!(
        h.query_by_role_and_label(Role::DisclosureTriangle, "2023").is_none(),
        "no arrow without folders below"
    );
    h.get_by_label("Italien (2)").click();
    step_until(&mut h, "the subfolder's files", |h| h.state().lib.total() == Some(2));
    let (under, scope) = h.state().lib.form.folder.clone().unwrap();
    assert_eq!(
        (under, scope.root, scope.sub_path.as_str()),
        (Some(space), root, "2024/Italien")
    );
    assert!(h.get_by_label("Italien (2)").accesskit_node().toggled() == Some(Toggled::True));
    // neither the space nor its folder (both "Reisen (5)") is marked
    assert!(
        h.query_all_by_label(&format!("{label} (5)"))
            .all(|n| n.accesskit_node().toggled() != Some(Toggled::True))
    );
}

#[test]
fn a_saved_search_on_a_subfolder_opens_the_tree_down_to_it() {
    use deepdive_core::query::{FolderScope, Query};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("Reisen");
    std::fs::create_dir_all(&dir).unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    let root = seed_tree(&mut h, &dir);
    let q = Query {
        folder: Some(FolderScope::new(root, "2024/Italien")),
        ..Query::default()
    };
    h.state_mut().lib.load_saved(&q);
    step_until(&mut h, "the subfolder, shown and marked", |h| {
        h.query_by_label("Italien (2)")
            .is_some_and(|n| n.accesskit_node().toggled() == Some(Toggled::True))
    });
    assert_eq!(h.state().lib.total(), Some(2));
    assert!(h.query_by_label("2023 (1)").is_some(), "its parents are open");
    assert!(!h.state().lib.reveal_folder, "opened once, then the user decides");
}

#[test]
fn the_same_folder_in_two_spaces_is_marked_only_under_the_clicked_one() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    seed(&mut h, &dir);
    let store = h.state().store().unwrap().clone();
    let second = store.create_space("Zweit").unwrap();
    store.add_folder(second, &dir).unwrap();
    h.state_mut().refresh_library();
    step_until(&mut h, "the second space", |h| h.state().lib.spaces.len() == 2);
    let (first, second) = (h.state().lib.spaces[0].id, h.state().lib.spaces[1].id);
    h.state_mut().lib.open_space = Some(first);
    h.run();
    h.state_mut().lib.open_space = Some(second);
    h.run();
    let label = h.state().lib.roots[0].label.clone();
    let folder = format!("{label} (3)");
    step_until(&mut h, "both folder rows", |h| {
        h.query_all_by_label(&folder).count() == 2
    });
    h.query_all_by_label(&folder).next().unwrap().click();
    wait_ms(&mut h, 300);
    assert_eq!(h.state().lib.form.folder.as_ref().unwrap().0, Some(first));
    let marked = h
        .get_all_by_label(&folder)
        .filter(|n| n.accesskit_node().toggled() == Some(Toggled::True))
        .count();
    assert_eq!(marked, 1, "only the row under the clicked space is marked");
}

#[test]
fn statistics_without_an_open_index_say_so() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        backend: deepdive_core::config::Backend::Postgres,
        postgres: Some(deepdive_core::config::PgConfig {
            host: "127.0.0.1".into(),
            port: 1,
            ..Default::default()
        }),
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    step_until(&mut h, "the error screen", |h| {
        h.query_by_role_and_label(Role::Button, "Settings").is_some()
    });
    h.get_by_role_and_label(Role::Button, "Settings").click();
    h.run();
    settings_page(&mut h, "Statistics");
    h.run();
    assert!(h.query_by_label("Statistics need an open index.").is_some());
    assert!(!h.state().lib.stats_loading(), "nothing is asked without an index");
    assert!(h.query_by_label("Working \u{2026}").is_none());
}

#[test]
fn the_error_screens_settings_button_opens_the_storage_page() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        backend: deepdive_core::config::Backend::Postgres,
        postgres: Some(deepdive_core::config::PgConfig {
            host: "127.0.0.1".into(),
            port: 1,
            ..Default::default()
        }),
        ..Config::default()
    };
    let app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
    let mut h = Harness::builder()
        .with_size([1440.0, 2000.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    step_until(&mut h, "the error screen", |h| {
        h.query_by_role_and_label(Role::Button, "Settings").is_some()
    });
    h.get_by_role_and_label(Role::Button, "Settings").click();
    h.run();
    h.run();
    assert!(
        h.query_by_label_contains("Current storage").is_some(),
        "the storage page is open"
    );
}

// ---- connections --------------------------------------------------------------------------------------------

/// A fake Ollama on 127.0.0.1: counts every connection and answers with `body`; with a `gate` only once the test
/// sends on it.
struct FakeOllama {
    url: String,
    port: u16,
    hits: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeOllama {
    fn start(body: &'static str, gate: Option<std::sync::mpsc::Receiver<()>>) -> FakeOllama {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                if let Some(gate) = &gate {
                    let _ = gate.recv();
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        FakeOllama {
            url: format!("http://127.0.0.1:{port}"),
            port,
            hits,
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

const TAGS: &str = r#"{"models":[{"name":"llava:13b"},{"name":"llama3.2-vision"}]}"#;

/// The app on the Connections page, with `secrets` as keychain and `change` applied to the config.
fn connections_page(
    base: &Path,
    secrets: Arc<dyn deepdive::secrets::Secrets>,
    change: impl FnOnce(&mut Config),
) -> Harness<'static, App> {
    let mut cfg = Config {
        language: Some("en".into()),
        scan_on_start: false,
        ..Config::default()
    };
    change(&mut cfg);
    let app = App::for_test_with_secrets(Dirs::in_dir(base), cfg, secrets);
    let mut h = Harness::builder()
        .with_size([1440.0, 2000.0])
        .with_context_setup(egui_extras::install_image_loaders)
        .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    settings_page(&mut h, "Connections");
    h
}

/// The "Check connection" button of the block: 0 mail, 1 Ollama, 2 Anthropic.
fn check_button<'h>(h: &'h Harness<'static, App>, block: usize) -> egui_kittest::Node<'h> {
    h.get_all_by_role_and_label(Role::Button, "Check connection")
        .nth(block)
        .expect("a check button per block")
}

fn config_text(base: &Path) -> String {
    std::fs::read_to_string(Dirs::in_dir(base).config_file).unwrap_or_default()
}

#[test]
fn smtp_password_goes_to_keychain_not_config() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = Arc::new(deepdive::secrets::Memory::default());
    let mut h = connections_page(tmp.path(), memory.clone(), |_| {});
    step_until(&mut h, "the password field", |h| {
        h.query_by_role_and_label(Role::PasswordInput, "Password").is_some()
    });
    type_into(&mut h, "Server", "mail.example.org");
    type_into(&mut h, "User name", "me@example.org");
    h.get_by_role_and_label(Role::PasswordInput, "Password").focus();
    h.run();
    h.get_by_role_and_label(Role::PasswordInput, "Password")
        .type_text("  pw-SECRET-4711 ");
    h.run();
    let field = deepdive::ui::secret_edit_id(deepdive::settings::SecretKind::Smtp);
    assert!(
        eframe::egui::text_edit::TextEditState::load(&h.ctx, field).is_some(),
        "egui holds the field while it is typed in"
    );
    // leave the field
    h.get_by_role_and_label(Role::TextInput, "Server").focus();
    h.run();
    h.run();
    assert!(
        eframe::egui::text_edit::TextEditState::load(&h.ctx, field).is_none(),
        "nothing of the typed password (text, undo history) stays in egui"
    );
    use deepdive::secrets::Secrets;
    assert_eq!(
        memory.load("smtp"),
        Ok(Some("pw-SECRET-4711".to_string())),
        "trimmed, in the keychain"
    );
    assert!(h.query_by_label("Saved").is_some(), "shown as saved");
    assert!(h.query_by_label("Replace").is_some() && h.query_by_label("Remove").is_some());
    assert!(
        h.query_by_role_and_label(Role::PasswordInput, "Password").is_none(),
        "the field is gone"
    );
    // "Replace": a fresh field without the old text or its undo history
    h.get_by_label("Replace").click();
    h.run();
    h.get_by_role_and_label(Role::PasswordInput, "Password").focus();
    h.run();
    let state = eframe::egui::text_edit::TextEditState::load(&h.ctx, field).unwrap_or_default();
    let mut undoer = state.undoer();
    let mut current = Default::default();
    for _ in 0..100 {
        let Some(earlier) = undoer.undo(&current).cloned() else {
            break;
        };
        let (_, text): &(_, String) = &earlier;
        assert!(!text.contains("pw-SECRET"), "undo would bring the old password back");
        current = earlier;
    }
    h.get_by_role_and_label(Role::TextInput, "User name").focus();
    h.run();
    saved_config(&mut h, tmp.path(), |c| {
        c.mail.host == "mail.example.org" && c.mail.user == "me@example.org"
    });
    assert!(!config_text(tmp.path()).contains("pw-SECRET"), "never in config.json");
}

#[test]
fn anthropic_key_can_be_removed() {
    use deepdive::secrets::Secrets;
    let tmp = tempfile::tempdir().unwrap();
    let memory = Arc::new(deepdive::secrets::Memory::default());
    memory.save("anthropic", "sk-ant-TEST-KEY").unwrap();
    let mut h = connections_page(tmp.path(), memory.clone(), |_| {});
    step_until(&mut h, "the stored key", |h| h.query_by_label("Saved").is_some());
    assert!(h.query_by_role_and_label(Role::PasswordInput, "API key").is_none());
    assert!(
        h.query_all_by_label_contains("sk-ant-TEST-KEY").next().is_none(),
        "never shown again"
    );
    h.get_by_label("Remove").click();
    h.run();
    assert_eq!(memory.load("anthropic"), Ok(None));
    assert!(h.query_by_role_and_label(Role::PasswordInput, "API key").is_some());
    assert!(h.query_by_label("Saved").is_none());
}

#[test]
fn check_fills_the_model_choice() {
    let tmp = tempfile::tempdir().unwrap();
    let (release, gate) = std::sync::mpsc::channel();
    let server = FakeOllama::start(TAGS, Some(gate));
    let url = server.url.clone();
    let mut h = connections_page(tmp.path(), Arc::new(deepdive::secrets::Memory::default()), |c| {
        c.ollama.url = url
    });
    check_button(&h, 1).click();
    h.step();
    step_until(&mut h, "the request", |_| server.hits() == 1);
    h.step();
    assert!(
        check_button(&h, 1).accesskit_node().is_disabled(),
        "disabled while running"
    );
    release.send(()).unwrap();
    step_until(&mut h, "the result", |h| {
        h.query_by_label_contains("2 models found").is_some()
    });
    assert!(!check_button(&h, 1).accesskit_node().is_disabled());
    h.get_all_by_role_and_label(Role::ComboBox, "Model")
        .next()
        .unwrap()
        .click();
    h.run();
    assert!(h.query_by_label("llama3.2-vision").is_some());
    h.get_by_label("llava:13b").click();
    h.run();
    saved_config(&mut h, tmp.path(), |c| c.ollama.model == "llava:13b");
}

#[test]
fn saved_model_missing_from_list_is_marked() {
    let tmp = tempfile::tempdir().unwrap();
    let server = FakeOllama::start(TAGS, None);
    let url = server.url.clone();
    let mut h = connections_page(tmp.path(), Arc::new(deepdive::secrets::Memory::default()), |c| {
        c.ollama.url = url;
        c.ollama.model = "llava:7b".into();
    });
    assert!(
        h.query_by_label("Not found on the server").is_none(),
        "unknown before a check"
    );
    check_button(&h, 1).click();
    step_until(&mut h, "the result", |h| {
        h.query_by_label_contains("2 models found").is_some()
    });
    assert!(h.query_by_label("Not found on the server").is_some());
    let combo = h.get_all_by_role_and_label(Role::ComboBox, "Model").next().unwrap();
    assert_eq!(combo.value().as_deref(), Some("llava:7b"), "still selected");
}

#[test]
fn connections_without_keychain_say_so() {
    let tmp = tempfile::tempdir().unwrap();
    let memory = Arc::new(deepdive::secrets::Memory::unavailable("no secret service here"));
    let mut h = connections_page(tmp.path(), memory, |_| {});
    step_until(&mut h, "the keychain message", |h| {
        h.query_all_by_label_contains("no secret service here").count() == 2
    });
    for label in ["Password", "API key"] {
        let field = h.get_by_role_and_label(Role::PasswordInput, label);
        assert!(field.accesskit_node().is_disabled(), "{label} disabled");
    }
    h.get_by_role_and_label(Role::PasswordInput, "Password").focus();
    h.run();
    h.get_by_role_and_label(Role::PasswordInput, "Password")
        .type_text("pw-SECRET-4711");
    h.run();
    type_into(&mut h, "Server", "mail.example.org");
    h.get_by_role_and_label(Role::TextInput, "User name").focus();
    h.run();
    saved_config(&mut h, tmp.path(), |c| c.mail.host == "mail.example.org");
    assert!(
        !config_text(tmp.path()).contains("pw-SECRET"),
        "nothing stored elsewhere"
    );
}

#[test]
fn opening_connections_makes_no_request() {
    let tmp = tempfile::tempdir().unwrap();
    let server = FakeOllama::start(TAGS, None);
    let (url, port) = (server.url.clone(), server.port);
    let memory = Arc::new(deepdive::secrets::Memory::default());
    {
        use deepdive::secrets::Secrets;
        memory.save("smtp", "pw").unwrap();
    }
    let mut h = connections_page(tmp.path(), memory, |c| {
        c.ollama.url = url;
        c.mail.host = "127.0.0.1".into();
        c.mail.port = port;
    });
    wait_ms(&mut h, 300);
    settings_page(&mut h, "General");
    settings_page(&mut h, "Connections");
    wait_ms(&mut h, 300);
    assert!(h.query_by_label("Saved").is_some());
    assert_eq!(server.hits(), 0, "no connection without a click");
}

#[test]
fn invalid_ollama_url_is_not_saved_or_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let server = FakeOllama::start(TAGS, None);
    let url = server.url.clone();
    let mut h = connections_page(tmp.path(), Arc::new(deepdive::secrets::Memory::default()), |c| {
        c.ollama.url = url
    });
    type_into(&mut h, "Address", "/?x=1");
    assert!(
        h.query_by_label_contains("http:// or https://").is_some(),
        "the field says what is wrong"
    );
    assert!(check_button(&h, 1).accesskit_node().is_disabled());
    check_button(&h, 1).click();
    h.get_by_role_and_label(Role::TextInput, "Server").focus();
    wait_ms(&mut h, 700);
    assert!(!config_text(tmp.path()).contains("x=1"), "not saved");
    assert_eq!(server.hits(), 0, "not checked");
}

#[test]
fn no_encryption_shows_a_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = connections_page(tmp.path(), Arc::new(deepdive::secrets::Memory::default()), |_| {});
    assert!(h.query_by_label_contains("readable").is_none());
    h.get_by_label("None (unencrypted)").click();
    h.run();
    assert!(h.query_by_label_contains("readable").is_some(), "the warning line");
    saved_config(&mut h, tmp.path(), |c| {
        c.mail.security == deepdive_core::config::MailSecurity::None
    });
}

/// A keychain that can be read (nothing stored) but refuses to save; it notes how often it was asked to.
#[derive(Default)]
struct RefusingKeychain {
    saves: std::sync::atomic::AtomicUsize,
}

impl deepdive::secrets::Secrets for RefusingKeychain {
    fn load(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn save(&self, _: &str, _: &str) -> Result<(), String> {
        self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err("locked by test".into())
    }
    fn delete(&self, _: &str) {}
}

#[test]
fn failed_keychain_save_keeps_the_secret_nowhere() {
    let tmp = tempfile::tempdir().unwrap();
    // the log of this run goes into the test's data folder
    let data_dir = Dirs::in_dir(tmp.path()).data_dir;
    deepdive::logging::init(&data_dir);
    let keychain = Arc::new(RefusingKeychain::default());
    let mut h = connections_page(tmp.path(), keychain.clone(), |_| {});
    step_until(&mut h, "the password field", |h| {
        h.query_by_role_and_label(Role::PasswordInput, "Password")
            .is_some_and(|n| !n.accesskit_node().is_disabled())
    });
    type_into(&mut h, "Server", "mail.example.org");
    h.get_by_role_and_label(Role::PasswordInput, "Password").focus();
    h.run();
    h.get_by_role_and_label(Role::PasswordInput, "Password")
        .type_text("pw-SECRET-4711");
    h.run();
    h.get_by_role_and_label(Role::TextInput, "Server").focus();
    h.run();
    h.run();
    assert_eq!(
        keychain.saves.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the keychain was asked"
    );
    let field = h.get_by_role_and_label(Role::PasswordInput, "Password");
    assert!(field.accesskit_node().is_disabled(), "the field is locked");
    assert!(
        h.query_by_label_contains("locked by test").is_some(),
        "the block says why"
    );
    assert!(h.query_by_label("Saved").is_none());
    assert!(
        eframe::egui::text_edit::TextEditState::load(
            &h.ctx,
            deepdive::ui::secret_edit_id(deepdive::settings::SecretKind::Smtp)
        )
        .is_none(),
        "egui keeps nothing of it"
    );
    h.get_by_role_and_label(Role::TextInput, "User name").focus();
    h.run();
    saved_config(&mut h, tmp.path(), |c| c.mail.host == "mail.example.org");
    assert!(!config_text(tmp.path()).contains("pw-SECRET"), "not in config.json");
    let log = std::fs::read_to_string(data_dir.join("deepdive.log")).unwrap_or_default();
    assert!(log.contains("locked by test"), "the failure is logged: {log}");
    assert!(!log.contains("pw-SECRET"), "but never the secret");
}

#[test]
fn index_controls_sit_beside_the_view_buttons() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness_width(tmp.path(), 1600.0);
    ready(&mut h);
    h.run();
    let now = h.get_by_role_and_label(Role::Button, "Index now").rect();
    let grid = h.get_by_label("Grid").rect();
    assert!(
        grid.left() - now.right() >= 0.0 && grid.left() - now.right() <= 16.0,
        "index button ends at {}, grid starts at {}",
        now.right(),
        grid.left()
    );
    let search = h.get_all_by_role(Role::TextInput).next().unwrap().rect();
    assert!(
        search.right() <= now.left(),
        "search ends at {}, index starts at {}",
        search.right(),
        now.left()
    );
}

#[test]
fn last_run_text_sits_beside_the_view_buttons() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_width(tmp.path(), 1600.0);
    h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(&dir)));
    ready(&mut h);
    seed_empty(&mut h, &dir);
    h.get_by_label("Index now").click();
    let text = "Last run: 3 new, 0 changed, 0 deleted, 0 errors";
    step_until(&mut h, "the last run summary", |h| h.query_by_label(text).is_some());
    h.run();
    let now = h.get_by_role_and_label(Role::Button, "Index now").rect();
    let grid = h.get_by_label("Grid").rect();
    let summary = h.get_by_label(text).rect();
    assert!(
        summary.right() <= now.left(),
        "summary keeps its place before the button"
    );
    assert!(
        (0.0..=16.0).contains(&(grid.left() - now.right())),
        "index button ends at {}, grid starts at {}",
        now.right(),
        grid.left()
    );
    let search = h.get_all_by_role(Role::TextInput).next().unwrap().rect();
    assert!(
        search.right() <= summary.left(),
        "search ends at {}, summary at {}",
        search.right(),
        summary.left()
    );
}

#[test]
fn space_stars_setting_is_a_choice_that_saves() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = harness(tmp.path());
    ready(&mut h);
    h.get_by_label("Settings").click();
    h.run();
    let combo = h.get_by_role_and_label(Role::ComboBox, "Stars given by the space key");
    assert_eq!(combo.value().as_deref(), Some("5"), "default");
    combo.click();
    h.run();
    h.get_by_role_and_label(Role::Button, "3").click();
    h.run();
    saved_config(&mut h, tmp.path(), |c| c.space_stars == 3);
}

// ---- RAW filter and the IPTC fields ----------------------------------------------------------------------------

fn is_raw(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| deepdive_core::model::is_raw_ext(ext))
}

#[test]
fn hide_raw_checkbox_on_the_left_hides_the_raw_files_of_the_demo() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    ready(&mut h);
    step_until(&mut h, "hits", |h| h.state().lib.results.total == 300 && loaded(h) > 0);
    assert!(
        h.state().lib.results.hits.iter().any(|hit| is_raw(&hit.name)),
        "the demo has RAW files"
    );
    h.get_by_label("Hide RAW files").click();
    step_until(&mut h, "fewer hits", |h| {
        h.state().lib.form.hide_raw && h.state().lib.results.total < 300 && !h.state().lib.results.loading
    });
    let state = h.state();
    assert!(loaded(&h) > 0);
    assert!(state.lib.results.hits.iter().all(|hit| !is_raw(&hit.name)));
    assert!(state.lib.form.to_query().unwrap().hide_raw);
}

#[test]
fn details_show_the_new_iptc_fields_and_the_form_finds_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut h = demo_harness(tmp.path(), 300);
    ready(&mut h);
    h.get_by_label("+ more filters …").click();
    h.run();
    h.get_by_label("Creator & rights").click();
    h.run();
    type_into(&mut h, "Usage terms", "editorial");
    step_until(&mut h, "the filtered hits", |h| {
        let r = &h.state().lib.results;
        r.answered && r.total > 0 && r.total < 300 && !r.loading
    });
    let name = h.state().lib.results.hits[0].name.clone();
    select_and_wait_for_detail(&mut h, &name);
    assert!(h.query_all_by_label("Usage terms").next().is_some(), "the label");
    assert!(
        h.query_all_by_label("Licensed for editorial use only").next().is_some(),
        "the value"
    );
}

// ---- the search form: tabs, counters, columns ------------------------------------------------------------------

const TABS: [&str; 7] = [
    "General",
    "Content",
    "Location",
    "Creator & rights",
    "Technical",
    "File",
    "Tags",
];

/// The library with the three sample files and the search form open.
fn open_form(h: &mut Harness<'static, App>, dir: &Path) {
    seed(h, dir);
    h.get_by_label("+ more filters …").click();
    h.run();
}

#[test]
fn form_has_tabs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    for tab in TABS {
        assert!(h.query_by_label(tab).is_some(), "tab {tab}");
    }
    // the general tab is the first one shown: it has the free text, the place and the marks, not the technical fields
    assert!(h.query_by_role_and_label(Role::TextInput, "Text").is_some());
    assert!(h.query_by_role_and_label(Role::TextInput, "City").is_some());
    assert!(h.query_by_role_and_label(Role::TextInput, "ISO").is_none());
    h.get_by_label("Technical").click();
    h.run();
    assert!(h.query_all_by_role_and_label(Role::TextInput, "ISO").next().is_some());
    assert!(h.query_by_role_and_label(Role::TextInput, "City").is_none());
}

#[test]
fn tab_counter_counts_active_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    type_into(&mut h, "City", "Berlin");
    assert!(h.query_by_label("General (1)").is_some(), "the city counts in General");
    assert!(h.query_by_label("Location (1)").is_some(), "and in Location");
    assert!(
        h.query_by_label("Content").is_some(),
        "no number without active filters"
    );
    assert!(h.query_by_label("Technical").is_some());
}

#[test]
fn shared_field_shows_same_value() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    type_into(&mut h, "City", "Berlin");
    h.get_by_label("Location (1)").click();
    h.run();
    assert!(
        h.query_by_role_and_label(Role::TextInput, "Region").is_some(),
        "the location tab is shown"
    );
    assert!(h.query_by_role_and_label(Role::TextInput, "Text").is_none());
    let city = h.get_by_role_and_label(Role::TextInput, "City");
    assert_eq!(city.value().as_deref(), Some("Berlin"));
}

#[test]
fn description_is_multiline_and_wide() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    h.get_by_label("Content").click();
    h.run();
    let field = text_field(&h, "Caption contains").rect();
    let line = h.get_by_role_and_label(Role::Label, "Caption contains").rect().height();
    assert!(
        field.height() >= 2.5 * line,
        "three lines: field {} high, a line {line}",
        field.height()
    );
    // the results column: from the left of its heading to the left of the details heading
    let area = h.get_by_label(RIGHT).rect().left() - h.get_by_label(CENTER).rect().left();
    assert!(
        field.width() >= 0.8 * area,
        "full width: field {} wide, column {area}",
        field.width()
    );
}

#[test]
fn fields_flow_into_columns() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_width(tmp.path(), 1600.0);
    h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(&dir)));
    ready(&mut h);
    open_form(&mut h, &dir);
    h.get_by_label("Technical").click();
    h.run();
    let rects: Vec<eframe::egui::Rect> = h.get_all_by_role(Role::TextInput).map(|n| n.rect()).collect();
    let side_by_side = rects.iter().enumerate().any(|(i, a)| {
        rects[i + 1..]
            .iter()
            .any(|b| (a.top() - b.top()).abs() < 2.0 && (a.left() - b.left()).abs() > 150.0)
    });
    // the min / max fields of one range sit side by side too, but less than 150 points apart
    assert!(side_by_side, "two fields in one row: {rects:?}");
}

#[test]
fn tab_with_error_is_marked() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    h.get_by_label("Technical").click();
    h.run();
    type_into(&mut h, "ISO", "abc");
    wait_ms(&mut h, 600);
    assert!(h.state().lib.errors().iter().any(|e| e.field == Field::IsoMin));
    h.get_by_label("General").click();
    h.run();
    assert!(
        h.get_by_label("Save as …").accesskit_node().is_disabled(),
        "saving stays blocked"
    );
    assert!(
        h.state().lib.errors().iter().any(|e| e.field == Field::IsoMin),
        "the error stays"
    );
    // the technical tab names the error when the pointer rests on it
    h.get_by_label("Technical (1)").hover();
    wait_ms(&mut h, 800);
    assert!(
        h.query_all_by_label("Not a valid number").next().is_some(),
        "the tab tells what is wrong"
    );
}

#[test]
fn form_remembers_the_tab() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = sample_dir(tmp.path());
    let mut h = harness_picking(tmp.path(), &dir);
    open_form(&mut h, &dir);
    h.get_by_label("Technical").click();
    h.run();
    h.get_by_label("Hide filters").click();
    h.run();
    assert!(h.query_by_label("Technical").is_none(), "the form is closed");
    h.get_by_label("+ more filters …").click();
    h.run();
    assert!(h.query_all_by_role_and_label(Role::TextInput, "ISO").next().is_some());
}

// ---- IPTC edit mode -----------------------------------------------------------------------------------------

mod edit {
    use super::*;
    use deepdive::editing::batch::BatchPhase;
    use deepdive::editing::{RecordingWriter, Stamp, Writer, WriterCall};
    use deepdive_core::edit::{Edit, EditError, ListEdit, ListField, TextField, Written};
    use eframe::egui::{Key, Modifiers};
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender};

    /// The sample folder seeded; edit mode as given; a recording writer unless `real` (then the files in the temp
    /// folder are written).
    fn setup(base: &Path, edit_mode: bool, real: bool) -> (Harness<'static, App>, PathBuf, Arc<RecordingWriter>) {
        let dir = sample_dir(base);
        let cfg = Config {
            language: Some("en".into()),
            scan_on_start: false,
            edit_mode,
            ..Config::default()
        };
        let app = App::for_test(Dirs::in_dir(base), cfg);
        let mut h = Harness::builder()
            .with_size([1440.0, 900.0])
            .with_context_setup(egui_extras::install_image_loaders)
            .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
        h.state_mut().set_folder_picker(Arc::new(FixedPicker::folder(&dir)));
        let writer = Arc::new(RecordingWriter::default());
        if !real {
            h.state_mut().set_edit_writer(writer.clone());
        }
        ready(&mut h);
        seed(&mut h, &dir);
        mark_read(&h, &dir);
        (h, dir, writer)
    }

    fn stamp_of(path: &Path) -> (u64, i64) {
        let md = std::fs::metadata(path).unwrap();
        let secs = md
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        (md.len(), secs as i64)
    }

    /// The seeded files as the indexer leaves them: metadata read, real size and mtime (the editor needs both).
    fn mark_read(h: &Harness<'static, App>, dir: &Path) {
        let store = h.state().store().unwrap().clone();
        let tools = deepdive_core::extract::Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(5),
        };
        for hit in store.hit_refs(&Default::default()).unwrap() {
            let path = dir.join(&hit.rel_path);
            let read = deepdive_core::extract::extract_file(&path, FileKind::Image, &tools).unwrap();
            let (size, mtime) = stamp_of(&path);
            store.save_edited(hit.id, size, mtime, &read).unwrap();
        }
    }

    fn edit_button<'h>(h: &'h Harness<'static, App>) -> Option<egui_kittest::Node<'h>> {
        h.query_by_role_and_label(Role::Button, "Edit")
    }

    /// Clicks "Edit" in the details and waits for the editor.
    fn open_editor(h: &mut Harness<'static, App>) {
        edit_button(h).expect("the edit button").click();
        step_until(h, "the editor", |h| h.state().editing.is_open());
        h.run();
    }

    fn title_edit(v: &str) -> Edit {
        Edit {
            texts: vec![(TextField::Title, Some(v.into()))],
            ..Edit::default()
        }
    }

    #[test]
    fn edit_mode_setting_is_off_by_default_and_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let mut h = harness(tmp.path());
        ready(&mut h);
        h.get_by_label("Settings").click();
        h.run();
        h.set_size(eframe::egui::vec2(1440.0, 2000.0));
        h.run();
        let toggle = h.get_by_label("Edit mode (write IPTC into files)");
        assert_eq!(
            toggle.accesskit_node().toggled(),
            Some(Toggled::False),
            "off by default"
        );
        assert!(
            h.query_by_label("deepdive then writes changed IPTC fields into your image files (JPEG only).")
                .is_some(),
            "the hint says what it does"
        );
        h.get_by_label("Edit mode (write IPTC into files)").click();
        h.run();
        saved_config(&mut h, tmp.path(), |c| c.edit_mode);
    }

    #[test]
    fn the_edit_button_is_only_there_in_edit_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), false, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        assert!(edit_button(&h).is_none(), "no edit button without edit mode");
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        assert!(!edit_button(&h).unwrap().accesskit_node().is_disabled());
    }

    #[test]
    fn save_writes_only_the_changed_fields_and_closes() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, writer) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        assert_eq!(
            writer.calls(),
            [WriterCall::Check(dir.join("bild1.jpg"))],
            "checked first"
        );
        let save = |h: &Harness<'static, App>| {
            h.get_by_role_and_label(Role::Button, "Save")
                .accesskit_node()
                .is_disabled()
        };
        assert!(save(&h), "nothing changed yet");
        type_into(&mut h, "Title", "Brunnen");
        assert!(!save(&h));
        h.get_by_role_and_label(Role::Button, "Save").click();
        step_until(&mut h, "the write", |_| !writer.writes().is_empty());
        assert_eq!(writer.writes(), [(dir.join("bild1.jpg"), title_edit("Brunnen"))]);
        step_until(&mut h, "the notice", |h| {
            h.state().lib.status.as_ref().is_some_and(|s| s.text == "Saved.")
        });
        assert!(!h.state().editing.is_open(), "the window closed");
    }

    #[test]
    fn invalid_urgency_blocks_saving() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        h.get_by_label("Creator & rights").click();
        h.run();
        type_into(&mut h, "Urgency", "9");
        assert!(
            h.get_by_role_and_label(Role::Button, "Save")
                .accesskit_node()
                .is_disabled()
        );
        assert!(
            h.query_by_label("Creator & rights (1)").is_some(),
            "the tab counts the change"
        );
    }

    #[test]
    fn a_failed_write_keeps_the_window_and_the_values() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), true, false);
        writer.fail_writes(Some(EditError::Changed));
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Save").click();
        let message = "The file was changed since deepdive last indexed it (or while saving). Nothing was saved. Update the index of its folder, then try again.";
        step_until(&mut h, "the error", |h| h.query_by_label(message).is_some());
        let editing = &h.state().editing;
        assert!(editing.is_open(), "the window stays");
        assert_eq!(editing.editor.as_ref().unwrap().text(TextField::Title), "Brunnen");
        assert!(
            !h.get_by_role_and_label(Role::Button, "Save")
                .accesskit_node()
                .is_disabled()
        );
    }

    /// A file whose metadata is not read yet (or failed) is not edited: the editor would start from empty values.
    #[test]
    fn a_file_not_read_yet_cannot_be_edited() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), true, false);
        let store = h.state().store().unwrap().clone();
        let root = store.roots().unwrap()[0].id;
        // found changed by a scan: pending again
        let changed = ScannedFile {
            rel_path: "bild1.jpg".into(),
            name: "bild1.jpg".into(),
            ext: "jpg".into(),
            kind: FileKind::Image,
            size: 5,
            mtime: 1_800_000_000,
        };
        store.upsert_scanned(root, &[changed]).unwrap();
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        assert!(!h.state().lib.detail.as_ref().unwrap().extracted);
        let hint = "The metadata of this file has not been read yet, or could not be read. Wait for the index run, or index the folder again.";
        assert!(h.query_by_label(hint).is_some(), "says why");
        assert!(edit_button(&h).unwrap().accesskit_node().is_disabled());
        assert!(writer.calls().is_empty(), "nothing is checked");
    }

    /// The check and the write expect the size and mtime the index has: a file changed since is refused.
    #[test]
    fn the_editor_checks_and_writes_with_the_index_stamp() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, writer) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Save").click();
        step_until(&mut h, "the write", |_| !writer.writes().is_empty());
        let stamp = Some(stamp_of(&dir.join("bild1.jpg")));
        assert_eq!(writer.expected(), [stamp, stamp]);
    }

    /// The real writer: a file changed by another program after the index saw it is not written.
    #[test]
    fn a_file_changed_after_indexing_is_refused_by_the_real_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, _) = setup(tmp.path(), true, true);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        let path = dir.join("bild1.jpg");
        let mut other = std::fs::read(&path).unwrap();
        other.extend([0, 0, 0]);
        std::fs::write(&path, &other).unwrap();
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Save").click();
        let message = "The file was changed since deepdive last indexed it (or while saving). Nothing was saved. Update the index of its folder, then try again.";
        step_until(&mut h, "the error", |h| h.query_by_label(message).is_some());
        assert_eq!(std::fs::read(&path).unwrap(), other, "not written");
    }

    #[test]
    fn a_failed_check_disables_the_button_and_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), true, false);
        writer.fail_checks(Some(EditError::ReadOnly));
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        edit_button(&h).unwrap().click();
        step_until(&mut h, "the reason", |h| {
            h.query_all_by_label("The file or its folder is read-only").count() > 0
        });
        assert!(edit_button(&h).unwrap().accesskit_node().is_disabled());
        assert!(!h.state().editing.is_open());
        assert!(h.state().editing.docked, "the edit area says why, below the results");
        assert_eq!(
            h.query_all_by_label("The file or its folder is read-only").count(),
            2,
            "in the details and in the edit area"
        );
    }

    #[test]
    fn offline_folder_disables_the_button() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), true, false);
        let store = h.state().store().unwrap().clone();
        let root = store.roots().unwrap()[0].id;
        store.set_root_status(root, RootStatus::Offline, None).unwrap();
        h.state_mut().refresh_library();
        step_until(&mut h, "the offline root", |h| {
            h.state()
                .lib
                .root(root)
                .is_some_and(|r| r.status == RootStatus::Offline)
        });
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        assert!(edit_button(&h).unwrap().accesskit_node().is_disabled());
        assert!(writer.calls().is_empty(), "nothing is checked");
    }

    #[test]
    fn key_e_in_the_lightbox_opens_the_editor_below_the_results() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        let id = h.state().lib.results.hits[1].id;
        h.state_mut().lib.open_lightbox(id);
        step_until(&mut h, "the details", |h| {
            h.state().lib.detail.as_ref().is_some_and(|d| d.id == id)
        });
        h.run();
        h.key_press(Key::E);
        step_until(&mut h, "the editor", |h| h.state().editing.is_open());
        h.run();
        assert_eq!(h.state().editing.editor.as_ref().unwrap().id, id);
        assert_eq!(h.state().lib.lightbox, None, "the lightbox made way for the edit area");
        assert!(
            h.query_by_label("Edit IPTC – bild1.jpg").is_some(),
            "the area names its file"
        );
        h.key_press(Key::Escape);
        h.run();
        assert!(!h.state().editing.is_open(), "Esc closes the editor");
        assert!(!h.state().editing.docked, "and the area");
    }

    /// The edit area is no window: the arrows move the selection, and an editor without changes follows it.
    #[test]
    fn the_editor_follows_the_selection_until_something_is_typed() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, writer) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        let (one, two) = (id_of(&h, "bild1.jpg"), id_of(&h, "bild2.jpg"));
        assert_eq!(h.state().editing.editor.as_ref().unwrap().id, one);
        h.state_mut().lib.select_one(two);
        step_until(&mut h, "the editor of the other file", |h| {
            h.state().editing.editor.as_ref().is_some_and(|e| e.id == two)
        });
        assert_eq!(
            writer.calls(),
            [
                WriterCall::Check(dir.join("bild1.jpg")),
                WriterCall::Check(dir.join("bild2.jpg"))
            ],
            "each file is checked before it opens"
        );
        type_into(&mut h, "Title", "Brunnen");
        h.state_mut().lib.select_one(one);
        wait_ms(&mut h, 200);
        let editor = h.state().editing.editor.as_ref().unwrap();
        assert_eq!(editor.id, two, "an editor with changes keeps its file");
        assert_eq!(editor.text(TextField::Title), "Brunnen");
    }

    /// "Find place" fills the location fields from the geocoder's answer (here a fake; the real one is only asked
    /// on the click).
    #[test]
    fn find_place_fills_the_location_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        h.get_by_label("Location").click();
        h.run();
        let gps = h.state().editing.editor.as_ref().unwrap().gps;
        if gps.is_none() {
            assert!(
                h.query_by_label("No GPS position – the place cannot be found.")
                    .is_some()
            );
            // give the editor a position, as a file with GPS would have
            h.state_mut().editing.editor.as_mut().unwrap().gps = Some((52.52, 13.405));
            h.run();
        }
        let answer = br#"{"features":[{"properties":{"city":"Berlin","district":"Mitte","state":"Berlin","country":"Deutschland","countrycode":"DE"}}]}"#;
        let fake = Arc::new(FakeHttp(Mutex::new(Vec::new()), answer.to_vec()));
        h.state_mut().set_geocoder_http(fake.clone());
        h.get_by_role_and_label(Role::Button, "Find place from GPS").click();
        step_until(&mut h, "the place", |h| {
            h.state()
                .editing
                .editor
                .as_ref()
                .is_some_and(|e| e.text(TextField::City) == "Berlin")
        });
        let editor = h.state().editing.editor.as_ref().unwrap();
        assert_eq!(editor.text(TextField::Sublocation), "Mitte");
        assert_eq!(editor.text(TextField::Country), "Deutschland");
        assert_eq!(editor.text(TextField::CountryCode), "DE");
        assert!(
            editor.can_save(),
            "the fields count as changed; nothing is written before Save"
        );
        let asked = fake.0.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].starts_with("https://geo.praeviso.de/reverse?lat=52.520000&lon=13.405000"));
    }

    struct FakeHttp(Mutex<Vec<String>>, Vec<u8>);

    impl deepdive::update::Http for FakeHttp {
        fn get(&self, url: &str, _limit: u64) -> anyhow::Result<Vec<u8>> {
            self.0.lock().unwrap().push(url.into());
            Ok(self.1.clone())
        }
    }

    #[test]
    fn key_e_does_nothing_without_edit_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), false, false);
        let id = h.state().lib.results.hits[1].id;
        h.state_mut().lib.open_lightbox(id);
        step_until(&mut h, "the details", |h| {
            h.state().lib.detail.as_ref().is_some_and(|d| d.id == id)
        });
        h.key_press(Key::E);
        wait_ms(&mut h, 200);
        assert!(!h.state().editing.is_open());
        assert!(writer.calls().is_empty());
    }

    /// The real writer on a JPEG in the temp folder: the file, the index and the details show the new title.
    #[test]
    fn saving_writes_the_file_and_updates_the_index_and_the_details() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, _) = setup(tmp.path(), true, true);
        let before = std::fs::read(dir.join("bild0.jpg")).unwrap();
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Save").click();
        step_until(&mut h, "the new title in the details", |h| {
            h.state()
                .lib
                .detail
                .as_ref()
                .is_some_and(|d| d.meta.title.as_deref() == Some("Brunnen"))
        });
        h.run();
        assert!(h.query_all_by_label("Brunnen").count() > 0, "the details show it");
        let id = h.state().lib.selected.unwrap();
        let stored = h.state().store().unwrap().file_detail(id).unwrap();
        assert_eq!(stored.meta.title.as_deref(), Some("Brunnen"));
        assert_eq!(stored.size, std::fs::metadata(dir.join("bild1.jpg")).unwrap().len());
        let tools = deepdive_core::extract::Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(5),
        };
        let read = deepdive_core::extract::extract_file(&dir.join("bild1.jpg"), FileKind::Image, &tools).unwrap();
        assert_eq!(read.meta.title.as_deref(), Some("Brunnen"));
        assert_eq!(
            std::fs::read(dir.join("bild0.jpg")).unwrap(),
            before,
            "other files untouched"
        );
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 3, "no temporary file left: {names:?}");
    }

    fn id_of(h: &Harness<'static, App>, name: &str) -> i64 {
        h.state().lib.results.hits.iter().find(|x| x.name == name).unwrap().id
    }

    fn stored_size(h: &Harness<'static, App>, id: i64) -> u64 {
        h.state().store().unwrap().file_detail(id).unwrap().size
    }

    /// An editor with changes stays with its file when the selection moves on: Save writes that file and saves its
    /// id.
    #[test]
    fn the_editor_saves_its_own_file_after_the_selection_moved() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, writer) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        open_editor(&mut h);
        let (one, two) = (id_of(&h, "bild1.jpg"), id_of(&h, "bild2.jpg"));
        type_into(&mut h, "Title", "Brunnen");
        h.state_mut().lib.select_one(two);
        step_until(&mut h, "the details of the other file", |h| {
            h.state().lib.detail.as_ref().is_some_and(|d| d.id == two)
        });
        h.run();
        h.get_by_role_and_label(Role::Button, "Save").click();
        step_until(&mut h, "the index", |h| stored_size(h, one) == 1);
        assert_eq!(writer.writes(), [(dir.join("bild1.jpg"), title_edit("Brunnen"))]);
        assert_eq!(
            stored_size(&h, two),
            stamp_of(&dir.join("bild2.jpg")).0,
            "the other file is untouched"
        );
    }

    #[test]
    fn the_edit_button_waits_while_another_edit_window_is_open() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.run();
        h.get_by_role_and_label(Role::Button, "Edit 3 files").click();
        h.run();
        assert!(h.state().editing.batch.is_some());
        let edit = edit_button(&h).unwrap();
        assert!(
            edit.accesskit_node().is_disabled(),
            "not while the window for several is open"
        );
        assert!(
            h.query_all_by_label("Another edit is still open in the edit area")
                .count()
                > 0
        );
    }

    /// Adds `bild3.png` to the sample folder in the index (no file: it is never written).
    fn add_png(h: &mut Harness<'static, App>) {
        let store = h.state().store().unwrap().clone();
        let root = store.roots().unwrap()[0].id;
        let png = ScannedFile {
            rel_path: "bild3.png".into(),
            name: "bild3.png".into(),
            ext: "png".into(),
            kind: FileKind::Image,
            size: 100,
            mtime: 1_700_000_100,
        };
        store.upsert_scanned(root, &[png]).unwrap();
        store.update_root_count(root).unwrap();
        h.state_mut().refresh_library();
        step_until(h, "four files", |h| h.query_by_label("Hits: 4").is_some());
        h.run();
    }

    /// Ctrl+A and "Edit N files".
    fn open_batch(h: &mut Harness<'static, App>, n: usize) {
        let name = h.state().lib.results.hits[0].name.clone();
        h.get_by_role_and_label(Role::Button, &name).click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.run();
        h.get_by_role_and_label(Role::Button, &format!("Edit {n} files"))
            .click();
        h.run();
        assert!(h.state().editing.batch.is_some(), "the window for several files");
    }

    fn batch_phase(h: &Harness<'static, App>) -> Option<BatchPhase> {
        h.state().editing.batch.as_ref().map(|b| b.phase)
    }

    #[test]
    fn the_batch_button_needs_edit_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), false, false);
        select_and_wait_for_detail(&mut h, "bild1.jpg");
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.run();
        assert!(
            h.query_all_by_label("3 selected").count() > 0,
            "selecting works without edit mode"
        );
        assert!(h.query_by_label("Edit 3 files").is_none());
    }

    #[test]
    fn apply_writes_one_edit_per_jpeg_skips_the_rest_and_searches_once() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, dir, writer) = setup(tmp.path(), true, false);
        add_png(&mut h);
        open_batch(&mut h, 4);
        type_into(&mut h, "Title", "Brunnen");
        type_into(&mut h, "Keywords: add", "Rom, Trevi");
        type_into(&mut h, "Persons: remove", "Anna");
        h.get_by_role_and_label(Role::Button, "Apply").click();
        h.run();
        assert!(
            h.query_by_label("Change 4 files? (1 of them skipped: not JPEG / offline)")
                .is_some(),
            "asks first"
        );
        assert!(writer.calls().is_empty(), "nothing written before the answer");
        h.get_by_role_and_label(Role::Button, "Yes").click();
        step_until(&mut h, "the summary", |h| batch_phase(h) == Some(BatchPhase::Finished));
        h.run();
        assert!(
            h.query_by_label("3 changed, 0 unchanged, 1 skipped, 0 failed")
                .is_some()
        );
        let edit = Edit {
            texts: vec![(TextField::Title, Some("Brunnen".into()))],
            lists: vec![
                (
                    ListField::Keywords,
                    ListEdit::Change {
                        add: vec!["Rom".into(), "Trevi".into()],
                        remove: vec![],
                    },
                ),
                (
                    ListField::Persons,
                    ListEdit::Change {
                        add: vec![],
                        remove: vec!["Anna".into()],
                    },
                ),
            ],
        };
        let mut written = writer.writes();
        written.sort_by(|a, b| a.0.cmp(&b.0));
        let expected: Vec<(PathBuf, Edit)> = (0..3)
            .map(|i| (dir.join(format!("bild{i}.jpg")), edit.clone()))
            .collect();
        assert_eq!(written, expected, "one edit per JPEG, no check of its own");
        assert!(
            writer.calls().iter().all(|c| matches!(c, WriterCall::Write(..))),
            "the write checks the file itself"
        );
        let ids: Vec<i64> = (0..3).map(|i| id_of(&h, &format!("bild{i}.jpg"))).collect();
        step_until(&mut h, "the index", |h| ids.iter().all(|id| stored_size(h, *id) == 1));
        assert_eq!(stored_size(&h, id_of(&h, "bild3.png")), 100, "skipped");
        assert!(
            h.state().lib.status.is_none(),
            "no notice per file: the window shows the summary"
        );
        h.get_by_role_and_label(Role::Button, "Close").click();
        h.run();
        assert!(!h.state().editing.is_open());
    }

    #[test]
    fn failures_are_listed_with_the_file_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, writer) = setup(tmp.path(), true, false);
        writer.fail_writes(Some(EditError::ReadOnly));
        open_batch(&mut h, 3);
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Apply").click();
        h.run();
        h.get_by_role_and_label(Role::Button, "Yes").click();
        step_until(&mut h, "the summary", |h| batch_phase(h) == Some(BatchPhase::Finished));
        h.run();
        assert!(
            h.query_by_label("0 changed, 0 unchanged, 0 skipped, 3 failed")
                .is_some()
        );
        assert!(
            h.query_by_label("bild1.jpg: The file or its folder is read-only")
                .is_some()
        );
    }

    #[test]
    fn an_invalid_value_blocks_apply() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        open_batch(&mut h, 3);
        h.get_by_label("Creator & rights").click();
        h.run();
        type_into(&mut h, "Urgency", "9");
        assert!(
            h.get_by_role_and_label(Role::Button, "Apply")
                .accesskit_node()
                .is_disabled()
        );
        assert!(h.query_by_label("Creator & rights (1)").is_some());
    }

    /// Records like [`RecordingWriter`], but each write waits for the test to let it finish.
    struct GatedWriter {
        inner: RecordingWriter,
        gate: Mutex<Receiver<()>>,
    }

    impl Writer for GatedWriter {
        fn check(&self, path: &Path, expected: Option<Stamp>) -> Result<(), EditError> {
            self.inner.check(path, expected)
        }

        fn write(&self, path: &Path, expected: Option<Stamp>, edit: &Edit) -> Result<Option<Written>, EditError> {
            let result = self.inner.write(path, expected, edit);
            let _ = self.gate.lock().unwrap().recv();
            result
        }
    }

    #[test]
    fn cancel_stops_after_the_file_being_written() {
        let tmp = tempfile::tempdir().unwrap();
        let (mut h, _, _) = setup(tmp.path(), true, false);
        let (release, gate): (Sender<()>, Receiver<()>) = std::sync::mpsc::channel();
        let writer = Arc::new(GatedWriter {
            inner: RecordingWriter::default(),
            gate: Mutex::new(gate),
        });
        h.state_mut().set_edit_writer(writer.clone());
        open_batch(&mut h, 3);
        type_into(&mut h, "Title", "Brunnen");
        h.get_by_role_and_label(Role::Button, "Apply").click();
        h.run();
        h.get_by_role_and_label(Role::Button, "Yes").click();
        step_until(&mut h, "the first write", |_| writer.inner.writes().len() == 1);
        h.step();
        assert!(h.query_by_label("0 of 3").is_some(), "the progress");
        h.get_by_role_and_label(Role::Button, "Cancel").click();
        h.step();
        release.send(()).unwrap();
        step_until(&mut h, "the summary", |h| batch_phase(h) == Some(BatchPhase::Finished));
        h.run();
        assert!(
            h.query_by_label("1 changed, 0 unchanged, 2 skipped, 0 failed")
                .is_some()
        );
        assert_eq!(writer.inner.writes().len(), 1, "no further file");
    }

    /// Steps without a pause until `done` (many quick round trips through the edit thread).
    fn spin_until(h: &mut Harness<'static, App>, what: &str, done: impl Fn(&Harness<'static, App>) -> bool) {
        let start = Instant::now();
        while !done(h) {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(1));
            h.step();
        }
    }

    /// Ctrl+A picks every hit of the search, also those beyond the loaded first page; the edit writes all of them, and
    /// the selection survives the search that follows.
    #[test]
    fn select_all_and_apply_writes_every_hit_beyond_the_first_page() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Viele");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config {
            language: Some("en".into()),
            scan_on_start: false,
            edit_mode: true,
            ..Config::default()
        };
        let app = App::for_test(Dirs::in_dir(tmp.path()), cfg);
        let mut h = Harness::builder()
            .with_size([1440.0, 900.0])
            .with_context_setup(egui_extras::install_image_loaders)
            .build_ui_state(|ui, app: &mut App| app.update_ui(ui), app);
        let writer = Arc::new(RecordingWriter::default());
        h.state_mut().set_edit_writer(writer.clone());
        ready(&mut h);
        seed_many(&mut h, &dir, 450);
        step_until(&mut h, "the first page", |h| h.query_by_label("Hits: 450").is_some());
        h.run();
        assert_eq!(h.state().lib.results.hits.len(), 200, "one page loaded");
        h.get_by_role_and_label(Role::Button, "foto0000.jpg").click();
        h.run();
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.step();
        step_until(&mut h, "every hit", |h| {
            !h.state().lib.selection_pending() && h.state().lib.selection_len() == 450
        });
        h.run();
        assert!(h.query_all_by_label("450 selected").count() > 0);
        h.get_by_role_and_label(Role::Button, "Edit 450 files").click();
        h.run();
        type_into(&mut h, "Title", "Viele");
        h.get_by_role_and_label(Role::Button, "Apply").click();
        h.run();
        assert!(
            h.query_by_label("Change 450 files? (0 of them skipped: not JPEG / offline)")
                .is_some()
        );
        h.get_by_role_and_label(Role::Button, "Yes").click();
        spin_until(&mut h, "the summary", |h| batch_phase(h) == Some(BatchPhase::Finished));
        let mut paths: Vec<PathBuf> = writer.writes().into_iter().map(|(p, _)| p).collect();
        paths.sort();
        let expected: Vec<PathBuf> = (0..450).map(|i| dir.join(format!("foto{i:04}.jpg"))).collect();
        assert_eq!(paths, expected, "every hit written once");
        // the one search after the edit keeps the selection, also beyond its first page
        let last = h.state().store().unwrap().hit_refs(&Default::default()).unwrap();
        let far = last.iter().find(|r| r.name == "foto0449.jpg").unwrap().id;
        spin_until(&mut h, "the index and the search", |h| {
            h.state().store().unwrap().file_detail(far).unwrap().size == 1 && !h.state().lib.selection_pending()
        });
        wait_ms(&mut h, 300);
        assert_eq!(h.state().lib.selection_len(), 450);
        assert!(h.state().lib.selected_ids().contains(&far));
    }
}
