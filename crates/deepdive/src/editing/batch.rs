//! Editing several files at once: per text field "unchanged" / "set to …" / "clear", items to add to and remove
//! from keywords, persons and supplemental categories. The files are written one after the other on the edit
//! thread (see [`super::Editing`]); a cancel stops after the file being written.

use std::path::PathBuf;

use deepdive_core::edit::{Edit, EditError, ListEdit, ListField, TextField, Written};
use deepdive_core::model::FileId;

use super::{EditTab, Item, split_list, tab_items};

/// The lists that an edit of several files changes item by item.
pub const BATCH_LISTS: [ListField; 3] = [ListField::Keywords, ListField::Persons, ListField::Categories];

/// What happens to a text field in every file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextChoice {
    Unchanged,
    /// Set to the typed value (an empty value clears it).
    Set,
    Clear,
}

impl TextChoice {
    pub const ALL: [TextChoice; 3] = [TextChoice::Unchanged, TextChoice::Set, TextChoice::Clear];

    pub fn key(self) -> &'static str {
        match self {
            TextChoice::Unchanged => "edit.choice.unchanged",
            TextChoice::Set => "edit.choice.set",
            TextChoice::Clear => "edit.choice.clear",
        }
    }
}

/// One selected file: where it is written, or the catalog key of why it is skipped (not a JPEG, folder offline).
#[derive(Clone, Debug, PartialEq)]
pub struct BatchItem {
    pub id: FileId,
    pub name: String,
    pub target: Result<PathBuf, &'static str>,
}

/// Where the window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchPhase {
    /// The changes are chosen.
    Editing,
    /// "Change N files?" is asked.
    Confirm,
    /// The files are written one after the other.
    Running,
    /// The summary is shown.
    Finished,
}

/// The outcome of a run so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// Files written (those not read back included).
    pub changed: usize,
    /// Files written but not read back: the next index run updates them.
    pub not_reread: usize,
    /// Files the edit changed nothing in (e.g. a keyword to remove they do not have): not written.
    pub unchanged: usize,
    /// Files not written: not JPEG, folder offline, or not reached after a cancel.
    pub skipped: usize,
    /// Files that could not be written: name and reason.
    pub failed: Vec<(String, EditError)>,
}

/// The run of an applied edit.
#[derive(Clone, Debug)]
struct Run {
    edit: Edit,
    /// Index into the items of the next file to look at.
    next: usize,
    /// The file being written.
    waiting: Option<FileId>,
    cancel: bool,
}

/// What [`BatchEditor::next_job`] has to do.
#[derive(Debug, PartialEq)]
pub enum Next {
    /// Write this file now.
    Write { id: FileId, path: PathBuf, edit: Edit },
    /// All done (or cancelled): the summary is ready.
    Finished,
    /// A file is being written, or nothing runs.
    Wait,
}

/// The window "Edit IPTC – N files".
#[derive(Clone, Debug)]
pub struct BatchEditor {
    /// Number of this window (salts its widget ids, so nothing typed carries over to the next one).
    pub no: u64,
    pub items: Vec<BatchItem>,
    pub tab: EditTab,
    pub phase: BatchPhase,
    pub summary: Summary,
    choices: Vec<TextChoice>,
    values: Vec<String>,
    adds: [String; 3],
    removes: [String; 3],
    run: Option<Run>,
}

fn text_index(f: TextField) -> usize {
    TextField::ALL.iter().position(|g| *g == f).unwrap_or(0)
}

fn list_index(f: ListField) -> Option<usize> {
    BATCH_LISTS.iter().position(|g| *g == f)
}

/// The fields of a tab in an edit of several files: every text, the lists of [`BATCH_LISTS`]; no read-only values.
pub fn batch_items(tab: EditTab) -> impl Iterator<Item = Item> {
    tab_items(tab).iter().copied().filter(|i| match i {
        Item::Text(_) | Item::Lines(_) => true,
        Item::List(f) => list_index(*f).is_some(),
        Item::ReadOnly(_) => false,
    })
}

impl BatchEditor {
    pub fn new(no: u64, items: Vec<BatchItem>) -> BatchEditor {
        BatchEditor {
            no,
            items,
            tab: EditTab::Content,
            phase: BatchPhase::Editing,
            summary: Summary::default(),
            choices: vec![TextChoice::Unchanged; TextField::ALL.len()],
            values: vec![String::new(); TextField::ALL.len()],
            adds: Default::default(),
            removes: Default::default(),
            run: None,
        }
    }

