//! State and behaviour of the library view: spaces, folders, saved searches, the search form and the live search.
//! Nothing here draws; the UI reads this state and calls its methods. All index work goes through [`Engine`]
//! requests (queued in an outbox, sent once per frame), so the UI never blocks.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use deepdive_core::i18n::Catalog;
use deepdive_core::model::{FileId, Mark, MarkColor, Root, RootId, Space, SpaceFolder, SpaceId};
use deepdive_core::query::{Facet, FolderScope, GpsFilter, HitRef, MapRequest, Page, Query, SortField};
use deepdive_core::store::{FileDetail, FolderAdded, IndexStats, SubFolder};

use crate::engine::{self, Engine, Reply, Request};
use crate::form::{FormError, GpsMode, SearchForm};
use crate::map::{MapState, Plan};
use crate::picker::FolderPicker;
use crate::results::{PAGE_SIZE, Results};

/// Quiet time after the last change before a new search starts.
pub const DEBOUNCE: Duration = Duration::from_millis(300);
/// Number of values asked for per facet list.
pub const FACET_LIMIT: usize = 200;
/// Most hits a repeated search fetches in its first page (the rest is paged in while scrolling).
const MAX_REFRESH: u64 = 5_000;
/// How long a status message stays.
const STATUS_TTL: Duration = Duration::from_secs(8);

/// A question the user has to answer before something is changed.
#[derive(Clone, Debug, PartialEq)]
pub enum Dialog {
    NewSpace(String),
    RenameSpace {
        id: SpaceId,
        name: String,
    },
    /// `orphans`: roots that are in no space after the deletion, as (id, path).
    DeleteSpace {
        id: SpaceId,
        name: String,
        orphans: Vec<(RootId, String)>,
    },
    RemoveFolder {
        space: SpaceId,
        root: RootId,
        sub_path: String,
        label: String,
        orphans: Vec<(RootId, String)>,
    },
    /// More than half of a folder's files seem gone: `count` index entries are only removed after this answer.
    RemoveMissing {
        root: RootId,
        label: String,
        count: u64,
    },
    SaveSearch(String),
}

/// A short message in the left column.
#[derive(Clone, Debug)]
pub struct Status {
    pub text: String,
    pub error: bool,
    at: Instant,
}

/// Why the list of all hits is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selecting {
    /// Ctrl+A: all of them are picked.
    All,
    /// A new search: the picked files that are still hits stay.
    Keep,
}

/// How a hit was clicked (see [`Library::click`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// Selects only this hit.
    Plain,
    /// Ctrl click: adds or removes it.
    Toggle,
    /// Shift click: the range from the anchor; `add` (Ctrl as well) keeps the files picked before.
    Range { add: bool },
}

#[derive(Clone, Copy, Debug)]
enum PickFor {
    AddFolder(SpaceId),
    Relocate(RootId),
}

type Picked = (PickFor, Option<PathBuf>);

/// A mark the user set and the store may not have shown in a search answer yet.
struct PendingMark {
    /// The latest wanted value.
    mark: Mark,
    /// `SetMark` requests sent for the file whose answer is still missing.
    outstanding: u32,
    /// Set when the last answer arrived: the search generation then current. An answer of a later generation was
    /// asked after the write, so it shows the stored value and the entry can go.
    settled_at: Option<u64>,
}

