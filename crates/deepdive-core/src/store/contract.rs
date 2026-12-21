//! Backend-neutral contract tests for the `Store` trait.
//!
//! Every test takes a [`Harness`] and uses only the `Store` trait plus portable SQL, so the same suite runs against
//! each backend: `store_contract_tests!(|| Some(my_harness()))` emits one `#[test]` per case. A backend that is not
//! available (e.g. no PostgreSQL configured) returns `None` and the tests pass trivially.

#![allow(clippy::field_reassign_with_default)]

use std::path::PathBuf;
use std::sync::Mutex;

use crate::model::FileId;
use crate::store::{SqliteStore, Store};

/// A store under test plus the means to prepare it with portable raw SQL.
pub(crate) trait Harness {
    fn store(&self) -> &dyn Store;
    /// Run portable raw SQL (no results), e.g. to age a lock heartbeat.
    fn exec(&self, sql: &str);
    /// Run a portable `SELECT` returning one integer.
    fn count(&self, sql: &str) -> i64;
    /// A fresh, existing directory that lives as long as the harness.
    fn new_dir(&self) -> PathBuf;
}

struct SqliteHarness {
    store: SqliteStore,
    dirs: Mutex<Vec<tempfile::TempDir>>,
}

impl Harness for SqliteHarness {
    fn store(&self) -> &dyn Store {
        &self.store
    }
    fn exec(&self, sql: &str) {
        self.store.exec_for_test(sql);
    }
    fn count(&self, sql: &str) -> i64 {
        self.store.count_for_test(sql)
    }
    fn new_dir(&self) -> PathBuf {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().to_path_buf();
        self.dirs.lock().unwrap().push(d);
        p
    }
}

/// A harness around a fresh in-memory SQLite store.
pub(crate) fn sqlite_harness() -> Box<dyn Harness> {
    Box::new(SqliteHarness {
        store: SqliteStore::open_in_memory().unwrap(),
        dirs: Mutex::new(Vec::new()),
    })
}

/// Emits one `#[test]` per contract case; `$make` is a closure returning `Option<Box<dyn Harness>>`.
macro_rules! emit_contract_tests {
    ($make:expr; $($m:ident: $($name:ident),* $(,)?;)*) => {
        $($(
            #[test]
            fn $name() {
                if let Some(h) = ($make)() {
                    $crate::store::contract::$m::$name(&*h);
                }
            }
        )*)*
    };
}

/// The list of contract cases (each listed once); calls `$emit!{$make; <modules and names>}`.
macro_rules! contract_test_list {
    ($emit:path, $make:expr) => {
        $emit! {$make;
            store_cases:
                folder_in_two_spaces_is_one_root,
                subfolder_becomes_sub_path,
                sibling_with_common_string_prefix_is_not_nested,
                parent_added_later_merges_children_keeping_file_ids,
                removing_last_reference_reports_orphan,
                delete_space_reports_orphans_and_rename_works,
                delete_root_removes_files,
                relocate_keeps_uuid_and_files,
                relocate_onto_other_root_fails,
                status_and_scan_time,
                instance_id_is_stable_and_survives_clear_all,
                lock_expiry_uses_db_clock,
                heartbeat_extends_and_unlock_releases,
                upsert_marks_changed_files_pending_only,
                marks_are_saved_and_survive_reindex,
                search_filters_by_mark,
                search_hides_raw_files,
                hit_refs_list_every_hit_in_search_order,
                new_iptc_fields_roundtrip_and_are_overwritten,
                search_filters_by_every_iptc_text_field,
                search_filters_by_urgency_and_iptc_date,
                iptc_date_range_treats_partial_dates_as_first_day,
                fulltext_finds_the_new_iptc_text,
                save_extracted_roundtrip,
                save_edited_keeps_thumb_and_mark,
                stale_extraction_does_not_overwrite_an_edit,
                file_detail_says_whether_the_metadata_was_read,
                save_error_sets_state_and_message,
                nul_text_in_one_file_does_not_block_the_batch,
                offline_roots_excluded_from_pending,
                pending_meta_can_be_restricted_to_roots,
                pending_meta_for_named_roots_ignores_offline,
                set_offline_if_unlocked_respects_active_locks,
                requeue_stale_repends_io_errors_and_outdated_extractions,
                requeue_stale_repends_vanished_rows,
                extraction_keeps_thumb_pending_but_stores_embedded,
                save_thumbs_marks_done_and_replaces_embedded,
                save_thumbs_ignores_changed_files,
                reextraction_of_unchanged_file_keeps_finished_thumbnail,
                changed_file_loses_its_old_thumbnail,
                save_thumbs_applies_only_current_results_of_a_mixed_batch,
                none_result_is_placeholder_and_can_be_requeued,
                pending_thumbs_skips_offline_roots_and_meta_pending,
                pending_thumbs_pages_by_id,
                batch_of_500_is_one_transaction_and_fast,
                delete_files_cascades_tags_keywords_thumbs,
                stats_count_the_index,
                subfolders_list_the_next_level_with_counts,
            ;
            query_cases:
                empty_query_returns_all_sorted_by_taken_desc_nulls_last,
                ascending_sort_keeps_nulls_last,
                text_matches_keyword_and_name_prefix_and_diacritics,
                date_range_is_inclusive_local_days,
                make_filter_ignores_case,
                numeric_ranges,
                radius_search_rome_5km,
                radius_across_antimeridian,
                gps_has_and_missing,
                keywords_all_vs_any,
                persons_and_city_and_rating,
                tag_conditions_eq_contains_gt_exists,
                space_with_sub_path_limits_results,
                folder_scope_matches_root_and_subfolders,
                folder_scope_is_literal_and_per_root,
                folder_and_space_intersect,
                only_errors,
                paging_total_and_offset,
                facets_count_desc_respect_query,
                saved_search_roundtrip,
                user_text_cannot_inject_sql,
                filters_fold_non_ascii_case,
                tag_eq_and_ne_ignore_case,
                single_valued_facet_ignores_its_own_filter,
                name_sort_folds_non_ascii_case,
                saved_searches_skips_undecodable_rows,
            ;
            map_cases:
                bbox_across_dateline_finds_both_sides,
                map_clusters_group_by_cell,
                map_clusters_respect_query_and_area,
                map_clusters_across_dateline,
                map_clusters_limit,
                map_clusters_floor_negatives_and_date_line_edges,
                map_clusters_reject_bad_cell,
            ;
        }
    };
}

/// Emits all contract tests for a backend.
macro_rules! store_contract_tests {
    ($make:expr) => {
        $crate::store::contract::contract_test_list!($crate::store::contract::emit_contract_tests, $make);
    };
}

pub(crate) use {contract_test_list, emit_contract_tests, store_contract_tests};

/// The test database URL from `DEEPDIVE_TEST_PG`; `None` if unset or empty.
pub(crate) fn pg_test_url() -> Option<String> {
    std::env::var("DEEPDIVE_TEST_PG").ok().filter(|s| !s.is_empty())
}

/// A PostgreSQL store in its own fresh schema (`dd_test_<uuid>`), dropped with the harness.
struct PgHarness {
    store: crate::store::pg::PgStore,
    schema: String,
    dirs: Mutex<Vec<tempfile::TempDir>>,
}

impl Harness for PgHarness {
    fn store(&self) -> &dyn Store {
        &self.store
    }
    fn exec(&self, sql: &str) {
        self.store.exec_for_test(sql);
    }
    fn count(&self, sql: &str) -> i64 {
        self.store.count_for_test(sql)
    }
    fn new_dir(&self) -> PathBuf {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().to_path_buf();
        self.dirs.lock().unwrap().push(d);
        p
    }
}

impl Drop for PgHarness {
    fn drop(&mut self) {
        // Never panic here: a second panic while a failed test unwinds would abort the whole test binary.
        // The schema name is generated here (`dd_test_` + hex), never user input.
        let sql = format!("DROP SCHEMA IF EXISTS {} CASCADE", self.schema);
        if let Err(e) = self.store.try_exec_for_test(&sql) {
            log::warn!("cleanup of test schema {} failed: {e:#}", self.schema);
        }
    }
}

/// A harness around a PostgreSQL store; `None` without `DEEPDIVE_TEST_PG` (also if it is empty).
pub(crate) fn pg_harness() -> Option<Box<dyn Harness>> {
    let url = pg_test_url()?;
    let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
    let store = crate::store::pg::PgStore::connect_url(&url, &schema, crate::config::SslMode::Disable).unwrap();
    Some(Box::new(PgHarness {
        store,
        schema,
        dirs: Mutex::new(Vec::new()),
    }))
}

use crate::model::{Extracted, FileKind, RawTag, RootId, RootStatus, TagNs, Thumb, ThumbSource};
use crate::store::{FolderAdded, ScannedFile, ThumbResult};

/// Space "A" with one new root in a fresh directory.
pub(crate) fn root(h: &dyn Harness) -> (RootId, PathBuf) {
    let s = h.store();
    let a = s.create_space("A").unwrap();
    let d = h.new_dir();
    let FolderAdded::NewRoot(r) = s.add_folder(a, &d).unwrap() else {
        panic!()
    };
    (r, d)
}

pub(crate) fn sf(rel: &str, size: u64) -> ScannedFile {
    ScannedFile {
        rel_path: rel.into(),
        name: rel.rsplit('/').next().unwrap().into(),
        ext: "jpg".into(),
        kind: FileKind::Image,
        size,
        mtime: 100,
    }
}

pub(crate) fn id_of(s: &dyn Store, r: RootId, rel: &str) -> FileId {
    s.pending_meta(10_000, None)
        .unwrap()
        .into_iter()
        .find(|p| p.root_id == r && p.rel_path == rel)
        .unwrap()
        .id
}

/// Scans in one file and returns its id.
fn insert_file(s: &dyn Store, root: RootId, rel: &str) -> FileId {
    s.upsert_scanned(root, &[sf(rel, 1)]).unwrap();
    id_of(s, root, rel)
}

fn file_row(s: &dyn Store, id: FileId) -> (RootId, String) {
    let d = s.file_detail(id).unwrap();
    (d.root_id, d.rel_path)
}

/// Runs a single-integer query; `?1` stands for the (test-controlled) file id.
pub(crate) fn count(h: &dyn Harness, sql: &str, id: FileId) -> i64 {
    h.count(&sql.replace("?1", &id.to_string()))
}

pub(crate) fn tag(key: &str, v: &str) -> RawTag {
    RawTag {
        ns: TagNs::Exif,
        key: key.into(),
        val_text: v.into(),
        val_num: None,
    }
}

pub(crate) fn jpeg_5x3() -> Vec<u8> {
    // SOI, SOF0 (height 3, width 5), EOI
    vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 3, 0, 5, 1, 1, 0x11, 0, 0xFF, 0xD9]
}

pub(crate) mod store_cases {
    use super::*;

    pub(crate) fn folder_in_two_spaces_is_one_root(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let b = s.create_space("B").unwrap();
        let d = h.new_dir();
        assert!(matches!(s.add_folder(a, d.as_path()).unwrap(), FolderAdded::NewRoot(_)));
        s.add_folder(b, d.as_path()).unwrap();
        assert_eq!(s.roots().unwrap().len(), 1);
        assert_eq!(s.add_folder(b, d.as_path()).unwrap(), FolderAdded::AlreadyInSpace);
    }

