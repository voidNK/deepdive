//! The engine: owns the store and serves requests on background threads so the UI never blocks.
//!
//! Two threads: the query thread (search, facets, counts, details; coalesces waiting requests) and the admin thread
//! (everything else; sends fresh spaces and roots after each change). Replies are collected with `poll`.

pub mod indexer;
pub mod thumbs;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};

use deepdive_core::model::{Extracted, FileId, Mark, Root, RootId, Space, SpaceId};
use deepdive_core::query::{Facet, FolderScope, HitRef, MapCluster, MapRequest, Page, Query, SearchPage};
use deepdive_core::store::{FileDetail, FolderAdded, IndexStats, Store, SubFolder};

pub enum Request {
    Search {
        r#gen: u64,
        query: Query,
        page: Page,
    },
    Facet {
        r#gen: u64,
        query: Query,
        facet: Facet,
        limit: usize,
    },
    SpaceCounts {
        r#gen: u64,
    },
    /// Counts and sizes of the whole index (the statistics page; `gen` is its own counter).
    Stats {
        r#gen: u64,
    },
    /// The folders directly below `parent` of root `root` (the folder tree in the left column; `gen` is its own counter).
    Subfolders {
        r#gen: u64,
        root: RootId,
        parent: String,
    },
    Detail {
        id: FileId,
    },
    /// The files with a position inside `area`, grouped into grid cells (the map view; `gen` is the map's own counter).
    MapClusters {
        r#gen: u64,
        query: Query,
        area: MapRequest,
    },
    /// Every hit of `query` (no paging), in the order of the search: select all and keeping a selection across a new
    /// result set. `gen` is that of the search.
    HitRefs {
        r#gen: u64,
        query: Query,
    },
    Spaces,
    Roots,
    SavedSearches,
    CreateSpace(String),
    RenameSpace(SpaceId, String),
    DeleteSpace(SpaceId),
    AddFolder {
        space: SpaceId,
        path: PathBuf,
    },
    RemoveFolder {
        space: SpaceId,
        root: RootId,
        sub_path: String,
    },
    DeleteRoots(Vec<RootId>),
    Relocate {
        root: RootId,
        path: PathBuf,
    },
    SaveSearch {
        name: String,
        query: Query,
    },
    DeleteSavedSearch(i64),
    RequeueThumbsNone,
    /// Writes the star and colour mark of a file (the full new mark).
    SetMark {
        id: FileId,
        mark: Mark,
    },
    /// Stores what was read back from a file whose IPTC the user edited (`Store::save_edited`): new size, mtime
    /// and metadata; thumbnail and mark stay.
    SaveEdited {
        id: FileId,
        size: u64,
        mtime: i64,
        extracted: Box<Extracted>,
        /// One file of an edit of several: answered as `edit.batch_item` (no notice, no search of its own).
        quiet: bool,
    },
    /// Answered as `edit.batch_saved` once the `SaveEdited` of an edit of several files sent before it are done
    /// (the admin thread works them off in order): then the search runs once.
    EditsDone,
    /// `epoch` comes back in the answer, so that the answer of an earlier store can be told from the current one.
    ResetInterrupted {
        holder: String,
        epoch: u64,
    },
    /// Answered (on the admin thread) once every change sent before it is done; see [`Engine::barrier`].
    Barrier(Sender<()>),
}

#[allow(clippy::large_enum_variant)] // replies are short-lived
pub enum Reply {
    Search {
        r#gen: u64,
        page: Page,
        result: Result<SearchPage, String>,
    },
    Facet {
        r#gen: u64,
        facet: Facet,
        result: Result<Vec<(String, u64)>, String>,
    },
    SpaceCounts {
        r#gen: u64,
        counts: Vec<(SpaceId, u64)>,
        all: u64,
        /// One entry per distinct (root, sub path) over all spaces.
        folders: Vec<(RootId, String, u64)>,
    },
    Stats {
        r#gen: u64,
        result: Result<IndexStats, String>,
    },
    Subfolders {
        r#gen: u64,
        root: RootId,
        parent: String,
        result: Result<Vec<SubFolder>, String>,
    },
    /// The details of file `id` (the id travels along, so a late answer can be told from the current one).
    Detail {
        id: FileId,
        result: Result<FileDetail, String>,
    },
    MapClusters {
        r#gen: u64,
        result: Result<Vec<MapCluster>, String>,
    },
    HitRefs {
        r#gen: u64,
        result: Result<Vec<HitRef>, String>,
    },
    Spaces(Result<Vec<Space>, String>),
    Roots(Result<Vec<Root>, String>),
    SavedSearches(Result<Vec<(i64, String, Query)>, String>),
    FolderAdded(Result<FolderAdded, String>),
    /// `what` is a catalog key for the message; `Ok` carries details (e.g. ids of orphaned roots, comma separated).
    Done {
        what: &'static str,
        result: Result<String, String>,
    },
    /// `ResetInterrupted` of this epoch was handled (successfully or not); indexing may start now.
    ResetDone(u64),
}

