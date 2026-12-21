//! Phase 2: metadata pipeline.
//!
//! `run_index` locks each root, scans it (phase 1) and then extracts metadata for all pending files with a pool of
//! worker threads. Results are collected by one writer thread that saves them in batches. Progress is reported over
//! a bounded channel without ever blocking the pipeline (intermediate events are dropped when the receiver lags;
//! only the final `Finished` / `Cancelled` event is delivered reliably when the run returns `Ok`; when it returns
//! `Err`, the error is the signal and no final event is sent).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use crossbeam_channel::{RecvTimeoutError, Sender, bounded, unbounded};

use crate::config::Config;
use crate::extract::ffprobe::Tools;
use crate::extract::tool::ToolTimeout;
use crate::extract::{IO_ERROR_PREFIX, VANISHED_ERROR, extract_file, is_io_class};
use crate::index::scan::{ScanOptions, ScanReport, scan_root};
use crate::index::{emit, panic_message, root_gone};
use crate::model::{Extracted, Root, RootId, RootStatus};
use crate::store::{LOCK_TIMEOUT_SECS, PendingFile, Store};

/// Results per `save_extracted` call (and files fetched per round).
const BATCH: usize = 2000;
/// Maximum time results wait in memory before they are saved.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);
/// Interval of lock heartbeats.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
/// Minimum interval between `Extracting` events.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// Minimum interval between `Scanning` events.
const SCAN_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// How long the final event may wait for a receiver that does not read.
pub(crate) const FINAL_SEND_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub enum Progress {
    Scanning {
        root: RootId,
        seen: u64,
    },
    Scanned(ScanReport),
    /// `total` is the number of files known to be pending so far (it can grow while batches are fetched).
    Extracting {
        done: u64,
        total: u64,
        per_sec: f64,
    },
    Finished {
        extracted: u64,
        failed: u64,
    },
    Cancelled,
    /// Phase 3: thumbnails finished so far.
    Thumbnails {
        done: u64,
        per_sec: f64,
    },
    ThumbsFinished(crate::index::ThumbStats),
}

pub struct IndexJob {
    /// Empty = all roots.
    pub roots: Vec<RootId>,
    /// Lock holder id, see `holder_for`.
    pub holder: String,
    /// Apply deletions the mass-deletion guard of the scan would withhold, up to this many files per root (the
    /// number the user confirmed; see `ScanOptions::allow_delete_up_to`).
    pub allow_delete_up_to: Option<u64>,
}

/// id, size and mtime of the row when fetched, what extraction found (see `Store::save_extracted_if_unchanged`).
type ExtractResult = crate::store::StampedResult;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Lock holder id of this process: `{machine_id}:{pid}`.
pub fn holder_for(machine_id: &str) -> String {
    format!("{machine_id}:{}", std::process::id())
}

fn full_path(f: &PendingFile) -> PathBuf {
    let mut p = PathBuf::from(&f.root_path);
    p.extend(f.rel_path.split('/'));
    p
}

/// Error message for a failed extraction. I/O-class failures (an `io::Error` other than NotFound / bad content /
/// read limit, e.g. permission denied, network errors) get `IO_ERROR_PREFIX`, so the next successful scan retries
/// them; NotFound means the single file vanished; everything else is a content (parse) error.
fn classify_error(e: &anyhow::Error) -> String {
    let not_found = !e.chain().any(|c| c.is::<ToolTimeout>())
        && e.chain()
            .find_map(|c| c.downcast_ref::<std::io::Error>())
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound);
    if not_found {
        VANISHED_ERROR.to_string()
    } else if is_io_class(e) {
        format!("{IO_ERROR_PREFIX}{e:#}")
    } else {
        format!("{e:#}")
    }
}