pub struct Library {
    pub spaces: Vec<Space>,
    pub roots: Vec<Root>,
    pub saved: Vec<(i64, String, Query)>,
    /// File count per space and of all files; `None` until the first answer.
    pub counts: Vec<(SpaceId, u64)>,
    pub all_count: Option<u64>,
    /// File count per distinct (root, sub path) of the spaces' folders; empty until the first answer.
    pub folder_counts: Vec<(RootId, String, u64)>,
    /// The folder tree: the folders below (root, sub path), `None` while they are asked for. Kept across refreshes
    /// (the old list shows until the new one arrives).
    subfolders: HashMap<(RootId, String), Option<Vec<SubFolder>>>,
    /// Generation of the folder tree (own counter; raised when the index changed).
    subfolders_gen: u64,
    /// The selected folder was set from outside the tree (saved search): its parents are opened once.
    pub reveal_folder: bool,
    /// The last answer of the statistics page; `None` until the first one.
    pub stats: Option<Result<IndexStats, String>>,
    /// The hits of the last accepted search, loaded page by page.
    pub results: Results,
    /// The file the user selected in the results (the details column shows it): the current one of a selection.
    pub selected: Option<FileId>,
    /// The files picked with Ctrl / Shift click or Ctrl+A (see [`Library::selected_ids`]); empty or one entry when
    /// only `selected` counts.
    selection: BTreeSet<FileId>,
    /// Where a Shift click starts its range: the file of the last plain or Ctrl click.
    anchor: Option<FileId>,
    /// Every hit of the search of a generation (asked for by Ctrl+A or to keep a selection across a new search).
    all_hits: Option<(u64, Vec<HitRef>)>,
    /// The list of all hits of this generation is asked for, and why.
    selecting: Option<(u64, Selecting)>,
    /// Index of a hit the results view has to bring into view (set when the selection moved by key).
    pub scroll_to: Option<usize>,
    /// Rows (grid) or hits (list) the results view drew last frame.
    pub visible_rows: std::ops::Range<usize>,
    /// The list of spaces arrived (before that, "no spaces" is not known).
    pub spaces_known: bool,
    /// The file the user asked to open in the system's program ("Open", the play button); the app takes it.
    pub open_request: Option<FileId>,
    /// The file the lightbox shows; None while it is closed.
    pub lightbox: Option<FileId>,
    /// The details of the selected file, once the index answered.
    pub detail: Option<FileDetail>,
    /// Why the details of the selected file could not be loaded.
    pub detail_error: Option<String>,
    /// The file the details were asked for (they are asked again only when the selection changes).
    detail_for: Option<FileId>,
    pub facets: Vec<(Facet, Vec<(String, u64)>)>,
    pub form: SearchForm,
    pub show_more_filters: bool,
    /// The tab of the search form shown (kept while the form is closed, not across restarts).
    pub form_tab: crate::form::FormTab,
    /// Text typed into the "add keyword" field of the full form.
    pub keyword_input: String,
    pub dialog: Option<Dialog>,
    pub status: Option<Status>,
    /// Space whose folder list is to be opened (set after adding a folder).
    pub open_space: Option<SpaceId>,
    /// Roots the user asked to index now (taken by the indexing code).
    pub index_requests: Vec<RootId>,
    /// Roots whose withheld deletions the user confirmed, with the number of files the question named (taken by the
    /// indexing code; each answer counts once, and for at most that many files).
    pub confirmed_deletions: Vec<(RootId, u64)>,
    /// Roots whose index entries the user agreed to delete (no space refers to them any more); sent by
    /// `release_doomed` once the indexer does not work on them.
    pub doomed_roots: Vec<RootId>,
    /// The startup cleanup of interrupted runs was answered (indexing must not start before).
    pub reset_done: bool,
    /// Number of the last cleanup that was asked for; an answer with another number is from an earlier store.
    pub reset_epoch: u64,
    /// Demo mode: nothing is indexed and no folder is added.
    pub demo: bool,
    /// Placeholder thumbnails were queued again: a thumbnail run for all roots is wanted.
    pub thumbs_job: bool,
    /// Set by the app while the index is being moved: changes wait in the outbox (a change to a table that was
    /// already copied would be lost when the app switches to the copy).
    pub hold_writes: bool,
    /// The map view: its section, clusters and tile source.
    pub map: MapState,
    /// The IPTC edit area is shown (set by the app each frame): it takes Esc, so Ctrl+A and Esc of the results wait.
    pub editor_open: bool,
    errors: Vec<FormError>,
    gen_no: u64,
    /// Generation of the last space counts asked for (own counter: the counts do not depend on the query).
    counts_gen: u64,
    /// Generation of the last statistics asked for, and whether its answer is still awaited.
    stats_gen: u64,
    stats_loading: bool,
    /// The statistics page is open (it asks once per opening).
    stats_open: bool,
    /// The last valid query that was searched.
    applied: Option<Query>,
    last_form: SearchForm,
    changed_at: Option<Instant>,
    immediate: bool,
    started: bool,
    outbox: Vec<Request>,
    /// One entry per sent `DeleteSpace` / `RemoveFolder` (answered in order): the roots the user saw in the question.
    pending_deletes: VecDeque<HashSet<RootId>>,
    /// Marks the user set that the store may not show in a search answer yet (searches and `SetMark` run on different
    /// threads, so an answer can overtake a write). Laid over every arriving search answer.
    marks: HashMap<FileId, PendingMark>,
    /// One entry per sent `SetMark` (answered in order): its file.
    mark_queue: VecDeque<FileId>,
    /// A `SetMark` failed; one search follows once no `SetMark` is outstanding.
    mark_failed: bool,
    picker: Arc<dyn FolderPicker>,
    pick_tx: Sender<Picked>,
    pick_rx: Receiver<Picked>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

/// The query for the value list of `facet`: the current form without the facet's own field (so the camera list keeps
/// showing all cameras). `None` while the form has an invalid field.
pub fn facet_query(form: &SearchForm, facet: Facet) -> Option<Query> {
    form.to_query().ok().map(|q| without_own_field(q, facet))
}

fn without_own_field(mut q: Query, facet: Facet) -> Query {
    match facet {
        Facet::Make => q.make = None,
        Facet::Model => q.model = None,
        Facet::Lens => q.lens = None,
        Facet::Keyword => q.keywords.clear(),
        Facet::Person => q.persons.clear(),
        Facet::Category => q.category = None,
        Facet::Country => q.country = None,
        Facet::City => q.city = None,
        Facet::TagKey(_) => q.tags.clear(),
    }
    q
}

/// Whether `space` lists the folder `scope`.
/// True if `scope` is one of the space's folders or lies below one of them.
fn has_folder(space: &Space, scope: &FolderScope) -> bool {
    space
        .folders
        .iter()
        .any(|f| f.root_id == scope.root && is_within(&scope.sub_path, &f.sub_path))
}

/// True if sub-path `path` is `folder` or lies below it (`""` is the whole root).
pub(crate) fn is_within(path: &str, folder: &str) -> bool {
    folder.is_empty() || path == folder || path.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Requests that change the index (held back while it is being moved).
fn writes(r: &Request) -> bool {
    !matches!(
        r,
        Request::Search { .. }
            | Request::Facet { .. }
            | Request::Stats { .. }
            | Request::Subfolders { .. }
            | Request::SpaceCounts { .. }
            | Request::Detail { .. }
            | Request::MapClusters { .. }
            | Request::HitRefs { .. }
            | Request::Spaces
            | Request::Roots
            | Request::SavedSearches
    )
}

/// `Done` replies that answer a `DeleteSpace` / `RemoveFolder` request.
fn is_delete(what: &str) -> bool {
    matches!(what, "space.deleted" | "folder.removed")
}

/// The message for a failed operation: which operation, and why.
fn failure_text(cat: &Catalog, what: &str, error: &str) -> String {
    let key = match what {
        "space.created" => "space.created.failed",
        "space.renamed" => "space.renamed.failed",
        "space.deleted" => "space.deleted.failed",
        "folder.removed" => "folder.removed.failed",
        "root.deleted" => "root.deleted.failed",
        "root.relocated" => "root.relocated.failed",
        "search.saved" => "search.saved.failed",
        "search.deleted" => "search.deleted.failed",
        "mark.set" => "mark.failed",
        "thumbs.requeued" => "thumbs.requeued.failed",
        "edit.saved" | "edit.batch_item" => "edit.index_failed",
        "index.reset_failed" => {
            return cat.trf("status.with_detail", &[("text", cat.tr(what)), ("error", error)]);
        }
        _ => return cat.trf("status.failed", &[("error", error)]),
    };
    cat.trf(key, &[("error", error)])
}

impl Library {
    pub fn new(picker: Arc<dyn FolderPicker>, notify: Arc<dyn Fn() + Send + Sync>) -> Library {
        let (pick_tx, pick_rx) = mpsc::channel();
        let form = SearchForm::default();
        Library {
            spaces: Vec::new(),
            roots: Vec::new(),
            saved: Vec::new(),
            counts: Vec::new(),
            all_count: None,
            folder_counts: Vec::new(),
            subfolders: HashMap::new(),
            subfolders_gen: 0,
            reveal_folder: false,
            results: Results::default(),
            selected: None,
            selection: BTreeSet::new(),
            anchor: None,
            all_hits: None,
            selecting: None,
            scroll_to: None,
            visible_rows: 0..0,
            spaces_known: false,
            open_request: None,
            lightbox: None,
            detail: None,
            detail_error: None,
            detail_for: None,
            facets: Vec::new(),
            last_form: form.clone(),
            form,
            show_more_filters: false,
            form_tab: crate::form::FormTab::General,
            keyword_input: String::new(),
            dialog: None,
            status: None,
            open_space: None,
            index_requests: Vec::new(),
            confirmed_deletions: Vec::new(),
            doomed_roots: Vec::new(),
            reset_done: false,
            reset_epoch: 0,
            demo: false,
            thumbs_job: false,
            hold_writes: false,
            map: MapState::default(),
            editor_open: false,
            errors: Vec::new(),
            gen_no: 0,
            counts_gen: 0,
            stats: None,
            stats_gen: 0,
            stats_loading: false,
            stats_open: false,
            applied: None,
            changed_at: None,
            immediate: false,
            started: false,
            outbox: Vec::new(),
            pending_deletes: VecDeque::new(),
            marks: HashMap::new(),
            mark_queue: VecDeque::new(),
            mark_failed: false,
            picker,
            pick_tx,
            pick_rx,
            notify,
        }
    }

    pub fn set_picker(&mut self, picker: Arc<dyn FolderPicker>) {
        self.picker = picker;
    }

    /// How many changes wait in the outbox because writes are held back.
    pub fn held_writes(&self) -> usize {
        self.outbox.iter().filter(|r| writes(r)).count()
    }

    /// The engine was (re)started: everything is asked for again.
    pub fn restart(&mut self) {
        self.started = false;
    }

    /// The index was replaced by another one whose ids mean other spaces, folders and files ("Nur umschalten",
    /// opening again from the config). Everything that names an id of the old index is forgotten: held changes,
    /// open questions and given answers, index requests, the selection, the details, and the lists the UI shows
    /// until the new index answered. The form stays (an unknown space is cleared once the spaces arrive).
    pub fn store_changed(&mut self) {
        self.outbox.retain(|r| !writes(r));
        self.pending_deletes.clear();
        self.marks.clear();
        self.mark_queue.clear();
        self.mark_failed = false;
        self.dialog = None;
        self.confirmed_deletions.clear();
        self.doomed_roots.clear();
        self.index_requests.clear();
        self.selected = None;
        self.selection.clear();
        self.anchor = None;
        self.all_hits = None;
        self.selecting = None;
        self.detail = None;
        self.detail_error = None;
        self.detail_for = None;
        self.open_request = None;
        self.lightbox = None;
        self.open_space = None;
        self.scroll_to = None;
        self.spaces.clear();
        self.roots.clear();
        self.saved.clear();
        self.counts.clear();
        self.all_count = None;
        self.folder_counts.clear();
        self.subfolders.clear();
        self.subfolders_gen += 1;
        self.reveal_folder = false;
        self.stats = None;
        self.stats_gen += 1;
        self.stats_loading = false;
        self.facets.clear();
        self.spaces_known = false;
        self.results.clear();
        self.map.reset();
        self.restart();
    }

    /// Sends the deletion of the doomed roots that `busy` (the indexer works on it, or will) does not hold back; the
    /// others wait (deleting a root under a running scan makes that run fail).
    pub fn release_doomed(&mut self, busy: impl Fn(RootId) -> bool) {
        let (wait, free): (Vec<RootId>, Vec<RootId>) = self.doomed_roots.iter().partition(|r| busy(**r));
        self.doomed_roots = wait;
        if !free.is_empty() {
            self.outbox.push(Request::DeleteRoots(free));
        }
    }

    /// Errors of the form as it is now, per field.
    pub fn errors(&self) -> &[FormError] {
        &self.errors
    }

    pub fn error_of(&self, field: crate::form::Field) -> Option<&'static str> {
        self.errors.iter().find(|e| e.field == field).map(|e| e.key)
    }

    /// Whether some text outside the hit list needs a CJK font: names of spaces, folders and saved searches, facet
    /// values and keywords of the sidebar, the search text, and the texts of the selected file.
    pub fn shows_cjk(&self) -> bool {
        use crate::fonts::{contains_cjk, detail_has_cjk};
        self.spaces
            .iter()
            .any(|s| contains_cjk(&s.name) || s.folders.iter().any(|f| contains_cjk(&f.sub_path)))
            || self
                .roots
                .iter()
                .any(|r| contains_cjk(&r.label) || contains_cjk(&r.path))
            || self.saved.iter().any(|(_, name, _)| contains_cjk(name))
            || self.facets.iter().any(|(_, v)| v.iter().any(|(s, _)| contains_cjk(s)))
            || self.form.keywords.iter().any(|k| contains_cjk(k))
            || contains_cjk(&self.form.text)
            || self.detail.as_ref().is_some_and(detail_has_cjk)
    }

    pub fn facet_values(&self, facet: Facet) -> &[(String, u64)] {
        self.facets
            .iter()
            .find(|(f, _)| *f == facet)
            .map_or(&[][..], |(_, v)| v.as_slice())
    }

    pub fn space_count(&self, id: SpaceId) -> Option<u64> {
        self.counts.iter().find(|(s, _)| *s == id).map(|(_, n)| *n)
    }

    /// Files in the folder `sub_path` of root `root`; `None` until the counts arrived.
    pub fn folder_count(&self, root: RootId, sub_path: &str) -> Option<u64> {
        self.folder_counts
            .iter()
            .find(|(r, p, _)| *r == root && p == sub_path)
            .map(|(_, _, n)| *n)
    }

    pub fn root(&self, id: RootId) -> Option<&Root> {
        self.roots.iter().find(|r| r.id == id)
    }

    // ---- frame -----------------------------------------------------------------------------------------------

    /// Once per frame before drawing: starts, collects replies and picked paths, runs the live search. Returns when
    /// the next frame is needed even without input.
    pub fn tick(&mut self, engine: &Engine, cat: &Catalog, now: Instant) -> Option<Duration> {
        if !self.started {
            self.started = true;
            self.outbox.push(Request::Spaces);
            self.outbox.push(Request::Roots);
            self.outbox.push(Request::SavedSearches);
            self.research();
        }
        for reply in engine.poll() {
            self.handle(reply, cat, now);
        }
        while let Ok((purpose, path)) = self.pick_rx.try_recv() {
            self.picked(purpose, path);
        }
        if self.form != self.last_form {
            self.last_form = self.form.clone();
            self.errors = self.form.to_query().err().unwrap_or_default();
            self.changed_at = Some(now);
        }
        let mut wait = None;
        if let Some(at) = self.changed_at {
            let due = at + if self.immediate { Duration::ZERO } else { DEBOUNCE };
            if now >= due {
                self.changed_at = None;
                self.immediate = false;
                if let Ok(q) = self.form.to_query()
                    && self.applied.as_ref() != Some(&q)
                {
                    self.search(q);
                }
            } else {
                wait = Some(due - now);
            }
        }
        if let Some(s) = &self.status {
            if now.duration_since(s.at) >= STATUS_TTL {
                self.status = None;
            } else {
                let left = STATUS_TTL - now.duration_since(s.at);
                wait = Some(wait.map_or(left, |w: Duration| w.min(left)));
            }
        }
        self.flush(engine);
        wait
    }

    /// Sends what the UI queued during this frame.
    pub fn flush(&mut self, engine: &Engine) {
        self.sync_detail();
        let held = self.hold_writes;
        let (mut send, keep): (Vec<Request>, Vec<Request>) = self.outbox.drain(..).partition(|r| !held || !writes(r));
        self.outbox = keep;
        // hits, then details, then facets and counts (stable: changes keep their order)
        send.sort_by_key(engine::priority);
        for request in send {
            engine.send(request);
        }
    }

    // ---- searching -------------------------------------------------------------------------------------------

    /// Starts a search with a new generation, then the facet lists (the hits come first: the query thread works one
    /// request at a time, and on a slow server every request ahead of the search delays the hits).
    fn search(&mut self, q: Query) {
        // The same query again (after an index change, retry): ask for as many hits as are loaded, so the scroll
        // position and the selection stay valid. A changed query starts at the top with one page.
        let limit = if self.applied.as_ref() == Some(&q) {
            (self.results.hits.len() as u64).clamp(PAGE_SIZE, MAX_REFRESH)
        } else {
            PAGE_SIZE
        };
        self.gen_no += 1;
        let r#gen = self.gen_no;
        self.outbox.push(Request::Search {
            r#gen,
            query: q.clone(),
            page: Page { offset: 0, limit },
        });
        for facet in [Facet::Make, Facet::Keyword] {
            self.outbox.push(Request::Facet {
                r#gen,
                query: without_own_field(q.clone(), facet),
                facet,
                limit: FACET_LIMIT,
            });
        }
        self.applied = Some(q);
        self.results.begin(r#gen);
    }

    /// Searches again with the last valid query (after something changed in the index, at start, "Retry"), and asks
    /// for the space counts again (they only change with the index, not with the query).
    pub fn research(&mut self) {
        self.map.invalidate();
        let q = self
            .applied
            .clone()
            .or_else(|| self.form.to_query().ok())
            .unwrap_or_default();
        self.search(q);
        self.request_counts();
    }

    /// Asks for the number of files per space and of all files.
    fn request_counts(&mut self) {
        self.counts_gen += 1;
        self.outbox.push(Request::SpaceCounts { r#gen: self.counts_gen });
        self.refresh_subfolders();
    }

    /// The folders below `parent` of root `root`; `None` until they arrived (the first call asks for them).
    pub fn subfolders(&mut self, root: RootId, parent: &str) -> Option<&[SubFolder]> {
        let key = (root, parent.to_string());
        if !self.subfolders.contains_key(&key) {
            self.subfolders.insert(key.clone(), None);
            self.outbox.push(Request::Subfolders {
                r#gen: self.subfolders_gen,
                root,
                parent: parent.to_string(),
            });
        }
        self.subfolders.get(&key).and_then(|v| v.as_deref())
    }

    /// The index changed (with the counts): every folder list shown so far is asked for again; the old lists stay
    /// until the new ones arrive.
    fn refresh_subfolders(&mut self) {
        self.subfolders_gen += 1;
        let keys: Vec<(RootId, String)> = self.subfolders.keys().cloned().collect();
        for (root, parent) in keys {
            self.outbox.push(Request::Subfolders {
                r#gen: self.subfolders_gen,
                root,
                parent,
            });
        }
    }

    /// Asks for the counts and sizes of the index (the statistics page; at opening and after "Refresh").
    pub fn request_stats(&mut self) {
        self.stats_gen += 1;
        self.stats_loading = true;
        self.outbox.push(Request::Stats { r#gen: self.stats_gen });
    }

    /// Called every frame with whether the statistics page is shown: asks once when it opens (and says so).
    pub fn stats_opened(&mut self, open: bool) -> bool {
        let opened = open && !self.stats_open;
        if opened {
            self.request_stats();
        }
        self.stats_open = open;
        opened
    }

    /// The answer to the last request for statistics is still awaited.
    pub fn stats_loading(&self) -> bool {
        self.stats_loading
    }

    /// The results view drew up to hit `last_visible`: asks for the next page when it is near.
    pub fn request_more(&mut self, last_visible: usize) {
        if let Some(page) = self.results.wants_more(last_visible)
            && let Some(query) = self.applied.clone()
        {
            self.results.mark_requested();
            self.outbox.push(Request::Search {
                r#gen: self.gen_no,
                query,
                page,
            });
        }
    }

    /// Sorts by `field` (a click on a column header): the same field flips the direction, a new one starts with its
    /// natural direction (dates newest first, texts A to Z). Searches at once.
    pub fn sort_by(&mut self, field: SortField) {
        if self.form.sort == field {
            self.form.sort_desc = !self.form.sort_desc;
        } else {
            self.form.sort = field;
            self.form.sort_desc = matches!(field, SortField::TakenAt | SortField::IndexedAt | SortField::Size);
        }
        self.immediate = true;
    }

    /// Whether the form restricts the search (the chosen space or folder and the sort order do not count).
    pub fn has_filters(&self) -> bool {
        let base = SearchForm {
            space: self.form.space,
            folder: self.form.folder.clone(),
            sort: self.form.sort,
            sort_desc: self.form.sort_desc,
            ..SearchForm::default()
        };
        self.form != base
    }

    /// Asks for the details when the selection changed (once per change, not once per frame).
    fn sync_detail(&mut self) {
        if self.selected != self.detail_for {
            self.detail_for = self.selected;
            self.detail = None;
            self.detail_error = None;
            if let Some(id) = self.selected {
                self.outbox.push(Request::Detail { id });
            }
        }
    }

    /// Asks for the details of the selected file again, keeping the shown ones until the answer (after an edit).
    fn reload_detail(&mut self) {
        if let Some(id) = self.selected {
            self.detail_for = Some(id);
            self.outbox.push(Request::Detail { id });
        }
    }

    /// A file's IPTC was written: its new size, mtime and metadata go to the index (held back while the index is
    /// moved, like every change). The answer (`edit.saved`) says so, reloads the details and searches again.
    /// With `quiet` (one file of an edit of several) the answer says nothing and does not search; [`Self::edits_done`]
    /// does that once for all of them.
    pub fn save_edited(&mut self, id: FileId, written: deepdive_core::edit::Written, quiet: bool) {
        self.outbox.push(Request::SaveEdited {
            id,
            size: written.size,
            mtime: written.mtime,
            extracted: Box::new(written.extracted),
            quiet,
        });
    }

    /// An edit of several files ended: once the index stored all of them (`edit.batch_saved`, answered after the
    /// `SaveEdited` sent before), the search runs again and the details reload.
    pub fn edits_done(&mut self) {
        self.outbox.push(Request::EditsDone);
    }

    // ---- selection of several files -----------------------------------------------------------------------------

    /// A click on hit `id`: a plain click selects only it, a Ctrl click adds or removes it, a Shift click selects
    /// the hits from the anchor (the last plain or Ctrl click) to it (with Ctrl as well: adds them).
    pub fn click(&mut self, id: FileId, how: Click) {
        self.forget_select_all();
        match how {
            Click::Plain => {
                self.selection = BTreeSet::from([id]);
                self.selected = Some(id);
                self.anchor = Some(id);
            }
            Click::Toggle => {
                let mut set: BTreeSet<FileId> = self.selected_ids().into_iter().collect();
                if set.remove(&id) {
                    if self.selected == Some(id) {
                        // the current file is the first one still picked (in the order of the hits)
                        self.selected = self.in_hit_order(&set).first().copied().or(self.selected);
                    }
                } else {
                    set.insert(id);
                    self.selected = Some(id);
                }
                self.selection = set;
                self.anchor = Some(id);
            }
            Click::Range { add } => {
                let anchor = self.anchor.or(self.selected).unwrap_or(id);
                let (Some(a), Some(b)) = (self.results.index_of(anchor), self.results.index_of(id)) else {
                    return self.click(id, Click::Plain);
                };
                let range = self.results.hits[a.min(b)..=a.max(b)].iter().map(|h| h.id);
                if add {
                    let mut set: BTreeSet<FileId> = self.selected_ids().into_iter().collect();
                    set.extend(range);
                    self.selection = set;
                } else {
                    self.selection = range.collect();
                }
                self.selected = Some(id);
                self.anchor = Some(anchor);
            }
        }
    }

    /// Ctrl+A: every hit of the search, the ones not loaded yet included. The loaded ones are picked at once; when
    /// there are more, the list of all hits is asked for (the selection is "pending" until it arrives).
    pub fn select_all(&mut self) {
        self.selection = self.results.hits.iter().map(|h| h.id).collect();
        if self.selected.is_none() {
            self.selected = self.results.hits.first().map(|h| h.id);
        }
        if let Some(all) = self.current_refs() {
            self.selection = all.iter().map(|h| h.id).collect();
            self.selecting = None;
        } else if !self.all_loaded() {
            self.ask_refs(Selecting::All);
        }
    }

    /// Every hit of the search is loaded (the hits answer the newest search and none are missing).
    fn all_loaded(&self) -> bool {
        self.results.answered
            && !self.results.loading
            && self.results.gen_no == self.gen_no
            && self.results.hits.len() as u64 >= self.results.total
    }

    /// The list of all hits, when it answers the newest search.
    fn current_refs(&self) -> Option<&[HitRef]> {
        self.all_hits
            .as_ref()
            .filter(|(g, _)| *g == self.gen_no)
            .map(|(_, refs)| refs.as_slice())
    }

    /// Asks for every hit of the newest search (one request per generation).
    fn ask_refs(&mut self, why: Selecting) {
        let Some(query) = self.applied.clone() else { return };
        let asked = self.selecting.is_some_and(|(g, _)| g == self.gen_no);
        // select all wins over keeping the picked ones
        let why = match self.selecting {
            Some((_, Selecting::All)) if asked => Selecting::All,
            _ => why,
        };
        self.selecting = Some((self.gen_no, why));
        if !asked {
            self.outbox.push(Request::HitRefs {
                r#gen: self.gen_no,
                query,
            });
        }
    }

    /// The list of all hits is still asked for (Ctrl+A, or a selection kept across a new search): "Edit N files"
    /// waits for it.
    pub fn selection_pending(&self) -> bool {
        self.selecting.is_some()
    }

    /// The answer with every hit of the search of generation `r#gen`.
    fn refs_arrived(&mut self, r#gen: u64, result: Result<Vec<HitRef>, String>, cat: &Catalog, now: Instant) {
        if r#gen != self.gen_no {
            return; // an older search: a newer request is on its way (or follows its first page)
        }
        let why = self.selecting.filter(|(g, _)| *g == r#gen).map(|(_, w)| w);
        self.selecting = None;
        match result {
            Ok(refs) => {
                match why {
                    Some(Selecting::All) => self.selection = refs.iter().map(|h| h.id).collect(),
                    Some(Selecting::Keep) => {
                        let present: HashSet<FileId> = refs.iter().map(|h| h.id).collect();
                        self.keep_only(&present);
                    }
                    None => {}
                }
                self.all_hits = Some((r#gen, refs));
            }
            Err(e) => {
                if why == Some(Selecting::Keep) {
                    // at least nothing that is no hit any more stays picked
                    let present: HashSet<FileId> = self.results.hits.iter().map(|h| h.id).collect();
                    self.keep_only(&present);
                }
                self.say(cat.trf("status.failed", &[("error", &e)]), true, now);
            }
        }
    }

    /// Drops the picked files that are not among `present` (and the anchor with them).
    fn keep_only(&mut self, present: &HashSet<FileId>) {
        self.selection.retain(|id| present.contains(id));
        if self.anchor.is_some_and(|id| !present.contains(&id)) {
            self.anchor = None;
        }
    }

    /// A new result set arrived (its first page): the picked files stay as far as they are still hits.
    fn keep_selection(&mut self) {
        if self.selection.len() < 2 && self.selecting.is_none() {
            return;
        }
        if self.all_loaded() {
            let present: HashSet<FileId> = self.results.hits.iter().map(|h| h.id).collect();
            self.keep_only(&present);
            self.selecting = None;
        } else if let Some(all) = self.current_refs() {
            let present: HashSet<FileId> = all.iter().map(|h| h.id).collect();
            self.keep_only(&present);
            self.selecting = None;
        } else {
            self.ask_refs(Selecting::Keep);
        }
    }

    /// The selected files with what an edit needs (root, path, name), in the order of the hits; files not loaded
    /// come from the list of all hits.
    pub fn selected_refs(&self) -> Vec<HitRef> {
        let loaded = self.results.hits.iter().map(|h| HitRef {
            id: h.id,
            root_id: h.root_id,
            rel_path: h.rel_path.clone(),
            name: h.name.clone(),
        });
        let picked: HashSet<FileId> = self.selected_ids().into_iter().collect();
        let mut seen = HashSet::new();
        let mut refs: Vec<HitRef> = loaded.filter(|h| picked.contains(&h.id) && seen.insert(h.id)).collect();
        if refs.len() < picked.len()
            && let Some((_, all)) = &self.all_hits
        {
            refs.extend(
                all.iter()
                    .filter(|h| picked.contains(&h.id) && seen.insert(h.id))
                    .cloned(),
            );
        }
        refs
    }

    /// A click or key picked files after Ctrl+A: its answer must not replace them.
    fn forget_select_all(&mut self) {
        if self.selecting.is_some_and(|(_, why)| why == Selecting::All) {
            self.selecting = None;
        }
    }

    /// Esc: back to the current file alone. Returns whether there was a selection of several to clear.
    pub fn clear_selection(&mut self) -> bool {
        self.forget_select_all();
        let several = self.selection.len() >= 2;
        self.selection.clear();
        several
    }

    /// Selects `id` alone (moved by key, clicked on the map).
    pub fn select_one(&mut self, id: FileId) {
        self.forget_select_all();
        self.selection.clear();
        self.selected = Some(id);
        self.anchor = Some(id);
    }

    /// Whether hit `id` is drawn as selected.
    pub fn is_selected(&self, id: FileId) -> bool {
        self.selected == Some(id) || (self.selection.len() >= 2 && self.selection.contains(&id))
    }

    /// The selected files in the order of the hits: those picked when several are, else the current one.
    pub fn selected_ids(&self) -> Vec<FileId> {
        if self.selection.len() >= 2 {
            self.in_hit_order(&self.selection)
        } else {
            self.selected.into_iter().collect()
        }
    }

    /// How many files are selected (more than one only with Ctrl / Shift / Ctrl+A).
    pub fn selection_len(&self) -> usize {
        if self.selection.len() >= 2 {
            self.selection.len()
        } else {
            usize::from(self.selected.is_some())
        }
    }

    /// The loaded hits come first (they are the start of the search); picked files not loaded yet follow in the order
    /// of the list of all hits (or by id while it is not there).
    fn in_hit_order(&self, set: &BTreeSet<FileId>) -> Vec<FileId> {
        let mut ids: Vec<FileId> = self
            .results
            .hits
            .iter()
            .map(|h| h.id)
            .filter(|id| set.contains(id))
            .collect();
        if ids.len() < set.len() {
            let mut seen: HashSet<FileId> = ids.iter().copied().collect();
            if let Some((_, all)) = &self.all_hits {
                ids.extend(
                    all.iter()
                        .map(|h| h.id)
                        .filter(|id| set.contains(id) && seen.insert(*id)),
                );
            }
            ids.extend(set.iter().copied().filter(|id| seen.insert(*id)));
        }
        ids
    }

    /// Opens a file in the system's program; the app takes `open_request` and opens the file.
    pub fn request_open(&mut self, id: FileId) {
        self.open_request = Some(id);
    }

    /// Shows `id` in the lightbox (double click on a hit); it becomes the selection as well.
    pub fn open_lightbox(&mut self, id: FileId) {
        self.selected = Some(id);
        self.lightbox = Some(id);
    }

    pub fn close_lightbox(&mut self) {
        self.lightbox = None;
    }

    /// The files the lightbox wants at full size: the shown image, the next and the previous one (images only).
    /// Empty while it is closed.
    pub fn lightbox_wanted(&self) -> Vec<FileId> {
        let Some(index) = self.lightbox.and_then(|id| self.results.index_of(id)) else {
            return Vec::new();
        };
        let hits = &self.results.hits;
        [Some(index), index.checked_add(1), index.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter_map(|i| hits.get(i))
            .filter(|h| h.kind == deepdive_core::model::FileKind::Image)
            .map(|h| h.id)
            .collect()
    }

    /// Number of hits of the last accepted search, `None` before the first one.
    pub fn total(&self) -> Option<u64> {
        self.results.answered.then_some(self.results.total)
    }

    /// The selected hit, if it is among the loaded ones.
    pub fn selected_hit(&self) -> Option<&deepdive_core::query::Hit> {
        let id = self.selected?;
        self.results.hits.iter().find(|h| h.id == id)
    }

    /// The user clicked a space (or "Alle Dateien"): search at once.
    pub fn select_space(&mut self, space: Option<SpaceId>) {
        if self.form.space != space || self.form.folder.is_some() {
            self.form.space = space;
            self.form.folder = None;
            self.immediate = true;
        }
    }

    /// The user clicked a folder under `space`: only that folder is searched (the space is not selected then).
    pub fn select_folder(&mut self, space: SpaceId, scope: FolderScope) {
        let folder = Some((Some(space), scope));
        if self.form.folder != folder || self.form.space.is_some() {
            self.form.folder = folder;
            self.form.space = None;
            self.immediate = true;
        }
        self.open_space = Some(space);
    }

    /// The form was replaced as a whole (saved search, reset): search at once.
    fn replace_form(&mut self, form: SearchForm) {
        self.form = form;
        self.immediate = true;
    }

    pub fn reset_form(&mut self) {
        let (space, folder) = (self.form.space, self.form.folder.clone());
        self.replace_form(SearchForm {
            space,
            folder,
            ..SearchForm::default()
        });
    }

    pub fn load_saved(&mut self, q: &Query) {
        let mut form = SearchForm::from_query(q);
        // highlight the folder under the first space that has it; no space lists it: "All files" (like a removed
        // folder). Before the spaces are known it waits for them (see `Reply::Spaces`).
        if let Some((under, scope)) = &mut form.folder {
            if under.is_none() {
                *under = self.spaces.iter().find(|s| has_folder(s, scope)).map(|s| s.id);
            }
            // that space is shown open, not marked
            if under.is_some() {
                self.open_space = *under;
            } else if self.spaces_known {
                form.folder = None;
            }
        }
        self.replace_form(form);
        // a subfolder deep in the tree: its parents are opened so it can be seen
        self.reveal_folder = self.form.folder.is_some();
    }

    // ---- map -------------------------------------------------------------------------------------------------

    /// The user drew an area on the map: it becomes the GPS filter of the search (searches at once).
    pub fn set_gps_area(&mut self, area: &GpsFilter) {
        self.form.set_bbox(area);
        self.immediate = true;
    }

    /// Takes the GPS filter off again.
    pub fn clear_gps_area(&mut self) {
        self.form.gps_mode = GpsMode::Any;
        self.immediate = true;
    }

    /// The map view shows `view`: asks for the clusters when they are needed (the first time for the whole world, to
    /// fit the section around the files). Returns how long to wait before the next frame is needed.
    pub fn map_tick(&mut self, view: MapRequest, now: Instant) -> Option<Duration> {
        let query = self.applied.clone()?;
        match self.map.plan(view, &query, now) {
            Plan::Send { r#gen, area } => {
                self.outbox.push(Request::MapClusters { r#gen, query, area });
                None
            }
            Plan::Wait(wait) => Some(wait),
            Plan::Nothing => None,
        }
    }

    // ---- replies ---------------------------------------------------------------------------------------------

    /// Shows a message in the left column.
    pub fn notice(&mut self, text: String, error: bool, now: Instant) {
        self.say(text, error, now);
    }

    fn say(&mut self, text: String, error: bool, now: Instant) {
        self.status = Some(Status { text, error, at: now });
    }

    fn handle(&mut self, reply: Reply, cat: &Catalog, now: Instant) {
        match reply {
            mut reply @ Reply::Search { .. } => {
                self.overlay_marks(&mut reply);
                let first_page = matches!(&reply, Reply::Search { page, result: Ok(_), .. } if page.offset == 0);
                if self.results.apply(reply) {
                    // new hits: the lightbox closes when its file is not among them any more
                    if self.lightbox.is_some_and(|id| self.results.index_of(id).is_none()) {
                        self.lightbox = None;
                    }
                    if first_page {
                        self.keep_selection();
                    }
                }
            }
            Reply::Facet { r#gen, facet, result } if engine::accept(self.gen_no, r#gen) => {
                if let Ok(values) = result {
                    self.facets.retain(|(f, _)| *f != facet);
                    self.facets.push((facet, values));
                }
            }
            Reply::MapClusters { r#gen, result } => self.map.apply(r#gen, result),
            Reply::HitRefs { r#gen, result } => self.refs_arrived(r#gen, result, cat, now),
            Reply::SpaceCounts {
                r#gen,
                counts,
                all,
                folders,
            } if engine::accept(self.counts_gen, r#gen) => {
                self.counts = counts;
                self.all_count = Some(all);
                self.folder_counts = folders;
            }
            Reply::Stats { r#gen, result } if engine::accept(self.stats_gen, r#gen) => {
                self.stats = Some(result);
                self.stats_loading = false;
            }
            Reply::Subfolders {
                r#gen,
                root,
                parent,
                result,
            } if engine::accept(self.subfolders_gen, r#gen) => {
                let list = result.unwrap_or_else(|e| {
                    log::warn!("folder tree: {e}");
                    Vec::new()
                });
                self.subfolders.insert((root, parent), Some(list));
            }
            Reply::Spaces(Ok(spaces)) => {
                let space_gone = self.form.space.is_some_and(|s| !spaces.iter().any(|x| x.id == s));
                let folder_gone = self.form.folder.as_ref().is_some_and(|(under, scope)| {
                    under.is_some_and(|u| !spaces.iter().any(|s| s.id == u && has_folder(s, scope)))
                });
                // a loaded folder that waited for the spaces: under the first that lists it, or "All files"
                let mut unplaced_gone = false;
                if let Some((under @ None, scope)) = &mut self.form.folder {
                    *under = spaces.iter().find(|s| has_folder(s, scope)).map(|s| s.id);
                    if under.is_some() {
                        self.open_space = *under;
                    } else {
                        unplaced_gone = true;
                    }
                }
                if space_gone || folder_gone || unplaced_gone {
                    self.select_space(None);
                }
                self.spaces = spaces;
                self.spaces_known = true;
            }
            Reply::ResetDone(epoch) => self.reset_done = self.reset_done || epoch == self.reset_epoch,
            Reply::Roots(Ok(roots)) => self.roots = roots,
            Reply::SavedSearches(Ok(saved)) => self.saved = saved,
            Reply::Spaces(Err(e)) | Reply::Roots(Err(e)) | Reply::SavedSearches(Err(e)) => {
                self.say(cat.trf("status.failed", &[("error", &e)]), true, now);
            }
            Reply::FolderAdded(result) => match result {
                Ok(added) => {
                    let text = match added {
                        FolderAdded::NewRoot(_) => cat.tr("folder.added.new_root").to_string(),
                        FolderAdded::InsideExisting { .. } => cat.tr("folder.added.inside").to_string(),
                        FolderAdded::MergedChildren { merged, .. } => {
                            cat.trf("folder.added.merged", &[("count", &merged.len().to_string())])
                        }
                        FolderAdded::AlreadyInSpace => cat.tr("folder.added.already").to_string(),
                    };
                    self.say(text, false, now);
                    self.research();
                }
                Err(e) => self.say(cat.trf("status.failed", &[("error", &e)]), true, now),
            },
            Reply::Done { what, result } => match result {
                Ok(_) if what == "mark.set" => self.mark_answered(false),
                // one file of an edit of several: the search runs once at the end
                Ok(_) if what == "edit.batch_item" => {}
                Ok(_) if what == "edit.batch_saved" => {
                    // the edit window shows the summary; the hits and the details show the new values
                    self.research();
                    self.reload_detail();
                }
                Ok(detail) => {
                    if is_delete(what) {
                        let confirmed = self.pending_deletes.pop_front().unwrap_or_default();
                        for id in detail.split(',').filter_map(|s| s.parse().ok()) {
                            if confirmed.contains(&id) && !self.doomed_roots.contains(&id) {
                                self.doomed_roots.push(id);
                            }
                        }
                    }
                    let text = if what == "thumbs.requeued" {
                        self.thumbs_job = detail.parse::<u64>().is_ok_and(|n| n > 0);
                        cat.trf(what, &[("count", &detail)])
                    } else {
                        cat.tr(what).to_string()
                    };
                    self.say(text, false, now);
                    if !matches!(what, "search.saved" | "search.deleted" | "thumbs.requeued") {
                        self.research();
                    }
                    if what == "edit.saved" {
                        // asked after the write: the details and the hits show the new values
                        self.reload_detail();
                    }
                }
                Err(e) => {
                    if is_delete(what) {
                        self.pending_deletes.pop_front();
                    }
                    self.say(failure_text(cat, what, &e), true, now);
                    if what == "mark.set" {
                        self.mark_answered(true);
                    }
                }
            },
            // Details of a file that is not selected any more are dropped.
            Reply::Detail { id, .. } if self.selected != Some(id) => {}
            Reply::Detail { result: Ok(detail), .. } => {
                self.detail_error = None;
                self.detail = Some(detail);
            }
            Reply::Detail { result: Err(e), .. } => {
                if self.detail.is_none() {
                    self.detail_error = Some(e);
                }
            }
            // Stale searches and facets are dropped.
            Reply::Facet { .. } | Reply::SpaceCounts { .. } | Reply::Stats { .. } | Reply::Subfolders { .. } => {}
        }
    }

    // ---- folder dialog ---------------------------------------------------------------------------------------

    /// Opens the folder dialog on its own thread (it blocks until closed); the result comes back through a channel.
    fn pick(&self, purpose: PickFor) {
        let (picker, tx, notify) = (self.picker.clone(), self.pick_tx.clone(), self.notify.clone());
        let spawned = std::thread::Builder::new().name("folder-dialog".into()).spawn(move || {
            let path = picker.pick_folder();
            let _ = tx.send((purpose, path));
            notify();
        });
        if let Err(e) = spawned {
            log::error!("cannot start the folder dialog: {e}");
        }
    }

    pub fn add_folder(&self, space: SpaceId) {
        if self.demo {
            return;
        }
        self.pick(PickFor::AddFolder(space));
    }

    pub fn relocate(&self, root: RootId) {
        if self.demo {
            return;
        }
        self.pick(PickFor::Relocate(root));
    }

    fn picked(&mut self, purpose: PickFor, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        match purpose {
            PickFor::AddFolder(space) => {
                self.open_space = Some(space);
                self.outbox.push(Request::AddFolder { space, path });
            }
            PickFor::Relocate(root) => self.outbox.push(Request::Relocate { root, path }),
        }
    }

    // ---- changes the user confirmed ---------------------------------------------------------------------------

    /// Roots among the folders selected by `removed` that no remaining folder of any space refers to, as (id, path).
    fn orphans(&self, removed: impl Fn(&Space, &SpaceFolder) -> bool) -> Vec<(RootId, String)> {
        let mut candidates: Vec<RootId> = Vec::new();
        let mut kept: HashSet<RootId> = HashSet::new();
        for space in &self.spaces {
            for folder in &space.folders {
                if removed(space, folder) {
                    candidates.push(folder.root_id);
                } else {
                    kept.insert(folder.root_id);
                }
            }
        }
        candidates.sort_unstable();
        candidates.dedup();
        candidates
            .into_iter()
            .filter(|id| !kept.contains(id))
            .map(|id| (id, self.root(id).map_or_else(|| id.to_string(), |r| r.path.clone())))
            .collect()
    }

    pub fn ask_delete_space(&mut self, id: SpaceId) {
        let Some(space) = self.spaces.iter().find(|s| s.id == id) else {
            return;
        };
        let name = space.name.clone();
        let orphans = self.orphans(|s, _| s.id == id);
        self.dialog = Some(Dialog::DeleteSpace { id, name, orphans });
    }

    pub fn ask_remove_folder(&mut self, space: SpaceId, folder: &SpaceFolder) {
        let orphans = self.orphans(|s, f| s.id == space && f == folder);
        let label = self.folder_label(folder);
        self.dialog = Some(Dialog::RemoveFolder {
            space,
            root: folder.root_id,
            sub_path: folder.sub_path.clone(),
            label,
            orphans,
        });
    }

    /// Name of a folder in a space: the root's path plus the sub path.
    pub fn folder_label(&self, folder: &SpaceFolder) -> String {
        let base = self
            .root(folder.root_id)
            .map_or_else(|| folder.root_id.to_string(), |r| r.path.clone());
        if folder.sub_path.is_empty() {
            base
        } else {
            format!("{base}/{}", folder.sub_path)
        }
    }

    /// The user confirmed `dialog` (with the text typed into it, if any).
    pub fn confirm(&mut self, dialog: Dialog) {
        match dialog {
            Dialog::NewSpace(name) => {
                let name = name.trim().to_string();
                if !name.is_empty() {
                    self.outbox.push(Request::CreateSpace(name));
                }
            }
            Dialog::RenameSpace { id, name } => {
                let name = name.trim().to_string();
                if !name.is_empty() {
                    self.outbox.push(Request::RenameSpace(id, name));
                }
            }
            Dialog::DeleteSpace { id, orphans, .. } => {
                self.pending_deletes
                    .push_back(orphans.iter().map(|(r, _)| *r).collect());
                self.outbox.push(Request::DeleteSpace(id));
            }
            Dialog::RemoveFolder {
                space,
                root,
                sub_path,
                orphans,
                ..
            } => {
                self.pending_deletes
                    .push_back(orphans.iter().map(|(r, _)| *r).collect());
                self.outbox.push(Request::RemoveFolder { space, root, sub_path });
            }
            Dialog::RemoveMissing { root, count, .. } => {
                // the number shown in the question is the most that may go (the job checks it again)
                self.confirmed_deletions.retain(|(r, _)| *r != root);
                self.confirmed_deletions.push((root, count));
            }
            Dialog::SaveSearch(name) => {
                let name = name.trim().to_string();
                if let (false, Ok(query)) = (name.is_empty(), self.form.to_query()) {
                    self.outbox.push(Request::SaveSearch { name, query });
                }
            }
        }
    }

    /// Stars `n` (1 to 5) for file `id`; the same value again takes them off. The hit is patched at once.
    pub fn toggle_stars(&mut self, id: FileId, n: u8) {
        self.change_mark(id, |m| m.stars = if m.stars == Some(n) { None } else { Some(n) });
    }

    /// Colour `c` for file `id`; the same colour again takes it off.
    pub fn toggle_color(&mut self, id: FileId, c: MarkColor) {
        self.change_mark(id, |m| m.color = if m.color == Some(c) { None } else { Some(c) });
    }

    fn change_mark(&mut self, id: FileId, change: impl FnOnce(&mut Mark)) {
        let Some(hit) = self.results.hits.iter_mut().find(|h| h.id == id) else {
            return;
        };
        // the wanted value is the base: the hit may still show an older answer
        let mut mark = self.marks.get(&id).map_or(hit.mark, |p| p.mark);
        change(&mut mark);
        hit.mark = mark;
        let p = self.marks.entry(id).or_insert(PendingMark {
            mark,
            outstanding: 0,
            settled_at: None,
        });
        p.mark = mark;
        p.outstanding += 1;
        p.settled_at = None;
        self.mark_queue.push_back(id);
        self.outbox.push(Request::SetMark { id, mark });
    }

    /// Lays the marks not yet stored over a search answer (and forgets those an answer asked later already shows).
    fn overlay_marks(&mut self, reply: &mut Reply) {
        let Reply::Search {
            r#gen,
            result: Ok(page),
            ..
        } = reply
        else {
            return;
        };
        self.marks
            .retain(|_, p| !p.settled_at.is_some_and(|settled| *r#gen > settled));
        for hit in &mut page.hits {
            if let Some(p) = self.marks.get(&hit.id) {
                hit.mark = p.mark;
            }
        }
    }

    /// The answer to the oldest sent `SetMark`. A failure forgets the wanted value of its file; one search follows
    /// once no `SetMark` is outstanding any more (an earlier one would not see the writes still queued).
    fn mark_answered(&mut self, failed: bool) {
        if let Some(id) = self.mark_queue.pop_front() {
            if failed {
                self.marks.remove(&id);
            } else if let Some(p) = self.marks.get_mut(&id) {
                p.outstanding = p.outstanding.saturating_sub(1);
                if p.outstanding == 0 {
                    p.settled_at = Some(self.gen_no);
                }
            }
        }
        self.mark_failed |= failed;
        if self.mark_failed && self.mark_queue.is_empty() {
            self.mark_failed = false;
            self.research();
        }
    }

    pub fn delete_saved(&mut self, id: i64) {
        self.outbox.push(Request::DeleteSavedSearch(id));
    }

    /// "Fehlende Dateien wirklich entfernen …": asks first, with the number of index entries concerned.
    pub fn ask_remove_missing(&mut self, root: RootId, count: u64) {
        let label = self.root(root).map_or_else(|| root.to_string(), |r| r.path.clone());
        self.dialog = Some(Dialog::RemoveMissing { root, label, count });
    }

    /// "Jetzt indizieren" for one folder's root; the indexing code takes the requests from `index_requests`.
    pub fn request_index(&mut self, roots: impl IntoIterator<Item = RootId>) {
        if self.demo {
            return;
        }
        for root in roots {
            if !self.index_requests.contains(&root) {
                self.index_requests.push(root);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::TagNs;
    use deepdive_core::query::{TagCond, TagOp};

    #[test]
    fn facet_query_ignores_own_field() {
        let form = SearchForm {
            make: Some("Canon".into()),
            model: Some("R5".into()),
            keywords: vec!["Urlaub".into()],
            city: "Berlin".into(),
            space: Some(7),
            ..SearchForm::default()
        };
        let q = facet_query(&form, Facet::Make).unwrap();
        assert_eq!(q.make, None);
        assert_eq!(q.model.as_deref(), Some("R5"), "other fields stay");
        assert_eq!(q.space, Some(7), "the space stays");
        let q = facet_query(&form, Facet::Keyword).unwrap();
        assert!(q.keywords.is_empty());
        assert_eq!(q.make.as_deref(), Some("Canon"));
        assert_eq!(q.city.as_deref(), Some("Berlin"));
        let invalid = SearchForm {
            iso_min: "abc".into(),
            ..SearchForm::default()
        };
        assert_eq!(facet_query(&invalid, Facet::Make), None);
    }

    #[test]
    fn own_field_is_cleared_for_every_facet() {
        let mut q = Query {
            make: Some("a".into()),
            model: Some("a".into()),
            lens: Some("a".into()),
            keywords: vec!["a".into()],
            persons: vec!["a".into()],
            category: Some("a".into()),
            country: Some("a".into()),
            city: Some("a".into()),
            tags: vec![TagCond {
                ns: TagNs::Exif,
                key: "k".into(),
                op: TagOp::Exists,
                value: String::new(),
            }],
            ..Query::default()
        };
        for facet in [
            Facet::Make,
            Facet::Model,
            Facet::Lens,
            Facet::Keyword,
            Facet::Person,
            Facet::Category,
            Facet::Country,
            Facet::City,
            Facet::TagKey(TagNs::Exif),
        ] {
            q = without_own_field(q, facet);
        }
        assert_eq!(q, Query::default());
    }

    fn done(what: &'static str, result: Result<&str, &str>) -> Reply {
        Reply::Done {
            what,
            result: result.map(String::from).map_err(String::from),
        }
    }

    fn delete_roots(lib: &Library) -> Vec<Vec<RootId>> {
        lib.outbox
            .iter()
            .filter_map(|r| match r {
                Request::DeleteRoots(ids) => Some(ids.clone()),
                _ => None,
            })
            .collect()
    }

    fn remove_dialog(orphans: &[RootId]) -> Dialog {
        Dialog::RemoveFolder {
            space: 1,
            root: 1,
            sub_path: String::new(),
            label: "x".into(),
            orphans: orphans.iter().map(|r| (*r, r.to_string())).collect(),
        }
    }

    #[test]
    fn a_stale_reset_answer_does_not_release_indexing() {
        let mut lib = library();
        let (cat, now) = (Catalog::load(deepdive_core::i18n::Lang::En), Instant::now());
        // the cleanup of the store that was switched away from is still answered after the new one was asked for
        lib.reset_epoch = 2;
        lib.reset_done = false;
        lib.handle(Reply::ResetDone(1), &cat, now);
        assert!(!lib.reset_done, "an answer of an earlier store");
        lib.handle(Reply::ResetDone(2), &cat, now);
        assert!(lib.reset_done);
    }

    #[test]
    fn writes_are_held_back_while_the_index_is_moved() {
        let store: Arc<dyn deepdive_core::store::Store> =
            Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let engine = Engine::start(store.clone(), Arc::new(|| {}));
        let mut lib = library();
        lib.hold_writes = true;
        lib.outbox.push(Request::CreateSpace("Neu".into()));
        lib.outbox.push(Request::Spaces);
        lib.flush(&engine);
        assert!(
            matches!(lib.outbox.as_slice(), [Request::CreateSpace(_)]),
            "the write waits, the read went out"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            store.list_spaces().unwrap().is_empty(),
            "nothing was written during the move"
        );
        lib.hold_writes = false;
        lib.flush(&engine);
        assert!(lib.outbox.is_empty());
        let start = Instant::now();
        while store.list_spaces().unwrap().is_empty() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "the write is sent afterwards"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn lib_with_hits(n: u64) -> Library {
        let mut lib = library();
        lib.results.hits = (0..n)
            .map(|i| deepdive_core::query::Hit {
                id: i as FileId,
                name: format!("f{i}"),
                rel_path: format!("f{i}"),
                root_id: 1,
                kind: deepdive_core::model::FileKind::Image,
                taken_at: None,
                make: None,
                model: None,
                lat: None,
                lon: None,
                has_thumb: false,
                mark: Default::default(),
            })
            .collect();
        lib
    }

    fn set_marks(lib: &Library) -> Vec<(FileId, Mark)> {
        lib.outbox
            .iter()
            .filter_map(|r| match r {
                Request::SetMark { id, mark } => Some((*id, *mark)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn toggle_stars_sets_and_clears() {
        let mut lib = lib_with_hits(3);
        lib.toggle_stars(1, 3);
        assert_eq!(lib.results.hits[1].mark.stars, Some(3), "patched at once");
        assert_eq!(
            set_marks(&lib),
            [(
                1,
                Mark {
                    stars: Some(3),
                    color: None
                }
            )]
        );
        lib.toggle_stars(1, 3);
        assert_eq!(lib.results.hits[1].mark.stars, None);
        assert_eq!(set_marks(&lib).len(), 2);
        assert_eq!(set_marks(&lib)[1].1, Mark::default());
        lib.toggle_stars(1, 4);
        lib.toggle_stars(1, 2);
        assert_eq!(lib.results.hits[1].mark.stars, Some(2), "another value replaces");
        assert_eq!(lib.results.hits[0].mark, Mark::default(), "other hits stay");
    }

    #[test]
    fn toggle_color_is_independent_of_stars() {
        let mut lib = lib_with_hits(2);
        lib.toggle_stars(0, 5);
        lib.toggle_color(0, MarkColor::Green);
        let want = Mark {
            stars: Some(5),
            color: Some(MarkColor::Green),
        };
        assert_eq!(lib.results.hits[0].mark, want);
        assert_eq!(set_marks(&lib).last(), Some(&(0, want)), "the whole new mark is sent");
        lib.toggle_color(0, MarkColor::Green);
        assert_eq!(lib.results.hits[0].mark.color, None);
        assert_eq!(lib.results.hits[0].mark.stars, Some(5), "stars stay");
        lib.toggle_color(0, MarkColor::Red);
        lib.toggle_stars(0, 5);
        assert_eq!(lib.results.hits[0].mark.color, Some(MarkColor::Red), "colour stays");
    }

    #[test]
    fn marking_an_unknown_file_does_nothing() {
        let mut lib = lib_with_hits(1);
        lib.toggle_stars(99, 3);
        lib.toggle_color(99, MarkColor::Red);
        assert!(lib.outbox.is_empty());
    }

    #[test]
    fn marks_are_held_back_while_the_index_is_moved() {
        let store: Arc<dyn deepdive_core::store::Store> =
            Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let engine = Engine::start(store, Arc::new(|| {}));
        let mut lib = lib_with_hits(1);
        lib.hold_writes = true;
        lib.toggle_stars(0, 2);
        lib.flush(&engine);
        assert!(
            matches!(lib.outbox.as_slice(), [Request::SetMark { .. }]),
            "the mark waits"
        );
        lib.hold_writes = false;
        lib.flush(&engine);
        assert!(lib.outbox.is_empty());
    }

    fn written() -> deepdive_core::edit::Written {
        deepdive_core::edit::Written {
            size: 10,
            mtime: 20,
            extracted: Default::default(),
        }
    }

    #[test]
    fn an_edited_file_is_saved_held_back_while_moving_and_then_reloaded() {
        let store: Arc<dyn deepdive_core::store::Store> =
            Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        let engine = Engine::start(store, Arc::new(|| {}));
        let mut lib = lib_with_hits(1);
        lib.hold_writes = true;
        lib.save_edited(0, written(), false);
        lib.flush(&engine);
        assert!(
            matches!(
                lib.outbox.as_slice(),
                [Request::SaveEdited {
                    id: 0,
                    size: 10,
                    mtime: 20,
                    ..
                }]
            ),
            "the save waits"
        );
        lib.outbox.clear();
        lib.selected = Some(0);
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        lib.handle(done("edit.saved", Ok("")), &cat, Instant::now());
        assert_eq!(
            lib.status.as_ref().map(|s| (s.text.as_str(), s.error)),
            Some(("Saved.", false))
        );
        assert!(
            lib.outbox.iter().any(|r| matches!(r, Request::Search { .. })),
            "searches again"
        );
        assert!(
            lib.outbox.iter().any(|r| matches!(r, Request::Detail { id: 0 })),
            "reloads the details"
        );
        lib.handle(done("edit.saved", Err("disk full")), &cat, Instant::now());
        let s = lib.status.as_ref().unwrap();
        assert!(
            s.error && s.text.contains("disk full") && s.text.contains("index"),
            "{}",
            s.text
        );
    }

    #[test]
    fn files_of_an_edit_of_several_are_saved_quietly_and_searched_once() {
        let mut lib = lib_with_hits(3);
        lib.selected = Some(1);
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        lib.save_edited(0, written(), true);
        lib.save_edited(1, written(), true);
        lib.edits_done();
        assert!(matches!(
            lib.outbox.as_slice(),
            [
                Request::SaveEdited { id: 0, quiet: true, .. },
                Request::SaveEdited { id: 1, quiet: true, .. },
                Request::EditsDone
            ]
        ));
        assert!(writes(&Request::EditsDone), "held back with the saves while moving");
        lib.outbox.clear();
        lib.handle(done("edit.batch_item", Ok("")), &cat, Instant::now());
        assert!(lib.outbox.is_empty() && lib.status.is_none(), "nothing per file");
        lib.handle(done("edit.batch_item", Err("disk full")), &cat, Instant::now());
        assert!(lib.status.as_ref().unwrap().text.contains("index"));
        lib.status = None;
        lib.handle(done("edit.batch_saved", Ok("")), &cat, Instant::now());
        assert!(lib.status.is_none(), "the window shows the summary");
        assert!(lib.outbox.iter().any(|r| matches!(r, Request::Search { .. })));
        assert!(lib.outbox.iter().any(|r| matches!(r, Request::Detail { id: 1 })));
    }

    #[test]
    fn ctrl_and_shift_clicks_pick_several_files() {
        let mut lib = lib_with_hits(6);
        lib.click(1, Click::Plain);
        assert_eq!((lib.selected_ids(), lib.selection_len()), (vec![1], 1));
        lib.click(3, Click::Toggle);
        assert_eq!(lib.selected_ids(), [1, 3]);
        assert_eq!(lib.selected, Some(3), "the clicked one is the current one");
        lib.click(5, Click::Range { add: false });
        assert_eq!(lib.selected_ids(), [3, 4, 5], "from the anchor (last Ctrl click)");
        lib.click(0, Click::Range { add: true });
        assert_eq!(lib.selected_ids(), [0, 1, 2, 3, 4, 5]);
        lib.click(0, Click::Toggle);
        assert_eq!(lib.selected_ids(), [1, 2, 3, 4, 5]);
        assert_eq!(
            lib.selected,
            Some(1),
            "the current one was removed: the first still picked"
        );
        lib.selected = Some(2);
        lib.click(2, Click::Toggle);
        assert_eq!(lib.selected, Some(1));
        assert!(lib.is_selected(1) && !lib.is_selected(2));
        assert!(lib.clear_selection());
        assert_eq!(lib.selected_ids(), [1]);
        assert!(!lib.clear_selection(), "nothing more to clear");
        lib.select_all();
        assert_eq!(lib.selection_len(), 6);
        lib.click(4, Click::Plain);
        assert_eq!(lib.selected_ids(), [4]);
    }

    /// A first page of generation `r#gen` with the hits `ids` of a search with `total` hits.
    fn first_page(r#gen: u64, ids: std::ops::Range<FileId>, total: u64) -> Reply {
        let mut hits = lib_with_hits(ids.end as u64).results.hits;
        hits.retain(|h| ids.contains(&h.id));
        Reply::Search {
            r#gen,
            page: Page { offset: 0, limit: 200 },
            result: Ok(deepdive_core::query::SearchPage { total, hits }),
        }
    }

    fn refs(ids: impl Iterator<Item = FileId>) -> Vec<HitRef> {
        ids.map(|id| HitRef {
            id,
            root_id: 1,
            rel_path: format!("f{id}"),
            name: format!("f{id}"),
        })
        .collect()
    }

    /// A library whose newest search (generation `r#gen`) is answered by `reply`.
    fn searched(r#gen: u64, reply: Reply) -> Library {
        let mut lib = lib_with_hits(0);
        lib.applied = Some(Query::default());
        lib.gen_no = r#gen;
        lib.results.begin(r#gen);
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        lib.handle(reply, &cat, Instant::now());
        lib
    }

    fn hit_refs_asked(lib: &Library) -> Vec<u64> {
        lib.outbox
            .iter()
            .filter_map(|r| match r {
                Request::HitRefs { r#gen, .. } => Some(*r#gen),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_new_result_set_keeps_only_the_picked_files_among_its_hits() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = searched(1, first_page(1, 0..4, 4));
        lib.select_all();
        assert_eq!(lib.selection_len(), 4);
        assert!(hit_refs_asked(&lib).is_empty(), "all hits are loaded: nothing to ask");
        lib.gen_no = 2;
        lib.results.begin(2);
        let mut page = first_page(2, 1..6, 5);
        if let Reply::Search { result: Ok(p), .. } = &mut page {
            p.hits.retain(|h| h.id != 2 && h.id != 4);
            p.total = 3;
        }
        lib.handle(page, &cat, Instant::now());
        assert_eq!(lib.selected_ids(), [1, 3]);
        assert!(!lib.selection_pending());
    }

    #[test]
    fn select_all_picks_every_hit_of_the_search_not_only_the_loaded_ones() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = searched(5, first_page(5, 0..200, 450));
        lib.select_all();
        assert_eq!(lib.selection_len(), 200, "the loaded ones at once");
        assert!(lib.selection_pending());
        assert_eq!(hit_refs_asked(&lib), [5]);
        lib.select_all();
        assert_eq!(hit_refs_asked(&lib), [5], "asked once");
        lib.handle(
            Reply::HitRefs {
                r#gen: 4,
                result: Ok(refs(0..10)),
            },
            &cat,
            Instant::now(),
        );
        assert!(lib.selection_pending(), "an older search's answer is dropped");
        lib.handle(
            Reply::HitRefs {
                r#gen: 5,
                result: Ok(refs(0..450)),
            },
            &cat,
            Instant::now(),
        );
        assert!(!lib.selection_pending());
        assert_eq!(lib.selection_len(), 450);
        let picked = lib.selected_refs();
        assert_eq!(picked.len(), 450);
        assert_eq!(
            picked.iter().map(|h| h.id).collect::<Vec<_>>(),
            (0..450).collect::<Vec<_>>()
        );
        assert_eq!(picked[449].rel_path, "f449", "files not loaded come from the list");
        lib.select_all();
        assert_eq!(hit_refs_asked(&lib), [5], "the list is known now");
        assert_eq!(lib.selection_len(), 450);
    }

    #[test]
    fn a_click_after_select_all_is_not_overwritten_by_the_answer() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = searched(5, first_page(5, 0..200, 450));
        lib.select_all();
        lib.click(7, Click::Plain);
        assert!(!lib.selection_pending());
        lib.handle(
            Reply::HitRefs {
                r#gen: 5,
                result: Ok(refs(0..450)),
            },
            &cat,
            Instant::now(),
        );
        assert_eq!(lib.selected_ids(), [7]);
    }

    #[test]
    fn a_new_search_keeps_the_picked_files_beyond_its_first_page() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = searched(5, first_page(5, 0..200, 450));
        lib.select_all();
        lib.handle(
            Reply::HitRefs {
                r#gen: 5,
                result: Ok(refs(0..450)),
            },
            &cat,
            Instant::now(),
        );
        // the same search again (after an edit): 449 hits, file 300 is gone
        lib.outbox.clear();
        lib.gen_no = 6;
        lib.results.begin(6);
        lib.handle(first_page(6, 0..200, 449), &cat, Instant::now());
        assert!(lib.selection_pending(), "waits for the list of all hits");
        assert_eq!(hit_refs_asked(&lib), [6]);
        lib.handle(
            Reply::HitRefs {
                r#gen: 6,
                result: Ok(refs((0..450).filter(|id| *id != 300))),
            },
            &cat,
            Instant::now(),
        );
        assert!(!lib.selection_pending());
        assert_eq!(lib.selection_len(), 449);
        assert!(lib.selected_ids().contains(&449) && !lib.selected_ids().contains(&300));
    }

    #[test]
    fn a_stored_mark_is_quiet_and_a_failed_one_says_so_and_reloads() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let now = Instant::now();
        let mut lib = lib_with_hits(1);
        lib.handle(done("mark.set", Ok("")), &cat, now);
        assert!(lib.status.is_none(), "no text");
        assert!(lib.outbox.is_empty(), "no new search");
        lib.handle(done("mark.set", Err("disk full")), &cat, now);
        let s = lib.status.as_ref().unwrap();
        assert!(
            s.error && s.text.contains("disk full") && s.text.contains("mark"),
            "{}",
            s.text
        );
        assert!(
            lib.outbox.iter().any(|r| matches!(r, Request::Search { .. })),
            "the real state is loaded again"
        );
    }

    fn page_reply(lib: &Library, gen_no: u64, ids: &[FileId]) -> Reply {
        Reply::Search {
            r#gen: gen_no,
            page: Page {
                offset: 0,
                limit: PAGE_SIZE,
            },
            result: Ok(deepdive_core::query::SearchPage {
                total: ids.len() as u64,
                hits: ids
                    .iter()
                    .map(|&i| {
                        let mut h = lib.results.hits[0].clone();
                        h.id = i;
                        h.mark = Mark::default();
                        h
                    })
                    .collect(),
            }),
        }
    }

    #[test]
    fn a_stale_answer_does_not_undo_a_fresh_mark() {
        let (cat, now) = (Catalog::load(deepdive_core::i18n::Lang::En), Instant::now());
        let mut lib = lib_with_hits(2);
        lib.research();
        let g = lib.gen_no;
        lib.toggle_stars(1, 3);
        // an answer asked before the write, with the old mark
        let stale = page_reply(&lib, g, &[0, 1]);
        lib.handle(stale, &cat, now);
        assert_eq!(lib.results.hits[1].mark.stars, Some(3), "the new mark stays");
        // the next press works on the new value
        lib.toggle_color(1, MarkColor::Red);
        assert_eq!(
            set_marks(&lib).last(),
            Some(&(
                1,
                Mark {
                    stars: Some(3),
                    color: Some(MarkColor::Red)
                }
            )),
            "the stars are not lost"
        );
        lib.toggle_stars(1, 3);
        assert_eq!(lib.results.hits[1].mark.stars, None, "the same press clears");
    }

    #[test]
    fn a_failed_mark_reloads_once_all_writes_are_done() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let now = Instant::now();
        let mut lib = lib_with_hits(2);
        lib.toggle_stars(0, 1);
        lib.toggle_stars(1, 2);
        lib.outbox.clear();
        lib.handle(done("mark.set", Err("busy")), &cat, now);
        assert!(lib.outbox.is_empty(), "a write is still outstanding");
        assert!(!lib.marks.contains_key(&0), "the failed one is forgotten");
        lib.handle(done("mark.set", Ok("")), &cat, now);
        let searches = lib
            .outbox
            .iter()
            .filter(|r| matches!(r, Request::Search { .. }))
            .count();
        assert_eq!(searches, 1, "one search after the last answer");
    }

    #[test]
    fn a_stored_mark_is_forgotten_after_a_later_search() {
        let (cat, now) = (Catalog::load(deepdive_core::i18n::Lang::En), Instant::now());
        let mut lib = lib_with_hits(1);
        lib.research();
        lib.toggle_stars(0, 2);
        lib.handle(done("mark.set", Ok("")), &cat, now);
        let before = page_reply(&lib, lib.gen_no, &[0]);
        lib.handle(before, &cat, now);
        assert!(
            lib.marks.contains_key(&0),
            "an answer asked before the write does not count"
        );
        lib.research();
        let after = page_reply(&lib, lib.gen_no, &[0]);
        lib.handle(after, &cat, now);
        assert!(lib.marks.is_empty(), "no leak");
    }

    #[test]
    fn requeued_thumbnails_are_counted_and_made_again() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        lib.handle(done("thumbs.requeued", Ok("7")), &cat, Instant::now());
        let s = lib.status.as_ref().unwrap();
        assert!(!s.error);
        assert!(s.text.contains('7'), "{}", s.text);
        assert!(lib.thumbs_job, "the thumbnail run is asked for");
        // nothing to redo: no run
        let mut lib = library();
        lib.handle(done("thumbs.requeued", Ok("0")), &cat, Instant::now());
        assert!(!lib.thumbs_job);
    }

    #[test]
    fn failures_name_the_operation_and_the_reason() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        let now = Instant::now();
        lib.handle(done("space.created", Err("disk full")), &cat, now);
        let s = lib.status.as_ref().unwrap();
        assert!(s.error);
        assert!(
            s.text.contains("create the space") && s.text.contains("disk full"),
            "{}",
            s.text
        );
        lib.handle(done("index.reset_failed", Err("busy")), &cat, now);
        let s = lib.status.as_ref().unwrap();
        assert!(
            s.text.contains("could not be reset") && s.text.contains("busy"),
            "{}",
            s.text
        );
    }

    #[test]
    fn only_roots_shown_in_the_question_are_deleted() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        lib.confirm(remove_dialog(&[10]));
        // The store reports 10 and 11 as orphans; only 10 was in the question.
        lib.handle(done("folder.removed", Ok("10,11")), &cat, Instant::now());
        lib.release_doomed(|_| false);
        assert_eq!(delete_roots(&lib), vec![vec![10]]);
    }

    #[test]
    fn roots_the_indexer_works_on_are_deleted_later() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        lib.confirm(remove_dialog(&[10, 11]));
        lib.handle(done("folder.removed", Ok("10,11")), &cat, Instant::now());
        lib.release_doomed(|r| r == 10);
        assert_eq!(delete_roots(&lib), vec![vec![11]]);
        lib.outbox.clear();
        lib.release_doomed(|r| r == 10);
        assert!(delete_roots(&lib).is_empty(), "still held");
        lib.release_doomed(|_| false);
        assert_eq!(delete_roots(&lib), vec![vec![10]]);
        assert!(lib.doomed_roots.is_empty());
    }

    #[test]
    fn confirmation_does_not_outlive_its_request() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        let now = Instant::now();
        lib.confirm(remove_dialog(&[5]));
        lib.handle(done("folder.removed", Err("locked")), &cat, now);
        // A later removal whose question listed no root must not delete root 5.
        lib.confirm(remove_dialog(&[]));
        lib.handle(done("folder.removed", Ok("5")), &cat, now);
        lib.release_doomed(|_| false);
        assert!(delete_roots(&lib).is_empty());
        assert!(lib.pending_deletes.is_empty());
    }

    #[test]
    fn root_in_two_spaces_survives_deleting_one_space() {
        use deepdive_core::store::{FolderAdded, ScannedFile, SqliteStore, Store};
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open_in_memory().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (store.create_space("A").unwrap(), store.create_space("B").unwrap());
        let FolderAdded::NewRoot(root) = store.add_folder(a, dir.path()).unwrap() else {
            panic!("new root expected")
        };
        store.add_folder(b, dir.path()).unwrap();
        let file = ScannedFile {
            rel_path: "x.jpg".into(),
            name: "x.jpg".into(),
            ext: "jpg".into(),
            kind: deepdive_core::model::FileKind::Image,
            size: 1,
            mtime: 1,
        };
        store.upsert_scanned(root, &[file]).unwrap();
        let engine = Engine::start(store.clone(), Arc::new(|| {}));
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        let pump = |lib: &mut Library, done: &dyn Fn(&Library) -> bool| {
            let start = Instant::now();
            while !done(lib) {
                assert!(start.elapsed() < Duration::from_secs(15), "timed out");
                lib.tick(&engine, &cat, Instant::now());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        pump(&mut lib, &|l| l.spaces.len() == 2 && l.roots.len() == 1);
        lib.ask_delete_space(a);
        let Some(Dialog::DeleteSpace { orphans, .. }) = lib.dialog.clone() else {
            panic!("question expected")
        };
        assert!(orphans.is_empty(), "the root is still in space B");
        lib.confirm(lib.dialog.clone().unwrap());
        pump(&mut lib, &|l| l.spaces.len() == 1);
        // Time for a wrongly sent DeleteRoots to take effect.
        let until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < until {
            lib.tick(&engine, &cat, Instant::now());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(store.roots().unwrap().len(), 1);
        pump(&mut lib, &|l| l.total() == Some(1));
    }

    #[test]
    fn same_query_again_keeps_loaded_hits_and_selection() {
        use deepdive_core::model::FileKind;
        use deepdive_core::query::SearchPage;
        let hits = |n: i64| -> Vec<deepdive_core::query::Hit> {
            (0..n)
                .map(|i| deepdive_core::query::Hit {
                    id: i,
                    name: format!("f{i}"),
                    rel_path: format!("f{i}"),
                    root_id: 1,
                    kind: FileKind::Image,
                    taken_at: None,
                    make: None,
                    model: None,
                    lat: None,
                    lon: None,
                    has_thumb: false,
                    mark: Default::default(),
                })
                .collect()
        };
        let reply = |gen_no: u64, offset: u64, n: i64| Reply::Search {
            r#gen: gen_no,
            page: Page {
                offset,
                limit: PAGE_SIZE,
            },
            result: Ok(SearchPage {
                total: 600,
                hits: hits(n),
            }),
        };
        let mut lib = library();
        lib.research();
        lib.outbox.clear();
        let gen1 = lib.gen_no;
        lib.results.apply(reply(gen1, 0, 200));
        lib.results.mark_requested();
        let mut second = reply(gen1, 200, 200);
        if let Reply::Search { result: Ok(p), .. } = &mut second {
            for (i, h) in p.hits.iter_mut().enumerate() {
                h.id = 200 + i as i64;
            }
        }
        lib.results.apply(second);
        assert_eq!(lib.results.hits.len(), 400);
        lib.selected = Some(350);
        lib.research();
        let limit = lib.outbox.iter().find_map(|r| match r {
            Request::Search { page, .. } => Some((page.offset, page.limit)),
            _ => None,
        });
        assert_eq!(limit, Some((0, 400)), "the repeated search asks for everything loaded");
        // Until the answer arrives the old hits stay; the answer has as many hits, the selection survives.
        assert_eq!(lib.results.hits.len(), 400);
        lib.results.apply(reply(lib.gen_no, 0, 400));
        assert_eq!(lib.results.hits.len(), 400);
        assert_eq!(lib.selected_hit().map(|h| h.id), Some(350));
        // A changed query starts with one page again.
        let mut q = lib.applied.clone().unwrap();
        q.text = Some("neu".into());
        lib.outbox.clear();
        lib.search(q);
        assert!(
            lib.outbox
                .iter()
                .any(|r| matches!(r, Request::Search { page, .. } if page.limit == PAGE_SIZE))
        );
    }

    fn kinds(lib: &Library) -> Vec<&'static str> {
        lib.outbox
            .iter()
            .map(|r| match r {
                Request::Search { .. } => "search",
                Request::Facet { .. } => "facet",
                Request::SpaceCounts { .. } => "counts",
                Request::Detail { .. } => "detail",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn a_changed_query_asks_for_hits_first_and_never_for_the_counts() {
        let mut lib = library();
        let q = Query {
            text: Some("x".into()),
            ..Query::default()
        };
        lib.search(q);
        assert_eq!(kinds(&lib), ["search", "facet", "facet"]);
    }

    #[test]
    fn counts_are_asked_for_at_start_and_after_changes_to_the_index() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        lib.research();
        assert_eq!(kinds(&lib), ["search", "facet", "facet", "counts"]);
        lib.outbox.clear();
        lib.handle(done("space.created", Ok("1")), &cat, Instant::now());
        assert!(kinds(&lib).contains(&"counts"));
        // a counts answer is taken even after newer searches (the counts do not depend on the query)
        let counts_gen = lib.outbox.iter().find_map(|r| match r {
            Request::SpaceCounts { r#gen } => Some(*r#gen),
            _ => None,
        });
        lib.search(Query {
            text: Some("y".into()),
            ..Query::default()
        });
        let reply = Reply::SpaceCounts {
            r#gen: counts_gen.unwrap(),
            counts: vec![(1, 5)],
            all: 5,
            folders: vec![],
        };
        lib.handle(reply, &cat, Instant::now());
        assert_eq!(lib.all_count, Some(5));
    }

    #[test]
    fn is_within_compares_whole_folder_names() {
        assert!(is_within("2024/Italien", ""));
        assert!(is_within("2024/Italien", "2024"));
        assert!(is_within("2024", "2024"));
        assert!(!is_within("2024x/a", "2024"), "a prefix of a name is another folder");
        assert!(!is_within("2024", "2024/Italien"));
    }

    #[test]
    fn stats_are_asked_once_per_opening() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let stats_gens = |lib: &Library| -> Vec<u64> {
            lib.outbox
                .iter()
                .filter_map(|r| match r {
                    Request::Stats { r#gen } => Some(*r#gen),
                    _ => None,
                })
                .collect()
        };
        let mut lib = library();
        assert!(!lib.stats_loading());
        // opening the page asks once; redrawing does not ask again
        lib.stats_opened(true);
        lib.stats_opened(true);
        lib.stats_opened(true);
        assert_eq!(stats_gens(&lib).len(), 1);
        assert!(lib.stats_loading());
        // "Refresh" asks again, with a higher generation
        lib.request_stats();
        let all = stats_gens(&lib);
        assert_eq!(all.len(), 2);
        assert!(all[1] > all[0]);
        // the older answer is dropped, the newer one is taken
        let reply = |g: u64, files: u64| Reply::Stats {
            r#gen: g,
            result: Ok(IndexStats {
                files,
                ..IndexStats::default()
            }),
        };
        lib.handle(reply(all[0], 1), &cat, Instant::now());
        assert!(lib.stats.is_none());
        assert!(lib.stats_loading());
        lib.handle(reply(all[1], 2), &cat, Instant::now());
        assert_eq!(
            lib.stats.as_ref().and_then(|s| s.as_ref().ok()).map(|s| s.files),
            Some(2)
        );
        assert!(!lib.stats_loading());
        // leaving the page and coming back is a new opening
        lib.stats_opened(false);
        lib.stats_opened(true);
        assert_eq!(stats_gens(&lib).len(), 3);
    }

    #[test]
    fn stale_detail_replies_are_dropped() {
        use deepdive_core::model::{FileKind, MediaMeta};
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let detail = |id: FileId| FileDetail {
            id,
            root_id: 1,
            rel_path: format!("f{id}.jpg"),
            name: format!("f{id}.jpg"),
            kind: FileKind::Image,
            size: 1,
            mtime: 0,
            meta: MediaMeta::default(),
            keywords: vec![],
            persons: vec![],
            categories: vec![],
            tags: vec![],
            error: None,
            extracted: true,
        };
        let now = Instant::now();
        let mut lib = library();
        lib.selected = Some(2);
        // A late answer (success or error) for file 1, selected before, must not show for file 2.
        let late_ok = Reply::Detail {
            id: 1,
            result: Ok(detail(1)),
        };
        lib.handle(late_ok, &cat, now);
        let late_err = Reply::Detail {
            id: 1,
            result: Err("gone".into()),
        };
        lib.handle(late_err, &cat, now);
        assert!(lib.detail.is_none());
        assert!(lib.detail_error.is_none());
        let err = Reply::Detail {
            id: 2,
            result: Err("locked".into()),
        };
        lib.handle(err, &cat, now);
        assert_eq!(lib.detail_error.as_deref(), Some("locked"));
        let ok = Reply::Detail {
            id: 2,
            result: Ok(detail(2)),
        };
        lib.handle(ok, &cat, now);
        assert_eq!(lib.detail.as_ref().map(|d| d.id), Some(2));
        assert!(lib.detail_error.is_none());
    }

    fn library() -> Library {
        Library::new(Arc::new(crate::picker::FixedPicker::default()), Arc::new(|| {}))
    }

    #[test]
    fn lightbox_wants_the_shown_image_and_its_neighbours_only() {
        use deepdive_core::model::FileKind;
        let mut lib = library();
        lib.results.hits = (0..5)
            .map(|i| deepdive_core::query::Hit {
                id: i,
                name: format!("f{i}"),
                rel_path: format!("f{i}"),
                root_id: 1,
                kind: if i == 3 { FileKind::Video } else { FileKind::Image },
                taken_at: None,
                make: None,
                model: None,
                lat: None,
                lon: None,
                has_thumb: false,
                mark: Default::default(),
            })
            .collect();
        assert!(lib.lightbox_wanted().is_empty(), "closed: nothing");
        lib.open_lightbox(2);
        assert_eq!(lib.selected, Some(2), "opening selects");
        assert_eq!(lib.lightbox_wanted(), [2, 1], "the video neighbour is left out");
        lib.open_lightbox(0);
        assert_eq!(lib.lightbox_wanted(), [0, 1]);
        lib.open_lightbox(1);
        assert_eq!(
            lib.lightbox_wanted(),
            [1, 2, 0],
            "current first, then next and previous"
        );
        lib.close_lightbox();
        assert!(lib.lightbox_wanted().is_empty());
    }

    fn space(id: SpaceId, folders: &[(RootId, &str)]) -> Space {
        Space {
            id,
            name: format!("S{id}"),
            color: None,
            folders: folders
                .iter()
                .map(|(r, p)| SpaceFolder {
                    root_id: *r,
                    sub_path: (*p).into(),
                })
                .collect(),
        }
    }

    /// One frame without the start-up requests (their answers would replace the test's spaces): runs the live search
    /// and sends what was queued; the answers are not awaited.
    fn frame(lib: &mut Library, engine: &Engine) {
        lib.started = true;
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        lib.tick(engine, &cat, Instant::now());
    }

    fn idle_engine() -> Engine {
        let store: Arc<dyn deepdive_core::store::Store> =
            Arc::new(deepdive_core::store::SqliteStore::open_in_memory().unwrap());
        Engine::start(store, Arc::new(|| {}))
    }

    #[test]
    fn selecting_a_folder_searches_only_it() {
        use deepdive_core::query::FolderScope;
        let engine = idle_engine();
        let mut lib = library();
        frame(&mut lib, &engine);
        let scope = FolderScope::new(4, "2024/Rom");
        lib.select_folder(3, scope.clone());
        frame(&mut lib, &engine);
        let q = lib.applied.clone().unwrap();
        assert_eq!(q.folder, Some(scope.clone()));
        assert_eq!(q.space, None);
        assert_eq!(lib.form.folder, Some((Some(3), scope)));
        lib.select_space(Some(3));
        frame(&mut lib, &engine);
        let q = lib.applied.clone().unwrap();
        assert_eq!((q.folder, q.space), (None, Some(3)));
        assert_eq!(lib.form.folder, None);
    }

    #[test]
    fn removed_folder_falls_back_to_all() {
        use deepdive_core::query::FolderScope;
        let engine = idle_engine();
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        lib.spaces = vec![space(3, &[(4, "a"), (5, "")])];
        frame(&mut lib, &engine);
        lib.select_folder(3, FolderScope::new(4, "a"));
        frame(&mut lib, &engine);
        // another folder goes away: the selection stays
        lib.handle(Reply::Spaces(Ok(vec![space(3, &[(4, "a")])])), &cat, Instant::now());
        assert!(lib.form.folder.is_some());
        // the selected folder goes away (or its space is deleted)
        for spaces in [vec![space(3, &[(5, "")])], vec![]] {
            lib.select_folder(3, FolderScope::new(4, "a"));
            frame(&mut lib, &engine);
            lib.handle(Reply::Spaces(Ok(spaces)), &cat, Instant::now());
            assert_eq!((lib.form.folder.clone(), lib.form.space), (None, None));
            frame(&mut lib, &engine);
            let q = lib.applied.clone().unwrap();
            assert_eq!((q.folder, q.space), (None, None), "a search for everything ran");
        }
    }

    #[test]
    fn folder_counts_come_with_space_counts() {
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let mut lib = library();
        assert_eq!(lib.folder_count(4, "a"), None);
        lib.research();
        let r#gen = lib.counts_gen;
        let reply = Reply::SpaceCounts {
            r#gen,
            counts: vec![],
            all: 9,
            folders: vec![(4, "a".into(), 7), (4, String::new(), 9)],
        };
        lib.handle(reply, &cat, Instant::now());
        assert_eq!(lib.folder_count(4, "a"), Some(7));
        assert_eq!(lib.folder_count(4, ""), Some(9));
        assert_eq!(lib.folder_count(5, "a"), None);
    }

    #[test]
    fn a_loaded_folder_opens_its_space_without_marking_it() {
        use deepdive_core::query::FolderScope;
        let engine = idle_engine();
        let mut lib = library();
        lib.spaces = vec![space(2, &[(9, "")]), space(3, &[(4, "a")]), space(5, &[(4, "a")])];
        let scope = FolderScope::new(4, "a");
        // a query with both a space and a folder: the folder wins, the first space that lists it is opened
        lib.load_saved(&Query {
            space: Some(2),
            folder: Some(scope.clone()),
            ..Query::default()
        });
        assert_eq!(lib.form.space, None);
        assert_eq!(lib.form.folder, Some((Some(2), scope.clone())));
        lib.load_saved(&Query {
            folder: Some(scope.clone()),
            ..Query::default()
        });
        assert_eq!(
            lib.form.folder,
            Some((Some(3), scope.clone())),
            "first space with the folder"
        );
        assert_eq!((lib.form.space, lib.open_space), (None, Some(3)));
        frame(&mut lib, &engine);
        assert_eq!(lib.applied.as_ref().unwrap().folder, Some(scope.clone()));
        // clicking it under space 5 does not mark it under space 3
        lib.select_folder(5, scope.clone());
        assert_eq!(lib.form.folder, Some((Some(5), scope)));
        assert_eq!(lib.open_space, Some(5));
    }

    #[test]
    fn a_loaded_folder_no_space_lists_falls_back_to_all() {
        use deepdive_core::query::FolderScope;
        let engine = idle_engine();
        let mut lib = library();
        lib.spaces = vec![space(3, &[(9, "")])];
        lib.spaces_known = true;
        lib.select_folder(3, FolderScope::new(9, ""));
        frame(&mut lib, &engine);
        lib.load_saved(&Query {
            folder: Some(FolderScope::new(4, "a")),
            ..Query::default()
        });
        assert_eq!((lib.form.folder.clone(), lib.form.space), (None, None));
        frame(&mut lib, &engine);
        let q = lib.applied.clone().unwrap();
        assert_eq!((q.folder, q.space), (None, None), "a search for everything ran");
    }

    #[test]
    fn a_loaded_folder_waits_for_the_spaces_then_falls_back() {
        use deepdive_core::query::FolderScope;
        let engine = idle_engine();
        let cat = Catalog::load(deepdive_core::i18n::Lang::En);
        let scope = FolderScope::new(4, "a");
        let q = Query {
            folder: Some(scope.clone()),
            ..Query::default()
        };
        let mut lib = library();
        lib.select_folder(3, FolderScope::new(9, ""));
        frame(&mut lib, &engine);
        lib.load_saved(&q);
        assert_eq!(
            lib.form.folder,
            Some((None, scope.clone())),
            "kept until the spaces are known"
        );
        lib.handle(Reply::Spaces(Ok(vec![space(3, &[(9, "")])])), &cat, Instant::now());
        assert_eq!((lib.form.folder.clone(), lib.form.space), (None, None));
        frame(&mut lib, &engine);
        assert_eq!(lib.applied.as_ref().unwrap().folder, None);
        // a space that lists it takes it in
        let mut lib = library();
        lib.load_saved(&q);
        lib.handle(Reply::Spaces(Ok(vec![space(3, &[(4, "a")])])), &cat, Instant::now());
        assert_eq!(lib.form.folder, Some((Some(3), scope)));
        assert_eq!(lib.open_space, Some(3));
    }

    #[test]
    fn a_store_switch_clears_the_statistics() {
        let mut lib = library();
        lib.request_stats();
        lib.stats = Some(Err("x".into()));
        lib.request_stats();
        lib.store_changed();
        assert!(lib.stats.is_none());
        assert!(!lib.stats_loading());
    }

    #[test]
    fn reset_keeps_folder() {
        use deepdive_core::query::FolderScope;
        let mut lib = library();
        lib.select_folder(3, FolderScope::new(4, "a"));
        lib.form.text = "x".into();
        lib.reset_form();
        assert_eq!(lib.form.text, "");
        assert_eq!(lib.form.folder, Some((Some(3), FolderScope::new(4, "a"))));
        assert!(!lib.has_filters(), "the folder is not a filter of the form");
    }

    #[test]
    fn orphans_are_roots_that_no_other_folder_refers_to() {
        let mut lib = library();
        lib.spaces = vec![space(1, &[(10, ""), (11, "")]), space(2, &[(11, "a"), (12, "")])];
        // Deleting space 1: root 10 is only there; root 11 is still in space 2.
        let o = lib.orphans(|s, _| s.id == 1);
        assert_eq!(o.iter().map(|(r, _)| *r).collect::<Vec<_>>(), vec![10]);
        // Removing one of two references to the same root of space 2 leaves nothing orphaned.
        lib.spaces = vec![space(2, &[(11, "a"), (11, "b")])];
        let f = SpaceFolder {
            root_id: 11,
            sub_path: "a".into(),
        };
        assert!(lib.orphans(|s, x| s.id == 2 && *x == f).is_empty());
    }
}
