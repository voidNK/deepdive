//! Copies the whole index from one store to another (SQLite <-> PostgreSQL), keeping every id. The source is only
//! read; a failed or cancelled copy leaves the target empty.

use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::bail;

use super::{META_COLS, Store};

/// Value type of a column; the same in every backend (`Int` = INTEGER/BIGINT, `Real` = REAL/DOUBLE PRECISION).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColType {
    Int,
    Real,
    Text,
    Blob,
}

/// A table to copy: its columns in order and a deterministic `ORDER BY` (primary key).
pub struct TableSpec {
    pub name: &'static str,
    pub cols: &'static [(&'static str, ColType)],
    pub order_by: &'static str,
}

use ColType::{Blob, Int, Real, Text};

/// Columns of `file`: 13 bookkeeping columns, then the 54 `META_COLS`, then `location` and the two mark columns.
pub(crate) const FILE_COLS: &[(&str, ColType)] = &[
    ("id", Int),
    ("root_id", Int),
    ("rel_path", Text),
    ("name", Text),
    ("ext", Text),
    ("kind", Text),
    ("size", Int),
    ("mtime", Int),
    ("meta_state", Int),
    ("meta_version", Int),
    ("thumb_state", Int),
    ("error", Text),
    ("indexed_at", Int),
    ("taken_at", Text),
    ("taken_utc", Int),
    ("make", Text),
    ("model", Text),
    ("lens", Text),
    ("iso", Int),
    ("f_number", Real),
    ("exposure_s", Real),
    ("focal_mm", Real),
    ("focal35_mm", Real),
    ("flash", Int),
    ("orientation", Int),
    ("width", Int),
    ("height", Int),
    ("duration_s", Real),
    ("video_codec", Text),
    ("fps", Real),
    ("lat", Real),
    ("lon", Real),
    ("alt", Real),
    ("direction", Real),
    ("title", Text),
    ("headline", Text),
    ("description", Text),
    ("creator", Text),
    ("creator_title", Text),
    ("copyright", Text),
    ("credit", Text),
    ("source", Text),
    ("category", Text),
    ("instructions", Text),
    ("job_id", Text),
    ("urgency", Int),
    ("iptc_created", Text),
    ("rating", Int),
    ("sublocation", Text),
    ("city", Text),
    ("region", Text),
    ("country", Text),
    ("country_code", Text),
    ("event", Text),
    ("description_writer", Text),
    ("usage_terms", Text),
    ("copyright_owner", Text),
    ("creator_contact", Text),
    ("genre", Text),
    ("scene_codes", Text),
    ("subject_codes", Text),
    ("organisations", Text),
    ("location_shown", Text),
    ("location_created", Text),
    ("digital_source_type", Text),
    ("model_release", Text),
    ("property_release", Text),
    ("location", Text),
    ("mark_stars", Int),
    ("mark_color", Text),
];

/// Index of `META_COLS[0]` in [`FILE_COLS`].
const FILE_META_START: usize = 13;

/// Types of the `META_COLS` columns of `file`, in order.
pub(crate) fn meta_types() -> Vec<ColType> {
    FILE_COLS[FILE_META_START..FILE_META_START + META_COLS.len()]
        .iter()
        .map(|c| c.1)
        .collect()
}

