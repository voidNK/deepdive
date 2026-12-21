//! The IPTC edit mode (opt-in, JPEG only): the state of the editor window and the worker thread that checks and
//! writes files. Writing is the one place where deepdive changes media files, and only after "Save". Nothing in here
//! draws (`ui::edit` does); the worker runs the file I/O off the UI thread, one job after the other. Editing several
//! files at once lives in [`batch`].

pub mod batch;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deepdive_core::edit::{
    Edit, EditError, ListEdit, ListField, TextField, Written, check_editable, is_jpeg_name, write_edit,
};
use deepdive_core::extract::Tools;
use deepdive_core::model::FileId;
use deepdive_core::store::FileDetail;

// ---- the file system seam -------------------------------------------------------------------------------------

/// What checks and writes files. Behind a trait so that UI tests can record the calls instead of writing.
pub trait Writer: Send + Sync {
    /// Whether `path` can be edited (see `check_editable`); changes nothing.
    fn check(&self, path: &Path) -> Result<(), EditError>;
    /// Writes `edit` into the file safely and reads it back (see `write_edit`).
    fn write(&self, path: &Path, edit: &Edit) -> Result<Written, EditError>;
}

/// The real thing: the safe JPEG writer of the core.
pub struct FileWriter;

impl Writer for FileWriter {
    fn check(&self, path: &Path) -> Result<(), EditError> {
        check_editable(path)
    }

    fn write(&self, path: &Path, edit: &Edit) -> Result<Written, EditError> {
        // only JPEGs are written: extraction never needs ffprobe or ffmpeg here
        let tools = Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(30),
        };
        write_edit(path, edit, &tools)
    }
}

/// What a [`RecordingWriter`] was asked to do.
#[derive(Clone, Debug, PartialEq)]
pub enum WriterCall {
    Check(PathBuf),
    Write(PathBuf, Edit),
}

/// A writer for tests: records the calls and touches no file. Checks pass and writes succeed with `written` unless
/// told to fail.
pub struct RecordingWriter {
    calls: Mutex<Vec<WriterCall>>,
    check_error: Mutex<Option<EditError>>,
    write_error: Mutex<Option<EditError>>,
    written: Written,
}

impl Default for RecordingWriter {
    fn default() -> Self {
        RecordingWriter {
            calls: Mutex::default(),
            check_error: Mutex::default(),
            write_error: Mutex::default(),
            written: Written {
                size: 1,
                mtime: 1,
                extracted: Default::default(),
            },
        }
    }
}

impl RecordingWriter {
    pub fn calls(&self) -> Vec<WriterCall> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The writes only, as (path, edit).
    pub fn writes(&self) -> Vec<(PathBuf, Edit)> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                WriterCall::Write(p, e) => Some((p, e)),
                WriterCall::Check(_) => None,
            })
            .collect()
    }

    /// Every following check fails with `error` (`None`: they pass again).
    pub fn fail_checks(&self, error: Option<EditError>) {
        *self.check_error.lock().unwrap_or_else(|e| e.into_inner()) = error;
    }

    /// Every following write fails with `error` (`None`: they succeed again).
    pub fn fail_writes(&self, error: Option<EditError>) {
        *self.write_error.lock().unwrap_or_else(|e| e.into_inner()) = error;
    }

    fn record(&self, call: WriterCall) {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(call);
    }
}

impl Writer for RecordingWriter {
    fn check(&self, path: &Path) -> Result<(), EditError> {
        self.record(WriterCall::Check(path.to_path_buf()));
        self.check_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .map_or(Ok(()), Err)
    }

    fn write(&self, path: &Path, edit: &Edit) -> Result<Written, EditError> {
        self.record(WriterCall::Write(path.to_path_buf(), edit.clone()));
        match self.write_error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(e) => Err(e),
            None => Ok(self.written.clone()),
        }
    }
}

// ---- the worker ---------------------------------------------------------------------------------------------

/// Work for the edit thread. One job runs at a time, in the order sent (files are never written in parallel).
#[derive(Debug)]
pub enum Job {
    /// Whether the file can be edited (before the editor opens).
    Check { id: FileId, path: PathBuf },
    /// Writes an edit into one file.
    Write {
        id: FileId,
        path: PathBuf,
        edit: Edit,
        /// One file of an edit of several (see [`batch`]).
        batch: bool,
    },
}

/// The answer to a [`Job`]; `epoch` is that of the job (see [`Editing::forget`]).
#[derive(Debug)]
pub enum Outcome {
    Checked {
        epoch: u64,
        id: FileId,
        result: Result<(), EditError>,
    },
    Written {
        batch: bool,
        epoch: u64,
        id: FileId,
        result: Result<Box<Written>, EditError>,
    },
}

type Sent = (Arc<dyn Writer>, u64, Job);

/// The edit thread: takes jobs from a channel, answers through another one and wakes the UI.
struct Worker {
    tx: Sender<Sent>,
    rx: Receiver<Outcome>,
}

