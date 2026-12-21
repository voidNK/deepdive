//! Storage layer: the `Store` trait and its SQLite and PostgreSQL implementations.

pub mod pg;
pub mod schema;
pub mod sqlite;
pub mod transfer;

#[cfg(test)]
pub(crate) mod contract;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::config::{Backend, Config};
use crate::query::{Facet, HitRef, MapCluster, MapRequest, Page, Query, SearchPage};
use anyhow::{Context, Result};

use crate::model::{
    Extracted, FileId, FileKind, Mark, MediaMeta, RawTag, Root, RootId, RootStatus, Space, SpaceId, Thumb,
};

pub use sqlite::{SCHEMA_VERSION, SqliteStore};
pub use transfer::{Cell, ColType, CopyError, CopyOptions, CopyProgress, Row, TABLES, TableSpec, copy_store};

/// A store to look at without opening it for use.
pub enum StoreTarget<'a> {
    Sqlite(&'a Path),
    Postgres {
        cfg: &'a crate::config::PgConfig,
        password: Option<&'a str>,
    },
}

/// The instance id of the store at `target`, read-only: nothing is created, migrated or locked, so asking whether a
/// store is the one in use never changes it. `None` = no such store (missing file, schema or table).
pub fn read_instance_id(target: &StoreTarget<'_>) -> Result<Option<String>> {
    match target {
        StoreTarget::Sqlite(path) => SqliteStore::read_instance_id(path),
        StoreTarget::Postgres { cfg, password } => pg::PgStore::read_instance_id(cfg, *password),
    }
}

/// Seconds without heartbeat after which an index lock may be taken over.
pub const LOCK_TIMEOUT_SECS: i64 = 300;

// Values of `file.meta_state` and `file.thumb_state` (identical in every backend).
pub(crate) const META_PENDING: i64 = 0;
pub(crate) const META_DONE: i64 = 1;
pub(crate) const META_ERROR: i64 = 2;
pub(crate) const THUMB_PENDING: i64 = 0;
pub(crate) const THUMB_DONE: i64 = 1;
pub(crate) const THUMB_NONE: i64 = 2;

/// One aggregate over `file` (joined to its root) for `Store::stats`: files, photos, videos, with errors, metadata
/// pending, with GPS, thumbnails pending. The pending conditions are those of `pending_meta` / `pending_thumbs`, the
/// error and GPS conditions those of the query compiler. Valid in both dialects.
pub(crate) fn file_stats_sql() -> String {
    format!(
        "SELECT COUNT(*), \
         COUNT(*) FILTER (WHERE f.kind = 'image'), \
         COUNT(*) FILTER (WHERE f.kind = 'video'), \
         COUNT(*) FILTER (WHERE f.error IS NOT NULL), \
         COUNT(*) FILTER (WHERE f.meta_state = {META_PENDING} AND r.status <> 'offline'), \
         COUNT(*) FILTER (WHERE f.lat IS NOT NULL AND f.lon IS NOT NULL), \
         COUNT(*) FILTER (WHERE f.thumb_state = {THUMB_PENDING} AND f.meta_state <> {META_PENDING} \
                          AND r.status <> 'offline') \
         FROM file f JOIN root r ON r.id = f.root_id"
    )
}

/// Typed `MediaMeta` columns of `file`, in the order of each backend's row conversion.
pub(crate) const META_COLS: [&str; 54] = [
    "taken_at",
    "taken_utc",
    "make",
    "model",
    "lens",
    "iso",
    "f_number",
    "exposure_s",
    "focal_mm",
    "focal35_mm",
    "flash",
    "orientation",
    "width",
    "height",
    "duration_s",
    "video_codec",
    "fps",
    "lat",
    "lon",
    "alt",
    "direction",
    "title",
    "headline",
    "description",
    "creator",
    "creator_title",
    "copyright",
    "credit",
    "source",
    "category",
    "instructions",
    "job_id",
    "urgency",
    "iptc_created",
    "rating",
    "sublocation",
    "city",
    "region",
    "country",
    "country_code",
    "event",
    "description_writer",
    "usage_terms",
    "copyright_owner",
    "creator_contact",
    "genre",
    "scene_codes",
    "subject_codes",
    "organisations",
    "location_shown",
    "location_created",
    "digital_source_type",
    "model_release",
    "property_release",
];

