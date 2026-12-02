//! Ties the indexer to the app: finds the lock holder id, runs the startup cleanup and the startup scan, starts the
//! jobs the UI asked for, runs the schedule and refreshes the library when a run ended. Called once per frame.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use deepdive_core::config::Config;
use deepdive_core::i18n::Catalog;
use deepdive_core::index::Progress;
use deepdive_core::model::RootId;
use deepdive_core::store::Store;

use crate::engine::indexer::{IndexEvent, IndexStatus, Indexer, JobSpec, next_due, resolve_holder};
use crate::engine::{Engine, Request};
use crate::library::Library;

/// How often the progress display is redrawn while a job runs.
const REFRESH: Duration = Duration::from_millis(100);

/// What `IndexDriver::tick` needs from the app.
pub struct Env<'a> {
    pub engine: &'a Engine,
    pub store: &'a Arc<dyn Store>,
    pub cfg: &'a Config,
    pub cat: &'a Catalog,
    pub notify: &'a Arc<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
pub struct IndexDriver {
    indexer: Option<Indexer>,
    /// A cancelled run of the store that was closed, watched until its thread ended.
    ending: Option<Indexer>,
    holder: String,
    holder_rx: Option<Receiver<String>>,
    /// `ResetInterrupted` was sent for the current store.
    reset_sent: bool,
    /// The scan at startup still has to be started.
    startup_scan: bool,
    /// The last run (the start of the app counts as one); only kept in memory.
    last_finished: Option<SystemTime>,
    /// "Jetzt indizieren" in the top bar: all roots.
    pub request_all: bool,
    show_details: bool,
    /// Set by the app while the index is being moved: no run starts (a run would make the copy fail).
    pub paused: bool,
}

impl IndexDriver {
    /// The index was opened: a fresh indexer is made as soon as the lock holder id is known.
    pub fn store_opened(&mut self, cfg: &Config, config_dir: std::path::PathBuf, notify: Arc<dyn Fn() + Send + Sync>) {
        self.closed();
        self.holder_rx = Some(resolve_holder(config_dir, notify));
        self.startup_scan = cfg.scan_on_start;
    }

    /// The index is closed (or being opened again): a running job is told to stop and the indexer is dropped once
    /// its thread has ended (until then [`IndexDriver::is_running`] stays true, so neither a store switch nor the
    /// reset of interrupted runs can race it).
    pub fn closed(&mut self) {
        let mut ending = self.ending.take();
        if let Some(ix) = self.indexer.take() {
            ix.cancel();
            if ix.is_running() {
                ending = Some(ix);
            }
        }
        *self = IndexDriver {
            ending,
            ..IndexDriver::default()
        };
    }