    pub fn choice(&self, f: TextField) -> TextChoice {
        self.choices[text_index(f)]
    }

    pub fn choice_mut(&mut self, f: TextField) -> &mut TextChoice {
        &mut self.choices[text_index(f)]
    }

    pub fn value_mut(&mut self, f: TextField) -> &mut String {
        &mut self.values[text_index(f)]
    }

    /// The items to add to list `f` (comma-separated); `None` for a list not edited here.
    pub fn add_mut(&mut self, f: ListField) -> Option<&mut String> {
        list_index(f).map(|i| &mut self.adds[i])
    }

    pub fn remove_mut(&mut self, f: ListField) -> Option<&mut String> {
        list_index(f).map(|i| &mut self.removes[i])
    }

    /// The list change of `f`, when something is to be added or removed.
    fn list_edit(&self, f: ListField) -> Option<ListEdit> {
        let i = list_index(f)?;
        let (add, remove) = (split_list(&self.adds[i]), split_list(&self.removes[i]));
        (!add.is_empty() || !remove.is_empty()).then_some(ListEdit::Change { add, remove })
    }

    /// The new value of a text field: `None` unchanged, `Some(None)` cleared. "Set to" an empty value changes
    /// nothing (clearing is chosen as such, never by accident).
    fn text_edit(&self, f: TextField) -> Option<Option<String>> {
        match self.choice(f) {
            TextChoice::Unchanged => None,
            TextChoice::Clear => Some(None),
            TextChoice::Set => {
                let v = self.values[text_index(f)].trim();
                (!v.is_empty()).then(|| Some(v.to_string()))
            }
        }
    }

    pub fn item_changed(&self, item: Item) -> bool {
        match item {
            Item::Text(f) | Item::Lines(f) => self.text_edit(f).is_some(),
            Item::List(f) => self.list_edit(f).is_some(),
            Item::ReadOnly(_) => false,
        }
    }

    pub fn changed_in(&self, tab: EditTab) -> usize {
        batch_items(tab).filter(|i| self.item_changed(*i)).count()
    }

    pub fn is_changed(&self) -> bool {
        EditTab::ALL.iter().any(|t| self.changed_in(*t) > 0)
    }