/// Text stored in `root.status`.
pub(crate) fn status_str(s: RootStatus) -> &'static str {
    match s {
        RootStatus::Online => "online",
        RootStatus::Offline => "offline",
        RootStatus::Indexing => "indexing",
        RootStatus::Incomplete => "incomplete",
        RootStatus::Error => "error",
    }
}

/// Unknown text (e.g. written by a newer version) falls back to `Online`.
pub(crate) fn status_from(s: &str) -> RootStatus {
    match s {
        "offline" => RootStatus::Offline,
        "indexing" => RootStatus::Indexing,
        "incomplete" => RootStatus::Incomplete,
        "error" => RootStatus::Error,
        _ => RootStatus::Online,
    }
}

/// Unknown text (e.g. written by a newer version) falls back to `Image`.
pub(crate) fn kind_from(s: &str) -> FileKind {
    s.parse().unwrap_or(FileKind::Image)
}

/// Result of adding a folder to a space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderAdded {
    /// A new root was created.
    NewRoot(RootId),
    /// The folder lies below an existing root; the space references root + sub path.
    InsideExisting { root: RootId, sub_path: String },
    /// The folder is a parent of existing roots; their files were moved into the new root.
    MergedChildren { root: RootId, merged: Vec<RootId> },
    /// The space already covers this folder.
    AlreadyInSpace,
}

/// A file found by the scanner (`rel_path` uses `/`, `name` is NFC).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedFile {
    pub rel_path: String,
    pub name: String,
    pub ext: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime: i64,
}

/// A result of the indexer: id, size and mtime of the row when it was fetched, and what extraction found.
pub type StampedResult = (FileId, u64, i64, std::result::Result<Extracted, String>);

/// A file whose metadata still has to be extracted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFile {
    pub id: FileId,
    pub root_id: RootId,
    pub root_path: String,
    pub rel_path: String,
    pub kind: FileKind,
    /// Size and mtime of the row when it was fetched: the result is only saved while they still match (see
    /// `Store::save_extracted_if_unchanged`).
    pub size: u64,
    pub mtime: i64,
}

/// A file whose thumbnail still has to be made.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingThumb {
    pub id: FileId,
    pub root_id: RootId,
    pub root_path: String,
    pub rel_path: String,
    pub ext: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime: i64,
    pub orientation: Option<u8>,
    pub duration_s: Option<f64>,
    /// Embedded preview stored by the metadata phase (source 'embedded'), if any.
    pub embedded: Option<Vec<u8>>,
}

/// Outcome of thumbnailing one file; only applied if `size` and `mtime` still match the stored row.
#[derive(Clone, Debug, PartialEq)]
pub struct ThumbResult {
    pub id: FileId,
    pub size: u64,
    pub mtime: i64,
    /// `None` = placeholder (no thumbnail could be made).
    pub thumb: Option<Thumb>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileDetail {
    pub id: FileId,
    pub root_id: RootId,
    pub rel_path: String,
    pub name: String,
    pub kind: FileKind,
    pub size: u64,
    pub mtime: i64,
    pub meta: MediaMeta,
    pub keywords: Vec<String>,
    pub persons: Vec<String>,
    pub categories: Vec<String>,
    pub tags: Vec<RawTag>,
    pub error: Option<String>,
    /// The metadata was read (state done): neither still pending nor failed.
    pub extracted: bool,
}
/// A folder below an indexed folder (see `Store::subfolders`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubFolder {
    /// Its own name, without the path above it.
    pub name: String,
    /// Indexed files in it and in its subfolders.
    pub files: u64,
    /// It has folders below it that hold indexed files (the tree shows an arrow to open it).
    pub has_subfolders: bool,
}