    /// At exit: stops the running job (and a cancelled one of an earlier store) and waits at most `wait` for its
    /// thread to end, so that it gives back the locks of its roots and does not leave them "Indexing". Blocks; only
    /// for when the window is gone. True if nothing runs any more.
    pub fn shutdown(&mut self, wait: Duration) -> bool {
        let start = Instant::now();
        self.cancel();
        if let Some(ix) = &self.ending {
            ix.cancel();
        }
        loop {
            if let Some(ix) = &mut self.indexer {
                ix.poll();
            }
            self.still_ending();
            if !self.is_running() {
                return true;
            }
            if start.elapsed() >= wait {
                log::warn!("the index run did not end within {wait:?} at exit");
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Polls a cancelled run of an earlier store; true while its thread still works.
    pub fn still_ending(&mut self) -> bool {
        if let Some(ix) = &mut self.ending {
            ix.poll();
            if !ix.is_running() {
                self.ending = None;
            }
        }
        self.ending.is_some()
    }

    /// New settings: the next run uses them.
    pub fn set_config(&mut self, cfg: &Config) {
        if let Some(ix) = &mut self.indexer {
            ix.set_config(cfg.clone());
        }
    }

    /// The store was switched without closing the index: later runs use `store`, and interrupted runs are reset
    /// there. Refused (false) while a run is active.
    pub fn replace_store(&mut self, store: Arc<dyn Store>) -> bool {
        if self.is_running() {
            return false;
        }
        if let Some(ix) = &mut self.indexer
            && !ix.replace_store(store)
        {
            return false;
        }
        self.reset_sent = false;
        true
    }

    /// The window with the scan reports is open.
    pub fn details_open(&self) -> bool {
        self.show_details
    }

    /// Opens or closes the details window. The reports are shown since the window was last opened: closing it
    /// means they were seen, so the next opening starts with the runs that came after.
    pub fn set_details(&mut self, open: bool) {
        if self.show_details
            && !open
            && let Some(ix) = &mut self.indexer
        {
            ix.clear_history();
        }
        self.show_details = open;
    }

    pub fn status(&self) -> Option<&IndexStatus> {
        self.indexer.as_ref().map(Indexer::status)
    }

    /// A job runs, or a cancelled one of an earlier store has not ended yet.
    pub fn is_running(&self) -> bool {
        self.ending.is_some() || self.indexer.as_ref().is_some_and(Indexer::is_running)
    }

    pub fn cancel(&self) {
        if let Some(ix) = &self.indexer {
            ix.cancel();
        }
    }

    /// Roots with withheld deletions and the number of files concerned.
    pub fn withheld(&self) -> &[(RootId, u64)] {
        self.status().map_or(&[], |s| s.withheld.as_slice())
    }

    /// Once per frame, before drawing. Returns when the next frame is needed even without input.
    ///
    /// Afterwards the deletion of roots the user removed is sent, except for roots a job works on or waits for:
    /// those are deleted once that job ended (deleting a root under a running scan makes the run fail).
    pub fn tick(&mut self, env: &Env<'_>, lib: &mut Library, now: Instant) -> Option<Duration> {
        let wait = self.tick_jobs(env, lib, now);
        let indexer = self.indexer.as_ref();
        lib.release_doomed(|root| indexer.is_some_and(|ix| ix.works_on(root)));
        if lib.doomed_roots.is_empty() {
            wait
        } else {
            Some(wait.map_or(REFRESH, |w| w.min(REFRESH)))
        }
    }

    fn tick_jobs(&mut self, env: &Env<'_>, lib: &mut Library, now: Instant) -> Option<Duration> {
        let mut wait = None;
        if self.still_ending() {
            return Some(REFRESH);
        }
        if self.indexer.is_none() {
            let Some(rx) = &self.holder_rx else { return None };
            let Ok(holder) = rx.try_recv() else {
                return Some(REFRESH);
            };
            self.holder_rx = None;
            self.holder = holder.clone();
            self.indexer = Some(Indexer::new(
                env.store.clone(),
                env.cfg.clone(),
                holder,
                env.notify.clone(),
            ));
            self.last_finished = Some(SystemTime::now());
        }
        // Interrupted runs of an earlier process are reset once per opened index, never while a job of ours runs
        // (it would mark our own roots incomplete).
        if !self.reset_sent && !self.is_running() && !self.paused {
            self.reset_sent = true;
            lib.reset_done = false;
            lib.reset_epoch += 1;
            env.engine.send(Request::ResetInterrupted {
                holder: self.holder.clone(),
                epoch: lib.reset_epoch,
            });
        }
        let ready = lib.reset_done && !self.paused;
        let wall = SystemTime::now();
        if let Some(ix) = &mut self.indexer {
            if ready {
                let user = self.request_all || !lib.index_requests.is_empty();
                let wanted = jobs_wanted(&mut self.startup_scan, &mut self.request_all, lib, ix.status());
                for spec in drop_covered(wanted, user, ix, lib, env.cat, now) {
                    ix.start(spec);
                }
            }
            for event in ix.poll() {
                match event {
                    IndexEvent::Progress(Progress::Scanned(_)) => env.engine.send(Request::Roots),
                    IndexEvent::Progress(_) => {}
                    IndexEvent::Finished => {
                        self.last_finished = Some(wall);
                        refresh(env.engine, lib);
                    }
                    IndexEvent::Failed(error) => {
                        self.last_finished = Some(wall);
                        lib.notice(env.cat.trf("index.failed", &[("error", &error)]), true, now);
                        refresh(env.engine, lib);
                    }
                }
            }
            if ix.is_running() {
                wait = Some(REFRESH);
            } else if ready {
                match next_due(self.last_finished, env.cfg.scan_interval_hours, wall) {
                    Some(Duration::ZERO) => {
                        ix.start(all_roots());
                        wait = Some(REFRESH);
                    }
                    due => wait = due,
                }
            }
        }
        wait
    }
}

fn all_roots() -> JobSpec {
    JobSpec {
        roots: Vec::new(),
        allow_delete_up_to: None,
        thumbs_only: false,
    }
}

/// The jobs the app wants to start now: the startup scan, "Jetzt indizieren" (all, or the roots collected in the
/// library) and confirmed deletions. A confirmation only counts for a root whose deletions are withheld right now,
/// only for that root, and only for as many files as the user saw in the question.
fn jobs_wanted(startup: &mut bool, all: &mut bool, lib: &mut Library, status: &IndexStatus) -> Vec<JobSpec> {
    let mut jobs = Vec::new();
    let (startup, all) = (std::mem::take(startup), std::mem::take(all));
    if startup || all {
        jobs.push(all_roots());
    }
    if std::mem::take(&mut lib.thumbs_job) {
        jobs.push(JobSpec {
            thumbs_only: true,
            ..all_roots()
        });
    }
    let roots = std::mem::take(&mut lib.index_requests);
    if !roots.is_empty() && !jobs.iter().any(|j: &JobSpec| j.roots.is_empty()) {
        jobs.push(JobSpec { roots, ..all_roots() });
    }
    for (root, count) in std::mem::take(&mut lib.confirmed_deletions) {
        if status.withheld.iter().any(|(r, _)| *r == root) {
            jobs.push(JobSpec {
                roots: vec![root],
                allow_delete_up_to: Some(count),
                thumbs_only: false,
            });
        }
    }
    jobs
}

/// Leaves out the jobs the running one already does ("Jetzt indizieren" for a folder that is being indexed), with a
/// note that it is running already (only when the user asked: the startup scan is dropped silently); a request that is not covered goes on and waits in the queue.
fn drop_covered(
    specs: Vec<JobSpec>,
    user: bool,
    ix: &Indexer,
    lib: &mut Library,
    cat: &Catalog,
    now: Instant,
) -> Vec<JobSpec> {
    let (covered, rest): (Vec<JobSpec>, Vec<JobSpec>) = specs.into_iter().partition(|spec| ix.covers(spec));
    if user && !covered.is_empty() {
        lib.notice(cat.tr("index.already_running").to_string(), false, now);
    }
    rest
}

/// After a run: spaces, folders, counts and the current search are asked for again.
fn refresh(engine: &Engine, lib: &mut Library) {
    engine.send(Request::Spaces);
    engine.send(Request::Roots);
    lib.research();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::indexer::Phase;
    use crate::picker::FixedPicker;

    fn lib() -> Library {
        Library::new(Arc::new(FixedPicker::default()), Arc::new(|| {}))
    }

    fn status(withheld: Vec<(RootId, u64)>) -> IndexStatus {
        IndexStatus {
            phase: Phase::Idle,
            done: 0,
            total: 0,
            per_sec: 0.0,
            started: None,
            withheld,
            last_error: None,
            reports: Vec::new(),
            history: Vec::new(),
        }
    }

    #[test]
    fn confirmation_counts_only_for_a_root_with_withheld_deletions_and_only_once() {
        let mut lib = lib();
        lib.confirmed_deletions = vec![(4, 100), (5, 3)];
        let (mut startup, mut all) = (false, false);
        let jobs = jobs_wanted(&mut startup, &mut all, &mut lib, &status(vec![(4, 100)]));
        assert_eq!(
            jobs,
            [JobSpec {
                roots: vec![4],
                allow_delete_up_to: Some(100),
                thumbs_only: false
            }]
        );
        assert!(lib.confirmed_deletions.is_empty(), "the answer is used up");
        assert!(jobs_wanted(&mut startup, &mut all, &mut lib, &status(vec![(4, 100)])).is_empty());
    }

    #[test]
    fn a_request_for_what_the_running_job_covers_is_ignored_with_a_note() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..40 {
            std::fs::write(
                dir.path().join(format!("b{i}.jpg")),
                deepdive_testkit::jpeg_image(32, 32),
            )
            .unwrap();
        }
        let store: Arc<dyn Store> = Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let space = store.create_space("S").unwrap();
        let deepdive_core::store::FolderAdded::NewRoot(root) = store.add_folder(space, dir.path()).unwrap() else {
            panic!("new root expected")
        };
        let mut ix = Indexer::new(store, Config::default(), "test:1".into(), Arc::new(|| {}));
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = lib();
        let job = |roots: Vec<RootId>| JobSpec {
            roots,
            allow_delete_up_to: None,
            thumbs_only: false,
        };
        // nothing runs: everything goes on, no note
        let kept = drop_covered(vec![job(vec![root])], true, &ix, &mut lib, &cat, Instant::now());
        assert_eq!(kept.len(), 1);
        assert!(lib.status.is_none());
        ix.start(job(vec![root]));
        let kept = drop_covered(
            vec![job(vec![root]), job(vec![])],
            true,
            &ix,
            &mut lib,
            &cat,
            Instant::now(),
        );
        assert_eq!(
            kept,
            [job(vec![])],
            "the request for all roots is more than the running job does"
        );
        assert_eq!(lib.status.as_ref().map(|s| s.text.as_str()), Some("Already running."));
        // not asked for by the user (the startup scan): dropped without a note
        lib.status = None;
        let kept = drop_covered(vec![job(vec![root])], false, &ix, &mut lib, &cat, Instant::now());
        assert!(kept.is_empty() && lib.status.is_none());
        ix.cancel();
    }

    #[test]
    fn plain_requests_never_allow_mass_deletion() {
        let mut lib = lib();
        lib.request_index([1, 2]);
        let (mut startup, mut all) = (false, false);
        let jobs = jobs_wanted(&mut startup, &mut all, &mut lib, &status(vec![(1, 100)]));
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].allow_delete_up_to, None);
        assert_eq!(jobs[0].roots, [1, 2]);
    }