impl Worker {
    fn start(notify: Arc<dyn Fn() + Send + Sync>) -> Worker {
        let (tx, jobs) = mpsc::channel::<Sent>();
        let (done, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("iptc-edit".into()).spawn(move || {
            for (writer, epoch, job) in jobs {
                let outcome = match job {
                    Job::Check { id, path } => Outcome::Checked {
                        epoch,
                        id,
                        result: writer.check(&path),
                    },
                    Job::Write { id, path, edit, batch } => Outcome::Written {
                        batch,
                        epoch,
                        id,
                        result: writer.write(&path, &edit).map(Box::new),
                    },
                };
                if done.send(outcome).is_err() {
                    return;
                }
                notify();
            }
        });
        if let Err(e) = spawned {
            log::error!("cannot start the edit thread: {e}");
        }
        Worker { tx, rx }
    }
}

// ---- availability of the "Edit" button --------------------------------------------------------------------------

/// What the "Edit" button of a file does (it is only shown in edit mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    /// A click checks the file and opens the editor.
    Ready,
    /// The check runs (spinner).
    Checking,
    /// Disabled; the catalog key of the reason.
    Disabled(&'static str),
}

/// Why a file cannot be edited now, in this order: demo (never writes), not a JPEG, folder offline, the index is
/// being moved, an edit window is open (`busy`), the last check failed; else whether its check runs.
pub fn availability(
    demo: bool,
    rel_path: &str,
    reachable: bool,
    hold_writes: bool,
    busy: bool,
    check: Option<&Result<(), EditError>>,
    checking: bool,
) -> Availability {
    if demo {
        Availability::Disabled("demo.data_hint")
    } else if !is_jpeg_name(Path::new(rel_path)) {
        Availability::Disabled(EditError::NotJpeg.key())
    } else if !reachable {
        Availability::Disabled("action.offline")
    } else if hold_writes {
        Availability::Disabled("edit.moving")
    } else if busy {
        Availability::Disabled("edit.already_open")
    } else if let Some(Err(e)) = check {
        Availability::Disabled(e.key())
    } else if checking {
        Availability::Checking
    } else {
        Availability::Ready
    }
}

// ---- the editor ---------------------------------------------------------------------------------------------

/// The tabs of the editor (named like those of the search form).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EditTab {
    Content,
    Location,
    Rights,
}

impl EditTab {
    pub const ALL: [EditTab; 3] = [EditTab::Content, EditTab::Location, EditTab::Rights];

    pub fn key(self) -> &'static str {
        match self {
            EditTab::Content => "form.tab.content",
            EditTab::Location => "form.tab.location",
            EditTab::Rights => "form.tab.rights",
        }
    }
}

/// Composite values that are shown for context but cannot be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnly {
    CreatorContact,
    CopyrightOwner,
    LocationShown,
    LocationCreated,
}

impl ReadOnly {
    pub const ALL: [ReadOnly; 4] = [
        ReadOnly::CreatorContact,
        ReadOnly::CopyrightOwner,
        ReadOnly::LocationShown,
        ReadOnly::LocationCreated,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ReadOnly::CreatorContact => "form.creator_contact",
            ReadOnly::CopyrightOwner => "form.copyright_owner",
            ReadOnly::LocationShown => "form.location_shown",
            ReadOnly::LocationCreated => "form.location_created",
        }
    }
}

/// One entry of an editor tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    /// A one-line text field.
    Text(TextField),
    /// A text over several lines (description, instructions, usage terms).
    Lines(TextField),
    /// A list as comma-separated text.
    List(ListField),
    ReadOnly(ReadOnly),
}

/// What each tab shows: every editable field once, the composite ones read-only at the end.
pub fn tab_items(tab: EditTab) -> &'static [Item] {
    use Item::*;
    match tab {
        EditTab::Content => &[
            Text(TextField::Title),
            Text(TextField::Headline),
            Lines(TextField::Description),
            Text(TextField::DescriptionWriter),
            List(ListField::Keywords),
            List(ListField::Persons),
            List(ListField::Organisations),
            Text(TextField::Event),
            Text(TextField::Category),
            List(ListField::Categories),
            Text(TextField::Genre),
            List(ListField::SceneCodes),
            List(ListField::SubjectCodes),
        ],
        EditTab::Location => &[
            Text(TextField::Sublocation),
            Text(TextField::City),
            Text(TextField::Region),
            Text(TextField::Country),
            Text(TextField::CountryCode),
            ReadOnly(self::ReadOnly::LocationShown),
            ReadOnly(self::ReadOnly::LocationCreated),
        ],
        EditTab::Rights => &[
            Text(TextField::Creator),
            Text(TextField::CreatorTitle),
            Text(TextField::Credit),
            Text(TextField::Source),
            Text(TextField::Copyright),
            Text(TextField::JobId),
            Text(TextField::Urgency),
            Text(TextField::IptcCreated),
            Text(TextField::DigitalSourceType),
            Text(TextField::ModelRelease),
            Text(TextField::PropertyRelease),
            Lines(TextField::UsageTerms),
            Lines(TextField::Instructions),
            ReadOnly(self::ReadOnly::CreatorContact),
            ReadOnly(self::ReadOnly::CopyrightOwner),
        ],
    }
}

