//! Runs the core's indexing (metadata phase, then thumbnail phase) as background jobs: one at a time, further
//! requests wait in a queue. The UI only starts jobs, polls events and reads the status; the work happens on the
//! job's own thread (including `Tools::detect`, which starts programs).

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use deepdive_core::config::Config;
use deepdive_core::extract::Tools;
use deepdive_core::index::pipeline::holder_for;
use deepdive_core::index::{IndexJob, Progress, ScanReport, ThumbJob, run_index, run_thumbs};
use deepdive_core::model::RootId;
use deepdive_core::store::Store;

/// Scan reports kept for the detail window.
pub const KEPT_REPORTS: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct JobSpec {
    /// Empty = all roots.
    pub roots: Vec<RootId>,
    /// Apply deletions the scan would withhold, up to this many files per root (only after the user confirmed that
    /// number for exactly these roots; more gone by then are withheld again).
    pub allow_delete_up_to: Option<u64>,
    /// Only make thumbnails (to redo placeholders).
    pub thumbs_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Scanning { seen: u64 },
    Extracting,
    Thumbnails,
    Cancelling,
}

#[derive(Clone, Debug)]
pub struct IndexStatus {
    pub phase: Phase,
    pub done: u64,
    /// Files known to be pending so far; grows during `Extracting`; 0 when unknown.
    pub total: u64,
    pub per_sec: f64,
    pub started: Option<Instant>,
    /// Roots whose deletions were withheld by the scan (more than half of the files gone), with the file count.
    pub withheld: Vec<(RootId, u64)>,
    pub last_error: Option<String>,
    /// The scan reports of the latest run, or of the chain of runs that followed each other (newest last, at most
    /// `KEPT_REPORTS`): the summary of the top bar.
    pub reports: Vec<ScanReport>,
    /// The scan reports of all runs since the details window was last seen (newest last, at most `KEPT_REPORTS`).
    pub history: Vec<ScanReport>,
}

#[derive(Debug)]
pub enum IndexEvent {
    Progress(Progress),
    Finished,
    Failed(String),
}

type Notify = Arc<dyn Fn() + Send + Sync>;

struct Run {
    /// The roots of the job (empty = all).
    roots: Vec<RootId>,
    thumbs_only: bool,
    progress: crossbeam_channel::Receiver<Progress>,
    done: crossbeam_channel::Receiver<Result<(), String>>,
    cancel: Arc<AtomicBool>,
}

pub struct Indexer {
    store: Arc<dyn Store>,
    cfg: Config,
    holder: String,
    notify: Notify,
    status: IndexStatus,
    queue: VecDeque<JobSpec>,
    run: Option<Run>,
    /// Set by `cancel`: the jobs that wait are dropped when the running one ends.
    drop_queue: AtomicBool,
}

/// Time until the next scheduled run: `None` without an interval, zero when due or never run. A clock that went
/// backwards counts as "just ran".
pub fn next_due(last_finished: Option<SystemTime>, interval_hours: Option<u32>, now: SystemTime) -> Option<Duration> {
    let interval = Duration::from_secs(u64::from(interval_hours.filter(|h| *h > 0)?) * 3600);
    let Some(last) = last_finished else {
        return Some(Duration::ZERO);
    };
    let since = now.duration_since(last).unwrap_or(Duration::ZERO);
    Some(interval.saturating_sub(since))
}

/// The machine id is read from (or written to) a file, so the lock holder id is found on its own thread.
pub fn resolve_holder(config_dir: PathBuf, notify: Notify) -> Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("machine-id".into()).spawn(move || {
        let holder = match deepdive_core::paths::machine_id(&config_dir) {
            Ok(id) => holder_for(&id),
            Err(e) => {
                log::warn!("no machine id, using the process id: {e:#}");
                holder_for(&format!("pid-{}", std::process::id()))
            }
        };
        let _ = tx.send(holder);
        notify();
    });
    if let Err(e) = spawned {
        log::error!("cannot start the machine id thread: {e}");
    }
    rx
}