/// `parent` plus `/` (`""` for the root): what the `rel_path` of every file below it starts with.
pub(crate) fn subfolder_prefix(parent: &str) -> String {
    let parent = parent.trim_matches('/');
    if parent.is_empty() {
        String::new()
    } else {
        format!("{parent}/")
    }
}

/// Sorts by name without regard to case (both databases sort the same).
pub(crate) fn sort_subfolders(mut v: Vec<SubFolder>) -> Vec<SubFolder> {
    v.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    v
}

/// Counts and sizes of the index, for the statistics page. A value that cannot be read is `None` (shown as a dash),
/// never an error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexStats {
    /// SQLite: main file + `-wal` (in-memory store: pages in use); PostgreSQL: sum of the relation sizes in the schema.
    pub db_bytes: Option<u64>,
    pub files: u64,
    pub photos: u64,
    pub videos: u64,
    /// Same set as `Query { only_errors: true }`.
    pub with_errors: u64,
    /// Same set as `pending_meta(.., None)`: metadata still to be read, root not offline.
    pub meta_pending: u64,
    pub with_gps: u64,
    /// Thumbnails present.
    pub thumbs: u64,
    /// Same set as `pending_thumbs(.., None)`.
    pub thumbs_pending: u64,
    /// Total stored thumbnail bytes.
    pub thumb_bytes: Option<u64>,
}

pub trait Store: Send + Sync {
    /// Random id of this store, written once at schema init (table `store_info`, not copied by `copy_store`). Two
    /// handles on the same database return the same id.
    fn instance_id(&self) -> Result<String>;
    fn create_space(&self, name: &str) -> Result<SpaceId>;
    fn rename_space(&self, id: SpaceId, name: &str) -> Result<()>;
    /// Returns roots that are in no space any more.
    fn delete_space(&self, id: SpaceId) -> Result<Vec<RootId>>;
    fn list_spaces(&self) -> Result<Vec<Space>>;
    fn add_folder(&self, space: SpaceId, path: &Path) -> Result<FolderAdded>;
    /// Returns orphaned roots (not deleted automatically).
    fn remove_folder(&self, space: SpaceId, root: RootId, sub_path: &str) -> Result<Vec<RootId>>;
    /// Deletes the root including all its files (the UI asks first).
    fn delete_root(&self, root: RootId) -> Result<()>;
    fn roots(&self) -> Result<Vec<Root>>;
    fn relocate_root(&self, root: RootId, new_path: &Path) -> Result<()>;
    fn set_root_status(&self, root: RootId, status: RootStatus, scanned_at: Option<i64>) -> Result<()>;
    /// Sets the root `Offline` unless some holder has an active (not expired) index lock on it, in one statement.
    /// For callers that do not hold the lock (thumbnail phase): the lock holder decides the status of its roots.
    /// Returns true if the status was set.
    fn set_offline_if_unlocked(&self, root: RootId) -> Result<bool>;
    /// True if the lock was acquired (free, expired after 300 s without heartbeat by the database clock, or already
    /// held by `holder`).
    fn try_lock_root(&self, root: RootId, holder: &str) -> Result<bool>;
    /// Extends the lock. `Ok(false)`: `holder` does not hold the lock any more (lost); `Err`: the store could not
    /// be asked (e.g. busy) and the caller may retry.
    fn heartbeat(&self, root: RootId, holder: &str) -> Result<bool>;
    fn unlock_root(&self, root: RootId, holder: &str) -> Result<()>;