    pub(crate) fn subfolder_becomes_sub_path(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, d.as_path()).unwrap() else {
            panic!()
        };
        let got = s.add_folder(a, &d.join("2024")).unwrap();
        assert_eq!(
            got,
            FolderAdded::InsideExisting {
                root: r,
                sub_path: "2024".into()
            }
        );
        assert_eq!(s.roots().unwrap().len(), 1);
    }

    pub(crate) fn sibling_with_common_string_prefix_is_not_nested(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        s.add_folder(a, &d.join("b")).unwrap();
        assert!(matches!(
            s.add_folder(a, &d.join("bc")).unwrap(),
            FolderAdded::NewRoot(_)
        ));
        assert_eq!(s.roots().unwrap().len(), 2);
    }

    pub(crate) fn parent_added_later_merges_children_keeping_file_ids(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let b = s.create_space("B").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(child) = s.add_folder(a, &d.join("2024")).unwrap() else {
            panic!()
        };
        let fid = insert_file(s, child, "a.jpg");
        let got = s.add_folder(b, d.as_path()).unwrap();
        let FolderAdded::MergedChildren { root, merged } = got else {
            panic!("{got:?}")
        };
        assert_eq!(merged, vec![child]);
        assert_eq!(file_row(s, fid), (root, "2024/a.jpg".to_string()));
        let roots = s.roots().unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].id, root);
        assert_eq!(roots[0].file_count, 1);
        let spaces = s.list_spaces().unwrap();
        let fa = &spaces.iter().find(|x| x.id == a).unwrap().folders;
        assert_eq!(
            fa.as_slice(),
            [crate::model::SpaceFolder {
                root_id: root,
                sub_path: "2024".into()
            }]
        );
        let fb = &spaces.iter().find(|x| x.id == b).unwrap().folders;
        assert_eq!(
            fb.as_slice(),
            [crate::model::SpaceFolder {
                root_id: root,
                sub_path: String::new()
            }]
        );
    }

    pub(crate) fn removing_last_reference_reports_orphan(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let b = s.create_space("B").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, d.as_path()).unwrap() else {
            panic!()
        };
        s.add_folder(b, d.as_path()).unwrap();
        assert!(s.remove_folder(a, r, "").unwrap().is_empty());
        assert_eq!(s.remove_folder(b, r, "").unwrap(), vec![r]);
        assert_eq!(s.roots().unwrap().len(), 1, "not deleted automatically");
    }

    pub(crate) fn delete_space_reports_orphans_and_rename_works(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let b = s.create_space("B").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r1) = s.add_folder(a, &d.join("x")).unwrap() else {
            panic!()
        };
        s.add_folder(a, &d.join("y")).unwrap();
        s.add_folder(b, &d.join("y")).unwrap();
        s.rename_space(b, "B2").unwrap();
        assert!(s.list_spaces().unwrap().iter().any(|x| x.name == "B2"));
        assert_eq!(s.delete_space(a).unwrap(), vec![r1]);
        assert_eq!(s.list_spaces().unwrap().len(), 1);
    }

    pub(crate) fn delete_root_removes_files(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, d.as_path()).unwrap() else {
            panic!()
        };
        let f = insert_file(s, r, "a.jpg");
        s.delete_root(r).unwrap();
        assert!(s.roots().unwrap().is_empty());
        assert!(s.file_detail(f).is_err());
        assert!(s.list_spaces().unwrap()[0].folders.is_empty());
    }

    pub(crate) fn relocate_keeps_uuid_and_files(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, &d.join("old")).unwrap() else {
            panic!()
        };
        let f = insert_file(s, r, "a.jpg");
        let before = s.roots().unwrap().remove(0);
        s.relocate_root(r, &d.join("new")).unwrap();
        let after = s.roots().unwrap().remove(0);
        assert_eq!(before.uuid, after.uuid);
        assert_ne!(before.path, after.path);
        assert!(after.path.ends_with("new"));
        assert_eq!(file_row(s, f), (r, "a.jpg".to_string()));
    }

    pub(crate) fn relocate_onto_other_root_fails(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, &d.join("one")).unwrap() else {
            panic!()
        };
        s.add_folder(a, &d.join("two")).unwrap();
        assert!(s.relocate_root(r, &d.join("two")).is_err());
    }

    pub(crate) fn instance_id_is_stable_and_survives_clear_all(h: &dyn Harness) {
        let s = h.store();
        let id = s.instance_id().unwrap();
        assert!(id.len() >= 32, "{id}");
        assert_eq!(s.instance_id().unwrap(), id);
        root(h);
        s.clear_all().unwrap();
        assert_eq!(s.instance_id().unwrap(), id);
        assert_eq!(h.count("SELECT COUNT(*) FROM store_info"), 1);
    }

    pub(crate) fn status_and_scan_time(h: &dyn Harness) {
        let s = h.store();
        let a = s.create_space("A").unwrap();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(a, d.as_path()).unwrap() else {
            panic!()
        };
        s.set_root_status(r, RootStatus::Incomplete, Some(42)).unwrap();
        let root = s.roots().unwrap().remove(0);
        assert_eq!((root.status, root.last_scan_at), (RootStatus::Incomplete, Some(42)));
        s.set_root_status(r, RootStatus::Offline, None).unwrap();
        let root = s.roots().unwrap().remove(0);
        assert_eq!((root.status, root.last_scan_at), (RootStatus::Offline, Some(42)));
    }

    fn lock_fixture(h: &dyn Harness) -> RootId {
        root(h).0
    }

    pub(crate) fn lock_expiry_uses_db_clock(h: &dyn Harness) {
        let s = h.store();
        let r = lock_fixture(h);
        assert!(s.try_lock_root(r, "a").unwrap());
        assert!(!s.try_lock_root(r, "b").unwrap());
        h.exec("UPDATE index_lock SET heartbeat_at = heartbeat_at - 301");
        assert!(s.try_lock_root(r, "b").unwrap());
        assert!(!s.heartbeat(r, "a").unwrap());
    }

    pub(crate) fn heartbeat_extends_and_unlock_releases(h: &dyn Harness) {
        let s = h.store();
        let r = lock_fixture(h);
        assert!(s.try_lock_root(r, "a").unwrap());
        h.exec("UPDATE index_lock SET heartbeat_at = heartbeat_at - 250");
        assert!(s.heartbeat(r, "a").unwrap());
        h.exec("UPDATE index_lock SET heartbeat_at = heartbeat_at - 100");
        assert!(!s.try_lock_root(r, "b").unwrap(), "heartbeat renewed the lock");
        assert!(!s.heartbeat(r, "b").unwrap(), "not held is Ok(false), not an error");
        s.unlock_root(r, "b").unwrap(); // not holder: no effect
        assert!(!s.try_lock_root(r, "b").unwrap());
        s.unlock_root(r, "a").unwrap();
        assert!(s.try_lock_root(r, "b").unwrap());
    }

    pub(crate) fn upsert_marks_changed_files_pending_only(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 2)]).unwrap();
        assert_eq!(s.pending_meta(10, None).unwrap().len(), 2);
        let known = s.known_files(r).unwrap();
        assert_eq!(known["a.jpg"], (1, 100));
        let res: Vec<_> = s
            .pending_meta(10, None)
            .unwrap()
            .into_iter()
            .map(|p| (p.id, Ok(Extracted::default())))
            .collect();
        s.save_extracted(&res).unwrap();
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 99)]).unwrap();
        let p = s.pending_meta(10, None).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].rel_path, "b.jpg");
        assert_eq!(p[0].kind, FileKind::Image);
        assert_eq!(s.roots().unwrap()[0].file_count, 2);
    }

    fn marks_of(s: &dyn Store, rel: &str) -> Vec<crate::model::Mark> {
        let q = crate::query::Query {
            path_contains: Some(rel.into()),
            ..Default::default()
        };
        let page = crate::query::Page { offset: 0, limit: 10 };
        s.search(&q, page).unwrap().hits.into_iter().map(|h| h.mark).collect()
    }

    pub(crate) fn marks_are_saved_and_survive_reindex(h: &dyn Harness) {
        use crate::model::{Mark, MarkColor};
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        assert_eq!(marks_of(s, "a.jpg"), vec![Mark::default()]);
        let m = Mark {
            stars: Some(4),
            color: Some(MarkColor::Blue),
        };
        s.set_mark(id, m).unwrap();
        assert_eq!(marks_of(s, "a.jpg"), vec![m]);
        // the file changes on disk: re-indexed and read again, the mark stays
        s.upsert_scanned(r, &[sf("a.jpg", 99)]).unwrap();
        assert_eq!(marks_of(s, "a.jpg"), vec![m]);
        let mut e = Extracted::default();
        e.meta.make = Some("Canon".into());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        assert_eq!(marks_of(s, "a.jpg"), vec![m]);
        s.set_mark(id, Mark::default()).unwrap();
        assert_eq!(marks_of(s, "a.jpg"), vec![Mark::default()]);
        assert_eq!(
            count(
                h,
                "SELECT COUNT(*) FROM file WHERE id = ?1 AND mark_stars IS NULL AND mark_color IS NULL",
                id
            ),
            1
        );
    }

    pub(crate) fn hit_refs_list_every_hit_in_search_order(h: &dyn Harness) {
        use crate::query::{Page, Query, SortField};
        let s = h.store();
        let (r, _d) = root(h);
        let files: Vec<ScannedFile> = (0..7)
            .map(|i| ScannedFile {
                ext: if i == 3 { "nef".into() } else { "jpg".into() },
                ..sf(&format!("d/f{i}.{}", if i == 3 { "nef" } else { "jpg" }), 1)
            })
            .collect();
        s.upsert_scanned(r, &files).unwrap();
        let q = Query {
            sort: SortField::Name,
            sort_desc: true,
            ..Query::default()
        };
        let refs = s.hit_refs(&q).unwrap();
        let page = s.search(&q, Page { offset: 0, limit: 3 }).unwrap();
        assert_eq!(refs.len(), 7, "no paging");
        let first: Vec<_> = refs.iter().take(3).map(|h| h.id).collect();
        assert_eq!(first, page.hits.iter().map(|h| h.id).collect::<Vec<_>>(), "same order");
        assert_eq!(refs[0].name, "f6.jpg");
        assert_eq!((refs[0].root_id, refs[0].rel_path.as_str()), (r, "d/f6.jpg"));
        let no_raw = Query { hide_raw: true, ..q };
        let names: Vec<_> = s.hit_refs(&no_raw).unwrap().into_iter().map(|h| h.name).collect();
        assert_eq!(
            names,
            ["f6.jpg", "f5.jpg", "f4.jpg", "f2.jpg", "f1.jpg", "f0.jpg"],
            "the conditions of the search"
        );
    }

    pub(crate) fn search_hides_raw_files(h: &dyn Harness) {
        use crate::query::{Page, Query};
        let s = h.store();
        let (r, _d) = root(h);
        let file = |rel: &str, ext: &str, kind: FileKind| ScannedFile {
            ext: ext.into(),
            kind,
            ..sf(rel, 1)
        };
        s.upsert_scanned(
            r,
            &[
                file("a.jpg", "jpg", FileKind::Image),
                file("a.nef", "nef", FileKind::Image),
                file("c.braw", "braw", FileKind::Video),
                file("d.mp4", "mp4", FileKind::Video),
            ],
        )
        .unwrap();
        let names = |q: Query| -> Vec<String> {
            let mut v: Vec<_> = s
                .search(&q, Page { offset: 0, limit: 10 })
                .unwrap()
                .hits
                .into_iter()
                .map(|h| h.name)
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(Query::default()), vec!["a.jpg", "a.nef", "c.braw", "d.mp4"]);
        assert_eq!(
            names(Query {
                hide_raw: true,
                ..Default::default()
            }),
            vec!["a.jpg", "d.mp4"]
        );
    }

    /// Sets all 20 IPTC text columns that have an own filter (7 older, 13 of schema 4) to texts containing `v`.
    fn fill_iptc_text(m: &mut crate::model::MediaMeta, v: &str) {
        macro_rules! set {
            ($($f:ident),*) => {$( m.$f = Some(format!("{} {}", stringify!($f), v)); )*};
        }
        set!(
            title,
            headline,
            copyright,
            creator_title,
            instructions,
            country_code,
            description_writer,
            usage_terms,
            copyright_owner,
            creator_contact,
            genre,
            scene_codes,
            subject_codes,
            organisations,
            location_shown,
            location_created,
            digital_source_type,
            model_release,
            property_release
        );
    }

    fn names_of(s: &dyn Store, q: &crate::query::Query) -> Vec<String> {
        let mut v: Vec<_> = s
            .search(q, crate::query::Page { offset: 0, limit: 50 })
            .unwrap()
            .hits
            .into_iter()
            .map(|h| h.name)
            .collect();
        v.sort();
        v
    }

    pub(crate) fn new_iptc_fields_roundtrip_and_are_overwritten(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        fill_iptc_text(&mut e.meta, "eins");
        s.save_extracted(&[(id, Ok(e.clone()))]).unwrap();
        assert_eq!(s.file_detail(id).unwrap().meta, e.meta);
        let m = s.file_detail(id).unwrap().meta;
        assert_eq!(m.usage_terms.as_deref(), Some("usage_terms eins"));
        assert_eq!(m.property_release.as_deref(), Some("property_release eins"));
        // read again: the new values replace the old ones, missing ones are cleared; the mark stays
        let mark = crate::model::Mark {
            stars: Some(3),
            color: None,
        };
        s.set_mark(id, mark).unwrap();
        let mut e2 = Extracted::default();
        e2.meta.genre = Some("neu".into());
        s.save_extracted(&[(id, Ok(e2.clone()))]).unwrap();
        assert_eq!(s.file_detail(id).unwrap().meta, e2.meta);
        let q = crate::query::Query {
            min_mark_stars: Some(3),
            ..Default::default()
        };
        assert_eq!(names_of(s, &q), vec!["a.jpg"]);
    }

    pub(crate) fn search_filters_by_every_iptc_text_field(h: &dyn Harness) {
        use crate::query::Query;
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1), sf("c.jpg", 1)])
            .unwrap();
        let (a, b) = (id_of(s, r, "a.jpg"), id_of(s, r, "b.jpg"));
        let (mut ea, mut eb) = (Extracted::default(), Extracted::default());
        fill_iptc_text(&mut ea.meta, "Alpha Wert");
        fill_iptc_text(&mut eb.meta, "Beta Wert");
        ea.categories = vec!["Sport Alpha".into()];
        eb.categories = vec!["Politik Beta".into()];
        s.save_extracted(&[(a, Ok(ea)), (b, Ok(eb))]).unwrap();
        macro_rules! check {
            ($($f:ident),*) => {$(
                let q = |v: &str| Query { $f: Some(v.into()), ..Default::default() };
                assert_eq!(names_of(s, &q("aLPHA")), vec!["a.jpg"], stringify!($f));
                assert_eq!(names_of(s, &q("BETA wert")), vec!["b.jpg"], stringify!($f));
                assert_eq!(names_of(s, &q("wert")), vec!["a.jpg", "b.jpg"], stringify!($f));
                assert!(names_of(s, &q("gamma")).is_empty(), stringify!($f));
            )*};
        }
        check!(
            title,
            headline,
            copyright,
            creator_title,
            instructions,
            country_code,
            description_writer,
            usage_terms,
            copyright_owner,
            creator_contact,
            genre,
            scene_codes,
            subject_codes,
            organisations,
            location_shown,
            location_created,
            digital_source_type,
            model_release,
            property_release
        );
        // supplemental categories are looked up in the category list
        let sc = |v: &str| Query {
            supplemental_category: Some(v.into()),
            ..Default::default()
        };
        assert_eq!(names_of(s, &sc("SPORT")), vec!["a.jpg"]);
        assert_eq!(names_of(s, &sc("beta")), vec!["b.jpg"]);
        assert!(names_of(s, &sc("gamma")).is_empty());
    }

    pub(crate) fn search_filters_by_urgency_and_iptc_date(h: &dyn Harness) {
        use crate::query::Query;
        let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        let s = h.store();
        let (r, _d) = root(h);
        let files = [
            ("u2.jpg", Some(2), Some("2024-03-10")),
            ("u5.jpg", Some(5), Some("2024-03-11T23:59:59")),
            ("u8.jpg", Some(8), Some("2024-03-12T00:00:00+01:00")),
            ("none.jpg", None, None),
        ];
        s.upsert_scanned(r, &files.map(|f| sf(f.0, 1))).unwrap();
        for (name, urgency, created) in files {
            let mut e = Extracted::default();
            e.meta.urgency = urgency;
            e.meta.iptc_created = created.map(Into::into);
            s.save_extracted(&[(id_of(s, r, name), Ok(e))]).unwrap();
        }
        let urg = |n| Query {
            max_urgency: Some(n),
            ..Default::default()
        };
        assert_eq!(names_of(s, &urg(3)), vec!["u2.jpg"]);
        assert_eq!(names_of(s, &urg(5)), vec!["u2.jpg", "u5.jpg"]);
        assert_eq!(names_of(s, &urg(8)), vec!["u2.jpg", "u5.jpg", "u8.jpg"]);
        let range = |from, to| Query {
            iptc_created_from: from,
            iptc_created_to: to,
            ..Default::default()
        };
        assert_eq!(
            names_of(s, &range(Some(d(2024, 3, 11)), Some(d(2024, 3, 11)))),
            vec!["u5.jpg"]
        );
        assert_eq!(
            names_of(s, &range(Some(d(2024, 3, 11)), None)),
            vec!["u5.jpg", "u8.jpg"]
        );
        assert_eq!(names_of(s, &range(None, Some(d(2024, 3, 10)))), vec!["u2.jpg"]);
        assert_eq!(
            names_of(s, &range(Some(d(2024, 3, 10)), Some(d(2024, 3, 12)))),
            vec!["u2.jpg", "u5.jpg", "u8.jpg"]
        );
        assert!(names_of(s, &range(Some(d(2025, 1, 1)), None)).is_empty());
    }

    pub(crate) fn iptc_date_range_treats_partial_dates_as_first_day(h: &dyn Harness) {
        use crate::query::Query;
        let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        let s = h.store();
        let (r, _d) = root(h);
        let files = [
            ("y.jpg", "2024"),
            ("m.jpg", "2024-03"),
            ("f.jpg", "2024-03-05T10:00:00+02:00"),
        ];
        s.upsert_scanned(r, &files.map(|f| sf(f.0, 1))).unwrap();
        for (name, created) in files {
            let mut e = Extracted::default();
            e.meta.iptc_created = Some(created.into());
            s.save_extracted(&[(id_of(s, r, name), Ok(e))]).unwrap();
        }
        let range = |from, to| Query {
            iptc_created_from: from,
            iptc_created_to: to,
            ..Default::default()
        };
        let all = vec!["f.jpg", "m.jpg", "y.jpg"];
        assert_eq!(names_of(s, &range(Some(d(2024, 1, 1)), None)), all);
        assert_eq!(names_of(s, &range(None, Some(d(2024, 12, 31)))), all);
        assert!(names_of(s, &range(None, Some(d(2023, 12, 31)))).is_empty());
        assert_eq!(names_of(s, &range(Some(d(2024, 3, 1)), None)), vec!["f.jpg", "m.jpg"]);
        assert_eq!(names_of(s, &range(Some(d(2024, 3, 2)), None)), vec!["f.jpg"]);
        assert_eq!(names_of(s, &range(None, Some(d(2024, 2, 29)))), vec!["y.jpg"]);
        assert_eq!(
            names_of(s, &range(Some(d(2024, 3, 1)), Some(d(2024, 3, 1)))),
            vec!["m.jpg"]
        );
    }

    pub(crate) fn fulltext_finds_the_new_iptc_text(h: &dyn Harness) {
        use crate::query::Query;
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1)]).unwrap();
        let mut e = Extracted::default();
        e.meta.usage_terms = Some("Nur fuer Redaktionszwecke".into());
        e.meta.location_shown = Some("Forum, Rom; Paris".into());
        s.save_extracted(&[(id_of(s, r, "a.jpg"), Ok(e))]).unwrap();
        let t = |v: &str| Query {
            text: Some(v.into()),
            ..Default::default()
        };
        assert_eq!(names_of(s, &t("redaktionszwecke")), vec!["a.jpg"]);
        assert_eq!(names_of(s, &t("PARIS")), vec!["a.jpg"]);
        assert!(names_of(s, &t("london")).is_empty());
    }

    pub(crate) fn search_filters_by_mark(h: &dyn Harness) {
        use crate::model::{Mark, MarkColor};
        use crate::query::{Page, Query};
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("red3.jpg", 1), sf("five.jpg", 1), sf("none.jpg", 1)])
            .unwrap();
        s.set_mark(
            id_of(s, r, "red3.jpg"),
            Mark {
                stars: Some(3),
                color: Some(MarkColor::Red),
            },
        )
        .unwrap();
        s.set_mark(
            id_of(s, r, "five.jpg"),
            Mark {
                stars: Some(5),
                color: None,
            },
        )
        .unwrap();
        let names = |q: Query| -> Vec<String> {
            let mut v: Vec<_> = s
                .search(&q, Page { offset: 0, limit: 10 })
                .unwrap()
                .hits
                .into_iter()
                .map(|h| h.name)
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(Query::default()).len(), 3);
        assert_eq!(
            names(Query {
                min_mark_stars: Some(4),
                ..Default::default()
            }),
            vec!["five.jpg"]
        );
        assert_eq!(
            names(Query {
                min_mark_stars: Some(3),
                ..Default::default()
            }),
            vec!["five.jpg", "red3.jpg"]
        );
        assert_eq!(
            names(Query {
                mark_color: Some(MarkColor::Red),
                ..Default::default()
            }),
            vec!["red3.jpg"]
        );
        assert!(
            names(Query {
                mark_color: Some(MarkColor::Green),
                ..Default::default()
            })
            .is_empty()
        );
    }

    pub(crate) fn save_extracted_roundtrip(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        e.meta.make = Some("Canon".into());
        e.meta.city = Some("Berlin".into());
        e.meta.iso = Some(200);
        e.meta.flash = Some(true);
        e.keywords = vec!["sunset".into(), "beach".into()];
        e.persons = vec!["Anna".into()];
        e.categories = vec!["travel".into()];
        e.tags = vec![tag("A", "1"), tag("B", "2"), tag("C", "3")];
        e.thumb = Some(jpeg_5x3());
        s.save_extracted(&[(id, Ok(e.clone()))]).unwrap();
        let d = s.file_detail(id).unwrap();
        assert_eq!(d.meta.make.as_deref(), Some("Canon"));
        assert_eq!(d.meta.iso, Some(200));
        assert_eq!(d.meta.flash, Some(true));
        let mut kw = d.keywords.clone();
        kw.sort();
        assert_eq!(kw, vec!["beach", "sunset"]);
        assert_eq!(d.persons, vec!["Anna"]);
        assert_eq!(d.categories, vec!["travel"]);
        assert_eq!(d.tags.len(), 3);
        assert_eq!(d.error, None);
        assert_eq!(d.name, "a.jpg");
        assert_eq!(
            count(
                h,
                "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1 AND source = 'embedded' AND width = 5 AND height = 3",
                id
            ),
            1
        );

        let mut e2 = Extracted::default();
        e2.keywords = vec!["only".into()];
        e2.tags = vec![tag("Z", "9")];
        s.save_extracted(&[(id, Ok(e2))]).unwrap();
        let d = s.file_detail(id).unwrap();
        assert_eq!(d.keywords, vec!["only"]);
        assert_eq!(d.tags.len(), 1);
        assert!(d.persons.is_empty());
        assert_eq!(d.meta.make, None);
        assert_eq!(count(h, "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1", id), 0); // re-extraction without thumb drops the stale one
    }

    /// The indexer read the old bytes, then the user's edit was saved: the late result of the indexer must not
    /// overwrite the edited values (the new mtime would keep the next scan from healing it).
    pub(crate) fn stale_extraction_does_not_overwrite_an_edit(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 2)]).unwrap();
        let pending = s.pending_meta(10, None).unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|p| p.mtime == 100) && pending[0].size != pending[1].size);
        let (a, b) = (id_of(s, r, "a.jpg"), id_of(s, r, "b.jpg"));
        let stamp = |id| {
            let p = pending.iter().find(|p| p.id == id).unwrap();
            (p.size, p.mtime)
        };
        let mut edited = Extracted::default();
        edited.meta.city = Some("Neu".into());
        edited.keywords = vec!["neu".into()];
        s.save_edited(a, 4242, 777, &edited).unwrap();
        let mut old = Extracted::default();
        old.meta.city = Some("Alt".into());
        old.keywords = vec!["alt".into()];
        let (sa, sb) = (stamp(a), stamp(b));
        s.save_extracted_if_unchanged(&[(a, sa.0, sa.1, Ok(old.clone())), (b, sb.0, sb.1, Ok(old.clone()))])
            .unwrap();
        let d = s.file_detail(a).unwrap();
        assert_eq!(d.meta.city.as_deref(), Some("Neu"), "the edit stays");
        assert_eq!(d.keywords, vec!["neu"]);
        assert_eq!((d.size, d.mtime), (4242, 777));
        assert!(d.extracted);
        let d = s.file_detail(b).unwrap();
        assert_eq!(d.meta.city.as_deref(), Some("Alt"), "an unchanged row takes the result");
        assert!(d.extracted);
        // a late error neither
        s.save_extracted_if_unchanged(&[(a, sa.0, sa.1, Err("kaputt".into()))])
            .unwrap();
        let d = s.file_detail(a).unwrap();
        assert_eq!((d.error, d.meta.city.as_deref()), (None, Some("Neu")));
        // the plain save (no stamp) still writes
        s.save_extracted(&[(a, Ok(old))]).unwrap();
        assert_eq!(s.file_detail(a).unwrap().meta.city.as_deref(), Some("Alt"));
    }

    pub(crate) fn file_detail_says_whether_the_metadata_was_read(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        assert!(!s.file_detail(id).unwrap().extracted, "pending");
        s.save_extracted(&[(id, Err("kaputt".into()))]).unwrap();
        assert!(!s.file_detail(id).unwrap().extracted, "failed");
        s.save_extracted(&[(id, Ok(Extracted::default()))]).unwrap();
        assert!(s.file_detail(id).unwrap().extracted);
    }

    pub(crate) fn save_edited_keeps_thumb_and_mark(h: &dyn Harness) {
        use crate::model::{Mark, MarkColor};
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        e.meta.city = Some("Berlin".into());
        e.keywords = vec!["alt".into()];
        e.persons = vec!["Anna".into()];
        e.categories = vec!["x".into()];
        e.tags = vec![tag("A", "1")];
        e.thumb = Some(jpeg_5x3());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        let p = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(&p[0], Some(preview_thumb()))]).unwrap(), 1);
        let mark = Mark {
            stars: Some(4),
            color: Some(MarkColor::Blue),
        };
        s.set_mark(id, mark).unwrap();
        s.save_extracted(&[(id, Err("kaputt".into()))]).unwrap();

        let mut e2 = Extracted::default();
        e2.meta.city = Some("Rom".into());
        e2.meta.title = Some("Neu".into());
        e2.keywords = vec!["neu".into(), "zwei".into()];
        e2.persons = vec!["Bea".into()];
        e2.tags = vec![tag("Z", "9")];
        s.save_edited(id, 4242, 777, &e2).unwrap();

        let d = s.file_detail(id).unwrap();
        assert_eq!((d.size, d.mtime), (4242, 777));
        assert_eq!(d.meta, e2.meta);
        let mut kw = d.keywords.clone();
        kw.sort();
        assert_eq!(kw, vec!["neu", "zwei"]);
        assert_eq!(d.persons, vec!["Bea"]);
        assert!(d.categories.is_empty());
        assert_eq!(d.tags.len(), 1);
        assert_eq!(d.error, None);
        assert_eq!(s.thumbnail(id).unwrap(), Some(preview_thumb()));
        assert_eq!(marks_of(s, "a.jpg"), vec![mark]);
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty());
        assert_eq!(
            count(h, "SELECT COUNT(*) FROM file WHERE id = ?1 AND meta_state = 1", id),
            1
        );
        // the new values are what search finds now
        let q = crate::query::Query {
            text: Some("neu".into()),
            ..Default::default()
        };
        let page = crate::query::Page { offset: 0, limit: 10 };
        assert_eq!(s.search(&q, page).unwrap().hits.len(), 1);
        let q = crate::query::Query {
            text: Some("alt".into()),
            ..Default::default()
        };
        assert!(s.search(&q, page).unwrap().hits.is_empty());
        // an unknown id is ignored
        s.save_edited(id + 1000, 1, 1, &e2).unwrap();
    }

    pub(crate) fn save_error_sets_state_and_message(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        s.save_extracted(&[(id, Err("kaputt".to_string()))]).unwrap();
        assert_eq!(s.file_detail(id).unwrap().error.as_deref(), Some("kaputt"));
        assert!(s.pending_meta(10, None).unwrap().is_empty());
    }

    pub(crate) fn nul_text_in_one_file_does_not_block_the_batch(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("good.jpg", 1), sf("bad.jpg", 1), sf("err.jpg", 1)])
            .unwrap();
        let (good, bad, err) = (id_of(s, r, "good.jpg"), id_of(s, r, "bad.jpg"), id_of(s, r, "err.jpg"));
        let mut g = Extracted::default();
        g.keywords = vec!["fine".into()];
        g.tags = vec![tag("A", "1")];
        let mut b = Extracted::default();
        b.meta.title = Some("t\0".into());
        b.keywords = vec!["a\0b".into()];
        b.persons = vec!["P\0".into()];
        b.tags = vec![tag("K\0", "x\0")];
        s.save_extracted(&[
            (good, Ok(g)),
            (bad, Ok(b.clone())),
            (err, Err("broken\0block".to_string())),
        ])
        .unwrap();
        assert!(s.pending_meta(10, None).unwrap().is_empty(), "no file stays pending");
        let d = s.file_detail(good).unwrap();
        assert_eq!((d.keywords, d.tags.len(), d.error), (vec!["fine".to_string()], 1, None));
        assert!(s.file_detail(bad).is_ok());
        assert!(s.file_detail(err).unwrap().error.is_some());
        // the same content alone (next run) is not an error for the caller either
        s.save_extracted(&[(bad, Ok(b))]).unwrap();
    }

    pub(crate) fn offline_roots_excluded_from_pending(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        s.set_root_status(r, RootStatus::Offline, None).unwrap();
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        s.set_root_status(r, RootStatus::Online, None).unwrap();
        assert_eq!(s.pending_meta(10, None).unwrap().len(), 1);
    }

    pub(crate) fn pending_meta_for_named_roots_ignores_offline(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        // someone else (the thumbnail phase) marked the root offline while its lock holder is extracting
        s.set_root_status(r, RootStatus::Offline, None).unwrap();
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        assert_eq!(s.pending_meta(10, Some(&[r])).unwrap().len(), 1);
    }

    pub(crate) fn set_offline_if_unlocked_respects_active_locks(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        let status = || s.roots().unwrap()[0].status;
        assert!(s.try_lock_root(r, "indexer").unwrap());
        assert!(!s.set_offline_if_unlocked(r).unwrap());
        assert_eq!(status(), RootStatus::Online);
        h.exec("UPDATE index_lock SET heartbeat_at = heartbeat_at - 301");
        assert!(s.set_offline_if_unlocked(r).unwrap(), "expired lock does not count");
        assert_eq!(status(), RootStatus::Offline);
        s.set_root_status(r, RootStatus::Online, None).unwrap();
        s.unlock_root(r, "indexer").unwrap();
        assert!(s.set_offline_if_unlocked(r).unwrap());
        assert_eq!(status(), RootStatus::Offline);
    }

    pub(crate) fn pending_meta_can_be_restricted_to_roots(h: &dyn Harness) {
        let s = h.store();
        let (r1, _d1) = root(h);
        let (r2, _d2) = root(h);
        s.upsert_scanned(r1, &[sf("a.jpg", 1), sf("b.jpg", 1)]).unwrap();
        s.upsert_scanned(r2, &[sf("c.jpg", 1)]).unwrap();
        assert_eq!(s.pending_meta(10, None).unwrap().len(), 3);
        let only2 = s.pending_meta(10, Some(&[r2])).unwrap();
        assert_eq!((only2.len(), only2[0].rel_path.as_str()), (1, "c.jpg"));
        assert_eq!(s.pending_meta(10, Some(&[r1, r2])).unwrap().len(), 3);
        assert_eq!(s.pending_meta(1, Some(&[r2])).unwrap().len(), 1);
        assert!(s.pending_meta(10, Some(&[])).unwrap().is_empty());
    }

    fn meta_version(h: &dyn Harness, id: FileId) -> i64 {
        count(h, "SELECT meta_version FROM file WHERE id = ?1", id)
    }

    pub(crate) fn requeue_stale_repends_io_errors_and_outdated_extractions(h: &dyn Harness) {
        use crate::extract::{EXTRACTOR_VERSION, IO_ERROR_PREFIX};
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(
            r,
            &[sf("io.jpg", 1), sf("bad.jpg", 1), sf("old.jpg", 1), sf("new.jpg", 1)],
        )
        .unwrap();
        let (io, bad, old, new) = (
            id_of(s, r, "io.jpg"),
            id_of(s, r, "bad.jpg"),
            id_of(s, r, "old.jpg"),
            id_of(s, r, "new.jpg"),
        );
        s.save_extracted(&[
            (
                io,
                Err(format!(
                    "{IO_ERROR_PREFIX}cannot open: network name no longer available"
                )),
            ),
            (bad, Err("not a JPEG".to_string())),
            (old, Ok(Extracted::default())),
            (new, Ok(Extracted::default())),
        ])
        .unwrap();
        for id in [io, bad, old, new] {
            assert_eq!(meta_version(h, id), EXTRACTOR_VERSION);
        }
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        h.exec(&format!(
            "UPDATE file SET meta_version = {} WHERE id = {old}",
            EXTRACTOR_VERSION - 1
        ));

        assert_eq!(s.requeue_stale(r).unwrap(), 2);
        let mut p: Vec<String> = s
            .pending_meta(10, None)
            .unwrap()
            .into_iter()
            .map(|p| p.rel_path)
            .collect();
        p.sort();
        assert_eq!(p, vec!["io.jpg", "old.jpg"]);
        assert_eq!(s.file_detail(io).unwrap().error, None);
        assert_eq!(s.file_detail(bad).unwrap().error.as_deref(), Some("not a JPEG"));
        assert_eq!(s.requeue_stale(r).unwrap(), 0, "pending files are not counted again");
    }

    pub(crate) fn requeue_stale_repends_vanished_rows(h: &dyn Harness) {
        use crate::extract::VANISHED_ERROR;
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("v.jpg", 1)]).unwrap();
        let v = id_of(s, r, "v.jpg");
        s.save_extracted(&[(v, Err(VANISHED_ERROR.to_string()))]).unwrap();
        assert!(s.pending_meta(10, None).unwrap().is_empty());
        assert_eq!(s.requeue_stale(r).unwrap(), 1);
        let p = s.pending_meta(10, None).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].rel_path, "v.jpg");
        assert_eq!(s.file_detail(v).unwrap().error, None);
    }

    fn extract_with_thumb(s: &dyn Store, id: FileId) {
        let mut e = Extracted::default();
        e.thumb = Some(jpeg_5x3());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
    }
    fn preview_thumb() -> Thumb {
        Thumb {
            jpeg: jpeg_5x3(),
            width: 5,
            height: 3,
            source: ThumbSource::Preview,
        }
    }
    fn thumb_result(p: &crate::store::PendingThumb, thumb: Option<Thumb>) -> ThumbResult {
        ThumbResult {
            id: p.id,
            size: p.size,
            mtime: p.mtime,
            thumb,
        }
    }

    pub(crate) fn extraction_keeps_thumb_pending_but_stores_embedded(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        extract_with_thumb(s, id);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].id, id);
        assert_eq!(p[0].embedded, Some(jpeg_5x3()));
        assert_eq!((p[0].size, p[0].mtime, p[0].ext.as_str()), (1, 100, "jpg"));
        assert_eq!(p[0].kind, FileKind::Image);
        assert_eq!(p[0].root_id, r);
        assert_eq!(p[0].rel_path, "a.jpg");
        assert_eq!(p[0].orientation, None);
        assert_eq!(p[0].duration_s, None);
    }

    pub(crate) fn save_thumbs_marks_done_and_replaces_embedded(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        extract_with_thumb(s, id);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(&p[0], Some(preview_thumb()))]).unwrap(), 1);
        assert_eq!(s.thumbnail(id).unwrap(), Some(preview_thumb()));
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty());
    }

    pub(crate) fn save_thumbs_ignores_changed_files(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        extract_with_thumb(s, id);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        let mut changed = sf("a.jpg", 1);
        changed.mtime = 999;
        s.upsert_scanned(r, &[changed]).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(&p[0], Some(preview_thumb()))]).unwrap(), 0);
        assert!(
            s.thumbnail(id)
                .unwrap()
                .is_none_or(|t| t.source != ThumbSource::Preview)
        );
        // changed file is pending again once its metadata has been re-extracted
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty(), "meta still pending");
        extract_with_thumb(s, id);
        let p2 = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!((p2.len(), p2[0].mtime), (1, 999));
    }

    pub(crate) fn reextraction_of_unchanged_file_keeps_finished_thumbnail(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1)]).unwrap();
        let (a, b) = (id_of(s, r, "a.jpg"), id_of(s, r, "b.jpg"));
        extract_with_thumb(s, a);
        extract_with_thumb(s, b);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        let res: Vec<_> = p.iter().map(|p| thumb_result(p, Some(preview_thumb()))).collect();
        assert_eq!(s.save_thumbs(&res).unwrap(), 2);
        // EXTRACTOR_VERSION bump / io retry: same file extracted again, once with and once without preview
        extract_with_thumb(s, a);
        s.save_extracted(&[(b, Ok(Extracted::default()))]).unwrap();
        for id in [a, b] {
            assert_eq!(s.thumbnail(id).unwrap(), Some(preview_thumb()), "file {id}");
            assert_eq!(
                count(h, "SELECT thumb_state FROM file WHERE id = ?1", id),
                1,
                "file {id}"
            );
        }
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty());
    }

    pub(crate) fn changed_file_loses_its_old_thumbnail(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("done.jpg", 1), sf("emb.jpg", 1)]).unwrap();
        let (done, emb) = (id_of(s, r, "done.jpg"), id_of(s, r, "emb.jpg"));
        extract_with_thumb(s, done);
        extract_with_thumb(s, emb);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        let first = p.iter().find(|p| p.id == done).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(first, Some(preview_thumb()))]).unwrap(), 1);
        let mut changed = vec![sf("done.jpg", 2), sf("emb.jpg", 2)];
        changed.iter_mut().for_each(|f| f.mtime = 500);
        s.upsert_scanned(r, &changed).unwrap();
        for id in [done, emb] {
            assert_eq!(
                count(h, "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1", id),
                0,
                "file {id}"
            );
            assert_eq!(
                count(h, "SELECT thumb_state FROM file WHERE id = ?1", id),
                0,
                "file {id}"
            );
        }
    }

    pub(crate) fn save_thumbs_applies_only_current_results_of_a_mixed_batch(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1)]).unwrap();
        let (a, b) = (id_of(s, r, "a.jpg"), id_of(s, r, "b.jpg"));
        extract_with_thumb(s, a);
        extract_with_thumb(s, b);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        let mut changed = sf("b.jpg", 7);
        changed.mtime = 900;
        s.upsert_scanned(r, &[changed]).unwrap();
        extract_with_thumb(s, b); // re-extracted after the change: new embedded preview, thumb still pending
        let res: Vec<_> = p.iter().map(|p| thumb_result(p, Some(preview_thumb()))).collect();
        assert_eq!(s.save_thumbs(&res).unwrap(), 1);
        assert_eq!(s.thumbnail(a).unwrap(), Some(preview_thumb()));
        assert_eq!(count(h, "SELECT thumb_state FROM file WHERE id = ?1", b), 0);
        assert_eq!(
            count(
                h,
                "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1 AND source = 'embedded'",
                b
            ),
            1
        );
        // a stale placeholder result does not delete the existing (embedded) thumbnail either
        let stale_none = thumb_result(p.iter().find(|p| p.id == b).unwrap(), None);
        assert_eq!(s.save_thumbs(&[stale_none]).unwrap(), 0);
        assert_eq!(
            count(
                h,
                "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1 AND source = 'embedded'",
                b
            ),
            1
        );
        assert_eq!(count(h, "SELECT thumb_state FROM file WHERE id = ?1", b), 0);
    }

    pub(crate) fn none_result_is_placeholder_and_can_be_requeued(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        extract_with_thumb(s, id);
        let p = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(&p[0], None)]).unwrap(), 1);
        assert_eq!(s.thumbnail(id).unwrap(), None);
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty());
        assert_eq!(s.requeue_thumbs_none().unwrap(), 1);
        assert_eq!(s.pending_thumbs(0, 10, None).unwrap().len(), 1);
        assert_eq!(s.requeue_thumbs_none().unwrap(), 0);
    }

    pub(crate) fn pending_thumbs_skips_offline_roots_and_meta_pending(h: &dyn Harness) {
        let s = h.store();
        let (r1, _d1) = root(h);
        let (r2, _d2) = root(h);
        s.upsert_scanned(r1, &[sf("a.jpg", 1)]).unwrap();
        s.upsert_scanned(r2, &[sf("b.jpg", 1)]).unwrap();
        assert!(s.pending_thumbs(0, 10, None).unwrap().is_empty(), "meta pending");
        let a = id_of(s, r1, "a.jpg");
        let b = id_of(s, r2, "b.jpg");
        s.save_extracted(&[(a, Ok(Extracted::default())), (b, Ok(Extracted::default()))])
            .unwrap();
        assert_eq!(s.pending_thumbs(0, 10, None).unwrap().len(), 2);
        s.set_root_status(r2, RootStatus::Offline, None).unwrap();
        let p = s.pending_thumbs(0, 10, None).unwrap();
        assert_eq!((p.len(), p[0].id), (1, a));
        assert!(s.pending_thumbs(0, 10, Some(&[])).unwrap().is_empty());
        assert_eq!(s.pending_thumbs(0, 10, Some(&[r1])).unwrap().len(), 1);
        assert!(s.pending_thumbs(0, 10, Some(&[r2])).unwrap().is_empty());
    }

    pub(crate) fn pending_thumbs_pages_by_id(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1), sf("c.jpg", 1)])
            .unwrap();
        let ids: Vec<FileId> = s.pending_meta(10, None).unwrap().iter().map(|p| p.id).collect();
        let res: Vec<_> = ids.iter().map(|i| (*i, Ok(Extracted::default()))).collect();
        s.save_extracted(&res).unwrap();
        let first = s.pending_thumbs(0, 2, None).unwrap();
        assert_eq!(first.iter().map(|p| p.id).collect::<Vec<_>>(), ids[..2]);
        let rest = s.pending_thumbs(first[1].id, 2, None).unwrap();
        assert_eq!(rest.iter().map(|p| p.id).collect::<Vec<_>>(), ids[2..]);
        assert!(s.pending_thumbs(ids[2], 2, None).unwrap().is_empty());
    }

    pub(crate) fn batch_of_500_is_one_transaction_and_fast(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        let files: Vec<_> = (0..500).map(|i| sf(&format!("d/{i}.jpg"), i)).collect();
        s.upsert_scanned(r, &files).unwrap();
        let res: Vec<_> = s
            .pending_meta(1000, None)
            .unwrap()
            .into_iter()
            .map(|p| {
                let mut e = Extracted::default();
                e.meta.make = Some("X".into());
                e.keywords = vec!["a".into(), "b".into()];
                e.tags = vec![tag("A", "1"), tag("B", "2")];
                (p.id, Ok(e))
            })
            .collect();
        assert_eq!(res.len(), 500);
        let t = std::time::Instant::now();
        s.save_extracted(&res).unwrap();
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
        assert!(s.pending_meta(1000, None).unwrap().is_empty());
    }
    pub(crate) fn subfolders_list_the_next_level_with_counts(h: &dyn Harness) {
        use crate::store::SubFolder;
        let s = h.store();
        let (r, _d) = root(h);
        let (other, _e) = root(h);
        let files = [
            "a.jpg",
            "2024/top.jpg",
            "2024/Italien/x.jpg",
            "2024/Italien/y.jpg",
            "2024/Spanien/z.jpg",
            "2023/b.jpg",
            "Ärger/c.jpg",
            "abc/d.jpg",
        ];
        s.upsert_scanned(r, &files.map(|f| sf(f, 1))).unwrap();
        s.upsert_scanned(other, &[sf("2024/elsewhere/q.jpg", 1)]).unwrap();
        let got = |parent: &str| -> Vec<(String, u64)> {
            s.subfolders(r, parent)
                .unwrap()
                .into_iter()
                .map(|SubFolder { name, files, .. }| (name, files))
                .collect()
        };
        let v =
            |list: &[(&str, u64)]| -> Vec<(String, u64)> { list.iter().map(|(n, c)| (n.to_string(), *c)).collect() };
        // sorted by name without regard to case; counts include the folders further down
        assert_eq!(got(""), v(&[("2023", 1), ("2024", 4), ("abc", 1), ("Ärger", 1)]));
        assert_eq!(got("2024"), v(&[("Italien", 2), ("Spanien", 1)]));
        // only "2024" has folders further down (the tree shows an arrow there)
        let deeper: Vec<(String, bool)> = s
            .subfolders(r, "")
            .unwrap()
            .into_iter()
            .map(|f| (f.name, f.has_subfolders))
            .collect();
        let expect = [("2023", false), ("2024", true), ("abc", false), ("Ärger", false)];
        assert_eq!(deeper, expect.map(|(n, b)| (n.to_string(), b)));
        assert_eq!(got("/2024/"), got("2024"));
        assert!(got("2024/Italien").is_empty());
        // a prefix of a name is not a folder; another root's folders do not show
        assert!(got("20").is_empty());
        assert!(got("2024/Ital").is_empty());
        assert_eq!(s.subfolders(other, "2024").unwrap().len(), 1);
    }

    pub(crate) fn stats_count_the_index(h: &dyn Harness) {
        use crate::store::IndexStats;
        let s = h.store();
        let empty = s.stats().unwrap();
        // db_bytes: SQLite file size (+ -wal; page_count * page_size for the in-memory test store), PostgreSQL
        // relation sizes: readable in both test setups.
        assert!(empty.db_bytes.is_some_and(|b| b > 0));
        assert_eq!(
            IndexStats {
                db_bytes: None,
                ..empty
            },
            IndexStats {
                thumb_bytes: Some(0),
                ..IndexStats::default()
            }
        );

        let (r, _d) = root(h);
        let mut vid = sf("v.mp4", 1);
        vid.kind = FileKind::Video;
        vid.ext = "mp4".into();
        s.upsert_scanned(r, &[sf("gps.jpg", 1), sf("bad.jpg", 1), sf("new.jpg", 1), vid])
            .unwrap();
        let (gps, bad, v) = (id_of(s, r, "gps.jpg"), id_of(s, r, "bad.jpg"), id_of(s, r, "v.mp4"));
        let mut e = Extracted::default();
        e.meta.lat = Some(41.9);
        e.meta.lon = Some(12.5);
        s.save_extracted(&[(gps, Ok(e)), (bad, Err("kaputt".into())), (v, Ok(Extracted::default()))])
            .unwrap();
        // one thumbnail saved (gps.jpg); bad.jpg and v.mp4 still await theirs; new.jpg awaits its metadata first
        let p = s.pending_thumbs(0, 10, None).unwrap();
        let first = p.iter().find(|p| p.id == gps).unwrap();
        assert_eq!(s.save_thumbs(&[thumb_result(first, Some(preview_thumb()))]).unwrap(), 1);

        let st = s.stats().unwrap();
        assert!(st.db_bytes.is_some_and(|b| b > 0));
        assert_eq!(
            IndexStats {
                db_bytes: None,
                ..st.clone()
            },
            IndexStats {
                db_bytes: None,
                files: 4,
                photos: 3,
                videos: 1,
                with_errors: 1,
                meta_pending: 1,
                with_gps: 1,
                thumbs: 1,
                thumbs_pending: 2,
                thumb_bytes: Some(jpeg_5x3().len() as u64),
            }
        );
        // same sets as the queries they mirror
        assert_eq!(st.meta_pending as usize, s.pending_meta(100, None).unwrap().len());
        assert_eq!(
            st.thumbs_pending as usize,
            s.pending_thumbs(0, 100, None).unwrap().len()
        );
    }

    pub(crate) fn delete_files_cascades_tags_keywords_thumbs(h: &dyn Harness) {
        let s = h.store();
        let (r, _d) = root(h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        e.keywords = vec!["k".into()];
        e.persons = vec!["P".into()];
        e.tags = vec![tag("A", "1")];
        e.thumb = Some(jpeg_5x3());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        s.delete_files(r, &["a.jpg".to_string()]).unwrap();
        for q in [
            "SELECT COUNT(*) FROM tag WHERE file_id = ?1",
            "SELECT COUNT(*) FROM file_keyword WHERE file_id = ?1",
            "SELECT COUNT(*) FROM file_person WHERE file_id = ?1",
            "SELECT COUNT(*) FROM thumbnail WHERE file_id = ?1",
        ] {
            assert_eq!(count(h, q, id), 0, "{q}");
        }
        assert_eq!(s.roots().unwrap()[0].file_count, 1);
    }
}