fn same_roots(a: &[RootId], b: &[RootId]) -> bool {
    let (mut a, mut b) = (a.to_vec(), b.to_vec());
    a.sort_unstable();
    b.sort_unstable();
    a == b
}

fn run_job(
    store: Arc<dyn Store>,
    cfg: &Config,
    holder: String,
    spec: JobSpec,
    progress: crossbeam_channel::Sender<Progress>,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let tools = Tools::detect(cfg);
    if !spec.thumbs_only {
        let job = IndexJob {
            roots: spec.roots.clone(),
            holder,
            allow_delete_up_to: spec.allow_delete_up_to,
        };
        run_index(store.clone(), job, cfg, &tools, progress.clone(), cancel.clone())?;
    }
    if !cancel.load(Ordering::Relaxed) {
        run_thumbs(store, ThumbJob { roots: spec.roots }, cfg, &tools, progress, cancel)?;
    }
    Ok(())
}

impl Indexer {
    pub fn new(store: Arc<dyn Store>, cfg: Config, holder: String, notify: Notify) -> Indexer {
        Indexer {
            store,
            cfg,
            holder,
            notify,
            status: IndexStatus {
                phase: Phase::Idle,
                done: 0,
                total: 0,
                per_sec: 0.0,
                started: None,
                withheld: Vec::new(),
                last_error: None,
                reports: Vec::new(),
                history: Vec::new(),
            },
            queue: VecDeque::new(),
            run: None,
            drop_queue: AtomicBool::new(false),
        }
    }

    /// Starts the job, or queues it when a run is active (false then; a job for the same roots and with the same
    /// settings that already waits is ignored).
    pub fn start(&mut self, spec: JobSpec) -> bool {
        if self.run.is_none() {
            self.launch(spec, false);
            return true;
        }
        if self.drop_queue.swap(false, Ordering::Relaxed) {
            // a cancel came first: what waited then is dropped, what is asked for now stays
            self.queue.clear();
        }
        let waiting = self.queue.iter().any(|q| {
            q.allow_delete_up_to == spec.allow_delete_up_to
                && q.thumbs_only == spec.thumbs_only
                && same_roots(&q.roots, &spec.roots)
        });
        if !waiting {
            self.queue.push_back(spec);
        }
        false
    }