    /// Catalog key of the error of a value (like the editor of one file).
    pub fn error(&self, item: Item) -> Option<&'static str> {
        let edit = match item {
            Item::Text(f) | Item::Lines(f) => Edit {
                texts: vec![(f, self.text_edit(f)?)],
                ..Edit::default()
            },
            Item::List(f) => Edit {
                lists: vec![(f, self.list_edit(f)?)],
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

    pub fn tab_has_error(&self, tab: EditTab) -> bool {
        batch_items(tab).any(|i| self.error(i).is_some())
    }

    pub fn has_errors(&self) -> bool {
        EditTab::ALL.iter().any(|t| self.tab_has_error(*t))
    }

    /// The chosen changes: texts set or cleared, lists changed item by item (against each file's own values).
    pub fn to_edit(&self) -> Edit {
        let texts = TextField::ALL
            .iter()
            .filter_map(|f| self.text_edit(*f).map(|v| (*f, v)))
            .collect();
        let lists = BATCH_LISTS
            .iter()
            .filter_map(|f| self.list_edit(*f).map(|e| (*f, e)))
            .collect();
        Edit { texts, lists }
    }

    /// Files that will be written.
    pub fn writable(&self) -> usize {
        self.items.iter().filter(|i| i.target.is_ok()).count()
    }

    /// Files skipped up front (not a JPEG, folder offline).
    pub fn skipped(&self) -> usize {
        self.items.len() - self.writable()
    }

    /// "Apply" is possible: something chosen, nothing invalid, at least one file to write.
    pub fn can_apply(&self) -> bool {
        self.phase == BatchPhase::Editing && self.is_changed() && !self.has_errors() && self.writable() > 0
    }

    /// "Apply": asks first.
    pub fn confirm(&mut self) {
        if self.can_apply() {
            self.phase = BatchPhase::Confirm;
        }
    }

    /// "Back" in the question.
    pub fn back(&mut self) {
        if self.phase == BatchPhase::Confirm {
            self.phase = BatchPhase::Editing;
        }
    }

    /// The question was answered "yes": the run starts with the changes chosen now.
    pub fn start(&mut self) {
        if self.phase != BatchPhase::Confirm || !self.is_changed() || self.has_errors() {
            return;
        }
        self.phase = BatchPhase::Running;
        self.summary = Summary {
            skipped: self.skipped(),
            ..Summary::default()
        };
        self.run = Some(Run {
            edit: self.to_edit(),
            next: 0,
            waiting: None,
            cancel: false,
        });
    }

    /// "Cancel" while running: stops after the file being written.
    pub fn cancel(&mut self) {
        if let Some(run) = &mut self.run {
            run.cancel = true;
        }
    }

    pub fn cancelling(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.cancel)
    }

    /// Files done and files to write in all (for "k of N").
    pub fn progress(&self) -> (usize, usize) {
        (
            self.summary.changed + self.summary.unchanged + self.summary.failed.len(),
            self.writable(),
        )
    }

    /// The next file to write, once the one before is done.
    pub fn next_job(&mut self) -> Next {
        let Some(run) = self.run.as_mut() else {
            return Next::Wait;
        };
        if run.waiting.is_some() {
            return Next::Wait;
        }
        let next = (!run.cancel)
            .then(|| {
                self.items[run.next..]
                    .iter()
                    .enumerate()
                    .find_map(|(k, item)| item.target.as_ref().ok().map(|p| (run.next + k, item.id, p.clone())))
            })
            .flatten();
        match next {
            Some((index, id, path)) => {
                run.next = index + 1;
                run.waiting = Some(id);
                Next::Write {
                    id,
                    path,
                    edit: run.edit.clone(),
                }
            }
            None => {
                // after a cancel the files not reached count as skipped
                let (done, total) = self.progress();
                self.summary.skipped += total - done;
                self.run = None;
                self.phase = BatchPhase::Finished;
                Next::Finished
            }
        }
    }

    /// The file being written is done. Returns whether the answer was for it.
    pub fn written(&mut self, id: FileId, result: &Result<Option<Box<Written>>, EditError>) -> bool {
        let Some(run) = self.run.as_mut().filter(|r| r.waiting == Some(id)) else {
            return false;
        };
        run.waiting = None;
        match result {
            Ok(Some(_)) => self.summary.changed += 1,
            Ok(None) => self.summary.unchanged += 1,
            Err(EditError::WrittenNotReread(_)) => {
                self.summary.changed += 1;
                self.summary.not_reread += 1;
            }
            Err(e) => {
                let name = self.items.iter().find(|i| i.id == id).map(|i| i.name.clone());
                self.summary.failed.push((name.unwrap_or_default(), e.clone()));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: FileId, target: Result<&str, &'static str>) -> BatchItem {
        BatchItem {
            id,
            name: format!("f{id}.jpg"),
            target: target.map(PathBuf::from),
        }
    }

    fn batch() -> BatchEditor {
        BatchEditor::new(
            1,
            vec![
                item(1, Ok("a/f1.jpg")),
                item(2, Err("edit.err.not_jpeg")),
                item(3, Ok("a/f3.jpg")),
                item(4, Err("action.offline")),
                item(5, Ok("a/f5.jpg")),
            ],
        )
    }

    fn ok() -> Result<Option<Box<Written>>, EditError> {
        Ok(Some(Box::new(Written {
            size: 1,
            mtime: 1,
            extracted: Default::default(),
        })))
    }

    #[test]
    fn the_choices_make_the_edit() {
        let mut b = batch();
        assert!(!b.is_changed() && !b.can_apply(), "nothing chosen");
        *b.value_mut(TextField::City) = "Rom".into();
        assert!(!b.is_changed(), "a value alone changes nothing");
        *b.choice_mut(TextField::City) = TextChoice::Set;
        *b.choice_mut(TextField::Credit) = TextChoice::Clear;
        *b.choice_mut(TextField::Title) = TextChoice::Set;
        *b.value_mut(TextField::Title) = "  ".into();
        *b.add_mut(ListField::Keywords).unwrap() = "Brunnen, Trevi ,".into();
        *b.remove_mut(ListField::Persons).unwrap() = "Anna".into();
        assert!(b.add_mut(ListField::SceneCodes).is_none(), "not edited here");
        assert!(
            !b.item_changed(Item::Text(TextField::Title)),
            "set to nothing: never cleared by accident"
        );
        assert_eq!(b.changed_in(EditTab::Content), 2);
        assert_eq!(b.changed_in(EditTab::Location), 1);
        assert_eq!(b.changed_in(EditTab::Rights), 1);
        assert_eq!(
            b.to_edit(),
            Edit {
                texts: vec![(TextField::Credit, None), (TextField::City, Some("Rom".into()))],
                lists: vec![
                    (
                        ListField::Keywords,
                        ListEdit::Change {
                            add: vec!["Brunnen".into(), "Trevi".into()],
                            remove: vec![]
                        }
                    ),
                    (
                        ListField::Persons,
                        ListEdit::Change {
                            add: vec![],
                            remove: vec!["Anna".into()]
                        }
                    ),
                ],
            }
        );
        assert!(b.can_apply());
    }

    #[test]
    fn invalid_values_block_applying() {
        let mut b = batch();
        *b.choice_mut(TextField::Urgency) = TextChoice::Set;
        *b.value_mut(TextField::Urgency) = "9".into();
        assert_eq!(b.error(Item::Text(TextField::Urgency)), Some("edit.invalid_urgency"));
        assert!(b.tab_has_error(EditTab::Rights) && !b.can_apply());
        *b.choice_mut(TextField::Urgency) = TextChoice::Clear;
        assert!(b.can_apply(), "clearing is fine");
        *b.add_mut(ListField::Keywords).unwrap() = "a\u{1}b".into();
        assert_eq!(b.error(Item::List(ListField::Keywords)), Some("edit.invalid_text"));
        assert!(!b.can_apply());
    }

    #[test]
    fn a_run_writes_the_writable_files_one_after_the_other() {
        let mut b = batch();
        *b.choice_mut(TextField::Credit) = TextChoice::Clear;
        assert_eq!((b.writable(), b.skipped()), (3, 2));
        assert_eq!(b.next_job(), Next::Wait, "nothing runs before the question");
        b.start();
        assert_eq!(b.phase, BatchPhase::Editing, "not without the question");
        b.confirm();
        assert_eq!(b.phase, BatchPhase::Confirm);
        b.start();
        assert_eq!(b.phase, BatchPhase::Running);
        let Next::Write { id: 1, path, edit } = b.next_job() else {
            panic!("the first JPEG");
        };
        assert_eq!(path, PathBuf::from("a/f1.jpg"));
        assert_eq!(edit.texts, [(TextField::Credit, None)]);
        assert_eq!(b.next_job(), Next::Wait, "one file at a time");
        assert!(!b.written(3, &ok()), "not the file being written");
        assert!(b.written(1, &ok()));
        assert!(matches!(b.next_job(), Next::Write { id: 3, .. }));
        assert!(b.written(3, &Err(EditError::ReadOnly)));
        assert_eq!(b.progress(), (2, 3));
        assert!(matches!(b.next_job(), Next::Write { id: 5, .. }));
        assert!(b.written(5, &Err(EditError::WrittenNotReread("x".into()))));
        assert_eq!(b.next_job(), Next::Finished);
        assert_eq!(b.phase, BatchPhase::Finished);
        assert_eq!(
            b.summary,
            Summary {
                changed: 2,
                not_reread: 1,
                unchanged: 0,
                skipped: 2,
                failed: vec![("f3.jpg".into(), EditError::ReadOnly)],
            }
        );
    }

    #[test]
    fn files_the_edit_changes_nothing_in_count_as_unchanged() {
        let mut b = batch();
        *b.remove_mut(ListField::Keywords).unwrap() = "Rom".into();
        b.confirm();
        b.start();
        assert!(matches!(b.next_job(), Next::Write { id: 1, .. }));
        assert!(b.written(1, &Ok(None)));
        assert!(matches!(b.next_job(), Next::Write { id: 3, .. }));
        assert!(b.written(3, &ok()));
        assert!(matches!(b.next_job(), Next::Write { id: 5, .. }));
        assert!(b.written(5, &Ok(None)));
        assert_eq!(b.progress(), (3, 3));
        assert_eq!(b.next_job(), Next::Finished);
        assert_eq!((b.summary.changed, b.summary.unchanged, b.summary.skipped), (1, 2, 2));
    }

    #[test]
    fn cancel_stops_after_the_file_being_written() {
        let mut b = batch();
        *b.choice_mut(TextField::Credit) = TextChoice::Clear;
        b.confirm();
        b.start();
        assert!(matches!(b.next_job(), Next::Write { id: 1, .. }));
        b.cancel();
        assert!(b.cancelling());
        assert_eq!(b.next_job(), Next::Wait, "the file being written finishes");
        b.written(1, &ok());
        assert_eq!(b.next_job(), Next::Finished);
        assert_eq!((b.summary.changed, b.summary.skipped), (1, 4));
    }
}