pub(crate) mod query_cases {

    use super::*;
    use crate::query::*;
    use std::collections::HashMap;

    pub(crate) struct Fx<'a> {
        pub h: &'a dyn Harness,
        pub s: &'a dyn Store,
        pub space: i64,
    }

    fn sfk(rel: &str, kind: FileKind) -> ScannedFile {
        ScannedFile {
            rel_path: rel.into(),
            name: rel.rsplit('/').next().unwrap().into(),
            ext: if kind == FileKind::Video { "mp4" } else { "jpg" }.into(),
            kind,
            size: 1000,
            mtime: 1,
        }
    }

    fn ex(f: impl FnOnce(&mut Extracted)) -> Result<Extracted, String> {
        let mut e = Extracted::default();
        f(&mut e);
        Ok(e)
    }

    fn tg(ns: TagNs, key: &str, text: &str, num: Option<f64>) -> RawTag {
        RawTag {
            ns,
            key: key.into(),
            val_text: text.into(),
            val_num: num,
        }
    }

    /// Space "S" with roots R1 (rome, milan, Müller, nodate, bad) and R2 (a); space "T" with root R3 (far, clip).
    fn fixture_store(h: &dyn Harness) -> Fx<'_> {
        let s = h.store();
        let space = s.create_space("S").unwrap();
        let other = s.create_space("T").unwrap();
        let add = |sp: i64, files: Vec<ScannedFile>| -> i64 {
            let d = h.new_dir();
            let FolderAdded::NewRoot(r) = s.add_folder(sp, &d).unwrap() else {
                panic!()
            };
            s.upsert_scanned(r, &files).unwrap();
            r
        };
        let img = FileKind::Image;
        add(
            space,
            vec![
                sfk("rome.jpg", img),
                sfk("sub/milan.jpg", img),
                sfk("sub/Müller.jpg", img),
                sfk("nodate.jpg", img),
                sfk("bad.jpg", img),
            ],
        );
        add(space, vec![sfk("a.jpg", img)]);
        add(other, vec![sfk("far.jpg", img), sfk("clip.mp4", FileKind::Video)]);
        let ids: HashMap<String, i64> = s
            .pending_meta(100, None)
            .unwrap()
            .into_iter()
            .map(|p| (p.rel_path, p.id))
            .collect();
        let id = |n: &str| ids[n];
        s.save_extracted(&[
            (
                id("rome.jpg"),
                ex(|e| {
                    e.meta.make = Some("Canon".into());
                    e.meta.model = Some("5D".into());
                    e.meta.iso = Some(100);
                    e.meta.f_number = Some(2.8);
                    e.meta.taken_at = Some("2024-05-01T10:00:00".into());
                    e.meta.lat = Some(41.9028);
                    e.meta.lon = Some(12.4964);
                    e.meta.city = Some("Rom".into());
                    e.meta.rating = Some(5);
                    e.meta.description = Some("Kolosseum bei Nacht".into());
                    e.keywords = vec!["sunset".into(), "beach".into()];
                    e.persons = vec!["Anna".into()];
                    e.tags = vec![
                        tg(TagNs::Exif, "LensSerialNumber", "12345", None),
                        tg(TagNs::Xmp, "lr:hierarchicalSubject", "Reisen|Italien", None),
                        tg(TagNs::Exif, "FocalLength", "50", Some(50.0)),
                    ];
                }),
            ),
            (
                id("sub/milan.jpg"),
                ex(|e| {
                    e.meta.make = Some("Canon".into());
                    e.meta.iso = Some(400);
                    e.meta.f_number = Some(4.0);
                    e.meta.taken_at = Some("2024-05-02T23:30:00".into());
                    e.meta.lat = Some(45.4642);
                    e.meta.lon = Some(9.19);
                    e.meta.city = Some("Mailand".into());
                    e.meta.rating = Some(3);
                    e.keywords = vec!["beach".into()];
                    e.persons = vec!["Anna".into(), "Ben".into()];
                    e.tags = vec![tg(TagNs::Exif, "FocalLength", "24", Some(24.0))];
                }),
            ),
            (
                id("sub/Müller.jpg"),
                ex(|e| {
                    e.meta.copyright = Some("© Nando Pérez".into());
                    e.meta.make = Some("Sony".into());
                    e.meta.iso = Some(800);
                    e.meta.taken_at = Some("2024-06-10T08:00:00".into());
                    e.keywords = vec!["city".into()];
                }),
            ),
            (
                id("nodate.jpg"),
                ex(|e| {
                    e.meta.make = Some("Canon".into());
                    e.meta.city = Some("Überlingen".into());
                    e.persons = vec!["Ärzte".into()];
                    e.keywords = vec!["Öland".into()];
                }),
            ),
            (id("bad.jpg"), Err("broken".into())),
            (
                id("a.jpg"),
                ex(|e| {
                    e.meta.make = Some("Sony".into());
                    e.meta.iso = Some(1600);
                    e.meta.f_number = Some(1.8);
                    e.meta.taken_at = Some("2023-01-01T00:00:00".into());
                }),
            ),
            (
                id("far.jpg"),
                ex(|e| {
                    e.meta.make = Some("Nikon".into());
                    e.meta.taken_at = Some("2022-01-01T00:00:00".into());
                    e.meta.lat = Some(0.0);
                    e.meta.lon = Some(179.99);
                }),
            ),
            (
                id("clip.mp4"),
                ex(|e| {
                    e.meta.duration_s = Some(12.5);
                    e.tags = vec![tg(TagNs::Ffprobe, "format.duration", "12.5", Some(12.5))];
                }),
            ),
        ])
        .unwrap();
        Fx { h, s, space }
    }

    fn page() -> Page {
        Page { offset: 0, limit: 100 }
    }

    fn names(fx: &Fx, q: &Query) -> Vec<String> {
        let mut v: Vec<String> =
            fx.s.search(q, page())
                .unwrap()
                .hits
                .into_iter()
                .map(|h| h.name)
                .collect();
        v.sort();
        v
    }

    fn q() -> Query {
        Query::default()
    }

    pub(crate) fn empty_query_returns_all_sorted_by_taken_desc_nulls_last(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = fx.s.search(&q(), page()).unwrap();
        assert_eq!(r.total, 8);
        let t: Vec<Option<&str>> = r.hits.iter().map(|h| h.taken_at.as_deref()).collect();
        assert_eq!(
            &t[..5],
            &[
                Some("2024-06-10T08:00:00"),
                Some("2024-05-02T23:30:00"),
                Some("2024-05-01T10:00:00"),
                Some("2023-01-01T00:00:00"),
                Some("2022-01-01T00:00:00")
            ]
        );
        assert!(t[5..].iter().all(|x| x.is_none()));
        let ids: Vec<i64> = r.hits[5..].iter().map(|h| h.id).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
    }

    pub(crate) fn ascending_sort_keeps_nulls_last(h: &dyn Harness) {
        let fx = fixture_store(h);
        let asc = Query {
            sort_desc: false,
            ..q()
        };
        let r = fx.s.search(&asc, page()).unwrap();
        assert_eq!(r.hits[0].taken_at.as_deref(), Some("2022-01-01T00:00:00"));
        assert!(r.hits[4].taken_at.is_some() && r.hits[5..].iter().all(|h| h.taken_at.is_none()));
        let by_name = Query {
            sort: SortField::Name,
            sort_desc: false,
            ..q()
        };
        let r = fx.s.search(&by_name, page()).unwrap();
        assert_eq!(r.hits[0].name, "a.jpg");
    }

    pub(crate) fn text_matches_keyword_and_name_prefix_and_diacritics(h: &dyn Harness) {
        let fx = fixture_store(h);
        let t = |s: &str| Query {
            text: Some(s.into()),
            ..q()
        };
        assert_eq!(names(&fx, &t("rom")), vec!["rome.jpg"]);
        assert_eq!(names(&fx, &t("mull")), vec!["Müller.jpg"]);
        assert_eq!(names(&fx, &t("kolos")), vec!["rome.jpg"]);
        assert_eq!(names(&fx, &t("sunset")), vec!["rome.jpg"]);
        // the other IPTC text fields count too (copyright here), without regard to case
        assert_eq!(names(&fx, &t("NANDO")), vec!["Müller.jpg"]);
        assert_eq!(names(&fx, &t("   ")).len(), 8);
    }

    pub(crate) fn date_range_is_inclusive_local_days(h: &dyn Harness) {
        let fx = fixture_store(h);
        let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
        let r = Query {
            taken_from: Some(d(2024, 5, 1)),
            taken_to: Some(d(2024, 5, 2)),
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["milan.jpg", "rome.jpg"]);
        let r = Query {
            taken_to: Some(d(2023, 1, 1)),
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["a.jpg", "far.jpg"]);
    }

    pub(crate) fn make_filter_ignores_case(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            make: Some("canon".into()),
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["milan.jpg", "nodate.jpg", "rome.jpg"]);
    }

    pub(crate) fn numeric_ranges(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            iso: NumRange {
                min: Some(100.0),
                max: Some(800.0),
            },
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["Müller.jpg", "milan.jpg", "rome.jpg"]);
        let r = Query {
            f_number: NumRange {
                min: Some(2.8),
                max: None,
            },
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["milan.jpg", "rome.jpg"]);
        let r = Query {
            duration_s: NumRange {
                min: Some(10.0),
                max: None,
            },
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["clip.mp4"]);
    }

    pub(crate) fn radius_search_rome_5km(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            gps: GpsFilter::Radius {
                lat: 41.9,
                lon: 12.5,
                km: 5.0,
            },
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["rome.jpg"]);
    }

    pub(crate) fn radius_across_antimeridian(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            gps: GpsFilter::Radius {
                lat: 0.0,
                lon: -179.99,
                km: 5.0,
            },
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["far.jpg"]);
    }

    pub(crate) fn gps_has_and_missing(h: &dyn Harness) {
        let fx = fixture_store(h);
        let h = Query {
            gps: GpsFilter::Has,
            ..q()
        };
        assert_eq!(names(&fx, &h), vec!["far.jpg", "milan.jpg", "rome.jpg"]);
        let m = Query {
            gps: GpsFilter::Missing,
            ..q()
        };
        assert_eq!(names(&fx, &m).len(), 5);
        let b = Query {
            gps: GpsFilter::BBox {
                min_lat: 40.0,
                min_lon: 8.0,
                max_lat: 46.0,
                max_lon: 13.0,
            },
            ..q()
        };
        assert_eq!(names(&fx, &b), vec!["milan.jpg", "rome.jpg"]);
    }

    pub(crate) fn keywords_all_vs_any(h: &dyn Harness) {
        let fx = fixture_store(h);
        let mut k = Query {
            keywords: vec!["Beach".into(), "sunset".into()],
            ..q()
        };
        assert_eq!(names(&fx, &k), vec!["rome.jpg"]);
        k.keywords_match = Match::Any;
        assert_eq!(names(&fx, &k), vec!["milan.jpg", "rome.jpg"]);
    }

    pub(crate) fn persons_and_city_and_rating(h: &dyn Harness) {
        let fx = fixture_store(h);
        let p = Query {
            persons: vec!["Anna".into(), "ben".into()],
            ..q()
        };
        assert_eq!(names(&fx, &p), vec!["milan.jpg"]);
        let c = Query {
            city: Some("rom".into()),
            ..q()
        };
        assert_eq!(names(&fx, &c), vec!["rome.jpg"]);
        // text fields match a part of the value, without regard to case
        let part = Query {
            city: Some("AILAN".into()),
            ..q()
        };
        assert_eq!(names(&fx, &part), vec!["milan.jpg"]);
        let person = Query {
            persons: vec!["BE".into()],
            ..q()
        };
        assert_eq!(names(&fx, &person), vec!["milan.jpg"]);
        let r = Query {
            min_rating: Some(4),
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["rome.jpg"]);
    }

    pub(crate) fn tag_conditions_eq_contains_gt_exists(h: &dyn Harness) {
        let fx = fixture_store(h);
        let tag = |ns, key: &str, op, v: &str| Query {
            tags: vec![TagCond {
                ns,
                key: key.into(),
                op,
                value: v.into(),
            }],
            ..q()
        };
        assert_eq!(
            names(&fx, &tag(TagNs::Exif, "LensSerialNumber", TagOp::Eq, "12345")),
            vec!["rome.jpg"]
        );
        assert!(names(&fx, &tag(TagNs::Exif, "LensSerialNumber", TagOp::Eq, "1234")).is_empty());
        assert_eq!(
            names(
                &fx,
                &tag(TagNs::Xmp, "lr:hierarchicalSubject", TagOp::Contains, "italien")
            ),
            vec!["rome.jpg"]
        );
        assert_eq!(
            names(&fx, &tag(TagNs::Exif, "FocalLength", TagOp::Gt, "35")),
            vec!["rome.jpg"]
        );
        assert_eq!(
            names(&fx, &tag(TagNs::Exif, "FocalLength", TagOp::Lt, "35")),
            vec!["milan.jpg"]
        );
        assert_eq!(
            names(&fx, &tag(TagNs::Exif, "FocalLength", TagOp::Ne, "50")),
            vec!["milan.jpg"]
        );
        assert_eq!(
            names(&fx, &tag(TagNs::Ffprobe, "format.duration", TagOp::Exists, "")),
            vec!["clip.mp4"]
        );
        assert!(names(&fx, &tag(TagNs::Exif, "FocalLength", TagOp::Gt, "abc")).is_empty());
    }

    fn root_path(fx: &Fx, root: i64) -> String {
        fx.s.roots().unwrap().into_iter().find(|r| r.id == root).unwrap().path
    }

    pub(crate) fn space_with_sub_path_limits_results(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            space: Some(fx.space),
            ..q()
        };
        assert_eq!(names(&fx, &r).len(), 6);
        // Narrow the space to R1/sub; R2 stays.
        let root =
            fx.s.roots()
                .unwrap()
                .into_iter()
                .find(|r| r.file_count == 5)
                .unwrap()
                .id;
        let sub = std::path::Path::new(&root_path(&fx, root)).join("sub");
        fx.s.remove_folder(fx.space, root, "").unwrap();
        fx.s.add_folder(fx.space, &sub).unwrap();
        assert_eq!(names(&fx, &r), vec!["Müller.jpg", "a.jpg", "milan.jpg"]);
    }

    fn scope_root(h: &dyn Harness, space: i64, files: &[&str]) -> i64 {
        let s = h.store();
        let d = h.new_dir();
        let FolderAdded::NewRoot(r) = s.add_folder(space, &d).unwrap() else {
            panic!()
        };
        let files: Vec<ScannedFile> = files.iter().map(|f| sfk(f, FileKind::Image)).collect();
        s.upsert_scanned(r, &files).unwrap();
        r
    }

    fn rels(fx: &Fx, q: &Query) -> Vec<String> {
        let mut v: Vec<String> =
            fx.s.search(q, page())
                .unwrap()
                .hits
                .into_iter()
                .map(|h| h.rel_path)
                .collect();
        v.sort();
        v
    }

    pub(crate) fn folder_scope_matches_root_and_subfolders(h: &dyn Harness) {
        let s = h.store();
        let sp = s.create_space("S").unwrap();
        let a = scope_root(
            h,
            sp,
            &["2024/Rom/a.jpg", "2024/Rom/x/b.jpg", "2024/Romeo/c.jpg", "d.jpg"],
        );
        let fx = Fx { h, s, space: sp };
        let f = |sub: &str| Query {
            folder: Some(FolderScope::new(a, sub)),
            ..q()
        };
        assert_eq!(rels(&fx, &f("2024/Rom")), vec!["2024/Rom/a.jpg", "2024/Rom/x/b.jpg"]);
        assert_eq!(rels(&fx, &f("/2024/Rom/")), vec!["2024/Rom/a.jpg", "2024/Rom/x/b.jpg"]);
        assert_eq!(rels(&fx, &f("")).len(), 4);
    }

    pub(crate) fn folder_scope_is_literal_and_per_root(h: &dyn Harness) {
        let s = h.store();
        let sp = s.create_space("S").unwrap();
        let a = scope_root(h, sp, &["a_b/1.jpg", "axb/2.jpg", "a%/3.jpg"]);
        scope_root(h, sp, &["a_b/4.jpg"]);
        let fx = Fx { h, s, space: sp };
        let f = |sub: &str| Query {
            folder: Some(FolderScope::new(a, sub)),
            ..q()
        };
        assert_eq!(rels(&fx, &f("a_b")), vec!["a_b/1.jpg"]);
        assert_eq!(rels(&fx, &f("a%")), vec!["a%/3.jpg"]);
        assert!(rels(&fx, &f("A_B")).is_empty());
    }

    pub(crate) fn folder_and_space_intersect(h: &dyn Harness) {
        let s = h.store();
        let sp = s.create_space("S").unwrap();
        let a = scope_root(
            h,
            sp,
            &["2024/Rom/a.jpg", "2024/Rom/x/b.jpg", "2024/Romeo/c.jpg", "d.jpg"],
        );
        let root = s.roots().unwrap().into_iter().find(|r| r.id == a).unwrap();
        s.remove_folder(sp, a, "").unwrap();
        s.add_folder(sp, &std::path::Path::new(&root.path).join("2024"))
            .unwrap();
        let fx = Fx { h, s, space: sp };
        let r = Query {
            space: Some(sp),
            folder: Some(FolderScope::new(a, "2024/Rom")),
            ..q()
        };
        assert_eq!(rels(&fx, &r), vec!["2024/Rom/a.jpg", "2024/Rom/x/b.jpg"]);
        let wide = Query {
            space: Some(sp),
            folder: Some(FolderScope::new(a, "")),
            ..q()
        };
        assert_eq!(rels(&fx, &wide).len(), 3);
    }

    pub(crate) fn only_errors(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            only_errors: true,
            ..q()
        };
        assert_eq!(names(&fx, &r), vec!["bad.jpg"]);
    }

    pub(crate) fn paging_total_and_offset(h: &dyn Harness) {
        let fx = fixture_store(h);
        let p = fx.s.search(&q(), Page { offset: 6, limit: 5 }).unwrap();
        assert_eq!(p.total, 8);
        assert_eq!(p.hits.len(), 2);
        let first = fx.s.search(&q(), Page { offset: 0, limit: 3 }).unwrap();
        assert_eq!(first.hits.len(), 3);
        assert_eq!(first.hits[0].name, "Müller.jpg");
        assert!(first.hits[0].root_id > 0 && !first.hits[0].has_thumb);
    }

    pub(crate) fn facets_count_desc_respect_query(h: &dyn Harness) {
        let fx = fixture_store(h);
        let sq = Query {
            space: Some(fx.space),
            ..q()
        };
        assert_eq!(
            fx.s.facet(&sq, Facet::Make, 10).unwrap(),
            vec![("Canon".to_string(), 3), ("Sony".to_string(), 2)]
        );
        assert_eq!(fx.s.facet(&sq, Facet::Make, 1).unwrap().len(), 1);
        assert_eq!(
            fx.s.facet(&sq, Facet::Keyword, 10).unwrap(),
            vec![
                ("beach".to_string(), 2),
                ("city".to_string(), 1),
                ("sunset".to_string(), 1),
                ("Öland".to_string(), 1)
            ]
        );
        assert_eq!(fx.s.facet(&sq, Facet::Person, 10).unwrap()[0], ("Anna".to_string(), 2));
        assert_eq!(fx.s.facet(&q(), Facet::City, 10).unwrap().len(), 3);
        assert_eq!(
            fx.s.facet(&q(), Facet::TagKey(TagNs::Exif), 10).unwrap()[0],
            ("FocalLength".to_string(), 2)
        );
    }

    pub(crate) fn saved_search_roundtrip(h: &dyn Harness) {
        let fx = fixture_store(h);
        let query = Query {
            make: Some("Canon".into()),
            gps: GpsFilter::Radius {
                lat: 1.0,
                lon: 2.0,
                km: 3.0,
            },
            keywords_match: Match::Any,
            sort: SortField::Name,
            ..q()
        };
        let id = fx.s.save_search("Canon trips", &query).unwrap();
        let all = fx.s.saved_searches().unwrap();
        assert_eq!(all, vec![(id, "Canon trips".to_string(), query)]);
        fx.s.delete_saved_search(id).unwrap();
        assert!(fx.s.saved_searches().unwrap().is_empty());
        // Partial JSON falls back to defaults.
        let parsed: Query = serde_json::from_str(r#"{"make":"x"}"#).unwrap();
        assert_eq!(parsed.make.as_deref(), Some("x"));
    }

    pub(crate) fn user_text_cannot_inject_sql(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r = Query {
            text: Some("x'); DROP TABLE file; --".into()),
            make: Some("' OR 1=1 --".into()),
            ..q()
        };
        assert_eq!(fx.s.search(&r, page()).unwrap().total, 0);
        let r = Query {
            text: Some("x'); DROP TABLE file; --".into()),
            ..q()
        };
        assert!(fx.s.search(&r, page()).is_ok());
        assert_eq!(fx.s.search(&q(), page()).unwrap().total, 8);
    }

    pub(crate) fn filters_fold_non_ascii_case(h: &dyn Harness) {
        let fx = fixture_store(h);
        let city = Query {
            city: Some("ÜBERLINGEN".into()),
            ..q()
        };
        assert_eq!(names(&fx, &city), vec!["nodate.jpg"]);
        let persons = Query {
            persons: vec!["ärzte".into()],
            ..q()
        };
        assert_eq!(names(&fx, &persons), vec!["nodate.jpg"]);
        let kw = Query {
            keywords: vec!["öland".into()],
            ..q()
        };
        assert_eq!(names(&fx, &kw), vec!["nodate.jpg"]);
        let caption = Query {
            caption_contains: Some("KOLOSSEUM".into()),
            ..q()
        };
        assert_eq!(names(&fx, &caption), vec!["rome.jpg"]);
    }

    pub(crate) fn tag_eq_and_ne_ignore_case(h: &dyn Harness) {
        let fx = fixture_store(h);
        let t = |op, v: &str| Query {
            tags: vec![TagCond {
                ns: TagNs::Xmp,
                key: "lr:hierarchicalSubject".into(),
                op,
                value: v.into(),
            }],
            ..q()
        };
        assert_eq!(names(&fx, &t(TagOp::Eq, "reisen|ITALIEN")), vec!["rome.jpg"]);
        assert!(names(&fx, &t(TagOp::Ne, "REISEN|italien")).is_empty());
    }

    pub(crate) fn single_valued_facet_ignores_its_own_filter(h: &dyn Harness) {
        let fx = fixture_store(h);
        let sq = Query {
            space: Some(fx.space),
            make: Some("Canon".into()),
            ..q()
        };
        assert_eq!(
            fx.s.facet(&sq, Facet::Make, 10).unwrap(),
            vec![("Canon".to_string(), 3), ("Sony".to_string(), 2)]
        );
        // Other filters still apply, and Keyword keeps the full query.
        let kw = fx.s.facet(&sq, Facet::Keyword, 10).unwrap();
        assert!(kw.iter().all(|(k, _)| k != "city"));
    }

    pub(crate) fn name_sort_folds_non_ascii_case(h: &dyn Harness) {
        let fx = fixture_store(h);
        let r =
            fx.s.search(
                &Query {
                    sort: SortField::Make,
                    sort_desc: false,
                    ..q()
                },
                page(),
            )
            .unwrap();
        assert_eq!(r.hits[0].make.as_deref(), Some("Canon"));
        assert!(r.hits.last().unwrap().make.is_none());
    }

    pub(crate) fn saved_searches_skips_undecodable_rows(h: &dyn Harness) {
        let fx = fixture_store(h);
        let id = fx.s.save_search("ok", &q()).unwrap();
        fx.h.exec("INSERT INTO saved_search (name, query_json) VALUES ('bad', '{\"sort\": 42}')");
        let all = fx.s.saved_searches().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, id);
    }
}