    /// Stops the running job at the next safe point and drops the jobs that wait.
    pub fn cancel(&self) {
        if let Some(run) = &self.run {
            self.drop_queue.store(true, Ordering::Relaxed);
            run.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The job that runs right now already does what `spec` asks for: a scan of the same roots or more (all roots
    /// when it runs for all), without a confirmation of deletions (that always counts) and not only thumbnails.
    pub fn covers(&self, spec: &JobSpec) -> bool {
        let Some(run) = &self.run else { return false };
        // a cancelled run is as good as over: what is asked for now must run after it (see `start`)
        if run.cancel.load(Ordering::Relaxed) {
            return false;
        }
        !spec.thumbs_only
            && spec.allow_delete_up_to.is_none()
            && !run.thumbs_only
            && (run.roots.is_empty() || (!spec.roots.is_empty() && spec.roots.iter().all(|r| run.roots.contains(r))))
    }

    /// Forgets the reports of the details window (it was seen).
    pub fn clear_history(&mut self) {
        self.status.history.clear();
    }

    /// The running job or one that waits covers `root` (a job for all roots covers every root).
    pub fn works_on(&self, root: RootId) -> bool {
        let covers = |roots: &[RootId]| roots.is_empty() || roots.contains(&root);
        self.run.as_ref().is_some_and(|r| covers(&r.roots)) || self.queue.iter().any(|q| covers(&q.roots))
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    pub fn status(&self) -> &IndexStatus {
        &self.status
    }

    /// New settings (extensions, excludes, workers, tool paths); a running job keeps the ones it started with, the
    /// next run uses these.
    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
    }

    /// The settings the next run uses.
    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Switches to another store; refused (false) while a job runs. What the status knows about the old store's
    /// roots (withheld deletions, scan reports, the last error) is dropped: root ids of another index mean other
    /// folders, and a warning (or its confirmation) must never land on one of them.
    pub fn replace_store(&mut self, store: Arc<dyn Store>) -> bool {
        if self.run.is_some() {
            return false;
        }
        self.store = store;
        self.queue.clear();
        self.status.withheld.clear();
        self.status.reports.clear();
        self.status.history.clear();
        self.status.last_error = None;
        true
    }

    fn launch(&mut self, spec: JobSpec, chained: bool) {
        let (roots, thumbs_only) = (spec.roots.clone(), spec.thumbs_only);
        let (progress_tx, progress) = crossbeam_channel::unbounded();
        let (done_tx, done) = crossbeam_channel::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        self.status.phase = if spec.thumbs_only {
            Phase::Thumbnails
        } else {
            Phase::Scanning { seen: 0 }
        };
        self.status.done = 0;
        self.status.total = 0;
        self.status.per_sec = 0.0;
        self.status.started = Some(Instant::now());
        self.status.last_error = None;
        if !chained {
            // a run that follows another one adds to the summary of the chain
            self.status.reports.clear();
        }
        let (store, cfg, holder, notify, flag) = (
            self.store.clone(),
            self.cfg.clone(),
            self.holder.clone(),
            self.notify.clone(),
            cancel.clone(),
        );
        // If the thread cannot start, `done_tx` is dropped with the closure and `poll` reports the failure.
        let spawned = std::thread::Builder::new().name("indexer".into()).spawn(move || {
            let run = || run_job(store, &cfg, holder, spec, progress_tx, flag);
            let result = std::panic::catch_unwind(AssertUnwindSafe(run))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("the indexing thread crashed")));
            let _ = done_tx.send(result.map_err(|e| format!("{e:#}")));
            notify();
        });
        if let Err(e) = spawned {
            log::error!("cannot start the indexer thread: {e}");
        }
        self.run = Some(Run {
            roots,
            thumbs_only,
            progress,
            done,
            cancel,
        });
    }

    /// Everything that happened since the last call; updates the status and starts the next waiting job when one
    /// ended. Does not block.
    pub fn poll(&mut self) -> Vec<IndexEvent> {
        let Some(run) = &self.run else { return Vec::new() };
        // The end signal is read first: everything the job sent before it is then already in the channel.
        let end = match run.done.try_recv() {
            Ok(result) => Some(result),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                Some(Err("the indexing thread ended unexpectedly".into()))
            }
        };
        let cancelling = run.cancel.load(Ordering::Relaxed);
        let progress: Vec<Progress> = run.progress.try_iter().collect();
        let mut events = Vec::new();
        for p in progress {
            self.apply(&p, cancelling);
            events.push(IndexEvent::Progress(p));
        }
        if cancelling {
            self.status.phase = Phase::Cancelling;
        }
        if let Some(result) = end {
            self.run = None;
            self.status.phase = Phase::Idle;
            self.status.per_sec = 0.0;
            self.status.started = None;
            match result {
                Ok(()) => events.push(IndexEvent::Finished),
                Err(e) => {
                    self.status.last_error = Some(e.clone());
                    events.push(IndexEvent::Failed(e));
                }
            }
            if self.drop_queue.swap(false, Ordering::Relaxed) {
                self.queue.clear();
            } else if let Some(next) = self.queue.pop_front() {
                self.launch(next, true);
            }
        }
        events
    }