/// Catalog key of a text field's label (the labels of the details and the search form).
pub fn text_label(f: TextField) -> &'static str {
    match f {
        TextField::Title => "detail.title",
        TextField::Headline => "detail.headline",
        TextField::Description => "detail.description",
        TextField::DescriptionWriter => "form.description_writer",
        TextField::Creator => "form.creator",
        TextField::CreatorTitle => "detail.creator_title",
        TextField::Credit => "detail.credit",
        TextField::Source => "detail.source",
        TextField::Copyright => "detail.copyright",
        TextField::UsageTerms => "form.usage_terms",
        TextField::Instructions => "detail.instructions",
        TextField::JobId => "form.job_id",
        TextField::Category => "form.category",
        TextField::Genre => "form.genre",
        TextField::Event => "form.event",
        TextField::Sublocation => "form.sublocation",
        TextField::City => "form.city",
        TextField::Region => "form.region",
        TextField::Country => "form.country",
        TextField::CountryCode => "form.country_code",
        TextField::DigitalSourceType => "form.digital_source_type",
        TextField::ModelRelease => "form.model_release",
        TextField::PropertyRelease => "form.property_release",
        TextField::Urgency => "detail.urgency",
        TextField::IptcCreated => "detail.iptc_created",
    }
}

/// Catalog key of a list field's label.
pub fn list_label(f: ListField) -> &'static str {
    match f {
        ListField::Keywords => "filter.keywords",
        ListField::Persons => "detail.persons",
        ListField::Categories => "form.supplemental_category",
        ListField::SceneCodes => "form.scene_codes",
        ListField::SubjectCodes => "form.subject_codes",
        ListField::Organisations => "form.organisations",
    }
}

fn text_index(f: TextField) -> usize {
    TextField::ALL.iter().position(|g| *g == f).unwrap_or(0)
}

fn list_index(f: ListField) -> usize {
    ListField::ALL.iter().position(|g| *g == f).unwrap_or(0)
}

/// The value of a text field in the index.
fn indexed_text(f: TextField, d: &FileDetail) -> String {
    let m = &d.meta;
    let v = match f {
        TextField::Title => &m.title,
        TextField::Headline => &m.headline,
        TextField::Description => &m.description,
        TextField::DescriptionWriter => &m.description_writer,
        TextField::Creator => &m.creator,
        TextField::CreatorTitle => &m.creator_title,
        TextField::Credit => &m.credit,
        TextField::Source => &m.source,
        TextField::Copyright => &m.copyright,
        TextField::UsageTerms => &m.usage_terms,
        TextField::Instructions => &m.instructions,
        TextField::JobId => &m.job_id,
        TextField::Category => &m.category,
        TextField::Genre => &m.genre,
        TextField::Event => &m.event,
        TextField::Sublocation => &m.sublocation,
        TextField::City => &m.city,
        TextField::Region => &m.region,
        TextField::Country => &m.country,
        TextField::CountryCode => &m.country_code,
        TextField::DigitalSourceType => &m.digital_source_type,
        TextField::ModelRelease => &m.model_release,
        TextField::PropertyRelease => &m.property_release,
        TextField::Urgency => return m.urgency.map(|u| u.to_string()).unwrap_or_default(),
        TextField::IptcCreated => &m.iptc_created,
    };
    v.clone().unwrap_or_default()
}

/// The value of a list field in the index, comma-separated.
fn indexed_list(f: ListField, d: &FileDetail) -> String {
    let m = &d.meta;
    match f {
        ListField::Keywords => d.keywords.join(", "),
        ListField::Persons => d.persons.join(", "),
        ListField::Categories => d.categories.join(", "),
        // already joined by ", " in the index
        ListField::SceneCodes => m.scene_codes.clone().unwrap_or_default(),
        ListField::SubjectCodes => m.subject_codes.clone().unwrap_or_default(),
        ListField::Organisations => m.organisations.clone().unwrap_or_default(),
    }
}

fn read_only_value(r: ReadOnly, d: &FileDetail) -> String {
    let m = &d.meta;
    let v = match r {
        ReadOnly::CreatorContact => &m.creator_contact,
        ReadOnly::CopyrightOwner => &m.copyright_owner,
        ReadOnly::LocationShown => &m.location_shown,
        ReadOnly::LocationCreated => &m.location_created,
    };
    v.clone().unwrap_or_default()
}

/// The items of comma-separated text: trimmed, without empty ones.
pub fn split_list(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Where the editor is.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Editing,
    /// The write runs (spinner, Save disabled).
    Saving,
    /// The write failed; the values stay for another try.
    Failed(EditError),
}

/// The editor of one file: the values from the index and the ones typed, as text.
#[derive(Clone, Debug)]
pub struct Editor {
    pub id: FileId,
    pub path: PathBuf,
    pub name: String,
    pub tab: EditTab,
    pub phase: Phase,
    texts: Vec<String>,
    texts_before: Vec<String>,
    lists: Vec<String>,
    lists_before: Vec<String>,
    read_only: Vec<String>,
}