    /// rel_path -> (size, mtime) of all known files of the root.
    fn known_files(&self, root: RootId) -> Result<HashMap<String, (u64, i64)>>;
    /// Inserts new / changed files (size or mtime differ) as pending (metadata and thumbnail; the thumbnail row of a
    /// changed file is deleted); unchanged files are left alone.
    fn upsert_scanned(&self, root: RootId, files: &[ScannedFile]) -> Result<()>;
    fn delete_files(&self, root: RootId, rel_paths: &[String]) -> Result<()>;
    /// Re-queues files of the root whose metadata has to be extracted again although the file did not change:
    /// files with an I/O-class error (`error` starts with `extract::IO_ERROR_PREFIX`), files whose error is
    /// `extract::VANISHED_ERROR` (the scan just ran, so a row that still exists means the file was seen or its
    /// deletion was withheld) and files extracted by an
    /// older extractor (`meta_version < extract::EXTRACTOR_VERSION`). Returns the number of files re-queued.
    fn requeue_stale(&self, root: RootId) -> Result<u64>;
    /// Files with pending metadata. `None`: all roots that are not offline. `Some(roots)`: only these roots,
    /// whatever their status — the caller holds their index locks and decides their status itself (another process
    /// may have marked a root offline meanwhile).
    fn pending_meta(&self, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingFile>>;
    /// Stores all results in one transaction. Never fails because of one file's content: if the database rejects a
    /// file's data, the files are saved one by one and the rejected one gets a per-file error. `thumb_state` is not
    /// touched; the embedded preview is stored (replacing any thumbnail row) only for files whose thumbnail is still
    /// PENDING, so a finished thumbnail of an unchanged file survives a re-extraction.
    fn save_extracted(&self, results: &[(FileId, std::result::Result<Extracted, String>)]) -> Result<()>;
    /// `save_extracted` for the indexer: each result carries the size and mtime its row had when `pending_meta`
    /// returned it, and only takes effect while the row still has them. A file changed meanwhile keeps its newer
    /// state: an edit saved with `save_edited` (the extraction may have read the old bytes), or a rescan that found
    /// it changed again (it is still pending and is read again).
    fn save_extracted_if_unchanged(&self, results: &[StampedResult]) -> Result<()>;
    /// After the app has written an edit into the file: stores the metadata read back from it like `save_extracted`
    /// (meta columns, tags, keywords, persons, categories, full text), sets `size` and `mtime` of the row to those of
    /// the new file and the metadata state to done (error cleared). Thumbnail row and state and the mark are not
    /// touched. An unknown id is ignored.
    fn save_edited(&self, id: FileId, size: u64, mtime: i64, ex: &Extracted) -> Result<()>;
    /// Files with thumb_state PENDING, meta_state not PENDING, root not offline, `id > after`, ascending by id.
    /// `embedded` = existing thumbnail row with source 'embedded' (from the metadata phase).
    fn pending_thumbs(&self, after: FileId, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingThumb>>;
    /// One transaction. A result only takes effect if size and mtime of the row still match (else ignored):
    /// `Some` replaces the thumbnail and sets thumb_state DONE; `None` deletes it and sets thumb_state NONE.
    /// Returns the number of effective results.
    fn save_thumbs(&self, results: &[ThumbResult]) -> Result<u64>;
    fn thumbnail(&self, id: FileId) -> Result<Option<Thumb>>;
    /// NONE -> PENDING for all files (the app calls this when ffmpeg becomes available). Returns the count.
    fn requeue_thumbs_none(&self) -> Result<u64>;
    /// Counts and sizes of the whole index (all roots, offline ones included, except where noted on `IndexStats`).
    fn stats(&self) -> Result<IndexStats>;
    /// The folders directly below `parent` in root `root` that hold indexed files (in them or further down), with the
    /// number of those files, sorted by name (case ignored). `parent` is a sub-path like `FolderScope::sub_path`
    /// (`""` = the root itself). Read from the index only; the media folders are never touched.
    fn subfolders(&self, root: RootId, parent: &str) -> Result<Vec<SubFolder>>;
    fn file_detail(&self, id: FileId) -> Result<FileDetail>;
    fn update_root_count(&self, root: RootId) -> Result<()>;
    /// Sets stars and colour of the file (both columns; `Mark::default()` clears them). Indexing never touches them.
    fn set_mark(&self, id: FileId, mark: Mark) -> Result<()>;

    fn search(&self, q: &Query, page: Page) -> Result<SearchPage>;
    /// Every hit of `q` (no paging), in the order of `search`: id, root, path and name (select all).
    fn hit_refs(&self, q: &Query) -> Result<Vec<HitRef>>;
    /// Value counts (descending) of `facet` over the files matching `q`.
    fn facet(&self, q: &Query, facet: Facet, limit: usize) -> Result<Vec<(String, u64)>>;
    /// Files of the search with GPS inside `area`, grouped into grid cells (at most `MAP_CLUSTER_LIMIT`, biggest first).
    fn map_clusters(&self, q: &Query, area: &MapRequest) -> Result<Vec<MapCluster>>;
    fn save_search(&self, name: &str, q: &Query) -> Result<i64>;
    fn saved_searches(&self) -> Result<Vec<(i64, String, Query)>>;
    fn delete_saved_search(&self, id: i64) -> Result<()>;

    /// Streams all rows of `t` (ordered by `t.order_by`) to `sink` in batches of at most `batch`; returns the count.
    fn export_table(&self, t: &TableSpec, batch: usize, sink: &mut dyn FnMut(Vec<Row>) -> Result<()>) -> Result<u64>;
    /// Inserts `rows` (all columns of `t`, ids included) in one transaction.
    fn import_rows(&self, t: &TableSpec, rows: &[Row]) -> Result<()>;
    fn count_rows(&self, t: &TableSpec) -> Result<u64>;
    /// No spaces, roots, files, saved searches or keywords.
    fn is_empty(&self) -> Result<bool>;
    /// Any `index_lock` row that has not expired (database clock, `LOCK_TIMEOUT_SECS`).
    fn has_active_locks(&self) -> Result<bool>;
    /// Deletes all data, the schema stays.
    fn clear_all(&self) -> Result<()>;
    /// After an import: rebuilds the full-text index and makes new ids continue after the imported ones.
    fn finish_import(&self) -> Result<()>;
}

/// Opens the configured index: SQLite (`cfg.sqlite_path` or `<data_dir>/deepdive.sqlite`) or PostgreSQL
/// (`cfg.postgres` + `pg_password`).
pub fn open_store(cfg: &Config, data_dir: &Path, pg_password: Option<&str>) -> Result<Arc<dyn Store>> {
    match cfg.backend {
        Backend::Sqlite => {
            let path = cfg
                .sqlite_path
                .clone()
                .unwrap_or_else(|| data_dir.join("deepdive.sqlite"));
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
            }
            Ok(Arc::new(SqliteStore::open(&path)?))
        }
        Backend::Postgres => {
            let pg = cfg
                .postgres
                .as_ref()
                .context("PostgreSQL is selected but not configured")?;
            Ok(Arc::new(pg::PgStore::connect(pg, pg_password)?))
        }
    }
}

fn path_components(p: &str) -> Vec<String> {
    use std::path::Component;
    Path::new(p)
        .components()
        .map(|c| match c {
            Component::Normal(s) => s.to_string_lossy().into_owned(),
            other => other.as_os_str().to_string_lossy().into_owned(),
        })
        .collect()
}

fn comp_eq(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

/// If `path` equals `base` or lies below it, returns the remainder joined with `/`
/// ("" if equal). Compared component-wise (never by string prefix), case-insensitive on Windows.
pub(crate) fn rel_under(base: &str, path: &str) -> Option<String> {
    let (b, p) = (path_components(base), path_components(path));
    if p.len() < b.len() || !b.iter().zip(&p).all(|(x, y)| comp_eq(x, y)) {
        return None;
    }
    Some(p[b.len()..].join("/"))
}

/// On-disk spelling (case, Unicode form) of the relative parts between `norm` and every root it overlaps, keyed by
/// `(base, rel)`. Touches the (possibly slow) share, so callers run it outside their write transaction.
pub(crate) fn disk_spellings(root_paths: &[String], norm: &str) -> HashMap<(String, String), String> {
    let mut spelled = HashMap::new();
    for rpath in root_paths {
        for (base, rel) in [(rpath.as_str(), rel_under(rpath, norm)), (norm, rel_under(norm, rpath))] {
            if let Some(rel) = rel.filter(|s| !s.is_empty()) {
                let s = crate::paths::on_disk_spelling(Path::new(base), &rel);
                spelled.insert((base.to_string(), rel), s);
            }
        }
    }
    spelled
}

/// Where a folder goes, decided from the current roots (`add_folder` of every backend).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FolderPlan {
    /// Equal to (`sub_path` "") or inside an existing root.
    Inside { root: RootId, sub_path: String },
    /// A new root; `children` are existing roots below it with their path prefix (empty: no merge).
    NewRoot { children: Vec<(RootId, String)> },
}

/// Classifies `norm` against `roots` (`(id, path)`, ascending by id); relative parts use the spelling from
/// [`disk_spellings`] where known.
pub(crate) fn plan_add_folder(
    norm: &str,
    roots: &[(RootId, String)],
    spelled: &HashMap<(String, String), String>,
) -> FolderPlan {
    let spell =
        |base: &str, rel: String| -> String { spelled.get(&(base.to_string(), rel.clone())).cloned().unwrap_or(rel) };
    for (id, rpath) in roots {
        if let Some(sub) = rel_under(rpath, norm) {
            return FolderPlan::Inside {
                root: *id,
                sub_path: spell(rpath, sub),
            };
        }
    }
    let children = roots
        .iter()
        .filter_map(|(id, rpath)| {
            rel_under(norm, rpath)
                .filter(|s| !s.is_empty())
                .map(|s| (*id, spell(norm, s)))
        })
        .collect();
    FolderPlan::NewRoot { children }
}

/// Label of a new root: its last path component (the whole path for a drive/share root).
pub(crate) fn root_label(norm: &str) -> String {
    Path::new(norm)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| norm.to_string())
}

