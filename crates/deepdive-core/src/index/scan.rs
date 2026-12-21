//! Phase 1: walk a root, stat files only, diff against the index.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use walkdir::WalkDir;

use crate::config::Config;
use crate::model::{Root, RootId, RootStatus, kind_for_ext};
use crate::paths::{nfc, rel_path_of};
use crate::store::{ScannedFile, Store};

const BATCH: usize = 500;
/// Max number of entries kept in `ScanReport::errors` (plus one summary entry).
const MAX_ERRORS: usize = 1000;
/// Mass-deletion guard: withhold if more than this share of known files vanished ...
const MASS_DELETE_RATIO: f64 = 0.5;
/// ... and at least this many files are known.
const MASS_DELETE_MIN_KNOWN: usize = 100;

/// Outcome of a scan. `deleted` is only non-zero if the root was reachable and the walk complete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub root: RootId,
    pub reachable: bool,
    pub complete: bool,
    pub errors: Vec<String>,
    pub new: u64,
    pub changed: u64,
    pub unchanged: u64,
    pub deleted: u64,
    /// Files that would have been deleted but were kept by a safety guard.
    pub deletions_withheld: u64,
    /// Unchanged files queued for extraction again (I/O error last time, or extracted by an older extractor).
    pub requeued: u64,
    /// Media files skipped because their name (or a folder name) is not valid UTF-8 (summarized in `errors`).
    pub skipped_non_utf8: u64,
}

pub(crate) fn unix_secs(t: SystemTime) -> i64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Directory names to skip: matching `exclude_dirs` (a trailing `*` means prefix
/// match; case-insensitive on Windows). Hidden (`.`-prefixed) names are handled by the caller.
fn dir_excluded(name: &str, cfg: &Config) -> bool {
    let fold = |s: &str| if cfg!(windows) { s.to_lowercase() } else { s.to_string() };
    let name = fold(name);
    cfg.exclude_dirs.iter().any(|pat| match pat.strip_suffix('*') {
        Some(prefix) => name.starts_with(&fold(prefix)),
        None => name == fold(pat),
    })
}

/// Per-run switches of `scan_root`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// Apply deletions the mass-deletion / empty-root guard would withhold, but only up to this many files (the
    /// number the user saw and confirmed). When more are gone by now (e.g. the share was unmounted meanwhile), they
    /// are withheld again.
    pub allow_delete_up_to: Option<u64>,
}

/// Number of media files between `seen` callbacks (the caller throttles by time).
const SEEN_EVERY: u64 = 64;

/// Walks the root (stat only, never opens files) and syncs the index.
///
/// Symbolic links are not followed: neither symlinked directories nor symlinked files are indexed (a link's
/// file type is "symlink", not "file"), which also rules out link loops and files counted twice.
///
/// `seen` is called with the running number of media files found, every few files and once at the end.
pub fn scan_root(
    store: &dyn Store,
    root: &Root,
    cfg: &Config,
    opts: &ScanOptions,
    cancel: &AtomicBool,
    seen: &dyn Fn(u64),
) -> anyhow::Result<ScanReport> {
    let mut report = ScanReport {
        root: root.id,
        ..Default::default()
    };
    let root_path = Path::new(&root.path);
    if std::fs::read_dir(root_path).is_err() {
        store.set_root_status(root.id, RootStatus::Offline, None)?;
        return Ok(report);
    }
    report.reachable = true;
    store.set_root_status(root.id, RootStatus::Indexing, None)?;
    match walk_and_sync(store, root, cfg, opts, cancel, seen, &mut report) {
        Ok(()) => Ok(report),
        Err(e) => {
            let _ = store.set_root_status(root.id, RootStatus::Error, None);
            Err(e)
        }
    }
}

fn push_error(report: &mut ScanReport, msg: String, dropped: &mut u64) {
    if report.errors.len() < MAX_ERRORS {
        report.errors.push(msg);
    } else {
        *dropped += 1;
    }
}