impl Editor {
    /// An editor filled with the index values of `d`, which lives at `path`.
    pub fn new(path: PathBuf, d: &FileDetail) -> Editor {
        let texts: Vec<String> = TextField::ALL.iter().map(|f| indexed_text(*f, d)).collect();
        let lists: Vec<String> = ListField::ALL.iter().map(|f| indexed_list(*f, d)).collect();
        Editor {
            id: d.id,
            path,
            name: d.name.clone(),
            tab: EditTab::Content,
            phase: Phase::Editing,
            texts_before: texts.clone(),
            texts,
            lists_before: lists.clone(),
            lists,
            read_only: ReadOnly::ALL.iter().map(|r| read_only_value(*r, d)).collect(),
        }
    }

    pub fn text(&self, f: TextField) -> &str {
        &self.texts[text_index(f)]
    }

    pub fn list(&self, f: ListField) -> &str {
        &self.lists[list_index(f)]
    }

    pub fn text_mut(&mut self, f: TextField) -> &mut String {
        &mut self.texts[text_index(f)]
    }

    pub fn list_mut(&mut self, f: ListField) -> &mut String {
        &mut self.lists[list_index(f)]
    }

    pub fn read_only(&self, r: ReadOnly) -> &str {
        let i = ReadOnly::ALL.iter().position(|x| *x == r).unwrap_or(0);
        &self.read_only[i]
    }

    /// Whether a text differs from the index (spaces around it do not count).
    pub fn text_changed(&self, f: TextField) -> bool {
        let i = text_index(f);
        self.texts[i].trim() != self.texts_before[i].trim()
    }

    /// Whether a list has other items than in the index (spaces around the commas do not count).
    pub fn list_changed(&self, f: ListField) -> bool {
        let i = list_index(f);
        split_list(&self.lists[i]) != split_list(&self.lists_before[i])
    }

    pub fn item_changed(&self, item: Item) -> bool {
        match item {
            Item::Text(f) | Item::Lines(f) => self.text_changed(f),
            Item::List(f) => self.list_changed(f),
            Item::ReadOnly(_) => false,
        }
    }

    /// Changed fields of a tab.
    pub fn changed_in(&self, tab: EditTab) -> usize {
        tab_items(tab).iter().filter(|i| self.item_changed(**i)).count()
    }

    pub fn is_changed(&self) -> bool {
        EditTab::ALL.iter().any(|t| self.changed_in(*t) > 0)
    }

    /// Catalog key of the error of a changed value: urgency 1-8, the IPTC date `YYYY[-MM[-DD]]`, no control
    /// characters (an empty value clears the field and is fine).
    pub fn error(&self, item: Item) -> Option<&'static str> {
        if !self.item_changed(item) {
            return None;
        }
        let edit = match item {
            Item::Text(f) | Item::Lines(f) => Edit {
                texts: vec![(f, Some(self.texts[text_index(f)].clone()))],
                ..Edit::default()
            },
            Item::List(f) => Edit {
                lists: vec![(f, ListEdit::Replace(split_list(&self.lists[list_index(f)])))],
                ..Edit::default()
            },
            Item::ReadOnly(_) => return None,
        };
        edit.validate().err().map(|_| match item {
            Item::Text(TextField::Urgency) => "edit.invalid_urgency",
            Item::Text(TextField::IptcCreated) => "edit.invalid_date",
            _ => "edit.invalid_text",
        })
    }

    /// A tab with an invalid value (its name turns red).
    pub fn tab_has_error(&self, tab: EditTab) -> bool {
        tab_items(tab).iter().any(|i| self.error(*i).is_some())
    }

    pub fn has_errors(&self) -> bool {
        EditTab::ALL.iter().any(|t| self.tab_has_error(*t))
    }

    /// Save is possible: something changed, nothing is invalid, no write runs.
    pub fn can_save(&self) -> bool {
        self.phase != Phase::Saving && self.is_changed() && !self.has_errors()
    }

    /// The changed fields only: a text as its new value (`None`: cleared), a list replaced as a whole.
    pub fn to_edit(&self) -> Edit {
        let texts = TextField::ALL
            .iter()
            .filter(|f| self.text_changed(**f))
            .map(|f| {
                let v = self.texts[text_index(*f)].trim();
                (*f, (!v.is_empty()).then(|| v.to_string()))
            })
            .collect();
        let lists = ListField::ALL
            .iter()
            .filter(|f| self.list_changed(**f))
            .map(|f| (*f, ListEdit::Replace(split_list(&self.lists[list_index(*f)]))))
            .collect();
        Edit { texts, lists }
    }
}

// ---- the whole edit mode --------------------------------------------------------------------------------------

/// A check of the file whose "Edit" button was clicked: running (`result` `None`) or failed.
struct Check {
    id: FileId,
    path: PathBuf,
    result: Option<Result<(), EditError>>,
}