pub(crate) mod map_cases {
    use super::*;
    use crate::query::*;
    use std::collections::HashMap;

    /// One file per `(name, lat, lon, make)`; `lat`/`lon` of `None` mean "no GPS".
    type Spec<'a> = (&'a str, Option<(f64, f64)>, &'a str);

    fn put(h: &dyn Harness, files: &[Spec]) -> HashMap<String, FileId> {
        let s = h.store();
        let (root, _) = root(h);
        let scanned: Vec<ScannedFile> = files.iter().map(|f| sf(f.0, 1)).collect();
        for chunk in scanned.chunks(500) {
            s.upsert_scanned(root, chunk).unwrap();
        }
        let ids: HashMap<String, FileId> = s
            .pending_meta(100_000, None)
            .unwrap()
            .into_iter()
            .map(|p| (p.rel_path, p.id))
            .collect();
        let results: Vec<_> = files
            .iter()
            .map(|(name, pos, make)| {
                let mut e = Extracted::default();
                e.meta.make = Some((*make).into());
                if let Some((lat, lon)) = pos {
                    e.meta.lat = Some(*lat);
                    e.meta.lon = Some(*lon);
                }
                (ids[*name], Ok(e))
            })
            .collect();
        for chunk in results.chunks(500) {
            s.save_extracted(chunk).unwrap();
        }
        ids
    }