    fn apply(&mut self, p: &Progress, cancelling: bool) {
        let s = &mut self.status;
        let phase = |new: Phase| if cancelling { Phase::Cancelling } else { new };
        match p {
            Progress::Scanning { seen, .. } => s.phase = phase(Phase::Scanning { seen: *seen }),
            Progress::Scanned(report) => {
                s.withheld.retain(|(root, _)| *root != report.root);
                if report.deletions_withheld > 0 {
                    s.withheld.push((report.root, report.deletions_withheld));
                }
                for list in [&mut s.reports, &mut s.history] {
                    list.push(report.clone());
                    let surplus = list.len().saturating_sub(KEPT_REPORTS);
                    list.drain(..surplus);
                }
            }
            Progress::Extracting { done, total, per_sec } => {
                s.phase = phase(Phase::Extracting);
                (s.done, s.total, s.per_sec) = (*done, *total, *per_sec);
            }
            Progress::Thumbnails { done, per_sec } => {
                s.phase = phase(Phase::Thumbnails);
                (s.done, s.total, s.per_sec) = (*done, 0, *per_sec);
            }
            Progress::Finished { .. } | Progress::Cancelled | Progress::ThumbsFinished(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::{FileKind, RootStatus};
    use deepdive_core::query::{Page, Query};
    use deepdive_core::store::{FolderAdded, ScannedFile, SqliteStore};
    use std::path::Path;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn next_due_cases() {
        let h = 3600;
        let now = at(100 * h);
        assert_eq!(next_due(Some(at(99 * h)), None, now), None);
        assert_eq!(next_due(None, None, now), None);
        assert_eq!(next_due(Some(at(99 * h)), Some(2), now), Some(Duration::from_secs(h)));
        assert_eq!(next_due(Some(at(97 * h)), Some(2), now), Some(Duration::ZERO));
        assert_eq!(next_due(Some(at(90 * h)), Some(2), now), Some(Duration::ZERO));
        assert_eq!(next_due(None, Some(2), now), Some(Duration::ZERO));
        // a clock that went backwards waits one interval at most
        assert_eq!(
            next_due(Some(at(101 * h)), Some(2), now),
            Some(Duration::from_secs(2 * h))
        );
    }

    fn store() -> Arc<dyn Store> {
        Arc::new(SqliteStore::open_in_memory().unwrap())
    }

    fn indexer(store: &Arc<dyn Store>) -> Indexer {
        Indexer::new(store.clone(), Config::default(), "test:1".into(), Arc::new(|| {}))
    }

    fn add_root(store: &Arc<dyn Store>, dir: &Path) -> RootId {
        let space = store.create_space("S").unwrap();
        match store.add_folder(space, dir).unwrap() {
            FolderAdded::NewRoot(r) => r,
            _ => panic!("new root expected"),
        }
    }

    fn jpegs(dir: &Path, n: usize) {
        for i in 0..n {
            std::fs::write(dir.join(format!("b{i}.jpg")), deepdive_testkit::jpeg_image(64, 48)).unwrap();
        }
    }

    fn all(roots: Vec<RootId>) -> JobSpec {
        JobSpec {
            roots,
            allow_delete_up_to: None,
            thumbs_only: false,
        }
    }

    /// Polls until the indexer is idle again (nothing running, nothing queued); returns every event.
    fn drain(ix: &mut Indexer) -> Vec<IndexEvent> {
        let start = Instant::now();
        let mut events = Vec::new();
        loop {
            events.extend(ix.poll());
            if !ix.is_running() {
                return events;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finished(events: &[IndexEvent]) -> usize {
        events.iter().filter(|e| matches!(e, IndexEvent::Finished)).count()
    }

    #[test]
    fn indexer_runs_meta_then_thumbs() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 3);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        assert!(ix.start(all(vec![root])));
        assert!(ix.is_running());
        let events = drain(&mut ix);
        let pos =
            |f: &dyn Fn(&Progress) -> bool| events.iter().position(|e| matches!(e, IndexEvent::Progress(p) if f(p)));
        let extracting = pos(&|p| matches!(p, Progress::Extracting { .. }));
        let thumbs = pos(&|p| matches!(p, Progress::Thumbnails { .. } | Progress::ThumbsFinished(_)));
        assert!(extracting.is_some(), "{events:?}");
        assert!(extracting < thumbs, "{events:?}");
        assert!(matches!(events.last(), Some(IndexEvent::Finished)), "{events:?}");
        assert_eq!(ix.status().phase, Phase::Idle);
        let page = store.search(&Query::default(), Page { offset: 0, limit: 10 }).unwrap();
        assert_eq!(page.total, 3);
        for hit in &page.hits {
            assert!(store.thumbnail(hit.id).unwrap().is_some(), "thumbnail of {}", hit.id);
        }
    }

    #[test]
    fn indexer_queues_second_job_and_ignores_duplicate() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        jpegs(a.path(), 2);
        jpegs(b.path(), 2);
        let store = store();
        let (ra, rb) = (add_root(&store, a.path()), add_root(&store, b.path()));
        let mut ix = indexer(&store);
        assert!(ix.start(all(vec![ra])));
        assert!(!ix.start(all(vec![rb])), "queued, not started");
        assert!(!ix.start(all(vec![rb])), "duplicate");
        let events = drain(&mut ix);
        assert_eq!(finished(&events), 2, "{events:?}");
        assert_eq!(store.roots().unwrap().iter().map(|r| r.file_count).sum::<u64>(), 4);
    }

    #[test]
    fn reports_of_chained_runs_are_collected_and_cleared_when_the_window_was_seen() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        jpegs(a.path(), 2);
        jpegs(b.path(), 2);
        let store = store();
        let (ra, rb) = (add_root(&store, a.path()), add_root(&store, b.path()));
        let mut ix = indexer(&store);
        ix.start(all(vec![ra]));
        ix.start(all(vec![rb])); // chained: starts when the first ended
        drain(&mut ix);
        let roots = |r: &[ScanReport]| r.iter().map(|r| r.root).collect::<Vec<_>>();
        assert_eq!(roots(&ix.status().history), [ra, rb], "both runs show in the details");
        assert_eq!(roots(&ix.status().reports), [ra, rb], "and in the summary of the chain");
        // a run of its own: the summary starts again, the details keep collecting
        ix.start(all(vec![ra]));
        drain(&mut ix);
        assert_eq!(roots(&ix.status().reports), [ra]);
        assert_eq!(roots(&ix.status().history), [ra, rb, ra]);
        ix.clear_history();
        assert!(ix.status().history.is_empty());
    }

    #[test]
    fn the_history_keeps_at_most_twenty_reports() {
        let mut ix = indexer(&store());
        for root in 1..=25 {
            ix.apply(
                &Progress::Scanned(ScanReport {
                    root,
                    ..ScanReport::default()
                }),
                false,
            );
        }
        let kept: Vec<RootId> = ix.status().history.iter().map(|r| r.root).collect();
        assert_eq!(kept, (6..=25).collect::<Vec<_>>(), "the newest 20");
        assert_eq!(KEPT_REPORTS, 20);
    }

    #[test]
    fn a_running_job_covers_requests_for_its_roots() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 30);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        assert!(!ix.covers(&all(vec![root])), "nothing runs");
        ix.start(all(vec![root]));
        assert!(ix.covers(&all(vec![root])));
        assert!(!ix.covers(&all(vec![root, root + 1])), "another root is not covered");
        assert!(!ix.covers(&all(vec![])), "all roots are more");
        assert!(!ix.covers(&JobSpec {
            thumbs_only: true,
            ..all(vec![root])
        }));
        assert!(
            !ix.covers(&JobSpec {
                allow_delete_up_to: Some(5),
                ..all(vec![root])
            }),
            "a confirmation always counts"
        );
        ix.cancel();
        assert!(
            !ix.covers(&all(vec![root])),
            "after a cancel the request is not covered: it runs next"
        );
        drain(&mut ix);
        // a run of all roots covers every root
        ix.start(all(vec![]));
        assert!(ix.covers(&all(vec![root])) && ix.covers(&all(vec![])));
        ix.cancel();
        drain(&mut ix);
    }