/// What the app has to do after an outcome of the worker.
#[derive(Debug)]
pub enum Event {
    /// The check of `id` passed: the editor may open for it at `path`.
    Editable { id: FileId, path: PathBuf },
    /// `id` was written: its new state goes to the index.
    Saved { id: FileId, written: Box<Written> },
    /// `id` was written, but could not be read back (the next index run updates it).
    SavedNotReread { id: FileId },
    /// A write failed while its editor was no longer open.
    Failed { id: FileId, error: EditError },
    /// A file of an edit of several was written: its new state goes to the index without a search of its own.
    BatchSaved { id: FileId, written: Box<Written> },
    /// An edit of several files ended: the search runs once when `changed` files were written.
    BatchFinished { changed: usize },
}

/// The edit mode's state: the worker, the running check and the open editor (of one file or of several).
pub struct Editing {
    writer: Arc<dyn Writer>,
    worker: Worker,
    check: Option<Check>,
    /// Raised when the index is replaced: outcomes of earlier jobs name ids of the old one and are dropped.
    epoch: u64,
    pub editor: Option<Editor>,
    pub batch: Option<batch::BatchEditor>,
    /// Number of the last window for several files.
    batches: u64,
}

impl Editing {
    pub fn new(writer: Arc<dyn Writer>, notify: Arc<dyn Fn() + Send + Sync>) -> Editing {
        Editing {
            writer,
            worker: Worker::start(notify),
            check: None,
            epoch: 0,
            editor: None,
            batch: None,
            batches: 0,
        }
    }

    pub fn set_writer(&mut self, writer: Arc<dyn Writer>) {
        self.writer = writer;
    }

    fn send(&self, job: Job) {
        if self.worker.tx.send((self.writer.clone(), self.epoch, job)).is_err() {
            log::error!("the edit thread is gone");
        }
    }

    /// An edit window is open (of one file or of several).
    pub fn is_open(&self) -> bool {
        self.editor.is_some() || self.batch.is_some()
    }

    /// The result of the last check of `id` (`None`: none, or it runs) and whether one runs.
    pub fn check_of(&self, id: FileId) -> (Option<&Result<(), EditError>>, bool) {
        match &self.check {
            Some(c) if c.id == id => (c.result.as_ref(), c.result.is_none()),
            _ => (None, false),
        }
    }

    /// Checks `path` on the worker; the editor opens when it passes (see [`Event::Editable`]).
    pub fn request(&mut self, id: FileId, path: PathBuf) {
        if self.check.as_ref().is_some_and(|c| c.id == id && c.result.is_none()) {
            return;
        }
        self.check = Some(Check {
            id,
            path: path.clone(),
            result: None,
        });
        self.send(Job::Check { id, path });
    }

    /// Forgets a failed check of another file than `selected` (a new selection may be checked again).
    pub fn forget_check_unless(&mut self, selected: Option<FileId>) {
        if self
            .check
            .as_ref()
            .is_some_and(|c| Some(c.id) != selected && c.result.is_some())
        {
            self.check = None;
        }
    }

    /// Writes the changed fields of the open editor.
    pub fn save(&mut self) {
        let Some(editor) = self.editor.as_mut() else { return };
        if !editor.can_save() {
            return;
        }
        editor.phase = Phase::Saving;
        let job = Job::Write {
            id: editor.id,
            path: editor.path.clone(),
            edit: editor.to_edit(),
            batch: false,
        };
        self.send(job);
    }

    /// Closes the editor of one file (a running write still finishes and is saved to the index).
    pub fn close(&mut self) {
        self.editor = None;
    }

    /// Opens the window for several files, unless an edit window is open.
    pub fn open_batch(&mut self, items: Vec<batch::BatchItem>) {
        if !self.is_open() {
            self.batches += 1;
            self.batch = Some(batch::BatchEditor::new(self.batches, items));
        }
    }

    /// Closes the window for several files, unless it is writing.
    pub fn close_batch(&mut self) {
        if self
            .batch
            .as_ref()
            .is_some_and(|b| b.phase != batch::BatchPhase::Running)
        {
            self.batch = None;
        }
    }

    /// Edit mode was switched off: every window closes (a file being written still finishes and is saved to the
    /// index; no further file is written).
    pub fn close_all(&mut self) {
        self.editor = None;
        self.batch = None;
    }

    /// The index was replaced: the windows close, checks and answers of earlier jobs are forgotten.
    pub fn forget(&mut self) {
        self.editor = None;
        self.batch = None;
        self.check = None;
        self.epoch += 1;
    }

    /// Sends the next file of a running edit of several once the one before is done; only while `allowed` (edit
    /// mode on, the index not being moved), else it waits. The end comes back as [`Event::BatchFinished`].
    pub fn pump_batch(&mut self, allowed: bool) -> Option<Event> {
        let b = self.batch.as_mut()?;
        if b.phase != batch::BatchPhase::Running || (!allowed && !b.cancelling()) {
            return None;
        }
        match b.next_job() {
            batch::Next::Write { id, path, edit } => {
                self.send(Job::Write {
                    id,
                    path,
                    edit,
                    batch: true,
                });
                None
            }
            batch::Next::Finished => Some(Event::BatchFinished {
                changed: b.summary.changed,
            }),
            batch::Next::Wait => None,
        }
    }