fn extract_one(f: &PendingFile, tools: &Tools) -> Result<Extracted, String> {
    let path = full_path(f);
    match std::fs::metadata(&path) {
        Ok(_) => extract_file(&path, f.kind, tools).map_err(|e| classify_error(&e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(VANISHED_ERROR.to_string()),
        Err(e) => Err(format!("{IO_ERROR_PREFIX}cannot stat {}: {e}", path.display())),
    }
}

/// Extraction function used by the pipeline (a seam so tests can inject panics or cancellation).
pub(crate) type Extractor<'a> = &'a (dyn Fn(&PendingFile, &Tools) -> Result<Extracted, String> + Sync);

/// Runs scan + metadata extraction for the roots of `job`. Per-file errors (including extractor panics) are stored
/// with the file; the function only fails on store errors, scan errors or a lost lock. Roots locked by someone else
/// are skipped. If a root's directory becomes unreachable during extraction, its remaining files stay pending (no
/// errors are stored for them) and the root is set `Offline`; I/O-class per-file errors (`IO_ERROR_PREFIX`) are
/// retried after the next scan.
///
/// The holder id is `machine_id:pid` (`holder_for`), so locking is re-entrant within a process: the application must
/// run at most one
/// index job per process at a time.
pub fn run_index(
    store: Arc<dyn Store>,
    job: IndexJob,
    cfg: &Config,
    tools: &Tools,
    progress: Sender<Progress>,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    run_index_with(store, job, cfg, tools, progress, cancel, &extract_one)
}

pub(crate) fn run_index_with(
    store: Arc<dyn Store>,
    job: IndexJob,
    cfg: &Config,
    tools: &Tools,
    progress: Sender<Progress>,
    cancel: Arc<AtomicBool>,
    extractor: Extractor<'_>,
) -> anyhow::Result<()> {
    let hooks = Hooks {
        heartbeat_interval: HEARTBEAT_INTERVAL,
        lost_after: Duration::from_secs(LOCK_TIMEOUT_SECS as u64 - 60),
        on_lost: &|_| {},
        on_heartbeat_error: &|root, e| log::warn!("heartbeat for root {root} failed, will retry: {e:#}"),
    };
    run_index_inner(store, job, cfg, tools, progress, cancel, extractor, &hooks)
}

/// Observation points of the lock heartbeat (tests use them to synchronize deterministically).
pub(crate) struct Hooks<'a> {
    pub heartbeat_interval: Duration,
    /// A root counts as lost once this long has passed since its last successful heartbeat (or the lock acquisition)
    /// while heartbeats keep failing. Default 240 s: checked once per interval (60 s), so the root is given up at
    /// about 240-300 s, i.e. no later than the 300 s server-side expiry (plus the duration of one slow call).
    pub lost_after: Duration,
    /// Called once when the lock of a root is found lost (heartbeat says "not held" or `lost_after` ran out).
    pub on_lost: &'a (dyn Fn(RootId) + Sync),
    /// Called for every transient heartbeat failure (the heartbeat is retried on the next tick).
    pub on_heartbeat_error: &'a (dyn Fn(RootId, &anyhow::Error) + Sync),
}

#[allow(clippy::too_many_arguments)]
fn run_index_inner(
    store: Arc<dyn Store>,
    job: IndexJob,
    cfg: &Config,
    tools: &Tools,
    progress: Sender<Progress>,
    cancel: Arc<AtomicBool>,
    extractor: Extractor<'_>,
    hooks: &Hooks<'_>,
) -> anyhow::Result<()> {
    let holder = job.holder.clone();
    let roots: Vec<Root> = store
        .roots()?
        .into_iter()
        .filter(|r| job.roots.is_empty() || job.roots.contains(&r.id))
        .collect();

    let mut locked = Vec::new();
    for r in roots {
        match store.try_lock_root(r.id, &holder) {
            Ok(true) => locked.push(r),
            Ok(false) => {} // somebody else is indexing this root
            Err(e) => {
                unlock_all(&*store, &locked, &holder);
                return Err(e);
            }
        }
    }

    // One heartbeat thread for the whole locked period (scan + extraction). An explicit "not held" answer means the
    // lock was lost (the root is then skipped from further processing). A failing heartbeat (e.g. database busy) is
    // reported and retried on the next tick; the root counts as lost once `lost_after` has passed since the last
    // successful heartbeat (or lock acquisition).
    let lost: Mutex<HashSet<RootId>> = Mutex::new(HashSet::new());
    let unreachable: Mutex<HashSet<RootId>> = Mutex::new(HashSet::new());
    let result = std::thread::scope(|scope| {
        let (stop_tx, stop_rx) = bounded::<()>(0);
        {
            let (lost, locked, store, holder) = (&lost, &locked, &store, &holder);
            scope.spawn(move || {
                // Start of the last successful heartbeat per root (seeded with the lock acquisition). The server
                // stamps the lock somewhere inside the call, so the time before the call is the safe reference.
                let mut last_ok: HashMap<RootId, Instant> = locked.iter().map(|r| (r.id, Instant::now())).collect();
                while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(hooks.heartbeat_interval) {
                    for r in locked {
                        if lost.lock().unwrap_or_else(|e| e.into_inner()).contains(&r.id) {
                            continue;
                        }
                        let started = Instant::now();
                        let is_lost = match store.heartbeat(r.id, holder) {
                            Ok(true) => {
                                last_ok.insert(r.id, started);
                                false
                            }
                            Ok(false) => true,
                            Err(e) => {
                                (hooks.on_heartbeat_error)(r.id, &e);
                                last_ok.get(&r.id).is_none_or(|t| t.elapsed() > hooks.lost_after)
                            }
                        };
                        if is_lost {
                            lost.lock().unwrap_or_else(|e| e.into_inner()).insert(r.id);
                            (hooks.on_lost)(r.id);
                        }
                    }
                }
            });
        }
        let ctx = Ctx {
            store: &store,
            cfg,
            allow_delete_up_to: job.allow_delete_up_to,
            tools,
            progress: &progress,
            cancel: &cancel,
            extractor,
            lost: &lost,
            unreachable: &unreachable,
        };
        let r = run_locked(&ctx, &locked);
        drop(stop_tx);
        r
    });
    unlock_all(&*store, &locked, &holder);
    let final_event = match &result {
        Ok(Outcome::Cancelled) => Some(Progress::Cancelled),
        Ok(Outcome::Done { extracted, failed }) => Some(Progress::Finished {
            extracted: *extracted,
            failed: *failed,
        }),
        Err(_) => None,
    };
    if let Some(ev) = final_event {
        let _ = progress.send_timeout(ev, FINAL_SEND_TIMEOUT);
    }
    result.map(|_| ())
}

/// Startup cleanup after a crash: every root left in status `Indexing` whose lock can be taken (nobody is indexing
/// it) is set `Incomplete`; the lock is released again at once. Roots locked by a live holder stay unchanged.
/// Returns the roots that were reset.
pub fn reset_interrupted(store: &dyn Store, holder: &str) -> anyhow::Result<Vec<RootId>> {
    let mut reset = Vec::new();
    for r in store.roots()?.into_iter().filter(|r| r.status == RootStatus::Indexing) {
        if !store.try_lock_root(r.id, holder)? {
            continue;
        }
        let result = store.set_root_status(r.id, RootStatus::Incomplete, None);
        let _ = store.unlock_root(r.id, holder);
        result?;
        reset.push(r.id);
    }
    Ok(reset)
}

fn unlock_all(store: &dyn Store, roots: &[Root], holder: &str) {
    for r in roots {
        let _ = store.unlock_root(r.id, holder);
    }
}

enum Outcome {
    Done { extracted: u64, failed: u64 },
    Cancelled,
}

struct Ctx<'a> {
    store: &'a Arc<dyn Store>,
    cfg: &'a Config,
    allow_delete_up_to: Option<u64>,
    tools: &'a Tools,
    progress: &'a Sender<Progress>,
    cancel: &'a AtomicBool,
    extractor: Extractor<'a>,
    lost: &'a Mutex<HashSet<RootId>>,
    /// Roots whose directory stopped being reachable during extraction (share unmounted, NAS offline).
    unreachable: &'a Mutex<HashSet<RootId>>,
}