    #[test]
    fn closing_keeps_watching_the_cancelled_run_until_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            std::fs::write(
                dir.path().join(format!("b{i}.jpg")),
                deepdive_testkit::jpeg_image(64, 48),
            )
            .unwrap();
        }
        let store: Arc<dyn Store> = Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let space = store.create_space("S").unwrap();
        store.add_folder(space, dir.path()).unwrap();
        let mut driver = IndexDriver {
            indexer: Some(Indexer::new(
                store.clone(),
                Config::default(),
                "test:1".into(),
                Arc::new(|| {}),
            )),
            ..IndexDriver::default()
        };
        driver.indexer.as_mut().unwrap().start(all_roots());
        driver.closed();
        assert!(
            driver.is_running(),
            "the cancelled run still counts until its thread ended"
        );
        let start = Instant::now();
        while driver.still_ending() {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!driver.is_running());
    }

    #[test]
    fn shutdown_stops_the_run_and_unlocks_its_roots() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..200 {
            std::fs::write(
                dir.path().join(format!("b{i}.jpg")),
                deepdive_testkit::jpeg_image(64, 48),
            )
            .unwrap();
        }
        let store: Arc<dyn Store> = Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let space = store.create_space("S").unwrap();
        store.add_folder(space, dir.path()).unwrap();
        let mut driver = IndexDriver {
            indexer: Some(Indexer::new(
                store.clone(),
                Config::default(),
                "test:1".into(),
                Arc::new(|| {}),
            )),
            ..IndexDriver::default()
        };
        driver.indexer.as_mut().unwrap().start(all_roots());
        // wait until the run holds the lock of its root
        let root = store.roots().unwrap()[0].id;
        let start = Instant::now();
        while store.roots().unwrap()[0].status != deepdive_core::model::RootStatus::Indexing {
            assert!(start.elapsed() < Duration::from_secs(30), "the run did not start");
            let ix = driver.indexer.as_mut().unwrap();
            ix.poll();
            if !ix.is_running() {
                break; // a very fast machine: the run already ended
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(driver.shutdown(Duration::from_secs(30)), "the run ended in time");
        assert!(!driver.is_running());
        assert_ne!(
            store.roots().unwrap()[0].status,
            deepdive_core::model::RootStatus::Indexing
        );
        assert!(store.try_lock_root(root, "other:2").unwrap(), "the lock was given back");
    }

    #[test]
    fn set_config_reaches_the_indexer() {
        let store: Arc<dyn Store> = Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let mut driver = IndexDriver {
            indexer: Some(Indexer::new(store, Config::default(), "test:1".into(), Arc::new(|| {}))),
            ..IndexDriver::default()
        };
        let cfg = Config {
            meta_workers: 9,
            ..Config::default()
        };
        driver.set_config(&cfg);
        assert_eq!(driver.indexer.as_ref().unwrap().config().meta_workers, 9);
    }

    #[test]
    fn requeued_placeholders_start_a_thumbnail_run_for_all_roots() {
        let mut lib = lib();
        lib.thumbs_job = true;
        let (mut startup, mut all) = (false, false);
        let jobs = jobs_wanted(&mut startup, &mut all, &mut lib, &status(Vec::new()));
        assert_eq!(
            jobs,
            [JobSpec {
                roots: vec![],
                allow_delete_up_to: None,
                thumbs_only: true
            }]
        );
        assert!(!lib.thumbs_job);
    }

    #[test]
    fn startup_and_top_bar_requests_make_one_job_for_everything() {
        let mut lib = lib();
        lib.request_index([1]);
        let (mut startup, mut all) = (true, true);
        let jobs = jobs_wanted(&mut startup, &mut all, &mut lib, &status(Vec::new()));
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].roots.is_empty());
        assert!(!startup && !all);
    }
}