    /// Takes the finished jobs; what the app has to do comes back as events.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Ok(outcome) = self.worker.rx.try_recv() {
            match outcome {
                Outcome::Checked { epoch, .. } | Outcome::Written { epoch, .. } if epoch != self.epoch => {
                    log::warn!("an edit answer for an index that is no longer open was dropped");
                }
                Outcome::Checked { id, result, .. } => {
                    let Some(check) = self.check.as_mut().filter(|c| c.id == id && c.result.is_none()) else {
                        continue;
                    };
                    match result {
                        Ok(()) => {
                            let path = check.path.clone();
                            self.check = None;
                            events.push(Event::Editable { id, path });
                        }
                        Err(e) => check.result = Some(Err(e)),
                    }
                }
                Outcome::Written {
                    batch: true,
                    id,
                    result,
                    ..
                } => {
                    // the window counts it; when it was closed meanwhile, the file still goes to the index
                    let counted = self.batch.as_mut().is_some_and(|b| b.written(id, &result));
                    let changed = match result {
                        Ok(written) => {
                            events.push(Event::BatchSaved { id, written });
                            1
                        }
                        Err(EditError::WrittenNotReread(e)) => {
                            log::warn!("edited file {id} not readable again: {e}");
                            1
                        }
                        Err(error) => {
                            if !counted {
                                events.push(Event::Failed { id, error });
                            }
                            0
                        }
                    };
                    if !counted {
                        events.push(Event::BatchFinished { changed });
                    }
                }
                Outcome::Written { id, result, .. } => {
                    let open = self.editor.as_mut().filter(|e| e.id == id);
                    match result {
                        Ok(written) => {
                            if open.is_some() {
                                self.editor = None;
                            }
                            events.push(Event::Saved { id, written });
                        }
                        Err(EditError::WrittenNotReread(e)) => {
                            log::warn!("edited file {id} not readable again: {e}");
                            if open.is_some() {
                                self.editor = None;
                            }
                            events.push(Event::SavedNotReread { id });
                        }
                        Err(error) => match open {
                            Some(editor) => editor.phase = Phase::Failed(error),
                            None => events.push(Event::Failed { id, error }),
                        },
                    }
                }
            }
        }
        events
    }
}

