//! Opt-in IPTC edit mode for JPEG: the edit model, its validation and resolution against the current
//! metadata, and the writers for the IIM block and the JPEG segments.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the JPEG edit pipeline of the next step")
)]
mod iim;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the JPEG edit pipeline of the next step")
)]
mod jpeg;

use chrono::NaiveDate;

use crate::model::Extracted;

/// Single-value fields that can be edited (columns of `MediaMeta`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextField {
    Title,
    Headline,
    Description,
    DescriptionWriter,
    Creator,
    CreatorTitle,
    Credit,
    Source,
    Copyright,
    UsageTerms,
    Instructions,
    JobId,
    Category,
    Genre,
    Event,
    Sublocation,
    City,
    Region,
    Country,
    CountryCode,
    DigitalSourceType,
    ModelRelease,
    PropertyRelease,
    /// 1–8.
    Urgency,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    IptcCreated,
}

/// List fields that can be edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListField {
    Keywords,
    Persons,
    Categories,
    SceneCodes,
    SubjectCodes,
    Organisations,
}

/// How a list changes: replaced as a whole, or items added and removed (for several files at once).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListEdit {
    Replace(Vec<String>),
    Change { add: Vec<String>, remove: Vec<String> },
}

/// The changes the user asked for. Fields not listed stay as they are; a text value `None` clears the field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub texts: Vec<(TextField, Option<String>)>,
    pub lists: Vec<(ListField, ListEdit)>,
}

/// An [`Edit`] applied to one file's current metadata: final values (trimmed, `None` = clear) and final lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    pub texts: Vec<(TextField, Option<String>)>,
    pub lists: Vec<(ListField, Vec<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    NotJpeg,
    NotFound,
    ReadOnly,
    Offline,
    /// The file changed on disk since it was read.
    Changed,
    XmpTooLarge,
    ExtendedXmp,
    Invalid(String),
    Io(String),
}

impl EditError {
    /// i18n key of the message.
    pub fn key(&self) -> &'static str {
        match self {
            EditError::NotJpeg => "edit.err.not_jpeg",
            EditError::NotFound => "edit.err.not_found",
            EditError::ReadOnly => "edit.err.read_only",
            EditError::Offline => "edit.err.offline",
            EditError::Changed => "edit.err.changed",
            EditError::XmpTooLarge => "edit.err.xmp_too_large",
            EditError::ExtendedXmp => "edit.err.extended_xmp",
            EditError::Invalid(_) => "edit.err.invalid",
            EditError::Io(_) => "edit.err.io",
        }
    }
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::NotJpeg => write!(f, "not a JPEG file"),
            EditError::NotFound => write!(f, "file not found"),
            EditError::ReadOnly => write!(f, "file is read-only"),
            EditError::Offline => write!(f, "folder is offline"),
            EditError::Changed => write!(f, "file changed on disk"),
            EditError::XmpTooLarge => write!(f, "XMP packet too large"),
            EditError::ExtendedXmp => write!(f, "extended XMP is not supported"),
            EditError::Invalid(s) => write!(f, "invalid value: {s}"),
            EditError::Io(s) => write!(f, "I/O error: {s}"),
        }
    }
}

impl std::error::Error for EditError {}