impl Ctx<'_> {
    fn is_lost(&self, root: RootId) -> bool {
        self.lost.lock().unwrap_or_else(|e| e.into_inner()).contains(&root)
    }
    fn is_unreachable(&self, root: RootId) -> bool {
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&root)
    }
    /// Files of lost or unreachable roots are not processed any more (they stay pending).
    fn skip(&self, root: RootId) -> bool {
        self.is_lost(root) || self.is_unreachable(root)
    }
    /// After a failed extraction: if the root directory itself is gone, marks the root unreachable and returns true
    /// (the result must then be dropped, so no error is stored for a file that may be perfectly fine).
    fn root_is_gone(&self, f: &PendingFile) -> bool {
        if self.is_unreachable(f.root_id) {
            return true;
        }
        if !root_gone(&f.root_path) {
            return false;
        }
        self.unreachable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(f.root_id);
        true
    }
}

fn run_locked(ctx: &Ctx<'_>, locked: &[Root]) -> anyhow::Result<Outcome> {
    let (store, cancel, progress) = (ctx.store, ctx.cancel, ctx.progress);
    // Phase 1: scan.
    let mut reports: Vec<ScanReport> = Vec::new();
    let mut first_err: Option<anyhow::Error> = None;
    for root in locked {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if ctx.is_lost(root.id) {
            continue;
        }
        emit(progress, Progress::Scanning { root: root.id, seen: 0 });
        let opts = ScanOptions {
            allow_delete_up_to: ctx.allow_delete_up_to,
        };
        // Throttled: the first call goes through, then at most one event per `SCAN_PROGRESS_INTERVAL`; the last
        // count is delivered by `Scanned`.
        let last_sent = Cell::new(None::<Instant>);
        let on_seen = |seen: u64| {
            if last_sent.get().is_none_or(|t| t.elapsed() >= SCAN_PROGRESS_INTERVAL) {
                last_sent.set(Some(Instant::now()));
                emit(progress, Progress::Scanning { root: root.id, seen });
            }
        };
        match scan_root(&**store, root, ctx.cfg, &opts, cancel, &on_seen) {
            Ok(rep) => {
                emit(progress, Progress::Scanned(rep.clone()));
                reports.push(rep);
            }
            Err(e) => {
                first_err.get_or_insert(e.context(format!("scan of {} failed", root.path)));
            }
        }
    }

    // Phase 2: metadata for the roots that were scanned and are reachable.
    let ready: HashSet<RootId> = reports.iter().filter(|r| r.reachable).map(|r| r.root).collect();
    let mut stats = Stats::default();
    let mut phase2 = Ok(());
    if !cancel.load(Ordering::Relaxed) {
        phase2 = extract_pending(ctx, &ready, &mut stats);
    }
    let cancelled = cancel.load(Ordering::Relaxed);

    // Restore root status and counts. The lock holder decides the status of its roots: reachability is checked
    // again here (the extraction may not have touched the disk after the root went away; another process, e.g. the
    // thumbnail phase, may have noticed it but must not change the status of a locked root).
    let mut lost_roots = Vec::new();
    for rep in reports.iter().filter(|r| r.reachable) {
        let lost = ctx.is_lost(rep.root);
        if lost {
            lost_roots.push(rep.root);
        }
        let gone_now = || {
            locked
                .iter()
                .find(|r| r.id == rep.root)
                .is_some_and(|r| root_gone(&r.path))
        };
        let (status, at) = if lost {
            (RootStatus::Incomplete, None)
        } else if ctx.is_unreachable(rep.root) || gone_now() {
            (RootStatus::Offline, None)
        } else if rep.complete && !cancelled && phase2.is_ok() {
            (RootStatus::Online, Some(now_secs()))
        } else {
            (RootStatus::Incomplete, None)
        };
        store.set_root_status(rep.root, status, at)?;
        store.update_root_count(rep.root)?;
    }

    phase2?;
    if let Some(e) = first_err {
        return Err(e);
    }
    if !lost_roots.is_empty() {
        anyhow::bail!("index lock lost for root(s) {lost_roots:?}; their remaining files were skipped");
    }
    Ok(if cancelled {
        Outcome::Cancelled
    } else {
        Outcome::Done {
            extracted: stats.extracted,
            failed: stats.failed,
        }
    })
}

#[derive(Default)]
struct Stats {
    extracted: u64,
    failed: u64,
}