/// Sub path of a merged child's space reference below the new root.
pub(crate) fn merged_sub(prefix: &str, sub: &str) -> String {
    if sub.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}/{sub}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing_a_sqlite_file_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("i.sqlite");
        assert_eq!(read_instance_id(&StoreTarget::Sqlite(&path)).unwrap(), None);
        assert!(!path.exists(), "a missing file is not created");
        let id = {
            let s = SqliteStore::open(&path).unwrap();
            s.instance_id().unwrap()
        };
        let before = std::fs::read(&path).unwrap();
        let names = || {
            let mut v: Vec<_> = std::fs::read_dir(d.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            v.sort();
            v
        };
        let files = names();
        assert_eq!(read_instance_id(&StoreTarget::Sqlite(&path)).unwrap(), Some(id));
        assert_eq!(std::fs::read(&path).unwrap(), before, "byte-identical");
        assert_eq!(names(), files, "no side files left");
        // not an index at all: nothing to read
        let other = d.path().join("other.sqlite");
        drop(rusqlite::Connection::open(&other).unwrap());
        assert_eq!(read_instance_id(&StoreTarget::Sqlite(&other)).unwrap(), None);
    }

    #[test]
    fn probing_a_postgres_schema_changes_nothing() {
        let Some(url) = contract::pg_test_url() else { return };
        let u: postgres::Config = url.parse().unwrap();
        let host = match u.get_hosts().first() {
            Some(postgres::config::Host::Tcp(h)) => h.clone(),
            _ => return,
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cfg = crate::config::PgConfig {
            host,
            port: *u.get_ports().first().unwrap_or(&5432),
            dbname: u.get_dbname().unwrap().to_string(),
            user: u.get_user().unwrap().to_string(),
            sslmode: crate::config::SslMode::Disable,
            schema: format!("dd_probe_{nanos:x}"),
        };
        let password = u.get_password().map(|p| String::from_utf8_lossy(p).into_owned());
        let target = StoreTarget::Postgres {
            cfg: &cfg,
            password: password.as_deref(),
        };
        let mut c = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        let exists = |c: &mut postgres::Client| -> bool {
            c.query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)",
                &[&cfg.schema],
            )
            .unwrap()
            .get(0)
        };
        assert_eq!(read_instance_id(&target).unwrap(), None);
        assert!(!exists(&mut c), "the probe did not create the schema");
        let store = pg::PgStore::connect(&cfg, password.as_deref()).unwrap();
        let id = store.instance_id().unwrap();
        assert_eq!(read_instance_id(&target).unwrap(), Some(id));
        drop(store);
        c.batch_execute(&format!("DROP SCHEMA \"{}\" CASCADE", cfg.schema))
            .unwrap();
        assert_eq!(read_instance_id(&target).unwrap(), None);
        assert!(!exists(&mut c), "still absent after dropping");
    }

    fn roots() -> Vec<(RootId, String)> {
        let base = std::env::temp_dir().join("dd_plan");
        vec![
            (1, base.join("a").to_string_lossy().into_owned()),
            (2, base.join("x").join("y").to_string_lossy().into_owned()),
        ]
    }

    #[test]
    fn plan_add_folder_classifies_inside_parent_and_new() {
        let r = roots();
        let none = HashMap::new();
        let p = |s: &str| {
            std::env::temp_dir()
                .join("dd_plan")
                .join(s)
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(
            plan_add_folder(&r[0].1, &r, &none),
            FolderPlan::Inside {
                root: 1,
                sub_path: String::new()
            }
        );
        assert_eq!(
            plan_add_folder(&p("a/b/c"), &r, &none),
            FolderPlan::Inside {
                root: 1,
                sub_path: "b/c".into()
            }
        );
        assert_eq!(
            plan_add_folder(&p("x"), &r, &none),
            FolderPlan::NewRoot {
                children: vec![(2, "y".into())]
            }
        );
        let all = std::env::temp_dir().join("dd_plan").to_string_lossy().into_owned();
        assert_eq!(
            plan_add_folder(&all, &r, &none),
            FolderPlan::NewRoot {
                children: vec![(1, "a".into()), (2, "x/y".into())]
            }
        );
        assert_eq!(
            plan_add_folder(&p("ab"), &r, &none),
            FolderPlan::NewRoot { children: vec![] }
        );
    }

    #[test]
    fn plan_add_folder_uses_disk_spelling() {
        let r = roots();
        let inner = std::env::temp_dir().join("dd_plan").join("a").join("b");
        let mut spelled = HashMap::new();
        spelled.insert((r[0].1.clone(), "b".to_string()), "B".to_string());
        assert_eq!(
            plan_add_folder(&inner.to_string_lossy(), &r, &spelled),
            FolderPlan::Inside {
                root: 1,
                sub_path: "B".into()
            }
        );
    }

    #[test]
    fn merged_sub_and_label() {
        assert_eq!(merged_sub("2024", ""), "2024");
        assert_eq!(merged_sub("2024", "05"), "2024/05");
        let p = std::env::temp_dir().join("Fotos");
        assert_eq!(root_label(&p.to_string_lossy()), "Fotos");
    }

    #[test]
    fn rel_under_is_component_wise() {
        assert_eq!(rel_under("/a/b", "/a/b"), Some(String::new()));
        assert_eq!(rel_under("/a/b", "/a/b/c/d"), Some("c/d".into()));
        assert_eq!(rel_under("/a/b", "/a/bc"), None);
        assert_eq!(rel_under("/a/b/c", "/a/b"), None);
    }
}