/// True if a reply of generation `reply_gen` is still wanted while the app is at `current_gen`.
pub(crate) fn accept(current_gen: u64, reply_gen: u64) -> bool {
    reply_gen >= current_gen
}

/// Drops requests the query thread does not need to answer: of several `MapClusters` only the newest stays, of several `Search` with `page.offset == 0` only the one
/// with the highest `gen` stays (follow-up pages stay if they belong to that generation or a newer one), of several
/// `Facet` the newest per facet, of several `SpaceCounts` the newest. Everything else keeps its order.
pub(crate) fn coalesce(queue: Vec<Request>) -> Vec<Request> {
    let newest_first_page = queue
        .iter()
        .filter_map(|r| match r {
            Request::Search { r#gen, page, .. } if page.offset == 0 => Some(*r#gen),
            _ => None,
        })
        .max();
    // Index of the request to keep among duplicates: highest r#gen, the later one on a tie.
    let mut best_facet: Vec<(Facet, usize, u64)> = Vec::new();
    let mut best_counts: Option<(usize, u64)> = None;
    let mut best_stats: Option<(usize, u64)> = None;
    let mut best_map: Option<(usize, u64)> = None;
    let mut best_refs: Option<(usize, u64)> = None;
    let mut best_first_page: Option<(usize, u64)> = None;
    for (i, r) in queue.iter().enumerate() {
        match r {
            Request::Facet { r#gen, facet, .. } => match best_facet.iter_mut().find(|(f, _, _)| f == facet) {
                Some(b) if *r#gen >= b.2 => (b.1, b.2) = (i, *r#gen),
                Some(_) => {}
                None => best_facet.push((*facet, i, *r#gen)),
            },
            Request::MapClusters { r#gen, .. } if best_map.is_none_or(|(_, g)| *r#gen >= g) => {
                best_map = Some((i, *r#gen))
            }
            Request::HitRefs { r#gen, .. } if best_refs.is_none_or(|(_, g)| *r#gen >= g) => {
                best_refs = Some((i, *r#gen))
            }
            Request::SpaceCounts { r#gen } if best_counts.is_none_or(|(_, g)| *r#gen >= g) => {
                best_counts = Some((i, *r#gen))
            }
            Request::Stats { r#gen } if best_stats.is_none_or(|(_, g)| *r#gen >= g) => best_stats = Some((i, *r#gen)),
            Request::Search { r#gen, page, .. }
                if page.offset == 0 && best_first_page.is_none_or(|(_, g)| *r#gen >= g) =>
            {
                best_first_page = Some((i, *r#gen));
            }
            _ => {}
        }
    }
    queue
        .into_iter()
        .enumerate()
        .filter(|(i, r)| match r {
            Request::Facet { facet, .. } => best_facet.iter().any(|(f, bi, _)| f == facet && bi == i),
            Request::SpaceCounts { .. } => best_counts.is_some_and(|(bi, _)| bi == *i),
            Request::Stats { .. } => best_stats.is_some_and(|(bi, _)| bi == *i),
            Request::MapClusters { .. } => best_map.is_some_and(|(bi, _)| bi == *i),
            Request::HitRefs { .. } => best_refs.is_some_and(|(bi, _)| bi == *i),
            Request::Search { r#gen, page, .. } if page.offset == 0 => best_first_page.is_some_and(|(bi, _)| bi == *i),
            Request::Search { r#gen, .. } => newest_first_page.is_none_or(|newest| *r#gen >= newest),
            _ => true,
        })
        .map(|(_, r)| r)
        .collect()
}

type Notify = Arc<dyn Fn() + Send + Sync>;
type SharedStore = Arc<Mutex<Arc<dyn Store>>>;

pub struct Engine {
    query_tx: Sender<Request>,
    admin_tx: Sender<Request>,
    replies: Mutex<Receiver<Reply>>,
    store: SharedStore,
}

impl Engine {
    /// Starts both threads. `notify` is called after every reply was queued (the app repaints).
    pub fn start(store: Arc<dyn Store>, notify: Notify) -> Engine {
        let store: SharedStore = Arc::new(Mutex::new(store));
        let (reply_tx, reply_rx) = mpsc::channel();
        let (query_tx, query_rx) = mpsc::channel();
        let (admin_tx, admin_rx) = mpsc::channel();
        spawn("engine-query", {
            let (store, tx, notify) = (store.clone(), reply_tx.clone(), notify.clone());
            move || query_loop(&store, &query_rx, &Out { tx, notify })
        });
        spawn("engine-admin", {
            let store = store.clone();
            move || admin_loop(&store, &admin_rx, &Out { tx: reply_tx, notify })
        });
        Engine {
            query_tx,
            admin_tx,
            replies: Mutex::new(reply_rx),
            store,
        }
    }

    /// Queues a request for the right thread. Never blocks.
    pub fn send(&self, request: Request) {
        let tx = match request {
            Request::Search { .. }
            | Request::Facet { .. }
            | Request::Stats { .. }
            | Request::Subfolders { .. }
            | Request::SpaceCounts { .. }
            | Request::Detail { .. }
            | Request::HitRefs { .. }
            | Request::MapClusters { .. } => &self.query_tx,
            _ => &self.admin_tx,
        };
        let _ = tx.send(request);
    }

    /// Answers once every change sent before is done (the admin thread works them off in order). Never blocks;
    /// the caller waits on the receiver off the UI thread. The receiver also returns when the engine is gone.
    pub fn barrier(&self) -> Receiver<()> {
        let (tx, rx) = mpsc::channel();
        let _ = self.admin_tx.send(Request::Barrier(tx));
        rx
    }

    /// All replies that arrived so far. Does not block.
    pub fn poll(&self) -> Vec<Reply> {
        let rx = self.replies.lock().unwrap_or_else(|e| e.into_inner());
        rx.try_iter().collect()
    }

    /// Requests that are running finish with the old store; every later one uses the new store.
    pub fn replace_store(&self, store: Arc<dyn Store>) {
        *lock(&self.store) = store;
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        log::error!("cannot start thread {name}: {e}");
    }
}

fn lock(store: &SharedStore) -> MutexGuard<'_, Arc<dyn Store>> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

struct Out {
    tx: Sender<Reply>,
    notify: Notify,
}

impl Out {
    fn send(&self, reply: Reply) {
        let _ = self.tx.send(reply);
        (self.notify)();
    }
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

fn query_loop(store: &SharedStore, rx: &Receiver<Request>, out: &Out) {
    serve_queries(rx, |request| {
        let store = lock(store).clone();
        answer(&*store, request, out);
    });
}

/// Generation of a first-page search (the start of a new result list), `None` for every other request.
fn generation(r: &Request) -> Option<u64> {
    match r {
        Request::Search { r#gen, page, .. } if page.offset == 0 => Some(*r#gen),
        _ => None,
    }
}

/// Which waiting query runs first (lower first): hits, then the details of the selected file, then the facet lists,
/// then the space counts, then the statistics. On a slow server every query ahead of the search delays the hits the user waits for.
pub(crate) fn priority(r: &Request) -> u8 {
    match r {
        Request::Search { .. } => 0,
        Request::Detail { .. } => 1,
        Request::Facet { .. } | Request::MapClusters { .. } | Request::HitRefs { .. } => 2,
        Request::SpaceCounts { .. } | Request::Subfolders { .. } => 3,
        Request::Stats { .. } => 4,
        _ => 0,
    }
}

/// Runs queries one by one, the most urgent first (see [`priority`]; equal ones in arrival order). Before each one,
/// everything waiting is fetched and coalesced again, and searches and facets of an older generation than the newest
/// first-page search seen so far are dropped (the space counts do not depend on the query and have their own
/// generations).
fn serve_queries(rx: &Receiver<Request>, mut run: impl FnMut(Request)) {
    let mut pending: VecDeque<Request> = VecDeque::new();
    let mut latest_gen = 0;
    loop {
        if pending.is_empty() {
            match rx.recv() {
                Ok(r) => pending.push_back(r),
                Err(_) => return,
            }
        }
        pending.extend(rx.try_iter());
        latest_gen = pending.iter().filter_map(generation).fold(latest_gen, u64::max);
        let queue = coalesce(pending.drain(..).collect());
        pending = queue
            .into_iter()
            .filter(|r| match r {
                Request::Search { r#gen, .. } | Request::Facet { r#gen, .. } | Request::HitRefs { r#gen, .. } => {
                    *r#gen >= latest_gen
                }
                _ => true,
            })
            .collect();
        let next = pending
            .iter()
            .enumerate()
            .min_by_key(|(i, r)| (priority(r), *i))
            .map(|(i, _)| i);
        if let Some(request) = next.and_then(|i| pending.remove(i)) {
            run(request);
        }
    }
}

fn count(store: &dyn Store, space: Option<SpaceId>, folder: Option<FolderScope>) -> anyhow::Result<u64> {
    let q = Query {
        space,
        folder,
        ..Query::default()
    };
    Ok(store.search(&q, Page { offset: 0, limit: 1 })?.total)
}

type SpaceCounts = (Vec<(SpaceId, u64)>, u64, Vec<(RootId, String, u64)>);

fn space_counts(store: &dyn Store) -> anyhow::Result<SpaceCounts> {
    let mut counts = Vec::new();
    let mut folders: Vec<(RootId, String, u64)> = Vec::new();
    for s in store.list_spaces()? {
        counts.push((s.id, count(store, Some(s.id), None)?));
        for f in &s.folders {
            if !folders.iter().any(|(r, p, _)| *r == f.root_id && *p == f.sub_path) {
                let n = count(store, None, Some(FolderScope::new(f.root_id, &f.sub_path)))?;
                folders.push((f.root_id, f.sub_path.clone(), n));
            }
        }
    }
    Ok((counts, count(store, None, None)?, folders))
}

fn answer(store: &dyn Store, request: Request, out: &Out) {
    match request {
        Request::Search { r#gen, query, page } => out.send(Reply::Search {
            r#gen,
            page,
            result: store.search(&query, page).map_err(err),
        }),
        Request::Facet {
            r#gen,
            query,
            facet,
            limit,
        } => out.send(Reply::Facet {
            r#gen,
            facet,
            result: store.facet(&query, facet, limit).map_err(err),
        }),
        Request::SpaceCounts { r#gen } => match space_counts(store) {
            Ok((counts, all, folders)) => out.send(Reply::SpaceCounts {
                r#gen,
                counts,
                all,
                folders,
            }),
            Err(e) => log::warn!("space counts failed: {e:#}"),
        },
        Request::Stats { r#gen } => out.send(Reply::Stats {
            r#gen,
            result: store.stats().map_err(err),
        }),
        Request::Subfolders { r#gen, root, parent } => out.send(Reply::Subfolders {
            r#gen,
            result: store.subfolders(root, &parent).map_err(err),
            root,
            parent,
        }),
        Request::Detail { id } => out.send(Reply::Detail {
            id,
            result: store.file_detail(id).map_err(err),
        }),
        Request::HitRefs { r#gen, query } => out.send(Reply::HitRefs {
            r#gen,
            result: store.hit_refs(&query).map_err(err),
        }),
        Request::MapClusters { r#gen, query, area } => out.send(Reply::MapClusters {
            r#gen,
            result: store.map_clusters(&query, &area).map_err(err),
        }),
        _ => log::error!("the query thread got an admin request"),
    }
}

fn admin_loop(store: &SharedStore, rx: &Receiver<Request>, out: &Out) {
    while let Ok(request) = rx.recv() {
        let store = lock(store).clone();
        admin(&*store, request, out);
    }
}

fn done(out: &Out, what: &'static str, result: anyhow::Result<String>) {
    out.send(Reply::Done {
        what,
        result: result.map_err(err),
    });
}

fn ids(roots: &[RootId]) -> String {
    roots.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(",")
}

fn refresh(store: &dyn Store, out: &Out) {
    out.send(Reply::Spaces(store.list_spaces().map_err(err)));
    out.send(Reply::Roots(store.roots().map_err(err)));
}

fn refresh_saved(store: &dyn Store, out: &Out) {
    out.send(Reply::SavedSearches(store.saved_searches().map_err(err)));
}

fn admin(store: &dyn Store, request: Request, out: &Out) {
    match request {
        Request::Spaces => out.send(Reply::Spaces(store.list_spaces().map_err(err))),
        Request::Roots => out.send(Reply::Roots(store.roots().map_err(err))),
        Request::SavedSearches => refresh_saved(store, out),
        Request::CreateSpace(name) => {
            done(out, "space.created", store.create_space(&name).map(|id| id.to_string()));
            refresh(store, out);
        }
        Request::RenameSpace(id, name) => {
            done(
                out,
                "space.renamed",
                store.rename_space(id, &name).map(|()| String::new()),
            );
            refresh(store, out);
        }
        Request::DeleteSpace(id) => {
            done(
                out,
                "space.deleted",
                store.delete_space(id).map(|orphans| ids(&orphans)),
            );
            refresh(store, out);
        }
        Request::AddFolder { space, path } => {
            out.send(Reply::FolderAdded(store.add_folder(space, &path).map_err(err)));
            refresh(store, out);
        }
        Request::RemoveFolder { space, root, sub_path } => {
            done(
                out,
                "folder.removed",
                store.remove_folder(space, root, &sub_path).map(|orphans| ids(&orphans)),
            );
            refresh(store, out);
        }
        Request::DeleteRoots(roots) => {
            let result = roots.iter().try_for_each(|r| store.delete_root(*r));
            done(out, "root.deleted", result.map(|()| String::new()));
            refresh(store, out);
        }
        Request::Relocate { root, path } => {
            done(
                out,
                "root.relocated",
                store.relocate_root(root, &path).map(|()| String::new()),
            );
            refresh(store, out);
        }
        Request::SaveSearch { name, query } => {
            done(
                out,
                "search.saved",
                store.save_search(&name, &query).map(|id| id.to_string()),
            );
            refresh_saved(store, out);
        }
        Request::DeleteSavedSearch(id) => {
            done(
                out,
                "search.deleted",
                store.delete_saved_search(id).map(|()| String::new()),
            );
            refresh_saved(store, out);
        }
        Request::SetMark { id, mark } => {
            done(out, "mark.set", store.set_mark(id, mark).map(|()| String::new()));
        }
        Request::SaveEdited {
            id,
            size,
            mtime,
            extracted,
            quiet,
        } => {
            let result = store.save_edited(id, size, mtime, &extracted);
            let what = if quiet { "edit.batch_item" } else { "edit.saved" };
            done(out, what, result.map(|()| String::new()));
        }
        Request::EditsDone => done(out, "edit.batch_saved", Ok(String::new())),
        Request::RequeueThumbsNone => {
            done(
                out,
                "thumbs.requeued",
                store.requeue_thumbs_none().map(|n| n.to_string()),
            );
        }
        Request::Barrier(done) => {
            let _ = done.send(());
        }
        Request::ResetInterrupted { holder, epoch } => {
            if let Err(e) = deepdive_core::index::reset_interrupted(store, &holder) {
                done(out, "index.reset_failed", Err(e));
            }
            refresh(store, out);
            out.send(Reply::ResetDone(epoch));
        }
        Request::Search { .. }
        | Request::Facet { .. }
        | Request::Stats { .. }
        | Request::Subfolders { .. }
        | Request::SpaceCounts { .. }
        | Request::Detail { .. }
        | Request::HitRefs { .. }
        | Request::MapClusters { .. } => {
            log::error!("the admin thread got a query request");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::FileKind;
    use deepdive_core::store::{ScannedFile, SqliteStore};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn search(r#gen: u64, offset: u64) -> Request {
        Request::Search {
            r#gen,
            query: Query::default(),
            page: Page { offset, limit: 200 },
        }
    }

    fn facet(r#gen: u64, facet: Facet) -> Request {
        Request::Facet {
            r#gen,
            query: Query::default(),
            facet,
            limit: 10,
        }
    }

    /// Short description of a request: kind, r#gen, offset or facet.
    fn tag(r: &Request) -> String {
        match r {
            Request::Search { r#gen, page, .. } => format!("S{}@{}", r#gen, page.offset),
            Request::Facet { r#gen, facet, .. } => format!("F{}{facet:?}", r#gen),
            Request::SpaceCounts { r#gen } => format!("C{}", r#gen),
            Request::Stats { r#gen } => format!("T{}", r#gen),
            Request::Detail { id } => format!("D{id}"),
            Request::CreateSpace(n) => format!("new {n}"),
            Request::DeleteSpace(id) => format!("del {id}"),
            _ => "other".into(),
        }
    }

    fn tags(q: Vec<Request>) -> Vec<String> {
        coalesce(q).iter().map(tag).collect()
    }

    #[test]
    fn coalesce_keeps_only_newest_search() {
        let q = vec![search(1, 0), search(2, 0), search(3, 0), search(3, 200)];
        assert_eq!(tags(q), ["S3@0", "S3@200"]);
        let q = vec![search(1, 0), search(1, 200), search(2, 0)];
        assert_eq!(tags(q), ["S2@0"]);
    }

    #[test]
    fn coalesce_keeps_newest_facet_per_kind() {
        let q = vec![
            facet(1, Facet::Make),
            facet(1, Facet::Lens),
            facet(2, Facet::Make),
            Request::SpaceCounts { r#gen: 1 },
            Request::SpaceCounts { r#gen: 2 },
        ];
        assert_eq!(tags(q), ["F1Lens", "F2Make", "C2"]);
    }

    #[test]
    fn coalesce_keeps_admin_order() {
        let q = vec![
            Request::CreateSpace("a".into()),
            search(1, 0),
            Request::DeleteSpace(4),
            Request::CreateSpace("b".into()),
        ];
        assert_eq!(tags(q), ["new a", "S1@0", "del 4", "new b"]);
    }

    #[test]
    fn stale_generation_is_dropped() {
        assert!(!accept(5, 4));
        assert!(accept(5, 5));
    }

    #[test]
    fn queued_queries_are_coalesced_again_before_each_run() {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let log = ran.clone();
        let worker = std::thread::spawn(move || {
            serve_queries(&rx, |r| {
                log.lock().unwrap().push(tag(&r));
                if matches!(r, Request::Search { r#gen: 5, .. }) {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
            });
        });
        tx.send(search(5, 0)).unwrap();
        started_rx.recv().unwrap();
        // while g5 is running: older leftovers and the newer generation arrive
        tx.send(facet(5, Facet::Make)).unwrap();
        tx.send(Request::SpaceCounts { r#gen: 5 }).unwrap();
        tx.send(search(5, 200)).unwrap();
        tx.send(search(6, 0)).unwrap();
        tx.send(facet(6, Facet::Make)).unwrap();
        release_tx.send(()).unwrap();
        drop(tx);
        worker.join().unwrap();
        // the space counts do not depend on the query: they are not dropped by a newer search
        assert_eq!(*ran.lock().unwrap(), ["S5@0", "S6@0", "F6Make", "C5"]);
    }

    #[test]
    fn hits_and_details_go_before_facets_and_counts() {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let log = ran.clone();
        let worker = std::thread::spawn(move || {
            serve_queries(&rx, |r| {
                log.lock().unwrap().push(tag(&r));
                if matches!(r, Request::Detail { id: 1 }) {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
            });
        });
        tx.send(Request::Detail { id: 1 }).unwrap();
        started_rx.recv().unwrap();
        // queued in this order while the first request runs (a slow server)
        tx.send(Request::SpaceCounts { r#gen: 1 }).unwrap();
        tx.send(facet(3, Facet::Make)).unwrap();
        tx.send(facet(3, Facet::Keyword)).unwrap();
        tx.send(search(3, 0)).unwrap();
        tx.send(Request::Detail { id: 2 }).unwrap();
        release_tx.send(()).unwrap();
        drop(tx);
        worker.join().unwrap();
        assert_eq!(*ran.lock().unwrap(), ["D1", "S3@0", "D2", "F3Make", "F3Keyword", "C1"]);
    }

    fn map_req(r#gen: u64) -> Request {
        Request::MapClusters {
            r#gen,
            query: Query::default(),
            area: deepdive_core::query::MapRequest {
                min_lat: -90.0,
                min_lon: -180.0,
                max_lat: 90.0,
                max_lon: 180.0,
                cell_deg: 5.0,
            },
        }
    }

    #[test]
    fn coalesce_keeps_only_the_newest_map_request() {
        let q = vec![map_req(1), search(1, 0), map_req(3), map_req(2)];
        let kept: Vec<String> = coalesce(q)
            .iter()
            .map(|r| match r {
                Request::MapClusters { r#gen, .. } => format!("M{}", r#gen),
                other => tag(other),
            })
            .collect();
        assert_eq!(kept, ["S1@0", "M3"]);
    }

    #[test]
    fn only_the_newest_list_of_all_hits_is_asked_and_it_follows_the_hits() {
        let refs = |r#gen| Request::HitRefs {
            r#gen,
            query: Query::default(),
        };
        let kept: Vec<u64> = coalesce(vec![refs(1), search(2, 0), refs(2)])
            .iter()
            .filter_map(|r| match r {
                Request::HitRefs { r#gen, .. } => Some(*r#gen),
                _ => None,
            })
            .collect();
        assert_eq!(kept, [2]);
        assert!(priority(&refs(1)) > priority(&search(1, 0)));
    }

    #[test]
    fn engine_hit_refs_roundtrip() {
        let (store, _, _dirs) = store_with(&[("A", 3)]);
        let (engine, _) = engine(store);
        engine.send(Request::HitRefs {
            r#gen: 4,
            query: Query::default(),
        });
        let refs = wait(&engine, |r| match r {
            Reply::HitRefs { r#gen: 4, result } => Some(result.unwrap()),
            _ => None,
        });
        assert_eq!(refs.len(), 3);
    }

    #[test]
    fn map_requests_go_after_hits_and_details() {
        assert!(priority(&map_req(1)) > priority(&search(1, 0)));
        assert!(priority(&map_req(1)) > priority(&Request::Detail { id: 1 }));
    }

    #[test]
    fn engine_map_clusters_roundtrip() {
        let (store, _, _dirs) = store_with(&[("A", 3)]);
        let (engine, _) = engine(store);
        engine.send(map_req(7));
        let clusters = wait(&engine, |r| match r {
            Reply::MapClusters { r#gen: 7, result } => Some(result.unwrap()),
            _ => None,
        });
        // the test files have no position
        assert!(clusters.is_empty());
    }

    fn files(n: usize, prefix: &str) -> Vec<ScannedFile> {
        (0..n)
            .map(|i| ScannedFile {
                rel_path: format!("{prefix}{i}.jpg"),
                name: format!("{prefix}{i}.jpg"),
                ext: "jpg".into(),
                kind: FileKind::Image,
                size: 1,
                mtime: 100,
            })
            .collect()
    }

    /// A store with the given spaces, each with a folder holding `n` files; returns the store.
    fn store_with(spaces: &[(&str, usize)]) -> (Arc<dyn Store>, Vec<SpaceId>, Vec<tempfile::TempDir>) {
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open_in_memory().unwrap());
        let mut ids = Vec::new();
        let mut dirs = Vec::new();
        for (name, n) in spaces {
            let space = store.create_space(name).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let FolderAdded::NewRoot(root) = store.add_folder(space, dir.path()).unwrap() else {
                panic!("new root expected")
            };
            store.upsert_scanned(root, &files(*n, name)).unwrap();
            let pending = store.pending_meta(1000, None).unwrap();
            let results: Vec<_> = pending
                .into_iter()
                .filter(|p| p.root_id == root)
                .map(|p| (p.id, Ok(Default::default())))
                .collect();
            store.save_extracted(&results).unwrap();
            ids.push(space);
            dirs.push(dir);
        }
        (store, ids, dirs)
    }

    fn engine(store: Arc<dyn Store>) -> (Engine, Arc<AtomicUsize>) {
        let notified = Arc::new(AtomicUsize::new(0));
        let n = notified.clone();
        let engine = Engine::start(
            store,
            Arc::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (engine, notified)
    }

    /// Polls until `pick` finds a reply it wants.
    fn wait<T>(engine: &Engine, mut pick: impl FnMut(Reply) -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            for r in engine.poll() {
                if let Some(v) = pick(r) {
                    return v;
                }
            }
            assert!(start.elapsed() < Duration::from_secs(15), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn engine_search_roundtrip() {
        let (store, _, _dirs) = store_with(&[("A", 3)]);
        let (engine, notified) = engine(store);
        engine.send(search(1, 0));
        let total = wait(&engine, |r| match r {
            Reply::Search { r#gen: 1, result, .. } => Some(result.unwrap().total),
            _ => None,
        });
        assert_eq!(total, 3);
        assert!(notified.load(Ordering::SeqCst) >= 1);
    }

    #[test]
    fn barrier_answers_after_the_changes_sent_before() {
        let (store, _, _dirs) = store_with(&[]);
        let (engine, _) = engine(store.clone());
        for i in 0..20 {
            engine.send(Request::CreateSpace(format!("S{i}")));
        }
        let drained = engine.barrier();
        drained.recv_timeout(Duration::from_secs(15)).expect("an answer");
        assert_eq!(store.list_spaces().unwrap().len(), 20, "every earlier change is done");
    }

    #[test]
    fn engine_admin_refreshes_spaces() {
        let (store, _, _dirs) = store_with(&[]);
        let (engine, _) = engine(store);
        engine.send(Request::CreateSpace("Urlaub".into()));
        let names = wait(&engine, |r| match r {
            Reply::Spaces(Ok(s)) => Some(s.into_iter().map(|s| s.name).collect::<Vec<_>>()),
            _ => None,
        });
        assert_eq!(names, ["Urlaub"]);
    }

    #[test]
    fn set_mark_reaches_the_store() {
        use deepdive_core::model::MarkColor;
        let (store, _, _dirs) = store_with(&[("A", 2)]);
        let (engine, _) = engine(store);
        engine.send(search(1, 0));
        let id = wait(&engine, |r| match r {
            Reply::Search { r#gen: 1, result, .. } => Some(result.unwrap().hits[0].id),
            _ => None,
        });
        let mark = Mark {
            stars: Some(4),
            color: Some(MarkColor::Blue),
        };
        engine.send(Request::SetMark { id, mark });
        wait(&engine, |r| match r {
            Reply::Done {
                what: "mark.set",
                result,
            } => Some(result.unwrap()),
            _ => None,
        });
        engine.send(search(2, 0));
        let hit_mark = wait(&engine, |r| match r {
            Reply::Search { r#gen: 2, result, .. } => {
                result.unwrap().hits.into_iter().find(|h| h.id == id).map(|h| h.mark)
            }
            _ => None,
        });
        assert_eq!(hit_mark, mark);
    }

    #[test]
    fn save_edited_reaches_the_store() {
        let (store, _, _dirs) = store_with(&[("A", 1)]);
        let (engine, _) = engine(store.clone());
        engine.send(search(1, 0));
        let id = wait(&engine, |r| match r {
            Reply::Search { r#gen: 1, result, .. } => Some(result.unwrap().hits[0].id),
            _ => None,
        });
        let mut extracted = Extracted::default();
        extracted.meta.city = Some("Rom".into());
        extracted.keywords = vec!["Brunnen".into()];
        engine.send(Request::SaveEdited {
            id,
            size: 4242,
            mtime: 777,
            extracted: Box::new(extracted),
            quiet: false,
        });
        let result = wait(&engine, |r| match r {
            Reply::Done {
                what: "edit.saved",
                result,
            } => Some(result),
            _ => None,
        });
        assert_eq!(result, Ok(String::new()));
        let detail = store.file_detail(id).unwrap();
        assert_eq!((detail.size, detail.mtime), (4242, 777));
        assert_eq!(detail.meta.city.as_deref(), Some("Rom"));
        assert_eq!(detail.keywords, ["Brunnen"]);
    }

    #[test]
    fn edits_of_several_files_answer_quietly_and_then_once() {
        let (store, _, _dirs) = store_with(&[("A", 1)]);
        let (engine, _) = engine(store.clone());
        engine.send(search(1, 0));
        let id = wait(&engine, |r| match r {
            Reply::Search { r#gen: 1, result, .. } => Some(result.unwrap().hits[0].id),
            _ => None,
        });
        engine.send(Request::SaveEdited {
            id,
            size: 5,
            mtime: 6,
            extracted: Box::default(),
            quiet: true,
        });
        engine.send(Request::EditsDone);
        let mut answers = Vec::new();
        let start = Instant::now();
        while answers.len() < 2 {
            answers.extend(engine.poll().into_iter().filter_map(|r| match r {
                Reply::Done { what, result } => Some((what, result)),
                _ => None,
            }));
            assert!(start.elapsed() < Duration::from_secs(15), "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            answers,
            [
                ("edit.batch_item", Ok(String::new())),
                ("edit.batch_saved", Ok(String::new()))
            ]
        );
        assert_eq!(store.file_detail(id).unwrap().size, 5);
    }

    #[test]
    fn engine_space_counts() {
        let (store, ids, _dirs) = store_with(&[("A", 2), ("B", 5)]);
        let (engine, _) = engine(store);
        engine.send(Request::SpaceCounts { r#gen: 1 });
        let (counts, all, folders) = wait(&engine, |r| match r {
            Reply::SpaceCounts {
                counts, all, folders, ..
            } => Some((counts, all, folders)),
            _ => None,
        });
        assert_eq!(counts, [(ids[0], 2), (ids[1], 5)]);
        assert_eq!(all, 7);
        // one entry per folder: the whole root of each space holds that space's files
        let mut per_folder: Vec<u64> = folders.iter().map(|(_, _, n)| *n).collect();
        per_folder.sort();
        assert_eq!(per_folder, [2, 5]);
    }

    #[test]
    fn engine_answers_stats_and_coalesces_them() {
        let (store, _, _dirs) = store_with(&[("A", 2), ("B", 5)]);
        let (engine, _) = engine(store);
        engine.send(Request::Stats { r#gen: 3 });
        let (g, stats) = wait(&engine, |r| match r {
            Reply::Stats { r#gen, result } => Some((r#gen, result.unwrap())),
            _ => None,
        });
        assert_eq!((g, stats.files), (3, 7));
        let kept = coalesce(vec![Request::Stats { r#gen: 1 }, Request::Stats { r#gen: 2 }]);
        assert_eq!(kept.iter().map(tag).collect::<Vec<_>>(), ["T2"]);
    }

    #[test]
    fn a_folder_in_two_spaces_is_counted_once() {
        let (store, _, dirs) = store_with(&[("A", 3)]);
        let b = store.create_space("B").unwrap();
        store.add_folder(b, dirs[0].path()).unwrap();
        let (engine, _) = engine(store);
        engine.send(Request::SpaceCounts { r#gen: 1 });
        let (counts, folders) = wait(&engine, |r| match r {
            Reply::SpaceCounts { counts, folders, .. } => Some((counts, folders)),
            _ => None,
        });
        assert_eq!(counts.len(), 2);
        assert_eq!(folders.len(), 1, "one entry for the shared folder: {folders:?}");
        assert_eq!(folders[0].1, "");
        assert_eq!(folders[0].2, 3);
    }

    #[test]
    fn replace_store_switches_later_requests() {
        let (old, _, _d1) = store_with(&[("A", 1)]);
        let (new, _, _d2) = store_with(&[("B", 4)]);
        let (engine, _) = engine(old);
        engine.replace_store(new);
        engine.send(search(1, 0));
        let total = wait(&engine, |r| match r {
            Reply::Search { result, .. } => Some(result.unwrap().total),
            _ => None,
        });
        assert_eq!(total, 4);
    }

    #[test]
    fn engine_reset_interrupted_refreshes_roots() {
        let (store, _, _dirs) = store_with(&[("A", 1)]);
        let (engine, _) = engine(store);
        engine.send(Request::ResetInterrupted {
            holder: "h".into(),
            epoch: 7,
        });
        let mut roots = Vec::new();
        let epoch = wait(&engine, |r| match r {
            Reply::Roots(Ok(r)) => {
                roots = r;
                None
            }
            Reply::ResetDone(epoch) => Some(epoch),
            _ => None,
        });
        assert_eq!(epoch, 7, "the answer names the request it belongs to");
        assert_eq!(roots.len(), 1, "roots are sent before the end signal");
    }
}