fn walk_and_sync(
    store: &dyn Store,
    root: &Root,
    cfg: &Config,
    opts: &ScanOptions,
    cancel: &AtomicBool,
    on_seen: &dyn Fn(u64),
    report: &mut ScanReport,
) -> anyhow::Result<()> {
    let root_path = Path::new(&root.path);
    let mut dropped = 0u64;
    let mut entries_seen = 0u64;
    let known = store.known_files(root.id)?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut batch: Vec<ScannedFile> = Vec::new();
    let mut complete = true;

    let walker = WalkDir::new(root_path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            if name.starts_with('.') {
                return false;
            }
            !(e.file_type().is_dir() && dir_excluded(&name, cfg))
        });
    for entry in walker {
        entries_seen += 1;
        if cancel.load(Ordering::Relaxed) {
            complete = false;
            break;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                push_error(report, err.to_string(), &mut dropped);
                complete = false;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        // Extension first: only media files matter, whatever the encoding of other names.
        let Some(ext) = Path::new(entry.file_name()).extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(kind) = kind_for_ext(ext, cfg) else {
            continue;
        };
        // Media files whose name or folder is not valid UTF-8 cannot be keys of the index; they are skipped and
        // counted. This does not make the walk incomplete: such a path can never be in `known`, so deleting
        // other vanished files stays safe.
        let (Some(file_name), Some(_)) = (entry.file_name().to_str(), entry.path().to_str()) else {
            report.skipped_non_utf8 += 1;
            continue;
        };
        let rel = match rel_path_of(root_path, entry.path()) {
            Some(r) => r,
            None => {
                push_error(
                    report,
                    format!("unusable path: {}", entry.path().display()),
                    &mut dropped,
                );
                complete = false;
                continue;
            }
        };
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(err) => {
                push_error(report, format!("{}: {err}", entry.path().display()), &mut dropped);
                complete = false;
                continue;
            }
        };
        let size = meta.len();
        let mtime = meta.modified().map(unix_secs).unwrap_or(0);
        seen.insert(rel.clone());
        if (seen.len() as u64).is_multiple_of(SEEN_EVERY) {
            on_seen(seen.len() as u64);
        }
        match known.get(&rel) {
            Some(&(s, m)) if s == size && m == mtime => report.unchanged += 1,
            prev => {
                if prev.is_some() {
                    report.changed += 1;
                } else {
                    report.new += 1;
                }
                batch.push(ScannedFile {
                    rel_path: rel,
                    name: nfc(file_name),
                    ext: ext.to_lowercase(),
                    kind,
                    size,
                    mtime,
                });
                if batch.len() >= BATCH {
                    store.upsert_scanned(root.id, &batch)?;
                    batch.clear();
                }
            }
        }
    }
    on_seen(seen.len() as u64);
    if !batch.is_empty() {
        store.upsert_scanned(root.id, &batch)?;
    }
    // The root is reachable again: retry files that failed with I/O errors, and re-extract files whose metadata
    // was produced by an older extractor version.
    report.requeued = store.requeue_stale(root.id)?;

    // Deletion only after a complete, uncancelled walk of a reachable root, and never
    // if the result looks like an unmounted share (empty mount point / vanished sub-share).
    if complete && !cancel.load(Ordering::Relaxed) {
        let gone: Vec<String> = known.keys().filter(|k| !seen.contains(*k)).cloned().collect();
        let empty_walk = entries_seen <= 1 && !known.is_empty(); // only the root entry itself
        let mass = known.len() >= MASS_DELETE_MIN_KNOWN && gone.len() as f64 > known.len() as f64 * MASS_DELETE_RATIO;
        if !gone.is_empty() && (empty_walk || mass) && !opts.allow_delete_up_to.is_some_and(|n| gone.len() as u64 <= n)
        {
            report.deletions_withheld = gone.len() as u64;
            let why = if empty_walk {
                "root is empty"
            } else {
                "most known files vanished"
            };
            push_error(
                report,
                format!(
                    "deletions withheld ({} files): {why}; is the share mounted?",
                    gone.len()
                ),
                &mut dropped,
            );
            complete = false;
        } else {
            if !gone.is_empty() {
                store.delete_files(root.id, &gone)?;
            }
            report.deleted = gone.len() as u64;
        }
    } else {
        complete = false;
    }
    if report.skipped_non_utf8 > 0 {
        push_error(
            report,
            format!(
                "{} media file(s) skipped: name or folder is not valid UTF-8",
                report.skipped_non_utf8
            ),
            &mut dropped,
        );
    }
    if dropped > 0 {
        report.errors.push(format!("... and {dropped} more"));
    }
    report.complete = complete;
    if complete {
        store.set_root_status(root.id, RootStatus::Online, Some(unix_secs(SystemTime::now())))?;
    } else {
        store.set_root_status(root.id, RootStatus::Incomplete, None)?;
    }
    store.update_root_count(root.id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RootStatus;
    use crate::query::{Page, Query};
    use crate::store::SqliteStore;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::Ordering;

    fn touch(p: &Path, content: &[u8]) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn setup(dir: &Path) -> (SqliteStore, Root) {
        let store = SqliteStore::open_in_memory().unwrap();
        let space = store.create_space("s").unwrap();
        store.add_folder(space, dir).unwrap();
        let root = store.roots().unwrap().remove(0);
        (store, root)
    }

    fn reload(store: &SqliteStore, root: &Root) -> Root {
        store.roots().unwrap().into_iter().find(|r| r.id == root.id).unwrap()
    }

    fn scan(store: &SqliteStore, root: &Root) -> ScanReport {
        scan_root(
            store,
            root,
            &Config::default(),
            &ScanOptions::default(),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap()
    }

    #[test]
    fn first_scan_finds_media_only() {
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("a.jpg"), b"a");
        touch(&t.path().join("b.MOV"), b"b");
        touch(&t.path().join("notes.txt"), b"n");
        touch(&t.path().join(".hidden/c.jpg"), b"c");
        touch(&t.path().join("@eaDir/d.jpg"), b"d");
        touch(&t.path().join(".Trash-1000/e.jpg"), b"e");
        touch(&t.path().join(".dot.jpg"), b"f");
        let (store, root) = setup(t.path());
        let r = scan(&store, &root);
        assert!(r.reachable && r.complete, "{r:?}");
        assert_eq!((r.new, r.changed, r.unchanged, r.deleted), (2, 0, 0, 0));
        let known = store.known_files(root.id).unwrap();
        let mut keys: Vec<_> = known.keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["a.jpg", "b.MOV"]);
        let root = reload(&store, &root);
        assert_eq!((root.status, root.file_count), (RootStatus::Online, 2));
    }

    #[test]
    fn rescan_detects_changed_and_deleted() {
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("a.jpg"), b"a");
        touch(&t.path().join("b.mov"), b"b");
        let (store, root) = setup(t.path());
        scan(&store, &root);
        fs::write(t.path().join("a.jpg"), b"longer content").unwrap();
        fs::remove_file(t.path().join("b.mov")).unwrap();
        let r = scan(&store, &root);
        assert_eq!((r.new, r.changed, r.unchanged, r.deleted), (0, 1, 0, 1), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 1);
    }

    #[test]
    fn offline_root_deletes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("nas");
        touch(&dir.join("a.jpg"), b"a");
        let (store, root) = setup(&dir);
        scan(&store, &root);
        fs::rename(&dir, t.path().join("gone")).unwrap();
        let r = scan(&store, &root);
        assert!(!r.reachable);
        assert_eq!(r.deleted, 0);
        assert_eq!(store.known_files(root.id).unwrap().len(), 1);
        assert_eq!(reload(&store, &root).status, RootStatus::Offline);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_subdir_makes_incomplete_and_keeps_files() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("sub/a.jpg"), b"a");
        touch(&t.path().join("b.jpg"), b"b");
        let (store, root) = setup(t.path());
        scan(&store, &root);
        let sub = t.path().join("sub");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
        let r = scan(&store, &root);
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        // (running as root would make the directory readable; then nothing to assert)
        if r.complete {
            return;
        }
        assert_eq!(r.deleted, 0);
        assert!(!r.errors.is_empty());
        assert_eq!(store.known_files(root.id).unwrap().len(), 2);
        assert_eq!(reload(&store, &root).status, RootStatus::Incomplete);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_are_skipped_without_blocking_deletions() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("a.jpg"), b"a");
        touch(&t.path().join("b.jpg"), b"b");
        let (store, root) = setup(t.path());
        assert_eq!(scan(&store, &root).new, 2);

        let bad_file = t.path().join(OsStr::from_bytes(b"caf\xe9.jpg"));
        if fs::write(&bad_file, b"x").is_err() {
            return; // filesystem rejects non-UTF-8 names (e.g. APFS): nothing to test
        }
        fs::write(t.path().join(OsStr::from_bytes(b"notes\xff.txt")), b"x").unwrap();
        let bad_dir = t.path().join(OsStr::from_bytes(b"d\xfe"));
        fs::create_dir(&bad_dir).unwrap();
        fs::write(bad_dir.join("c.jpg"), b"x").unwrap();
        fs::remove_file(t.path().join("b.jpg")).unwrap();

        let r = scan(&store, &root);
        assert!(r.reachable && r.complete, "{r:?}");
        assert_eq!((r.deleted, r.skipped_non_utf8), (1, 2), "{r:?}");
        assert_eq!(r.errors.len(), 1, "{r:?}");
        assert!(r.errors[0].contains("UTF-8"), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 1);
        assert_eq!(reload(&store, &root).status, RootStatus::Online);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loop_terminates() {
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("sub/a.jpg"), b"a");
        std::os::unix::fs::symlink("..", t.path().join("sub/loop")).unwrap();
        let (store, root) = setup(t.path());
        let r = scan(&store, &root);
        assert_eq!(r.new, 1, "{r:?}");
    }

    #[test]
    fn nfd_names_are_stored_nfc_and_searchable() {
        let t = tempfile::tempdir().unwrap();
        let nfd = "Mu\u{308}ller.jpg";
        touch(&t.path().join(nfd), b"a");
        let (store, root) = setup(t.path());
        let r = scan(&store, &root);
        assert_eq!(r.new, 1, "{r:?}");
        let q = Query {
            text: Some("Müller".into()),
            ..Default::default()
        };
        let page = store.search(&q, Page { offset: 0, limit: 50 }).unwrap();
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.hits[0].name, "M\u{fc}ller.jpg");
        // rel_path keeps the on-disk form on filesystems that preserve it
        let known = store.known_files(root.id).unwrap();
        let on_disk: Vec<String> = fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(known.keys().cloned().collect::<Vec<_>>(), on_disk);
    }

    #[test]
    fn rescan_requeues_files_of_an_older_extractor_version() {
        use crate::model::Extracted;
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("a.jpg"), b"a");
        touch(&t.path().join("b.jpg"), b"b");
        let (store, root) = setup(t.path());
        scan(&store, &root);
        let done: Vec<_> = store
            .pending_meta(10, None)
            .unwrap()
            .into_iter()
            .map(|p| (p.id, Ok(Extracted::default())))
            .collect();
        store.save_extracted(&done).unwrap();
        let r = scan(&store, &root);
        assert_eq!((r.unchanged, r.requeued), (2, 0), "{r:?}");
        assert!(store.pending_meta(10, None).unwrap().is_empty());

        store.exec_for_test(&format!(
            "UPDATE file SET meta_version = {} WHERE rel_path = 'a.jpg'",
            crate::extract::EXTRACTOR_VERSION - 1
        ));
        let r = scan(&store, &root);
        assert_eq!((r.unchanged, r.requeued), (2, 1), "{r:?}");
        let p = store.pending_meta(10, None).unwrap();
        assert_eq!((p.len(), p[0].rel_path.as_str()), (1, "a.jpg"));
    }

    /// Case-insensitive filesystems: a folder typed in another case must still match the scanned rel paths.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn sub_folder_typed_in_other_case_uses_on_disk_spelling() {
        use crate::store::FolderAdded;
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("Photos/2024/a.jpg"), b"a");
        touch(&t.path().join("other.jpg"), b"o");
        let (store, root) = setup(t.path());
        let sp = store.create_space("sub").unwrap();
        let got = store.add_folder(sp, &t.path().join("photos").join("2024")).unwrap();
        assert_eq!(
            got,
            FolderAdded::InsideExisting {
                root: root.id,
                sub_path: "Photos/2024".into()
            }
        );
        assert_eq!(
            store.add_folder(sp, &t.path().join("PHOTOS").join("2024")).unwrap(),
            FolderAdded::AlreadyInSpace
        );
        scan(&store, &root);
        let q = Query {
            space: Some(sp),
            ..Default::default()
        };
        let page = store.search(&q, Page { offset: 0, limit: 50 }).unwrap();
        assert_eq!(page.hits.len(), 1, "{page:?}");
        assert_eq!(page.hits[0].rel_path, "Photos/2024/a.jpg");
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn merge_with_child_typed_in_other_case_keeps_ids_and_deletes_nothing() {
        use crate::store::FolderAdded;
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("Sub/a.jpg"), b"a");
        touch(&t.path().join("b.jpg"), b"b");
        let store = SqliteStore::open_in_memory().unwrap();
        let sa = store.create_space("a").unwrap();
        let FolderAdded::NewRoot(child) = store.add_folder(sa, &t.path().join("sub")).unwrap() else {
            panic!()
        };
        let child_root = reload_id(&store, child);
        assert_eq!(scan(&store, &child_root).new, 1);
        let id = store.pending_meta(10, None).unwrap()[0].id;

        let sb = store.create_space("b").unwrap();
        let got = store.add_folder(sb, t.path()).unwrap();
        let FolderAdded::MergedChildren { root, .. } = got else {
            panic!("{got:?}")
        };
        let parent = reload_id(&store, root);
        let r = scan(&store, &parent);
        assert_eq!(
            (r.new, r.unchanged, r.deleted, r.deletions_withheld),
            (1, 1, 0, 0),
            "{r:?}"
        );
        assert_eq!(store.file_detail(id).unwrap().rel_path, "Sub/a.jpg");
        let folders = &store.list_spaces().unwrap()[0].folders;
        assert_eq!(folders[0].sub_path, "Sub");
        let q = Query {
            space: Some(sa),
            ..Default::default()
        };
        assert_eq!(store.search(&q, Page { offset: 0, limit: 50 }).unwrap().total, 1);
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn reload_id(store: &SqliteStore, id: RootId) -> Root {
        store.roots().unwrap().into_iter().find(|r| r.id == id).unwrap()
    }

    #[test]
    fn cancel_stops_without_deleting() {
        let t = tempfile::tempdir().unwrap();
        touch(&t.path().join("a.jpg"), b"a");
        touch(&t.path().join("b.jpg"), b"b");
        let (store, root) = setup(t.path());
        scan(&store, &root);
        fs::remove_file(t.path().join("a.jpg")).unwrap();
        let cancel = AtomicBool::new(true);
        let r = scan_root(
            &store,
            &root,
            &Config::default(),
            &ScanOptions::default(),
            &cancel,
            &|_| {},
        )
        .unwrap();
        assert!(!r.complete);
        assert_eq!(r.deleted, 0);
        assert_eq!(store.known_files(root.id).unwrap().len(), 2);
        assert_eq!(reload(&store, &root).status, RootStatus::Incomplete);
        cancel.store(false, Ordering::Relaxed);
        let r = scan_root(
            &store,
            &root,
            &Config::default(),
            &ScanOptions::default(),
            &cancel,
            &|_| {},
        )
        .unwrap();
        assert_eq!((r.deleted, r.complete), (1, true));
    }

    fn many(dir: &Path, n: usize) {
        for i in 0..n {
            touch(&dir.join(format!("f{i:03}.jpg")), b"x");
        }
    }

    #[test]
    fn emptied_root_withholds_deletions() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 3);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        for i in 0..3 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan(&store, &root);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (0, 3, false), "{r:?}");
        assert!(!r.errors.is_empty());
        assert_eq!(store.known_files(root.id).unwrap().len(), 3);
        assert_eq!(reload(&store, &root).status, RootStatus::Incomplete);
    }

    #[test]
    fn mass_deletion_is_withheld() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 120);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        for i in 0..80 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan(&store, &root);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (0, 80, false), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 120);
        assert_eq!(reload(&store, &root).status, RootStatus::Incomplete);
    }

    fn scan_allowing_mass_delete(store: &SqliteStore, root: &Root, up_to: u64) -> ScanReport {
        let opts = ScanOptions {
            allow_delete_up_to: Some(up_to),
        };
        scan_root(store, root, &Config::default(), &opts, &AtomicBool::new(false), &|_| {}).unwrap()
    }

    #[test]
    fn mass_deletion_is_applied_when_allowed() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 120);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        for i in 0..80 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan_allowing_mass_delete(&store, &root, 80);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (80, 0, true), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 40);
        assert_eq!(reload(&store, &root).status, RootStatus::Online);
    }

    #[test]
    fn empty_root_deletion_is_applied_when_allowed() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 3);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        for i in 0..3 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan_allowing_mass_delete(&store, &root, 3);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (3, 0, true), "{r:?}");
        assert!(store.known_files(root.id).unwrap().is_empty());
    }

    #[test]
    fn scanning_reports_seen_files() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 600);
        let (store, root) = setup(t.path());
        let values = std::cell::RefCell::new(Vec::new());
        let r = scan_root(
            &store,
            &root,
            &Config::default(),
            &ScanOptions::default(),
            &AtomicBool::new(false),
            &|n| values.borrow_mut().push(n),
        )
        .unwrap();
        assert_eq!(r.new, 600);
        let v = values.into_inner();
        assert_eq!(v.last(), Some(&600), "{v:?}");
        assert!(v.windows(2).all(|w| w[0] <= w[1]), "{v:?}");
        assert!(v.len() > 1, "{v:?}");
    }

    #[test]
    fn moderate_deletion_goes_through() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 120);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        for i in 0..10 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan(&store, &root);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (10, 0, true), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 110);
    }

    #[test]
    fn confirmation_only_covers_the_confirmed_number_of_files() {
        let t = tempfile::tempdir().unwrap();
        many(t.path(), 120);
        let (store, root) = setup(t.path());
        scan(&store, &root);
        // the user confirmed 80 missing files, but by the time the job runs, 100 are gone (the share went away)
        for i in 0..100 {
            fs::remove_file(t.path().join(format!("f{i:03}.jpg"))).unwrap();
        }
        let r = scan_allowing_mass_delete(&store, &root, 80);
        assert_eq!((r.deleted, r.deletions_withheld, r.complete), (0, 100, false), "{r:?}");
        assert_eq!(store.known_files(root.id).unwrap().len(), 120);
        // fewer than confirmed are gone: applied
        let r = scan_allowing_mass_delete(&store, &root, 100);
        assert_eq!((r.deleted, r.deletions_withheld), (100, 0), "{r:?}");
    }
}