/// Dependency order: space, root, root_path, space_folder, file, file_person, file_category, tag, keyword,
/// file_keyword, thumbnail, saved_search. Not copied: `index_lock`, `schema_version` and `file_fts` (rebuilt).
pub const TABLES: &[TableSpec] = &[
    TableSpec {
        name: "space",
        cols: &[
            ("id", Int),
            ("name", Text),
            ("color", Text),
            ("sort", Int),
            ("created_at", Int),
        ],
        order_by: "id",
    },
    TableSpec {
        name: "root",
        cols: &[
            ("id", Int),
            ("uuid", Text),
            ("path", Text),
            ("label", Text),
            ("status", Text),
            ("last_scan_at", Int),
            ("file_count", Int),
        ],
        order_by: "id",
    },
    TableSpec {
        name: "root_path",
        cols: &[("root_id", Int), ("machine_id", Text), ("path", Text)],
        order_by: "root_id, machine_id",
    },
    TableSpec {
        name: "space_folder",
        cols: &[("space_id", Int), ("root_id", Int), ("sub_path", Text)],
        order_by: "space_id, root_id, sub_path",
    },
    TableSpec {
        name: "file",
        cols: FILE_COLS,
        order_by: "id",
    },
    TableSpec {
        name: "file_person",
        cols: &[("id", Int), ("file_id", Int), ("name", Text)],
        order_by: "id",
    },
    TableSpec {
        name: "file_category",
        cols: &[("id", Int), ("file_id", Int), ("category", Text)],
        order_by: "id",
    },
    TableSpec {
        name: "tag",
        cols: &[
            ("id", Int),
            ("file_id", Int),
            ("ns", Text),
            ("key", Text),
            ("val_text", Text),
            ("val_num", Real),
        ],
        order_by: "id",
    },
    TableSpec {
        name: "keyword",
        cols: &[("id", Int), ("text", Text)],
        order_by: "id",
    },
    TableSpec {
        name: "file_keyword",
        cols: &[("file_id", Int), ("keyword_id", Int)],
        order_by: "file_id, keyword_id",
    },
    TableSpec {
        name: "thumbnail",
        cols: &[
            ("file_id", Int),
            ("jpeg", Blob),
            ("width", Int),
            ("height", Int),
            ("source", Text),
        ],
        order_by: "file_id",
    },
    TableSpec {
        name: "saved_search",
        cols: &[("id", Int), ("name", Text), ("query_json", Text), ("created_at", Int)],
        order_by: "id",
    },
];

/// Tables whose `id` column is an auto-increment / identity key.
pub(crate) const ID_TABLES: &[&str] = &[
    "space",
    "root",
    "file",
    "file_person",
    "file_category",
    "tag",
    "keyword",
    "saved_search",
];