impl Edit {
    pub fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.lists.is_empty()
    }

    /// Checks the values with a format: urgency 1–8, IPTC creation date `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    /// Empty values are fine (they clear the field).
    pub fn validate(&self) -> Result<(), EditError> {
        for (field, value) in &self.texts {
            let Some(v) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            match field {
                TextField::Urgency if !v.parse::<u8>().is_ok_and(|u| (1..=8).contains(&u)) => {
                    return Err(EditError::Invalid(format!("urgency must be 1-8: {v}")));
                }
                TextField::IptcCreated if !is_partial_date(v) => {
                    return Err(EditError::Invalid(format!(
                        "date must be YYYY, YYYY-MM or YYYY-MM-DD: {v}"
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`, a real calendar date.
fn is_partial_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let widths_ok = matches!(parts.len(), 1..=3)
        && parts
            .iter()
            .zip([4, 2, 2])
            .all(|(p, w)| p.len() == w && p.bytes().all(|b| b.is_ascii_digit()));
    if !widths_ok {
        return false;
    }
    let num = |i: usize| parts.get(i).map_or(Some(1), |p| p.parse::<u32>().ok());
    match (num(0), num(1), num(2)) {
        (Some(y), Some(m), Some(d)) => NaiveDate::from_ymd_opt(y as i32, m, d).is_some(),
        _ => false,
    }
}

/// A full `YYYY-MM-DD` date (the only form IIM can hold).
pub(crate) fn is_full_date(s: &str) -> bool {
    s.len() == 10 && is_partial_date(s)
}

/// Trimmed, non-empty, without repeats, in order.
fn clean(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in items {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    }
    out
}

fn current_list(f: ListField, ex: &Extracted) -> Vec<String> {
    let split = |v: &Option<String>| -> Vec<String> {
        v.as_deref()
            .map(|s| s.split(", ").map(str::to_string).collect())
            .unwrap_or_default()
    };
    match f {
        ListField::Keywords => ex.keywords.clone(),
        ListField::Persons => ex.persons.clone(),
        ListField::Categories => ex.categories.clone(),
        ListField::SceneCodes => split(&ex.meta.scene_codes),
        ListField::SubjectCodes => split(&ex.meta.subject_codes),
        ListField::Organisations => split(&ex.meta.organisations),
    }
}

/// Applies `edit` to the current metadata of one file. See [`Resolved`].
///
/// `Change` removes the `remove` items from the current list (ignoring case), then appends the `add` items that
/// are not in it yet. All lists are trimmed, without empty items and without repeats, in order.
pub fn resolve(edit: &Edit, current: &Extracted) -> Resolved {
    let texts = edit
        .texts
        .iter()
        .map(|(f, v)| {
            let v = v.as_deref().map(str::trim).filter(|v| !v.is_empty());
            (*f, v.map(str::to_string))
        })
        .collect();
    let lists = edit
        .lists
        .iter()
        .map(|(f, e)| {
            let items = match e {
                ListEdit::Replace(v) => clean(v.iter().cloned()),
                ListEdit::Change { add, remove } => {
                    let remove: Vec<String> = remove.iter().map(|r| r.trim().to_lowercase()).collect();
                    let kept = current_list(*f, current)
                        .into_iter()
                        .filter(|s| !remove.contains(&s.trim().to_lowercase()));
                    clean(kept.chain(add.iter().cloned()))
                }
            };
            (*f, items)
        })
        .collect();
    Resolved { texts, lists }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(f: TextField, v: &str) -> Edit {
        Edit {
            texts: vec![(f, Some(v.into()))],
            ..Edit::default()
        }
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn empty_edit() {
        assert!(Edit::default().is_empty());
        assert!(!text(TextField::Title, "x").is_empty());
        assert!(
            !Edit {
                lists: vec![(ListField::Keywords, ListEdit::Replace(vec![]))],
                ..Edit::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn urgency_must_be_1_to_8() {
        for ok in ["1", "8", " 5 ", ""] {
            assert_eq!(text(TextField::Urgency, ok).validate(), Ok(()), "{ok:?}");
        }
        for bad in ["0", "9", "x", "1.5", "-1"] {
            assert!(
                matches!(text(TextField::Urgency, bad).validate(), Err(EditError::Invalid(_))),
                "{bad:?}"
            );
        }
        let clear = Edit {
            texts: vec![(TextField::Urgency, None)],
            ..Edit::default()
        };
        assert_eq!(clear.validate(), Ok(()));
    }

    #[test]
    fn iptc_created_must_be_a_date() {
        for ok in ["2024", "2024-05", "2024-05-12", "2024-02-29", ""] {
            assert_eq!(text(TextField::IptcCreated, ok).validate(), Ok(()), "{ok:?}");
        }
        for bad in [
            "24",
            "2024-5",
            "2024-13",
            "2024-00",
            "2023-02-29",
            "2024-04-31",
            "2024-05-12T10:00:00",
            "20240512",
            "abcd",
        ] {
            assert!(
                matches!(text(TextField::IptcCreated, bad).validate(), Err(EditError::Invalid(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn other_text_fields_are_free() {
        assert_eq!(text(TextField::Title, "anything 9").validate(), Ok(()));
    }

    #[test]
    fn error_keys() {
        assert_eq!(EditError::NotJpeg.key(), "edit.err.not_jpeg");
        assert_eq!(EditError::Invalid("x".into()).key(), "edit.err.invalid");
        assert_eq!(EditError::Io("x".into()).to_string(), "I/O error: x");
    }

    fn current() -> Extracted {
        let mut ex = Extracted {
            keywords: strings(&["Rom", "Urlaub", "Italien"]),
            persons: strings(&["Anna"]),
            ..Extracted::default()
        };
        ex.meta.subject_codes = Some("IPTC:04000000, IPTC:15000000".into());
        ex
    }

    fn resolve_list(f: ListField, e: ListEdit) -> Vec<String> {
        let edit = Edit {
            lists: vec![(f, e)],
            ..Edit::default()
        };
        let r = resolve(&edit, &current());
        assert_eq!(r.lists.len(), 1);
        assert_eq!(r.lists[0].0, f);
        r.lists[0].1.clone()
    }

    #[test]
    fn resolve_replace_trims_drops_empties_and_dedups() {
        let v = resolve_list(
            ListField::Keywords,
            ListEdit::Replace(strings(&[" Berg ", "", "  ", "See", "Berg"])),
        );
        assert_eq!(v, strings(&["Berg", "See"]));
    }

    #[test]
    fn resolve_change_adds_absent_and_removes_case_insensitive() {
        let v = resolve_list(
            ListField::Keywords,
            ListEdit::Change {
                add: strings(&["Meer", "Rom", " Sonne ", ""]),
                remove: strings(&["urlaub", " ITALIEN "]),
            },
        );
        assert_eq!(v, strings(&["Rom", "Meer", "Sonne"]));
    }

    #[test]
    fn resolve_change_on_joined_text_lists() {
        let v = resolve_list(
            ListField::SubjectCodes,
            ListEdit::Change {
                add: strings(&["IPTC:01000000"]),
                remove: strings(&["iptc:04000000"]),
            },
        );
        assert_eq!(v, strings(&["IPTC:15000000", "IPTC:01000000"]));
        let v = resolve_list(
            ListField::Organisations,
            ListEdit::Change {
                add: strings(&["ACME"]),
                remove: vec![],
            },
        );
        assert_eq!(v, strings(&["ACME"]));
        let v = resolve_list(
            ListField::Persons,
            ListEdit::Change {
                add: strings(&["Ben"]),
                remove: vec![],
            },
        );
        assert_eq!(v, strings(&["Anna", "Ben"]));
    }

    #[test]
    fn resolve_texts_trims_and_blank_clears() {
        let edit = Edit {
            texts: vec![
                (TextField::Title, Some("  Titel ".into())),
                (TextField::City, Some("   ".into())),
                (TextField::Credit, None),
            ],
            ..Edit::default()
        };
        let r = resolve(&edit, &current());
        assert_eq!(
            r.texts,
            vec![
                (TextField::Title, Some("Titel".into())),
                (TextField::City, None),
                (TextField::Credit, None),
            ]
        );
    }
}