fn extract_pending(ctx: &Ctx<'_>, ready: &HashSet<RootId>, stats: &mut Stats) -> anyhow::Result<()> {
    let (store, cancel, progress, tools, extractor) = (ctx.store, ctx.cancel, ctx.progress, ctx.tools, ctx.extractor);
    let started = Instant::now();
    let mut last_progress: Option<Instant> = None;
    let workers = ctx.cfg.meta_workers.max(1);
    let mut done = 0u64;

    while !cancel.load(Ordering::Relaxed) {
        // Only this job's roots, minus those lost or gone meanwhile (their files stay pending, so the loop ends).
        let mut active: Vec<RootId> = ready.iter().copied().filter(|r| !ctx.skip(*r)).collect();
        active.sort_unstable();
        if active.is_empty() {
            break;
        }
        let batch = store.pending_meta(BATCH, Some(&active))?;
        if batch.is_empty() {
            break;
        }
        let total = done + batch.len() as u64;

        let (job_tx, job_rx) = unbounded::<PendingFile>();
        let (res_tx, res_rx) = unbounded::<ExtractResult>();
        for f in batch {
            let _ = job_tx.send(f);
        }
        drop(job_tx);
        let abort = AtomicBool::new(false);

        let writer_result: anyhow::Result<()> = std::thread::scope(|scope| {
            for _ in 0..workers {
                let (job_rx, res_tx) = (job_rx.clone(), res_tx.clone());
                let abort = &abort;
                scope.spawn(move || {
                    for f in job_rx.iter() {
                        if cancel.load(Ordering::Relaxed) || abort.load(Ordering::Relaxed) || ctx.skip(f.root_id) {
                            continue; // stays pending
                        }
                        let res = std::panic::catch_unwind(AssertUnwindSafe(|| extractor(&f, tools)))
                            .unwrap_or_else(|p| Err(format!("extractor panicked: {}", panic_message(&*p))));
                        if res.is_err() && ctx.root_is_gone(&f) {
                            continue; // root unreachable: stays pending, no error is stored
                        }
                        let _ = res_tx.send((f.id, f.size, f.mtime, res));
                    }
                });
            }
            drop(res_tx);

            // Writer: runs on the calling thread of this scope.
            let mut buf: Vec<ExtractResult> = Vec::new();
            let mut last_flush = Instant::now();
            let mut outcome = Ok(());
            loop {
                match res_rx.recv_timeout(FLUSH_INTERVAL) {
                    Ok(r) => {
                        buf.push(r);
                        done += 1;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if outcome.is_ok()
                    && (buf.len() >= BATCH || (!buf.is_empty() && last_flush.elapsed() >= FLUSH_INTERVAL))
                {
                    outcome = flush(&**store, &mut buf, stats);
                    last_flush = Instant::now();
                    if outcome.is_err() {
                        abort.store(true, Ordering::Relaxed);
                    }
                }
                if last_progress.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    let per_sec = done as f64 / started.elapsed().as_secs_f64().max(0.001);
                    emit(progress, Progress::Extracting { done, total, per_sec });
                    last_progress = Some(Instant::now());
                }
            }
            if outcome.is_ok() {
                outcome = flush(&**store, &mut buf, stats);
            }
            outcome
        });
        writer_result.context("saving extracted metadata")?;

        let per_sec = done as f64 / started.elapsed().as_secs_f64().max(0.001);
        emit(progress, Progress::Extracting { done, total, per_sec });
    }
    Ok(())
}

fn flush(store: &dyn Store, buf: &mut Vec<ExtractResult>, stats: &mut Stats) -> anyhow::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    store.save_extracted_if_unchanged(buf)?;
    for (.., r) in buf.iter() {
        if r.is_ok() {
            stats.extracted += 1;
        } else {
            stats.failed += 1;
        }
    }
    buf.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileId, FileKind, Space, SpaceId};
    use crate::query::{Facet, Page, Query, SearchPage};
    use crate::store::{FileDetail, FolderAdded, ScannedFile, SqliteStore};
    use deepdive_testkit::tiny_jpeg;
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, AtomicUsize};

    fn tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(5),
        }
    }

    /// `n` JPEGs directly in `dir`, which is added as the only root.
    fn fixture_at(dir: &Path, n: usize) -> Arc<SqliteStore> {
        std::fs::create_dir_all(dir).unwrap();
        for i in 0..n {
            std::fs::write(dir.join(format!("f{i:04}.jpg")), tiny_jpeg()).unwrap();
        }
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let space = store.create_space("s").unwrap();
        store.add_folder(space, dir).unwrap();
        store
    }

    fn fixture(n: usize) -> (tempfile::TempDir, Arc<SqliteStore>) {
        let t = tempfile::tempdir().unwrap();
        let store = fixture_at(t.path(), n);
        (t, store)
    }

    fn status(store: &dyn Store) -> RootStatus {
        store.roots().unwrap().remove(0).status
    }

    fn errors(store: &SqliteStore) -> SearchPage {
        let q = Query {
            only_errors: true,
            ..Query::default()
        };
        store.search(&q, Page { offset: 0, limit: 100 }).unwrap()
    }

    const TEST_HOLDER: &str = "test-machine:1";

    fn quiet_hooks(hb: Duration) -> Hooks<'static> {
        Hooks {
            heartbeat_interval: hb,
            lost_after: Duration::from_secs(240),
            on_lost: &|_| {},
            on_heartbeat_error: &|_, _| {},
        }
    }

    #[test]
    fn reset_interrupted_marks_unlocked_indexing_roots_incomplete() {
        let t = tempfile::tempdir().unwrap();
        let (da, db) = (t.path().join("a"), t.path().join("b"));
        std::fs::create_dir_all(&da).unwrap();
        std::fs::create_dir_all(&db).unwrap();
        let store = SqliteStore::open_in_memory().unwrap();
        let space = store.create_space("s").unwrap();
        store.add_folder(space, &da).unwrap();
        store.add_folder(space, &db).unwrap();
        let roots = store.roots().unwrap();
        let (a, b) = (roots[0].id, roots[1].id);
        store.set_root_status(a, RootStatus::Indexing, None).unwrap();
        store.set_root_status(b, RootStatus::Indexing, None).unwrap();
        assert!(store.try_lock_root(b, "other:1").unwrap());

        assert_eq!(reset_interrupted(&store, "me:2").unwrap(), vec![a]);
        let status_of = |id| store.roots().unwrap().into_iter().find(|r| r.id == id).unwrap().status;
        assert_eq!(status_of(a), RootStatus::Incomplete);
        assert_eq!(status_of(b), RootStatus::Indexing);
        assert!(store.try_lock_root(a, "x").unwrap(), "lock of A must be released");
    }

    fn go_with(
        store: Arc<dyn Store>,
        cancel: &Arc<AtomicBool>,
        ex: Extractor<'_>,
        hooks: &Hooks<'_>,
    ) -> (anyhow::Result<()>, Vec<Progress>) {
        let (tx, rx) = unbounded();
        let cfg = Config {
            meta_workers: 1,
            ..Config::default()
        };
        let r = run_index_inner(
            store,
            IndexJob {
                roots: vec![],
                holder: TEST_HOLDER.into(),
                allow_delete_up_to: None,
            },
            &cfg,
            &tools(),
            tx,
            cancel.clone(),
            ex,
            hooks,
        );
        (r, rx.try_iter().collect())
    }

    fn go(
        store: &Arc<SqliteStore>,
        cancel: &Arc<AtomicBool>,
        ex: Extractor<'_>,
        hb: Duration,
    ) -> (anyhow::Result<()>, Vec<Progress>) {
        go_with(store.clone(), cancel, ex, &quiet_hooks(hb))
    }

    fn real(f: &PendingFile, t: &Tools) -> Result<Extracted, String> {
        extract_one(f, t)
    }

    /// Polls `cond` for up to 10 s (synchronization with another thread, not a timing assumption).
    fn wait_until(cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "condition not reached within 10 s"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn vanished_file_yields_error() {
        let t = tempfile::tempdir().unwrap();
        let f = PendingFile {
            id: 1,
            root_id: 1,
            root_path: t.path().to_string_lossy().into_owned(),
            rel_path: "sub/gone.jpg".into(),
            kind: FileKind::Image,
            size: 0,
            mtime: 0,
        };
        assert_eq!(extract_one(&f, &tools()).unwrap_err(), VANISHED_ERROR);
    }

    #[test]
    fn io_class_errors_are_prefixed_parse_errors_are_not() {
        use std::io::{Error, ErrorKind};
        let io = |k: ErrorKind| anyhow::Error::new(Error::new(k, "x")).context("cannot open a.jpg");
        let msg = classify_error(&io(ErrorKind::PermissionDenied));
        assert!(
            msg.starts_with(IO_ERROR_PREFIX) && msg.contains("cannot open a.jpg"),
            "{msg}"
        );
        assert!(classify_error(&io(ErrorKind::ConnectionReset)).starts_with(IO_ERROR_PREFIX));
        assert_eq!(classify_error(&io(ErrorKind::NotFound)), VANISHED_ERROR);
        for k in [ErrorKind::UnexpectedEof, ErrorKind::InvalidData, ErrorKind::Other] {
            assert!(!classify_error(&io(k)).starts_with(IO_ERROR_PREFIX), "{k:?}");
        }
        assert_eq!(classify_error(&anyhow::anyhow!("not a JPEG")), "not a JPEG");
    }

    #[test]
    fn tool_timeout_is_io_class() {
        let e = anyhow::Error::new(ToolTimeout {
            tool: "ffprobe".into(),
            after: Duration::from_secs(1),
        })
        .context("ffprobe");
        assert!(classify_error(&e).starts_with(IO_ERROR_PREFIX));
    }

    #[test]
    fn ffprobe_timeout_from_extract_file_is_io_class() {
        let d = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let (script, body) = ("fake.bat", "@echo off\r\nping -n 30 127.0.0.1 >nul 2>nul\r\n");
        #[cfg(not(windows))]
        let (script, body) = ("slow.sh", "#!/bin/sh\nsleep 30\n");
        let exe = d.path().join(script);
        std::fs::write(&exe, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(d.path().join("v.mkv"), b"garbage").unwrap();
        let t = Tools {
            ffprobe: Some(exe),
            ffmpeg: None,
            timeout: Duration::from_millis(300),
        };
        let f = PendingFile {
            id: 1,
            root_id: 1,
            root_path: d.path().to_string_lossy().into_owned(),
            rel_path: "v.mkv".into(),
            kind: FileKind::Video,
            size: 0,
            mtime: 0,
        };
        let msg = extract_one(&f, &t).unwrap_err();
        assert!(msg.starts_with(IO_ERROR_PREFIX) && msg.contains("timed out"), "{msg}");
    }

    #[test]
    fn mount_gap_is_repaired_on_next_run() {
        let (_t, store) = fixture(3);
        let (r, _) = go(&store, &Arc::new(AtomicBool::new(false)), &real, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(errors(&store).total, 0);
        // the share hiccups: the extractor reports one file as vanished although it is still there
        store.exec_for_test("UPDATE file SET meta_state = 0 WHERE rel_path = 'f0001.jpg'");
        let ex = |f: &PendingFile, t: &Tools| {
            if f.rel_path == "f0001.jpg" {
                return Err(VANISHED_ERROR.to_string());
            }
            real(f, t)
        };
        let (r, _) = go(&store, &Arc::new(AtomicBool::new(false)), &ex, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(errors(&store).total, 1);
        let (r, _) = go(&store, &Arc::new(AtomicBool::new(false)), &real, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(errors(&store).total, 0);
        assert!(store.pending_meta(10, None).unwrap().is_empty());
    }

    #[test]
    fn extractor_panic_becomes_file_error_and_releases_lock() {
        let (_t, store) = fixture(5);
        let ex = |f: &PendingFile, t: &Tools| {
            if f.rel_path == "f0002.jpg" {
                panic!("boom");
            }
            real(f, t)
        };
        let (r, ev) = go(&store, &Arc::new(AtomicBool::new(false)), &ex, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 4,
                failed: 1
            })
        );
        assert_eq!(status(&*store), RootStatus::Online);
        let root = store.roots().unwrap().remove(0).id;
        assert!(store.try_lock_root(root, "other:1").unwrap(), "lock must be released");
        let hit = &errors(&store).hits[0];
        let err = store.file_detail(hit.id).unwrap().error.unwrap();
        assert!(err.contains("extractor panicked: boom"), "{err}");
    }

    #[test]
    fn cancel_mid_run_is_deterministic_and_resumable() {
        let (_t, store) = fixture(1200);
        let cancel = Arc::new(AtomicBool::new(false));
        let calls = AtomicUsize::new(0);
        let c2 = cancel.clone();
        let ex = |f: &PendingFile, t: &Tools| {
            if calls.fetch_add(1, Ordering::SeqCst) + 1 == 600 {
                c2.store(true, Ordering::SeqCst);
            }
            real(f, t)
        };
        let (r, ev) = go(&store, &cancel, &ex, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(ev.last(), Some(&Progress::Cancelled));
        assert_eq!(status(&*store), RootStatus::Incomplete);
        let pending = store.pending_meta(5000, None).unwrap().len();
        assert!((500..1200).contains(&(1200 - pending)), "saved {}", 1200 - pending);
        assert_eq!(pending, 600);

        let (r, ev) = go(&store, &Arc::new(AtomicBool::new(false)), &real, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 600,
                failed: 0
            })
        );
        assert_eq!(status(&*store), RootStatus::Online);
        assert!(store.pending_meta(10, None).unwrap().is_empty());
    }

    #[test]
    fn lost_lock_stops_processing_the_root() {
        let (_t, store) = fixture(30);
        let root = store.roots().unwrap().remove(0).id;
        let st = store.clone();
        let first = AtomicBool::new(true);
        let noticed = AtomicBool::new(false);
        let ex = |f: &PendingFile, t: &Tools| {
            if first.swap(false, Ordering::SeqCst) {
                // Steal the lock, then block until the heartbeat thread has observed the loss.
                st.unlock_root(root, TEST_HOLDER).unwrap();
                assert!(st.try_lock_root(root, "other:1").unwrap());
                wait_until(|| noticed.load(Ordering::SeqCst));
            }
            real(f, t)
        };
        let on_lost = |r: RootId| {
            assert_eq!(r, root);
            noticed.store(true, Ordering::SeqCst);
        };
        let hooks = Hooks {
            heartbeat_interval: Duration::from_millis(1),
            lost_after: Duration::from_secs(240),
            on_lost: &on_lost,
            on_heartbeat_error: &|_, _| {},
        };
        let (r, _ev) = go_with(store.clone(), &Arc::new(AtomicBool::new(false)), &ex, &hooks);
        let err = r.unwrap_err().to_string();
        assert!(err.contains("lock lost"), "{err}");
        assert_eq!(status(&*store), RootStatus::Incomplete);
        assert_eq!(store.pending_meta(100, None).unwrap().len(), 29);
    }

    #[test]
    fn io_error_leaves_the_file_retryable() {
        let (_t, store) = fixture(5);
        let ex = |f: &PendingFile, t: &Tools| {
            if f.rel_path == "f0002.jpg" {
                return Err(format!(
                    "{IO_ERROR_PREFIX}read failed: the network name is no longer available"
                ));
            }
            real(f, t)
        };
        let (r, ev) = go(&store, &Arc::new(AtomicBool::new(false)), &ex, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 4,
                failed: 1
            })
        );
        // The next run's scan re-queues the (unchanged) file and extracts it.
        let (r, ev) = go(&store, &Arc::new(AtomicBool::new(false)), &real, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 1,
                failed: 0
            })
        );
        assert_eq!(errors(&store).total, 0);
        assert_eq!(status(&*store), RootStatus::Online);
    }

    #[test]
    fn root_removed_mid_run_writes_no_errors() {
        let t = tempfile::tempdir().unwrap();
        let nas = t.path().join("nas");
        let store = fixture_at(&nas, 30);
        let first = AtomicBool::new(true);
        let ex = |f: &PendingFile, tl: &Tools| {
            if first.swap(false, Ordering::SeqCst) {
                std::fs::rename(&nas, t.path().join("unmounted")).unwrap(); // the share goes away
            }
            real(f, tl)
        };
        let (r, ev) = go(&store, &Arc::new(AtomicBool::new(false)), &ex, HEARTBEAT_INTERVAL);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 0,
                failed: 0
            })
        );
        assert_eq!(errors(&store).total, 0, "no error rows for an unreachable root");
        assert_eq!(status(&*store), RootStatus::Offline);
        let root = store.roots().unwrap()[0].id;
        store.set_root_status(root, RootStatus::Online, None).unwrap();
        assert_eq!(
            store.pending_meta(100, None).unwrap().len(),
            30,
            "all files stay pending"
        );
    }

    /// Delegates everything to SQLite, except that heartbeats fail transiently (e.g. SQLITE_BUSY).
    struct BusyHeartbeat {
        inner: Arc<SqliteStore>,
        calls: AtomicU64,
        /// 0: every heartbeat fails; n: every n-th heartbeat succeeds (delegates to the real store).
        ok_every: u64,
    }

    impl Store for BusyHeartbeat {
        fn heartbeat(&self, root: RootId, holder: &str) -> anyhow::Result<bool> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.ok_every > 0 && n.is_multiple_of(self.ok_every) {
                return self.inner.heartbeat(root, holder);
            }
            anyhow::bail!("database is locked")
        }
        fn create_space(&self, name: &str) -> anyhow::Result<SpaceId> {
            self.inner.create_space(name)
        }
        fn rename_space(&self, id: SpaceId, name: &str) -> anyhow::Result<()> {
            self.inner.rename_space(id, name)
        }
        fn delete_space(&self, id: SpaceId) -> anyhow::Result<Vec<RootId>> {
            self.inner.delete_space(id)
        }
        fn list_spaces(&self) -> anyhow::Result<Vec<Space>> {
            self.inner.list_spaces()
        }
        fn add_folder(&self, space: SpaceId, path: &Path) -> anyhow::Result<FolderAdded> {
            self.inner.add_folder(space, path)
        }
        fn remove_folder(&self, space: SpaceId, root: RootId, sub_path: &str) -> anyhow::Result<Vec<RootId>> {
            self.inner.remove_folder(space, root, sub_path)
        }
        fn delete_root(&self, root: RootId) -> anyhow::Result<()> {
            self.inner.delete_root(root)
        }
        fn roots(&self) -> anyhow::Result<Vec<Root>> {
            self.inner.roots()
        }
        fn relocate_root(&self, root: RootId, new_path: &Path) -> anyhow::Result<()> {
            self.inner.relocate_root(root, new_path)
        }
        fn set_root_status(&self, root: RootId, status: RootStatus, at: Option<i64>) -> anyhow::Result<()> {
            self.inner.set_root_status(root, status, at)
        }
        fn instance_id(&self) -> anyhow::Result<String> {
            self.inner.instance_id()
        }
        fn set_offline_if_unlocked(&self, root: RootId) -> anyhow::Result<bool> {
            self.inner.set_offline_if_unlocked(root)
        }
        fn try_lock_root(&self, root: RootId, holder: &str) -> anyhow::Result<bool> {
            self.inner.try_lock_root(root, holder)
        }
        fn unlock_root(&self, root: RootId, holder: &str) -> anyhow::Result<()> {
            self.inner.unlock_root(root, holder)
        }
        fn known_files(&self, root: RootId) -> anyhow::Result<HashMap<String, (u64, i64)>> {
            self.inner.known_files(root)
        }
        fn upsert_scanned(&self, root: RootId, files: &[ScannedFile]) -> anyhow::Result<()> {
            self.inner.upsert_scanned(root, files)
        }
        fn delete_files(&self, root: RootId, rel_paths: &[String]) -> anyhow::Result<()> {
            self.inner.delete_files(root, rel_paths)
        }
        fn requeue_stale(&self, root: RootId) -> anyhow::Result<u64> {
            self.inner.requeue_stale(root)
        }
        fn pending_meta(&self, limit: usize, roots: Option<&[RootId]>) -> anyhow::Result<Vec<PendingFile>> {
            self.inner.pending_meta(limit, roots)
        }
        fn save_extracted(&self, results: &[(FileId, Result<Extracted, String>)]) -> anyhow::Result<()> {
            self.inner.save_extracted(results)
        }
        fn save_extracted_if_unchanged(&self, results: &[crate::store::StampedResult]) -> anyhow::Result<()> {
            self.inner.save_extracted_if_unchanged(results)
        }
        fn save_edited(&self, id: FileId, size: u64, mtime: i64, ex: &Extracted) -> anyhow::Result<()> {
            self.inner.save_edited(id, size, mtime, ex)
        }
        fn pending_thumbs(
            &self,
            after: FileId,
            limit: usize,
            roots: Option<&[RootId]>,
        ) -> anyhow::Result<Vec<crate::store::PendingThumb>> {
            self.inner.pending_thumbs(after, limit, roots)
        }
        fn save_thumbs(&self, results: &[crate::store::ThumbResult]) -> anyhow::Result<u64> {
            self.inner.save_thumbs(results)
        }
        fn thumbnail(&self, id: FileId) -> anyhow::Result<Option<crate::model::Thumb>> {
            self.inner.thumbnail(id)
        }
        fn requeue_thumbs_none(&self) -> anyhow::Result<u64> {
            self.inner.requeue_thumbs_none()
        }
        fn stats(&self) -> anyhow::Result<crate::store::IndexStats> {
            self.inner.stats()
        }
        fn subfolders(&self, root: RootId, parent: &str) -> anyhow::Result<Vec<crate::store::SubFolder>> {
            self.inner.subfolders(root, parent)
        }
        fn file_detail(&self, id: FileId) -> anyhow::Result<FileDetail> {
            self.inner.file_detail(id)
        }
        fn update_root_count(&self, root: RootId) -> anyhow::Result<()> {
            self.inner.update_root_count(root)
        }
        fn set_mark(&self, id: FileId, mark: crate::model::Mark) -> anyhow::Result<()> {
            self.inner.set_mark(id, mark)
        }
        fn search(&self, q: &Query, page: Page) -> anyhow::Result<SearchPage> {
            self.inner.search(q, page)
        }
        fn hit_refs(&self, q: &Query) -> anyhow::Result<Vec<crate::query::HitRef>> {
            self.inner.hit_refs(q)
        }
        fn facet(&self, q: &Query, facet: Facet, limit: usize) -> anyhow::Result<Vec<(String, u64)>> {
            self.inner.facet(q, facet, limit)
        }
        fn map_clusters(
            &self,
            q: &Query,
            area: &crate::query::MapRequest,
        ) -> anyhow::Result<Vec<crate::query::MapCluster>> {
            self.inner.map_clusters(q, area)
        }
        fn save_search(&self, name: &str, q: &Query) -> anyhow::Result<i64> {
            self.inner.save_search(name, q)
        }
        fn saved_searches(&self) -> anyhow::Result<Vec<(i64, String, Query)>> {
            self.inner.saved_searches()
        }
        fn export_table(
            &self,
            t: &crate::store::TableSpec,
            batch: usize,
            sink: &mut dyn FnMut(Vec<crate::store::Row>) -> anyhow::Result<()>,
        ) -> anyhow::Result<u64> {
            self.inner.export_table(t, batch, sink)
        }
        fn import_rows(&self, t: &crate::store::TableSpec, rows: &[crate::store::Row]) -> anyhow::Result<()> {
            self.inner.import_rows(t, rows)
        }
        fn count_rows(&self, t: &crate::store::TableSpec) -> anyhow::Result<u64> {
            self.inner.count_rows(t)
        }
        fn is_empty(&self) -> anyhow::Result<bool> {
            self.inner.is_empty()
        }
        fn has_active_locks(&self) -> anyhow::Result<bool> {
            self.inner.has_active_locks()
        }
        fn clear_all(&self) -> anyhow::Result<()> {
            self.inner.clear_all()
        }
        fn finish_import(&self) -> anyhow::Result<()> {
            self.inner.finish_import()
        }
        fn delete_saved_search(&self, id: i64) -> anyhow::Result<()> {
            self.inner.delete_saved_search(id)
        }
    }

    #[test]
    fn transient_heartbeat_errors_do_not_lose_the_lock() {
        let (_t, inner) = fixture(5);
        let store = Arc::new(BusyHeartbeat {
            inner,
            calls: AtomicU64::new(0),
            ok_every: 0,
        });
        let reported = AtomicU64::new(0);
        let first = AtomicBool::new(true);
        let ex = |f: &PendingFile, t: &Tools| {
            if first.swap(false, Ordering::SeqCst) {
                // Block until several heartbeats have failed (and been reported) during extraction.
                wait_until(|| reported.load(Ordering::SeqCst) >= 3);
            }
            real(f, t)
        };
        let on_error = |_: RootId, _: &anyhow::Error| {
            reported.fetch_add(1, Ordering::SeqCst);
        };
        let hooks = Hooks {
            heartbeat_interval: Duration::from_millis(1),
            lost_after: Duration::from_secs(240),
            on_lost: &|r| panic!("root {r} must not be considered lost"),
            on_heartbeat_error: &on_error,
        };
        let (r, ev) = go_with(store.clone(), &Arc::new(AtomicBool::new(false)), &ex, &hooks);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 5,
                failed: 0
            })
        );
        assert!(store.calls.load(Ordering::SeqCst) >= 3);
        assert_eq!(status(&*store), RootStatus::Online);
    }

    #[test]
    fn heartbeat_failing_longer_than_lost_after_counts_as_lost() {
        let (_t, inner) = fixture(30);
        let root = inner.roots().unwrap().remove(0).id;
        let store = Arc::new(BusyHeartbeat {
            inner,
            calls: AtomicU64::new(0),
            ok_every: 0,
        });
        let noticed = AtomicBool::new(false);
        let first = AtomicBool::new(true);
        let ex = |f: &PendingFile, t: &Tools| {
            if first.swap(false, Ordering::SeqCst) {
                // Slow extractor: block until the heartbeat thread has given the root up.
                wait_until(|| noticed.load(Ordering::SeqCst));
            }
            real(f, t)
        };
        let on_lost = |r: RootId| {
            assert_eq!(r, root);
            noticed.store(true, Ordering::SeqCst);
        };
        let hooks = Hooks {
            heartbeat_interval: Duration::from_millis(10),
            lost_after: Duration::from_millis(50),
            on_lost: &on_lost,
            on_heartbeat_error: &|_, _| {},
        };
        let (r, _ev) = go_with(store.clone(), &Arc::new(AtomicBool::new(false)), &ex, &hooks);
        let err = r.unwrap_err().to_string();
        assert!(err.contains("lock lost"), "{err}");
        assert_eq!(status(&*store), RootStatus::Incomplete);
        // At most the file that was already in flight may have been stored (under load the loss can even be noticed
        // during the scan, before any extraction).
        let pending = store.pending_meta(100, None).unwrap().len();
        assert!(matches!(pending, 29 | 30), "pending {pending}");
    }

    #[test]
    fn failure_streaks_interrupted_by_success_do_not_count_as_lost() {
        let (_t, inner) = fixture(5);
        // Every 4th heartbeat succeeds: streaks of 3 failures (~30 ms) stay far below lost_after (500 ms), while the
        // total time spent failing exceeds it.
        let store = Arc::new(BusyHeartbeat {
            inner,
            calls: AtomicU64::new(0),
            ok_every: 4,
        });
        let first = AtomicBool::new(true);
        let ex = |f: &PendingFile, t: &Tools| {
            if first.swap(false, Ordering::SeqCst) {
                wait_until(|| store.calls.load(Ordering::SeqCst) >= 100);
            }
            real(f, t)
        };
        let hooks = Hooks {
            heartbeat_interval: Duration::from_millis(10),
            lost_after: Duration::from_millis(500),
            on_lost: &|r| panic!("root {r} must not be considered lost"),
            on_heartbeat_error: &|_, _| {},
        };
        let (r, ev) = go_with(store.clone(), &Arc::new(AtomicBool::new(false)), &ex, &hooks);
        r.unwrap();
        assert_eq!(
            ev.last(),
            Some(&Progress::Finished {
                extracted: 5,
                failed: 0
            })
        );
        assert_eq!(status(&*store), RootStatus::Online);
    }
}
