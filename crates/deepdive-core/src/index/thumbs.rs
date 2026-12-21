//! Phase 3: background thumbnail pipeline.
//!
//! One pass per call: files with pending thumbnails (metadata already extracted, root not offline) are fetched in
//! id order, processed by a pool of worker threads and saved by the calling thread in batches. No index lock is
//! taken: `save_thumbs` only applies a result if size and mtime of the row still match.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossbeam_channel::{RecvTimeoutError, Sender, unbounded};

use crate::config::Config;
use crate::extract::ffprobe::Tools;
use crate::index::pipeline::{FINAL_SEND_TIMEOUT, Progress};
use crate::index::{emit, panic_message, root_gone};
use crate::model::{FileId, RootId};
use crate::store::{PendingThumb, Store, ThumbResult};
use crate::thumb::{ThumbOutcome, make_thumb};

/// Files fetched per round and results per `save_thumbs` call.
pub const THUMB_BATCH: usize = 64;
/// Maximum time results wait in memory before they are saved.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum interval between `Thumbnails` events.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

pub struct ThumbJob {
    /// Empty = all roots.
    pub roots: Vec<RootId>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThumbStats {
    /// Thumbnails produced.
    pub made: u64,
    /// Placeholders stored (no usable source).
    pub none: u64,
    /// Files that stay pending after an I/O error (or because their root went away); not retried in this run.
    pub retry_later: u64,
    /// Results that were not saved because the file changed meanwhile (size or mtime no longer match).
    pub discarded: u64,
}

pub(crate) type Maker<'a> = &'a (dyn Fn(&PendingThumb, &Tools) -> Result<ThumbOutcome, String> + Sync);

/// Creates the missing thumbnails of the roots of `job` (one pass). Per-file problems never abort the run:
/// content problems and panics store a placeholder, I/O errors leave the file pending (it is not retried in this
/// run). If the root directory is gone (after an I/O error or a "no source" result) the file stays pending, the
/// root is skipped for the rest of the run and set `Offline` unless an indexer holds its lock (the lock holder
/// decides the status of its roots). Fails only on store errors. A final `ThumbsFinished` event is sent (also after
/// a cancel) when the run returns `Ok`.
pub fn run_thumbs(
    store: Arc<dyn Store>,
    job: ThumbJob,
    cfg: &Config,
    tools: &Tools,
    progress: Sender<Progress>,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<ThumbStats> {
    run_thumbs_with(store, job, cfg, tools, progress, cancel, &make_thumb)
}

pub(crate) fn run_thumbs_with(
    store: Arc<dyn Store>,
    job: ThumbJob,
    cfg: &Config,
    tools: &Tools,
    progress: Sender<Progress>,
    cancel: Arc<AtomicBool>,
    maker: Maker<'_>,
) -> anyhow::Result<ThumbStats> {
    let roots_filter: Option<&[RootId]> = (!job.roots.is_empty()).then_some(job.roots.as_slice());
    let workers = cfg.thumb_workers.max(1);
    let started = Instant::now();
    let mut last_progress: Option<Instant> = None;
    let mut stats = ThumbStats::default();
    // Roots whose directory vanished during this run (their files stay pending).
    let gone: Mutex<HashSet<RootId>> = Mutex::new(HashSet::new());
    let retry_later = AtomicU64::new(0);
    // Largest id handled so far: files with an I/O error are not offered again in this run.
    let mut after: FileId = 0;

    while !cancel.load(Ordering::Relaxed) {
        let batch = store.pending_thumbs(after, THUMB_BATCH, roots_filter)?;
        let Some(last) = batch.last() else { break };
        after = last.id;

        let (job_tx, job_rx) = unbounded::<PendingThumb>();
        let (res_tx, res_rx) = unbounded::<ThumbResult>();
        for f in batch {
            let _ = job_tx.send(f);
        }
        drop(job_tx);
        let abort = AtomicBool::new(false);

        let writer_result: anyhow::Result<()> = std::thread::scope(|scope| {
            for _ in 0..workers {
                let (job_rx, res_tx) = (job_rx.clone(), res_tx.clone());
                let (abort, gone, retry_later, store, cancel) = (&abort, &gone, &retry_later, &store, &cancel);
                scope.spawn(move || {
                    for f in job_rx.iter() {
                        if cancel.load(Ordering::Relaxed)
                            || abort.load(Ordering::Relaxed)
                            || gone.lock().unwrap_or_else(|e| e.into_inner()).contains(&f.root_id)
                        {
                            continue; // stays pending
                        }
                        let outcome =
                            std::panic::catch_unwind(AssertUnwindSafe(|| maker(&f, tools))).unwrap_or_else(|p| {
                                log::error!("thumbnail of {} panicked: {}", f.rel_path, panic_message(&*p));
                                Ok(ThumbOutcome::NoSource)
                            });
                        // "No source" while the root is gone (share dropped during an ffmpeg read) is an I/O problem,
                        // not a property of the file: no placeholder is stored.
                        let thumb = match outcome {
                            Ok(ThumbOutcome::Made(t)) => Some(t),
                            Ok(ThumbOutcome::NoSource) if !root_gone(&f.root_path) => None,
                            Ok(ThumbOutcome::NoSource) | Err(_) => {
                                retry_later.fetch_add(1, Ordering::Relaxed);
                                if root_gone(&f.root_path)
                                    && gone.lock().unwrap_or_else(|e| e.into_inner()).insert(f.root_id)
                                {
                                    // The holder of an index lock on this root decides its status itself.
                                    let _ = store.set_offline_if_unlocked(f.root_id);
                                }
                                continue; // stays pending, nothing is stored
                            }
                        };
                        let _ = res_tx.send(ThumbResult {
                            id: f.id,
                            size: f.size,
                            mtime: f.mtime,
                            thumb,
                        });
                    }
                });
            }
            drop(res_tx);

            // Writer: runs on the calling thread of this scope.
            let mut buf: Vec<ThumbResult> = Vec::new();
            let mut last_flush = Instant::now();
            let mut outcome = Ok(());
            loop {
                match res_rx.recv_timeout(FLUSH_INTERVAL) {
                    Ok(r) => buf.push(r),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if outcome.is_ok()
                    && (buf.len() >= THUMB_BATCH || (!buf.is_empty() && last_flush.elapsed() >= FLUSH_INTERVAL))
                {
                    outcome = flush(&*store, &mut buf, &mut stats);
                    last_flush = Instant::now();
                    if outcome.is_err() {
                        abort.store(true, Ordering::Relaxed);
                    }
                }
                if last_progress.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
                    report(&progress, &stats, buf.len(), &retry_later, started);
                    last_progress = Some(Instant::now());
                }
            }
            if outcome.is_ok() {
                outcome = flush(&*store, &mut buf, &mut stats);
            }
            outcome
        });
        writer_result.context("saving thumbnails")?;
        report(&progress, &stats, 0, &retry_later, started);
    }

    stats.retry_later = retry_later.load(Ordering::Relaxed);
    let _ = progress.send_timeout(Progress::ThumbsFinished(stats.clone()), FINAL_SEND_TIMEOUT);
    Ok(stats)
}

fn report(progress: &Sender<Progress>, stats: &ThumbStats, buffered: usize, retry_later: &AtomicU64, started: Instant) {
    let done = stats.made + stats.none + stats.discarded + buffered as u64 + retry_later.load(Ordering::Relaxed);
    let per_sec = done as f64 / started.elapsed().as_secs_f64().max(0.001);
    emit(progress, Progress::Thumbnails { done, per_sec });
}

fn flush(store: &dyn Store, buf: &mut Vec<ThumbResult>, stats: &mut ThumbStats) -> anyhow::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let saved = store.save_thumbs(buf)?;
    let (mut made, mut none) = (0u64, 0u64);
    for r in buf.iter() {
        if r.thumb.is_some() {
            made += 1;
        } else {
            none += 1;
        }
    }
    // The store says how many were applied, not which: the discarded ones are taken off the thumbnails first (a
    // changed file is far more likely to have had a real thumbnail than a placeholder), so the split is approximate
    // in the rare mixed case; the sum is exact.
    let discarded = (buf.len() as u64).saturating_sub(saved);
    let from_made = discarded.min(made);
    stats.made += made - from_made;
    stats.none += none - (discarded - from_made).min(none);
    stats.discarded += discarded;
    buf.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::pipeline::{IndexJob, run_index};
    use crate::model::{RootStatus, Thumb, ThumbSource};
    use crate::query::{Page, Query};
    use crate::store::{ScannedFile, SqliteStore};
    use deepdive_testkit::tiny_jpeg;
    use std::sync::atomic::AtomicUsize;

    fn tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(5),
        }
    }

    /// `n` JPEGs in a temp dir, indexed (phases 1 and 2), so all thumbnails are pending.
    fn fixture(n: usize) -> (tempfile::TempDir, Arc<SqliteStore>) {
        let t = tempfile::tempdir().unwrap();
        for i in 0..n {
            std::fs::write(t.path().join(format!("f{i:04}.jpg")), tiny_jpeg()).unwrap();
        }
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let space = store.create_space("s").unwrap();
        store.add_folder(space, t.path()).unwrap();
        let (tx, _rx) = unbounded();
        let s: Arc<dyn Store> = store.clone();
        run_index(
            s,
            IndexJob {
                roots: vec![],
                holder: "test-machine:1".into(),
                allow_delete_up_to: None,
            },
            &Config::default(),
            &tools(),
            tx,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        (t, store)
    }

    fn made() -> Result<ThumbOutcome, String> {
        Ok(ThumbOutcome::Made(Thumb {
            jpeg: tiny_jpeg(),
            width: 8,
            height: 8,
            source: ThumbSource::Decoded,
        }))
    }

    fn go(
        store: &Arc<SqliteStore>,
        cancel: &Arc<AtomicBool>,
        maker: Maker<'_>,
    ) -> (anyhow::Result<ThumbStats>, Vec<Progress>) {
        let (tx, rx) = unbounded();
        let cfg = Config {
            thumb_workers: 1,
            ..Config::default()
        };
        let s: Arc<dyn Store> = store.clone();
        let r = run_thumbs_with(s, ThumbJob { roots: vec![] }, &cfg, &tools(), tx, cancel.clone(), maker);
        (r, rx.try_iter().collect())
    }

    fn no_cancel() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn pending(store: &SqliteStore) -> Vec<FileId> {
        store
            .pending_thumbs(0, 10_000, None)
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect()
    }

    #[test]
    fn all_pending_get_processed_once() {
        let (_t, store) = fixture(150);
        const { assert!(150 > THUMB_BATCH * 2) };
        let calls = AtomicUsize::new(0);
        let maker = |_: &PendingThumb, _: &Tools| {
            calls.fetch_add(1, Ordering::SeqCst);
            made()
        };
        let (r, events) = go(&store, &no_cancel(), &maker);
        let stats = r.unwrap();
        assert_eq!(
            stats,
            ThumbStats {
                made: 150,
                none: 0,
                retry_later: 0,
                discarded: 0
            }
        );
        assert_eq!(calls.load(Ordering::SeqCst), 150);
        assert!(pending(&store).is_empty());
        assert_eq!(events.last(), Some(&Progress::ThumbsFinished(stats)));
        assert!(events.iter().any(|e| matches!(e, Progress::Thumbnails { .. })));
    }

    #[test]
    fn results_for_changed_files_are_counted_as_discarded() {
        let (_t, store) = fixture(5);
        let changed = pending(&store)[1];
        let maker = |p: &PendingThumb, _: &Tools| {
            if p.id == changed {
                // the file changes while its thumbnail is made: the saved result no longer matches size/mtime
                let file = ScannedFile {
                    rel_path: p.rel_path.clone(),
                    name: p.rel_path.clone(),
                    ext: "jpg".into(),
                    kind: crate::model::FileKind::Image,
                    size: p.size + 1,
                    mtime: p.mtime + 1,
                };
                store.upsert_scanned(p.root_id, &[file]).unwrap();
            }
            made()
        };
        let stats = go(&store, &no_cancel(), &maker).0.unwrap();
        assert_eq!(stats.discarded, 1);
        assert_eq!(stats.made, 4, "only results that were saved count as made");
        assert_eq!(stats.none, 0);
    }

    #[test]
    fn io_errors_stay_pending_and_are_not_retried_in_the_same_run() {
        let (_t, store) = fixture(5);
        let bad = pending(&store)[2];
        let bad_calls = AtomicUsize::new(0);
        let maker = |p: &PendingThumb, _: &Tools| {
            if p.id == bad {
                bad_calls.fetch_add(1, Ordering::SeqCst);
                Err("io: boom".to_string())
            } else {
                made()
            }
        };
        let stats = go(&store, &no_cancel(), &maker).0.unwrap();
        assert_eq!(bad_calls.load(Ordering::SeqCst), 1);
        assert_eq!(stats.retry_later, 1);
        assert_eq!(stats.made, 4);
        assert_eq!(pending(&store), vec![bad]);
    }

    #[test]
    fn root_gone_sets_offline_and_keeps_files_pending() {
        let (t, store) = fixture(5);
        let dir = t.path().to_path_buf();
        let maker = |_: &PendingThumb, _: &Tools| {
            let _ = std::fs::remove_dir_all(&dir);
            Err("io: gone".to_string())
        };
        let (r, _) = go(&store, &no_cancel(), &maker);
        let stats = r.unwrap();
        assert_eq!(stats.made + stats.none, 0);
        assert_eq!(store.roots().unwrap()[0].status, RootStatus::Offline);
        assert_eq!(store.requeue_thumbs_none().unwrap(), 0, "no file may be marked NONE");
        let root = store.roots().unwrap()[0].id;
        store.set_root_status(root, RootStatus::Online, None).unwrap();
        assert_eq!(pending(&store).len(), 5);
    }

    #[test]
    fn no_source_while_the_root_is_gone_stays_pending() {
        // e.g. the share dropped while ffmpeg was reading: the maker sees no usable output, not an I/O error
        let (t, store) = fixture(3);
        let dir = t.path().to_path_buf();
        let maker = |_: &PendingThumb, _: &Tools| {
            let _ = std::fs::remove_dir_all(&dir);
            Ok(ThumbOutcome::NoSource)
        };
        let stats = go(&store, &no_cancel(), &maker).0.unwrap();
        assert_eq!((stats.made, stats.none), (0, 0));
        assert_eq!(stats.retry_later, 1, "the rest of the root is skipped");
        assert_eq!(store.requeue_thumbs_none().unwrap(), 0, "no file may be marked NONE");
        assert_eq!(store.roots().unwrap()[0].status, RootStatus::Offline);
        let root = store.roots().unwrap()[0].id;
        store.set_root_status(root, RootStatus::Online, None).unwrap();
        assert_eq!(pending(&store).len(), 3);
    }

    #[test]
    fn root_vanishing_while_index_and_thumbnails_run_concurrently_ends_offline() {
        use crate::index::pipeline::run_index_with;
        use crate::model::Extracted;
        use crate::store::PendingFile;
        let (t, store) = fixture(3); // indexed: three thumbnails pending
        for i in 0..5 {
            std::fs::write(t.path().join(format!("new{i}.jpg")), tiny_jpeg()).unwrap();
        }
        let dir = t.path().to_path_buf();
        let root = store.roots().unwrap()[0].id;
        let (at_first_tx, at_first_rx) = crossbeam_channel::bounded::<()>(0);
        let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(0);
        let calls = AtomicUsize::new(0);
        // phase 2 pauses in its first extraction; it never touches the disk itself, so it cannot notice the loss
        let extractor = |_: &PendingFile, _: &Tools| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                at_first_tx.send(()).unwrap();
                go_rx.recv().unwrap();
            }
            Ok(Extracted::default())
        };
        let cfg = Config {
            meta_workers: 1,
            ..Config::default()
        };
        std::thread::scope(|s| {
            let go_tx = go_tx; // dropped if an assertion fails, which releases the paused extractor
            let index = s.spawn(|| {
                let (tx, _rx) = unbounded();
                let st: Arc<dyn Store> = store.clone();
                let job = IndexJob {
                    roots: vec![],
                    holder: "test-machine:1".into(),
                    allow_delete_up_to: None,
                };
                run_index_with(st, job, &cfg, &tools(), tx, no_cancel(), &extractor)
            });
            at_first_rx.recv().unwrap();
            // phase 3 runs while phase 2 holds the lock, and the root disappears
            let maker = |_: &PendingThumb, _: &Tools| {
                let _ = std::fs::remove_dir_all(&dir);
                Err("io: gone".to_string())
            };
            let stats = go(&store, &no_cancel(), &maker).0.unwrap();
            assert_eq!(stats.made + stats.none, 0);
            assert_ne!(
                store.roots().unwrap()[0].status,
                RootStatus::Offline,
                "phase 3 must not set the status of a root locked by phase 2"
            );
            go_tx.send(()).unwrap();
            index.join().unwrap().unwrap();
        });
        assert_eq!(calls.load(Ordering::SeqCst), 5, "phase 2 extracted all its files");
        assert!(store.pending_meta(100, Some(&[root])).unwrap().is_empty());
        assert_eq!(
            store.roots().unwrap()[0].status,
            RootStatus::Offline,
            "the lock holder re-checks reachability before setting Online"
        );
    }

    #[test]
    fn panic_in_maker_becomes_placeholder() {
        let (_t, store) = fixture(3);
        let bad = pending(&store)[1];
        let maker = |p: &PendingThumb, _: &Tools| {
            if p.id == bad {
                panic!("kaboom");
            }
            made()
        };
        let stats = go(&store, &no_cancel(), &maker).0.unwrap();
        assert_eq!((stats.made, stats.none, stats.retry_later), (2, 1, 0));
        assert!(pending(&store).is_empty());
        assert!(store.thumbnail(bad).unwrap().is_none());
    }

    #[test]
    fn video_raw_becomes_placeholder_without_error_or_ffmpeg() {
        let (t, store) = fixture(0);
        std::fs::write(t.path().join("clip.braw"), b"not a video").unwrap();
        let (tx, _rx) = unbounded();
        let s: Arc<dyn Store> = store.clone();
        let broken = Tools {
            ffprobe: Some("definitely/not/ffprobe".into()),
            ffmpeg: Some("definitely/not/ffmpeg".into()),
            timeout: Duration::from_secs(5),
        };
        run_index(
            s,
            IndexJob {
                roots: vec![],
                holder: "test-machine:1".into(),
                allow_delete_up_to: None,
            },
            &Config::default(),
            &broken,
            tx,
            no_cancel(),
        )
        .unwrap();
        let id = pending(&store)[0];
        let (tx, _rx) = unbounded();
        let s: Arc<dyn Store> = store.clone();
        let stats = run_thumbs(
            s,
            ThumbJob { roots: vec![] },
            &Config::default(),
            &broken,
            tx,
            no_cancel(),
        )
        .unwrap();
        assert_eq!((stats.made, stats.none, stats.retry_later), (0, 1, 0));
        assert!(pending(&store).is_empty());
        assert!(store.thumbnail(id).unwrap().is_none());
        let hits = store
            .search(&Query::default(), Page { offset: 0, limit: 10 })
            .unwrap()
            .hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(store.stats().unwrap().with_errors, 0);
    }

    #[test]
    fn cancel_stops_early_and_is_resumable() {
        let (_t, store) = fixture(150);
        let cancel = no_cancel();
        let calls = AtomicUsize::new(0);
        let maker = |_: &PendingThumb, _: &Tools| {
            if calls.fetch_add(1, Ordering::SeqCst) + 1 == THUMB_BATCH {
                cancel.store(true, Ordering::SeqCst);
            }
            made()
        };
        let first = go(&store, &cancel, &maker).0.unwrap();
        assert_eq!(first.made, THUMB_BATCH as u64);
        assert_eq!(pending(&store).len(), 150 - THUMB_BATCH);

        let second = go(&store, &no_cancel(), &|_: &PendingThumb, _: &Tools| made())
            .0
            .unwrap();
        assert_eq!(second.made, 150 - THUMB_BATCH as u64);
        assert!(pending(&store).is_empty());
    }

    #[test]
    fn file_changed_during_run_is_not_marked_done() {
        let (_t, store) = fixture(1);
        let id = pending(&store)[0];
        let maker = |p: &PendingThumb, _: &Tools| {
            store
                .upsert_scanned(
                    p.root_id,
                    &[ScannedFile {
                        rel_path: p.rel_path.clone(),
                        name: p.rel_path.clone(),
                        ext: p.ext.clone(),
                        kind: p.kind,
                        size: p.size,
                        mtime: p.mtime + 10,
                    }],
                )
                .unwrap();
            made()
        };
        go(&store, &no_cancel(), &maker).0.unwrap();
        assert!(store.thumbnail(id).unwrap().is_none());
        let hits = store
            .search(&Query::default(), Page { offset: 0, limit: 10 })
            .unwrap()
            .hits;
        assert!(!hits[0].has_thumb);
    }
}