/// The message for a failed write: the reason, with the details of an I/O error or an invalid value.
pub fn error_text(cat: &deepdive_core::i18n::Catalog, e: &EditError) -> String {
    match e {
        EditError::Invalid(s) | EditError::Io(s) => format!("{} ({s})", cat.tr(e.key())),
        _ => cat.tr(e.key()).to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::{FileKind, MediaMeta};
    use std::time::Instant;

    fn detail() -> FileDetail {
        FileDetail {
            id: 7,
            root_id: 1,
            rel_path: "a/b.jpg".into(),
            name: "b.jpg".into(),
            kind: FileKind::Image,
            size: 1,
            mtime: 1,
            meta: MediaMeta {
                city: Some("Berlin".into()),
                urgency: Some(3),
                scene_codes: Some("011100, 011200".into()),
                location_shown: Some("Rom (Italien)".into()),
                ..MediaMeta::default()
            },
            keywords: vec!["Rom".into(), "Urlaub".into()],
            persons: vec![],
            categories: vec![],
            tags: vec![],
            error: None,
        }
    }

    fn editor() -> Editor {
        Editor::new(PathBuf::from("b.jpg"), &detail())
    }

    #[test]
    fn availability_names_the_first_reason() {
        let failed = Err(EditError::ReadOnly);
        let passed = Ok(());
        assert_eq!(
            availability(true, "a.png", false, true, false, None, false),
            Availability::Disabled("demo.data_hint")
        );
        assert_eq!(
            availability(false, "a.png", false, true, false, None, false),
            Availability::Disabled("edit.err.not_jpeg")
        );
        assert_eq!(
            availability(false, "a.jpg", false, true, false, None, false),
            Availability::Disabled("action.offline")
        );
        assert_eq!(
            availability(false, "a.jpg", true, true, false, None, false),
            Availability::Disabled("edit.moving")
        );
        assert_eq!(
            availability(false, "a.jpg", true, false, true, Some(&failed), false),
            Availability::Disabled("edit.already_open")
        );
        assert_eq!(
            availability(false, "a.jpg", true, false, false, Some(&failed), false),
            Availability::Disabled("edit.err.read_only")
        );
        assert_eq!(
            availability(false, "a.jpg", true, false, false, None, true),
            Availability::Checking
        );
        assert_eq!(
            availability(false, "a.jpg", true, false, false, Some(&passed), false),
            Availability::Ready
        );
        assert_eq!(
            availability(false, "a.jpg", true, false, false, None, false),
            Availability::Ready
        );
    }

    #[test]
    fn editor_is_filled_from_the_index() {
        let mut e = editor();
        assert_eq!(e.text_mut(TextField::City), "Berlin");
        assert_eq!(e.text_mut(TextField::Urgency), "3");
        assert_eq!(e.list_mut(ListField::Keywords), "Rom, Urlaub");
        assert_eq!(e.list_mut(ListField::SceneCodes), "011100, 011200");
        assert_eq!(e.read_only(ReadOnly::LocationShown), "Rom (Italien)");
        assert!(!e.is_changed());
        assert!(!e.can_save(), "nothing to save");
        assert_eq!(e.to_edit(), Edit::default());
    }

    #[test]
    fn only_changed_fields_are_sent() {
        let mut e = editor();
        *e.text_mut(TextField::City) = " Berlin ".into();
        *e.list_mut(ListField::Keywords) = "Rom,Urlaub ,".into();
        assert!(!e.is_changed(), "spaces and empty items do not count");
        *e.text_mut(TextField::City) = String::new();
        *e.text_mut(TextField::Title) = "  Brunnen ".into();
        *e.list_mut(ListField::Keywords) = "Rom, Trevi".into();
        assert!(e.can_save());
        assert_eq!(e.changed_in(EditTab::Content), 2);
        assert_eq!(e.changed_in(EditTab::Location), 1);
        assert_eq!(e.changed_in(EditTab::Rights), 0);
        assert_eq!(
            e.to_edit(),
            Edit {
                texts: vec![(TextField::Title, Some("Brunnen".into())), (TextField::City, None)],
                lists: vec![(
                    ListField::Keywords,
                    ListEdit::Replace(vec!["Rom".into(), "Trevi".into()])
                )],
            }
        );
    }

    #[test]
    fn invalid_urgency_and_date_block_saving() {
        let mut e = editor();
        *e.text_mut(TextField::Urgency) = "9".into();
        assert_eq!(e.error(Item::Text(TextField::Urgency)), Some("edit.invalid_urgency"));
        assert!(e.tab_has_error(EditTab::Rights));
        assert!(!e.tab_has_error(EditTab::Content));
        assert!(!e.can_save());
        *e.text_mut(TextField::Urgency) = String::new();
        assert_eq!(e.error(Item::Text(TextField::Urgency)), None, "empty clears");
        *e.text_mut(TextField::IptcCreated) = "2024-13".into();
        assert_eq!(e.error(Item::Text(TextField::IptcCreated)), Some("edit.invalid_date"));
        *e.text_mut(TextField::IptcCreated) = "2024-12".into();
        assert!(e.can_save());
        *e.text_mut(TextField::Title) = "a\u{1}b".into();
        assert_eq!(e.error(Item::Text(TextField::Title)), Some("edit.invalid_text"));
        assert!(!e.can_save());
    }

    fn wait_events(editing: &mut Editing, n: usize) -> Vec<Event> {
        let start = Instant::now();
        let mut events = Vec::new();
        while events.len() < n {
            events.extend(editing.poll());
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }

    #[test]
    fn a_passed_check_opens_and_a_failed_one_is_kept_until_another_selection() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        editing.request(7, "b.jpg".into());
        assert_eq!(editing.check_of(7), (None, true));
        let events = wait_events(&mut editing, 1);
        assert!(matches!(&events[..], [Event::Editable { id: 7, path }] if path == Path::new("b.jpg")));
        assert_eq!(editing.check_of(7), (None, false));

        writer.fail_checks(Some(EditError::ReadOnly));
        editing.request(7, "b.jpg".into());
        let start = Instant::now();
        while editing.check_of(7).1 {
            assert!(editing.poll().is_empty());
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(editing.check_of(7), (Some(&Err(EditError::ReadOnly)), false));
        editing.forget_check_unless(Some(7));
        assert!(editing.check_of(7).0.is_some(), "kept while selected");
        editing.forget_check_unless(Some(8));
        assert_eq!(editing.check_of(7), (None, false));
        assert_eq!(writer.calls().len(), 2);
    }

    #[test]
    fn a_save_writes_the_edit_and_closes_and_a_failure_keeps_the_values() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        let mut e = editor();
        *e.text_mut(TextField::City) = "Rom".into();
        editing.editor = Some(e);

        writer.fail_writes(Some(EditError::Changed));
        editing.save();
        assert_eq!(editing.editor.as_ref().unwrap().phase, Phase::Saving);
        let start = Instant::now();
        while editing.editor.as_ref().unwrap().phase == Phase::Saving {
            assert!(editing.poll().is_empty());
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        let open = editing.editor.as_mut().unwrap();
        assert_eq!(open.phase, Phase::Failed(EditError::Changed));
        assert_eq!(open.text_mut(TextField::City), "Rom", "the value stays");
        assert!(open.can_save(), "another try");

        writer.fail_writes(None);
        editing.save();
        let events = wait_events(&mut editing, 1);
        assert!(matches!(&events[..], [Event::Saved { id: 7, .. }]));
        assert!(editing.editor.is_none());
        let city = Edit {
            texts: vec![(TextField::City, Some("Rom".into()))],
            ..Edit::default()
        };
        assert_eq!(
            writer.writes(),
            [(PathBuf::from("b.jpg"), city.clone()), ("b.jpg".into(), city)]
        );
    }

    #[test]
    fn a_file_written_but_not_read_back_closes_the_editor() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        let mut e = editor();
        *e.text_mut(TextField::City) = "Rom".into();
        editing.editor = Some(e);
        writer.fail_writes(Some(EditError::WrittenNotReread("boom".into())));
        editing.save();
        let events = wait_events(&mut editing, 1);
        assert!(matches!(&events[..], [Event::SavedNotReread { id: 7 }]));
        assert!(editing.editor.is_none());
    }

    #[test]
    fn answers_for_a_replaced_index_are_dropped() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        editing.request(7, "b.jpg".into());
        editing.forget();
        let start = Instant::now();
        while writer.calls().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert!(editing.poll().is_empty());
        assert_eq!(editing.check_of(7), (None, false));
    }

    #[test]
    fn real_writer_edits_a_jpeg_in_a_temp_folder() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.jpg");
        std::fs::write(&p, deepdive_testkit::jpeg_image(8, 8)).unwrap();
        FileWriter.check(&p).unwrap();
        let edit = Edit {
            texts: vec![(TextField::City, Some("Rom".into()))],
            ..Edit::default()
        };
        let w = FileWriter.write(&p, &edit).unwrap();
        assert_eq!(w.extracted.meta.city.as_deref(), Some("Rom"));
        assert_eq!(w.size, std::fs::metadata(&p).unwrap().len());
    }

    /// Pumps and polls until the edit of several files ends; returns all events.
    fn run_batch(editing: &mut Editing, allowed: bool) -> Vec<Event> {
        let start = Instant::now();
        let mut events = Vec::new();
        while !events.iter().any(|e| matches!(e, Event::BatchFinished { .. })) {
            events.extend(editing.pump_batch(allowed));
            events.extend(editing.poll());
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        events
    }

    fn batch_items() -> Vec<batch::BatchItem> {
        vec![
            batch::BatchItem {
                id: 1,
                name: "a.jpg".into(),
                target: Ok("a.jpg".into()),
            },
            batch::BatchItem {
                id: 2,
                name: "b.png".into(),
                target: Err("edit.err.not_jpeg"),
            },
            batch::BatchItem {
                id: 3,
                name: "c.jpg".into(),
                target: Ok("c.jpg".into()),
            },
        ]
    }

    #[test]
    fn an_edit_of_several_writes_one_file_after_the_other_and_ends_once() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        editing.open_batch(batch_items());
        assert!(editing.is_open());
        editing.open_batch(Vec::new());
        assert_eq!(editing.batch.as_ref().unwrap().no, 1, "one window at a time");
        let b = editing.batch.as_mut().unwrap();
        *b.choice_mut(TextField::City) = batch::TextChoice::Set;
        *b.value_mut(TextField::City) = "Rom".into();
        b.confirm();
        b.start();
        assert!(editing.pump_batch(false).is_none(), "waits while not allowed");
        assert!(writer.calls().is_empty());
        let events = run_batch(&mut editing, true);
        let city = Edit {
            texts: vec![(TextField::City, Some("Rom".into()))],
            ..Edit::default()
        };
        assert_eq!(
            writer.writes(),
            [(PathBuf::from("a.jpg"), city.clone()), ("c.jpg".into(), city)]
        );
        assert!(matches!(
            &events[..],
            [
                Event::BatchSaved { id: 1, .. },
                Event::BatchSaved { id: 3, .. },
                Event::BatchFinished { changed: 2 }
            ]
        ));
        let b = editing.batch.as_ref().unwrap();
        assert_eq!(b.phase, batch::BatchPhase::Finished);
        assert_eq!((b.summary.changed, b.summary.skipped), (2, 1));
        editing.close_batch();
        assert!(!editing.is_open());
    }

    #[test]
    fn a_running_edit_of_several_cannot_be_closed_and_its_failures_are_listed() {
        let writer = Arc::new(RecordingWriter::default());
        writer.fail_writes(Some(EditError::Changed));
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        editing.open_batch(batch_items());
        let b = editing.batch.as_mut().unwrap();
        *b.choice_mut(TextField::Credit) = batch::TextChoice::Clear;
        b.confirm();
        b.start();
        assert!(editing.pump_batch(true).is_none());
        editing.close_batch();
        assert!(editing.batch.is_some(), "not while writing");
        let events = run_batch(&mut editing, true);
        assert!(matches!(&events[..], [Event::BatchFinished { changed: 0 }]));
        let b = editing.batch.as_ref().unwrap();
        assert_eq!(
            b.summary.failed,
            [
                ("a.jpg".to_string(), EditError::Changed),
                ("c.jpg".to_string(), EditError::Changed)
            ]
        );
    }

    #[test]
    fn a_file_written_after_its_window_closed_still_goes_to_the_index() {
        let writer = Arc::new(RecordingWriter::default());
        let mut editing = Editing::new(writer.clone(), Arc::new(|| {}));
        editing.open_batch(batch_items());
        let b = editing.batch.as_mut().unwrap();
        *b.choice_mut(TextField::Credit) = batch::TextChoice::Clear;
        b.confirm();
        b.start();
        editing.pump_batch(true);
        editing.close_all();
        let events = run_batch(&mut editing, true);
        assert!(matches!(
            &events[..],
            [Event::BatchSaved { id: 1, .. }, Event::BatchFinished { changed: 1 }]
        ));
        assert_eq!(writer.writes().len(), 1, "no further file");
    }
}