    fn world(cell_deg: f64) -> MapRequest {
        MapRequest {
            min_lat: -90.0,
            min_lon: -180.0,
            max_lat: 90.0,
            max_lon: 180.0,
            cell_deg,
        }
    }

    pub(crate) fn bbox_across_dateline_finds_both_sides(h: &dyn Harness) {
        put(
            h,
            &[
                ("east.jpg", Some((0.0, 179.5)), "A"),
                ("west.jpg", Some((0.0, -179.5)), "A"),
                ("zero.jpg", Some((0.0, 0.0)), "A"),
            ],
        );
        let q = Query {
            gps: GpsFilter::BBox {
                min_lat: -10.0,
                min_lon: 179.0,
                max_lat: 10.0,
                max_lon: -179.0,
            },
            ..Query::default()
        };
        let mut names: Vec<String> = h
            .store()
            .search(&q, Page { offset: 0, limit: 100 })
            .unwrap()
            .hits
            .into_iter()
            .map(|x| x.name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["east.jpg", "west.jpg"]);
    }

    pub(crate) fn map_clusters_group_by_cell(h: &dyn Harness) {
        let ids = put(
            h,
            &[
                ("a.jpg", Some((10.1, 20.1)), "A"),
                ("b.jpg", Some((10.2, 20.3)), "A"),
                ("c.jpg", Some((10.6, 20.5)), "A"),
                ("d.jpg", Some((-5.5, -7.5)), "A"),
            ],
        );
        let c = h.store().map_clusters(&Query::default(), &world(1.0)).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].count, 3);
        assert_eq!(c[0].file_id, None);
        assert!((c[0].lat - (10.1 + 10.2 + 10.6) / 3.0).abs() < 1e-9);
        assert!((c[0].lon - (20.1 + 20.3 + 20.5) / 3.0).abs() < 1e-9);
        assert_eq!(c[1].count, 1);
        assert_eq!(c[1].file_id, Some(ids["d.jpg"]));
        assert!((c[1].lat + 5.5).abs() < 1e-9 && (c[1].lon + 7.5).abs() < 1e-9);
    }

    pub(crate) fn map_clusters_respect_query_and_area(h: &dyn Harness) {
        put(
            h,
            &[
                ("in.jpg", Some((10.0, 10.0)), "Canon"),
                ("sony.jpg", Some((10.0, 10.0)), "Sony"),
                ("outside.jpg", Some((50.0, 50.0)), "Canon"),
                ("nogps.jpg", None, "Canon"),
            ],
        );
        let area = MapRequest {
            min_lat: 0.0,
            min_lon: 0.0,
            max_lat: 20.0,
            max_lon: 20.0,
            cell_deg: 5.0,
        };
        let all = h.store().map_clusters(&Query::default(), &area).unwrap();
        assert_eq!(all.iter().map(|c| c.count).sum::<u64>(), 2);
        let q = Query {
            make: Some("canon".into()),
            ..Query::default()
        };
        let c = h.store().map_clusters(&q, &area).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].count, 1);
        assert!(c[0].file_id.is_some());
        // Without an area restriction the outside file shows up, the file without GPS never does.
        let c = h.store().map_clusters(&q, &world(5.0)).unwrap();
        assert_eq!(c.iter().map(|c| c.count).sum::<u64>(), 2);
    }

    pub(crate) fn map_clusters_across_dateline(h: &dyn Harness) {
        put(
            h,
            &[
                ("east.jpg", Some((0.5, 179.5)), "A"),
                ("west.jpg", Some((0.5, -179.5)), "A"),
                ("zero.jpg", Some((0.5, 0.5)), "A"),
            ],
        );
        let area = MapRequest {
            min_lat: -10.0,
            min_lon: 170.0,
            max_lat: 10.0,
            max_lon: -170.0,
            cell_deg: 1.0,
        };
        let c = h.store().map_clusters(&Query::default(), &area).unwrap();
        assert_eq!(c.len(), 2);
        assert!(c.iter().all(|c| c.count == 1 && c.file_id.is_some()));
        assert_eq!(c.iter().filter(|c| c.lon > 0.0).count(), 1);
    }

    pub(crate) fn map_clusters_limit(h: &dyn Harness) {
        let n = 5000;
        let names: Vec<String> = (0..n).map(|i| format!("f{i}.jpg")).collect();
        let specs: Vec<Spec> = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                // 100 x 50 distinct 1-degree cells.
                let (x, y) = ((i % 100) as f64, (i / 100) as f64);
                (name.as_str(), Some((y - 24.5, x - 49.5)), "A")
            })
            .collect();
        put(h, &specs);
        let c = h.store().map_clusters(&Query::default(), &world(1.0)).unwrap();
        assert_eq!(c.len(), MAP_CLUSTER_LIMIT);
    }

    pub(crate) fn map_clusters_floor_negatives_and_date_line_edges(h: &dyn Harness) {
        put(
            h,
            &[
                ("a.jpg", Some((-0.1, 0.5)), "A"),
                ("b.jpg", Some((-0.9, 0.6)), "A"),
                ("c.jpg", Some((-1.1, 0.5)), "A"),
                ("d.jpg", Some((0.5, 0.5)), "A"),
                ("e.jpg", Some((30.5, 180.0)), "A"),
                ("f.jpg", Some((60.5, -180.0)), "A"),
            ],
        );
        let area = MapRequest {
            min_lat: -2.0,
            min_lon: 0.0,
            max_lat: 2.0,
            max_lon: 1.0,
            cell_deg: 1.0,
        };
        let c = h.store().map_clusters(&Query::default(), &area).unwrap();
        let counts: Vec<u64> = c.iter().map(|c| c.count).collect();
        assert_eq!(counts, vec![2, 1, 1]);
        assert!((c[0].lat + 0.5).abs() < 1e-9);
        let c = h.store().map_clusters(&Query::default(), &world(1.0)).unwrap();
        assert_eq!(c.len(), 5);
        assert!(c.iter().any(|c| c.lon == 180.0) && c.iter().any(|c| c.lon == -180.0));
    }

    pub(crate) fn map_clusters_reject_bad_cell(h: &dyn Harness) {
        for cell in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(
                h.store().map_clusters(&Query::default(), &world(cell)).is_err(),
                "{cell}"
            );
        }
        let nan_area = MapRequest {
            min_lat: f64::NAN,
            ..world(1.0)
        };
        assert!(h.store().map_clusters(&Query::default(), &nan_area).is_err());
    }
}