/// Quoted, comma-separated column names of `t` (names come from constants only).
pub(crate) fn column_list(t: &TableSpec) -> String {
    t.cols
        .iter()
        .map(|c| format!("\"{}\"", c.0))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `SELECT col, ... FROM table ORDER BY ...` for [`Store::export_table`].
pub(crate) fn select_sql(t: &TableSpec) -> String {
    format!("SELECT {} FROM \"{}\" ORDER BY {}", column_list(t), t.name, t.order_by)
}

/// One value of a row, independent of the backend.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

pub type Row = Vec<Cell>;

pub struct CopyOptions {
    /// Replace the content of a non-empty target.
    pub overwrite: bool,
    /// Rows per batch (default 1000).
    pub batch: usize,
}

impl Default for CopyOptions {
    fn default() -> Self {
        CopyOptions {
            overwrite: false,
            batch: 1000,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CopyProgress {
    pub table: &'static str,
    pub copied: u64,
    pub total: u64,
}

#[derive(Debug)]
pub enum CopyError {
    /// The target already holds data and `overwrite` is off.
    TargetNotEmpty,
    /// Some root of the target is being indexed (checked before an overwrite).
    TargetLocked,
    /// Some root of the source is being indexed.
    SourceLocked,
    /// Source and target are the same database (same `Store::instance_id`).
    SameStore,
    Cancelled,
    CountMismatch {
        table: &'static str,
        src: u64,
        dst: u64,
    },
    Other(anyhow::Error),
}

impl std::fmt::Display for CopyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CopyError::TargetNotEmpty => write!(f, "the target index is not empty"),
            CopyError::SourceLocked => write!(f, "the source index is being updated right now"),
            CopyError::SameStore => write!(f, "source and target are the same index"),
            CopyError::TargetLocked => write!(f, "the target index is being updated right now"),
            CopyError::Cancelled => write!(f, "cancelled"),
            CopyError::CountMismatch { table, src, dst } => {
                write!(f, "table {table}: {src} rows in the source but {dst} in the target")
            }
            CopyError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for CopyError {}

impl From<anyhow::Error> for CopyError {
    fn from(e: anyhow::Error) -> Self {
        CopyError::Other(e)
    }
}

/// Copies every table of `src` into `dst` (ids preserved), rebuilds the full-text index and checks the row counts.
///
/// There is no global snapshot of the source: the tables are read one after the other. That is safe enough because
/// the copy refuses a source with active index locks, checks again before finishing (an indexer that started
/// meanwhile fails the copy), the target enforces foreign keys (a half-changed source cannot produce orphans) and
/// the row counts of source and target are compared at the end.
///
/// Only indexers take locks. The thumbnail phase (`index::run_thumbs`) takes none, so it may keep writing
/// thumbnails into the source during a copy. That is harmless: a thumbnail row copied before or after such a write
/// is complete either way, and whatever the target misses (or holds as a stale placeholder) it simply makes again,
/// because thumbnails are derived data.
///
/// Refuses (`CopyError::SameStore`) to copy a store onto itself (two handles on the same database have the same
/// `Store::instance_id`), which would otherwise delete the source on an overwrite.
///
/// On any error after copying began the target is cleared again (best effort). Returns the row count per table.
pub fn copy_store(
    src: &dyn Store,
    dst: &dyn Store,
    opts: &CopyOptions,
    progress: &dyn Fn(CopyProgress),
    cancel: &AtomicBool,
) -> Result<Vec<(&'static str, u64)>, CopyError> {
    // Before anything else: an overwrite of the source itself would delete it.
    if src.instance_id()? == dst.instance_id()? {
        return Err(CopyError::SameStore);
    }
    if src.has_active_locks()? {
        return Err(CopyError::SourceLocked);
    }
    if !dst.is_empty()? && !opts.overwrite {
        return Err(CopyError::TargetNotEmpty);
    }
    if opts.overwrite {
        if dst.has_active_locks()? {
            return Err(CopyError::TargetLocked);
        }
        dst.clear_all()?;
    }
    let out = run(src, dst, opts, progress, cancel);
    if out.is_err() {
        let _ = dst.clear_all();
    }
    out
}

fn run(
    src: &dyn Store,
    dst: &dyn Store,
    opts: &CopyOptions,
    progress: &dyn Fn(CopyProgress),
    cancel: &AtomicBool,
) -> Result<Vec<(&'static str, u64)>, CopyError> {
    let mut counts = Vec::with_capacity(TABLES.len());
    for t in TABLES {
        let total = src.count_rows(t)?;
        let (mut copied, mut cancelled) = (0u64, false);
        let res = src.export_table(t, opts.batch.max(1), &mut |rows| {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                bail!("cancelled");
            }
            dst.import_rows(t, &rows)?;
            copied += rows.len() as u64;
            progress(CopyProgress {
                table: t.name,
                copied,
                total,
            });
            Ok(())
        });
        match res {
            Err(_) if cancelled => return Err(CopyError::Cancelled),
            Err(e) => return Err(e.into()),
            Ok(n) => counts.push((t.name, n)),
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CopyError::Cancelled);
        }
    }
    // Last chance to notice an indexer that started on the source while it was copied.
    if src.has_active_locks()? {
        return Err(CopyError::SourceLocked);
    }
    dst.finish_import()?;
    for (t, (name, n)) in TABLES.iter().zip(&counts) {
        let d = dst.count_rows(t)?;
        if d != *n {
            return Err(CopyError::CountMismatch {
                table: name,
                src: *n,
                dst: d,
            });
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Config;
    use crate::model::{Extracted, FileId, RawTag, TagNs, Thumb, ThumbSource};
    use crate::query::{Page, Query, TagCond, TagOp};
    use crate::store::contract::{jpeg_5x3, pg_harness, sf};
    use crate::store::{FolderAdded, SqliteStore, ThumbResult, open_store};

    fn dump(s: &dyn Store) -> Vec<(&'static str, Vec<Row>)> {
        TABLES
            .iter()
            .map(|t| {
                let mut all = Vec::new();
                s.export_table(t, 7, &mut |rows| {
                    all.extend(rows);
                    Ok(())
                })
                .unwrap();
                // Text collations differ between the backends, so compare in a canonical order.
                all.sort_by_key(|r| format!("{r:?}"));
                (t.name, all)
            })
            .collect()
    }

    /// Two spaces with overlapping folders, 50 files with details, thumbnails and one saved search.
    fn fixture(s: &dyn Store, base: &Path) {
        let a = s.create_space("A").unwrap();
        let b = s.create_space("B").unwrap();
        let FolderAdded::NewRoot(_) = s.add_folder(a, &base.join("fotos").join("sub")).unwrap() else {
            panic!()
        };
        // The parent swallows the sub root; A keeps referencing it through a sub path.
        assert!(matches!(
            s.add_folder(b, &base.join("fotos")).unwrap(),
            FolderAdded::MergedChildren { .. }
        ));
        s.add_folder(b, &base.join("other")).unwrap();
        s.add_folder(a, &base.join("fotos").join("2024")).unwrap();
        let roots = s.roots().unwrap();
        assert_eq!(roots.len(), 2);
        for (i, r) in roots.iter().enumerate() {
            let files: Vec<_> = (0..25)
                .map(|n| sf(&format!("d{}/img_{n:02}.jpg", n % 3), 1000 + n))
                .collect();
            s.upsert_scanned(r.id, &files).unwrap();
            s.set_root_status(r.id, crate::model::RootStatus::Online, Some(1_700_000_000 + i as i64))
                .unwrap();
        }
        let pending = s.pending_meta(1000, None).unwrap();
        assert_eq!(pending.len(), 50);
        let results: Vec<_> = pending
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if i % 10 == 9 {
                    return (p.id, Err("kaputt".to_string()));
                }
                let mut e = Extracted::default();
                e.meta.taken_at = Some(format!("2024-05-{:02}T10:00:00", i % 28 + 1));
                e.meta.taken_utc = Some(1_700_000_000 + i as i64);
                e.meta.make = Some("Canon".into());
                e.meta.f_number = Some(1.0 / 3.0 + i as f64);
                e.meta.exposure_s = Some(0.004);
                e.meta.iso = Some(100 * (i as u32 % 5 + 1));
                e.meta.flash = Some(i % 2 == 0);
                e.meta.lat = Some(52.5 + i as f64 * 0.1);
                e.meta.lon = Some(13.4);
                e.meta.city = Some("München".into());
                if i % 2 == 0 {
                    e.meta.title = Some("Urlaub am Meer".into());
                    e.keywords = vec!["Urlaub".into(), "Strand".into()];
                    // the 13 IPTC columns of schema 4
                    for (k, col) in META_COLS[41..].iter().enumerate() {
                        let v = Some(format!("{col} Wert {k}"));
                        match *col {
                            "description_writer" => e.meta.description_writer = v,
                            "usage_terms" => e.meta.usage_terms = v,
                            "copyright_owner" => e.meta.copyright_owner = v,
                            "creator_contact" => e.meta.creator_contact = v,
                            "genre" => e.meta.genre = v,
                            "scene_codes" => e.meta.scene_codes = v,
                            "subject_codes" => e.meta.subject_codes = v,
                            "organisations" => e.meta.organisations = v,
                            "location_shown" => e.meta.location_shown = v,
                            "location_created" => e.meta.location_created = v,
                            "digital_source_type" => e.meta.digital_source_type = v,
                            "model_release" => e.meta.model_release = v,
                            "property_release" => e.meta.property_release = v,
                            other => panic!("unexpected column {other}"),
                        }
                    }
                }
                e.persons = vec!["Anna Müller".into()];
                e.categories = vec!["Reise".into()];
                e.tags = vec![
                    RawTag {
                        ns: TagNs::Exif,
                        key: "k".into(),
                        val_text: format!("v{}", i % 3),
                        val_num: Some(0.1 + 0.2),
                    },
                    RawTag {
                        ns: TagNs::Xmp,
                        key: "x".into(),
                        val_text: String::new(),
                        val_num: None,
                    },
                ];
                if i % 4 == 0 {
                    e.thumb = Some(jpeg_5x3());
                }
                (p.id, Ok(e))
            })
            .collect();
        s.save_extracted(&results).unwrap();
        // a few marks, so the copies have to carry them
        for (i, p) in pending.iter().enumerate().filter(|(i, _)| i % 7 == 0) {
            let mark = crate::model::Mark {
                stars: Some((i % 5) as u8 + 1),
                color: (i % 2 == 0).then_some(crate::model::MarkColor::ALL[i % 5]),
            };
            s.set_mark(p.id, mark).unwrap();
        }
        let thumbs: Vec<_> = pending
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 3 == 0)
            .map(|(i, p)| ThumbResult {
                id: p.id,
                size: 1000 + (i as u64 % 25),
                mtime: 100,
                thumb: (i % 2 == 0).then(|| Thumb {
                    jpeg: vec![0xFF, 0xD8, i as u8, 0, 0xFF, 0xD9],
                    width: 5,
                    height: 3,
                    source: ThumbSource::Decoded,
                }),
            })
            .collect();
        s.save_thumbs(&thumbs).unwrap();
        s.save_search("Urlaub", &text("Urlaub")).unwrap();
    }

    fn hits(s: &dyn Store, q: &Query) -> Vec<FileId> {
        s.search(q, Page { offset: 0, limit: 1000 })
            .unwrap()
            .hits
            .iter()
            .map(|h| h.id)
            .collect()
    }

    fn text(t: &str) -> Query {
        Query {
            text: Some(t.into()),
            ..Query::default()
        }
    }

    fn iptc_q() -> Query {
        Query {
            usage_terms: Some("WERT 1".into()),
            location_shown: Some("wert 8".into()),
            ..Query::default()
        }
    }

    fn tag_q() -> Query {
        Query {
            tags: vec![TagCond {
                ns: TagNs::Exif,
                key: "k".into(),
                op: TagOp::Eq,
                value: "v1".into(),
            }],
            ..Query::default()
        }
    }

    fn copy(src: &dyn Store, dst: &dyn Store, overwrite: bool) -> Result<Vec<(&'static str, u64)>, CopyError> {
        let opts = CopyOptions { overwrite, batch: 8 };
        copy_store(src, dst, &opts, &|_| {}, &AtomicBool::new(false))
    }

    fn mem() -> SqliteStore {
        SqliteStore::open_in_memory().unwrap()
    }

    #[test]
    fn spec_columns_match_the_sqlite_schema() {
        let s = mem();
        for t in TABLES {
            for (i, (name, _)) in t.cols.iter().enumerate() {
                let q = format!(
                    "SELECT COUNT(*) FROM pragma_table_info('{}') WHERE cid = {i} AND name = '{name}'",
                    t.name
                );
                assert_eq!(s.count_for_test(&q), 1, "table {} column {name}", t.name);
            }
            let n = s.count_for_test(&format!("SELECT COUNT(*) FROM pragma_table_info('{}')", t.name));
            assert_eq!(n as usize, t.cols.len(), "table {}", t.name);
        }
        let names: Vec<&str> = FILE_COLS[FILE_META_START..FILE_META_START + META_COLS.len()]
            .iter()
            .map(|c| c.0)
            .collect();
        assert_eq!(names, META_COLS);
    }

    #[test]
    fn sqlite_to_sqlite_is_identical() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (mem(), mem());
        fixture(&src, dir.path());
        // Nothing writes `root_path` yet; make sure such rows would survive a copy.
        src.exec_for_test("INSERT INTO root_path (root_id, machine_id, path) SELECT id, 'm1', path FROM root");
        let counts = copy(&src, &dst, false).unwrap();
        assert_eq!(counts.iter().find(|c| c.0 == "file").unwrap().1, 50);
        let d = dump(&dst);
        assert_eq!(d, dump(&src));
        assert!(d.iter().all(|(_, rows)| !rows.is_empty()), "fixture fills every table");
        assert_eq!(
            dst.count_for_test("SELECT COUNT(*) FROM file WHERE mark_stars IS NOT NULL"),
            8
        );
        assert_eq!(
            dst.count_for_test(
                "SELECT COUNT(*) FROM file WHERE usage_terms = 'usage_terms Wert 1' AND property_release IS NOT NULL"
            ),
            25
        );
        for q in [text("Urlaub"), text("muller"), tag_q()] {
            let h = hits(&src, &q);
            assert!(!h.is_empty());
            assert_eq!(hits(&dst, &q), h);
        }
        assert_eq!(dst.saved_searches().unwrap(), src.saved_searches().unwrap());
        // New ids continue after the copied ones.
        let old: Vec<i64> = dst.list_spaces().unwrap().iter().map(|s| s.id).collect();
        let new = dst.create_space("neu").unwrap();
        assert!(old.iter().all(|o| *o < new));
        let r = dst.roots().unwrap()[0].id;
        dst.upsert_scanned(r, &[sf("fresh.jpg", 1)]).unwrap();
    }

    #[test]
    fn target_not_empty_is_refused_then_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (mem(), mem());
        fixture(&src, dir.path());
        dst.create_space("vorhanden").unwrap();
        let before = dump(&dst);
        assert!(matches!(copy(&src, &dst, false), Err(CopyError::TargetNotEmpty)));
        assert_eq!(dump(&dst), before);
        copy(&src, &dst, true).unwrap();
        assert_eq!(dump(&dst), dump(&src));
    }

    #[test]
    fn cancel_leaves_target_empty_and_source_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (mem(), mem());
        fixture(&src, dir.path());
        let before = dump(&src);
        let cancel = AtomicBool::new(false);
        let opts = CopyOptions {
            overwrite: false,
            batch: 8,
        };
        // Cancel in the middle of the 50 file rows, so the check inside the batch loop fires.
        let on_progress = |p: CopyProgress| {
            if p.table == "file" {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let r = copy_store(&src, &dst, &opts, &on_progress, &cancel);
        assert!(matches!(r, Err(CopyError::Cancelled)), "{r:?}");
        assert!(dst.is_empty().unwrap());
        assert!(dump(&dst).iter().all(|(_, rows)| rows.is_empty()));
        assert_eq!(dump(&src), before);
    }

    #[test]
    fn copy_into_the_same_store_is_refused_and_the_source_stays_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        let (src, same) = (SqliteStore::open(&path).unwrap(), SqliteStore::open(&path).unwrap());
        fixture(&src, dir.path());
        let before = dump(&src);
        for overwrite in [false, true] {
            assert!(
                matches!(copy(&src, &same, overwrite), Err(CopyError::SameStore)),
                "overwrite {overwrite}"
            );
        }
        assert_eq!(dump(&src), before);
        // a different file is a different store, also after a copy (the id is not copied)
        let other = SqliteStore::open(&dir.path().join("other.sqlite")).unwrap();
        copy(&src, &other, false).unwrap();
        assert_ne!(other.instance_id().unwrap(), src.instance_id().unwrap());
        assert_eq!(src.instance_id().unwrap(), same.instance_id().unwrap());
    }

    #[test]
    fn overwrite_refuses_a_target_that_is_being_indexed() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (mem(), mem());
        fixture(&src, dir.path());
        fixture(&dst, dir.path());
        let before = dump(&dst);
        let r = dst.roots().unwrap()[0].id;
        assert!(dst.try_lock_root(r, "other").unwrap());
        assert!(matches!(copy(&src, &dst, true), Err(CopyError::TargetLocked)));
        assert_eq!(dump(&dst), before);
    }

    #[test]
    fn leftover_keywords_make_a_target_not_empty() {
        let dst = mem();
        assert!(dst.is_empty().unwrap());
        dst.exec_for_test("INSERT INTO keyword (text) VALUES ('x')");
        assert!(!dst.is_empty().unwrap());
        let src = mem();
        assert!(matches!(copy(&src, &dst, false), Err(CopyError::TargetNotEmpty)));
        copy(&src, &dst, true).unwrap();
        assert!(dst.is_empty().unwrap());
    }

    #[test]
    fn active_lock_in_source_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (mem(), mem());
        fixture(&src, dir.path());
        let r = src.roots().unwrap()[0].id;
        assert!(src.try_lock_root(r, "me").unwrap());
        assert!(matches!(copy(&src, &dst, false), Err(CopyError::SourceLocked)));
        assert!(dst.is_empty().unwrap());
        src.unlock_root(r, "me").unwrap();
        copy(&src, &dst, false).unwrap();
    }

    #[test]
    fn sqlite_to_pg_to_sqlite_is_identical() {
        let Some(h) = pg_harness() else { return };
        let pg = h.store();
        let dir = tempfile::tempdir().unwrap();
        let (src, back) = (mem(), mem());
        fixture(&src, dir.path());
        copy(&src, pg, false).unwrap();
        copy(pg, &back, false).unwrap();
        let want = dump(&src);
        assert_eq!(dump(pg), want);
        assert_eq!(dump(&back), want);
        for q in [text("muller"), text("Urlaub"), tag_q(), iptc_q()] {
            let hs = hits(&src, &q);
            assert!(!hs.is_empty());
            assert_eq!(hits(pg, &q), hs);
            assert_eq!(hits(&back, &q), hs);
        }
        // Identity sequences continue after the copied ids.
        pg.create_space("neu").unwrap();
        let r = pg.roots().unwrap()[0].id;
        pg.upsert_scanned(r, &[sf("fresh.jpg", 1)]).unwrap();
        assert!(!pg.has_active_locks().unwrap());
        // Overwriting a filled PG target works as well.
        copy(&src, pg, true).unwrap();
        assert_eq!(dump(pg), want);
    }

    #[test]
    fn open_store_defaults_to_sqlite_in_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        let s = open_store(&Config::default(), dir.path(), None).unwrap();
        s.create_space("A").unwrap();
        assert!(dir.path().join("deepdive.sqlite").exists());
        let cfg = Config {
            sqlite_path: Some(dir.path().join("x.sqlite")),
            ..Config::default()
        };
        open_store(&cfg, dir.path(), None).unwrap();
        assert!(dir.path().join("x.sqlite").exists());
        let cfg = Config {
            backend: crate::config::Backend::Postgres,
            ..Config::default()
        };
        assert!(open_store(&cfg, dir.path(), None).is_err());
    }
}