    #[test]
    fn cancel_stops_the_run() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 30);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        ix.cancel();
        let events = drain(&mut ix);
        let cancelled = events
            .iter()
            .position(|e| matches!(e, IndexEvent::Progress(Progress::Cancelled)));
        assert!(cancelled.is_some(), "{events:?}");
        assert!(matches!(events.last(), Some(IndexEvent::Finished)), "{events:?}");
        assert_ne!(store.roots().unwrap()[0].status, RootStatus::Indexing);
    }

    #[test]
    fn cancel_drops_waiting_jobs() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 5);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        ix.start(JobSpec {
            thumbs_only: true,
            ..all(vec![root])
        });
        ix.cancel();
        let events = drain(&mut ix);
        assert_eq!(finished(&events), 1, "{events:?}");
    }

    #[test]
    fn job_started_after_cancel_survives() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 5);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        ix.start(JobSpec {
            thumbs_only: true,
            ..all(vec![root])
        });
        ix.cancel();
        ix.start(JobSpec {
            allow_delete_up_to: Some(100),
            ..all(vec![root])
        });
        let events = drain(&mut ix);
        assert_eq!(finished(&events), 2, "{events:?}");
    }

    #[test]
    fn withheld_deletions_are_collected_and_confirm_job_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let store = store();
        let root = add_root(&store, dir.path());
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
        // only the first 20 are still on disk
        for f in &known[..20] {
            std::fs::write(dir.path().join(&f.rel_path), deepdive_testkit::jpeg_image(16, 16)).unwrap();
        }
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        drain(&mut ix);
        assert_eq!(ix.status().withheld, [(root, 100)]);
        assert_eq!(store.roots().unwrap()[0].file_count, 120);

        ix.start(JobSpec {
            allow_delete_up_to: Some(100),
            ..all(vec![root])
        });
        drain(&mut ix);
        assert!(ix.status().withheld.is_empty(), "{:?}", ix.status().withheld);
        assert_eq!(store.roots().unwrap()[0].file_count, 20);
    }

    #[test]
    fn set_config_applies_to_the_next_run() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 2);
        std::fs::write(dir.path().join("c.png"), deepdive_testkit::jpeg_image(8, 8)).unwrap();
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        ix.set_config(Config {
            image_exts: vec!["png".into()],
            ..Config::default()
        });
        ix.start(all(vec![root]));
        drain(&mut ix);
        assert_eq!(store.roots().unwrap()[0].file_count, 1, "only the png counts");
    }

    #[test]
    fn replace_store_only_while_idle() {
        let dir = tempfile::tempdir().unwrap();
        jpegs(dir.path(), 1);
        let store = store();
        let root = add_root(&store, dir.path());
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        assert!(!ix.replace_store(self::store()));
        drain(&mut ix);
        assert!(ix.replace_store(self::store()));
    }

    #[test]
    fn replace_store_forgets_withheld_deletions_and_reports_of_the_old_store() {
        let dir = tempfile::tempdir().unwrap();
        let store = store();
        let root = add_root(&store, dir.path());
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
        let mut ix = indexer(&store);
        ix.start(all(vec![root]));
        drain(&mut ix);
        assert_eq!(ix.status().withheld, [(root, 120)]);
        assert!(!ix.status().reports.is_empty());
        // another index (root ids mean other folders there): nothing of the old store may show
        assert!(ix.replace_store(self::store()));
        assert!(ix.status().withheld.is_empty(), "{:?}", ix.status().withheld);
        assert!(ix.status().reports.is_empty());
        assert!(ix.status().history.is_empty());
        assert!(ix.status().last_error.is_none());
    }
}
