//! Opt-in IPTC edit mode for JPEG: the edit model, its validation and resolution against the current
//! metadata, the writers for the IIM block, the XMP packet and the JPEG segments, and [`edit_jpeg_bytes`],
//! which puts them together in memory.

mod file;
mod iim;
mod jpeg;
mod xmp;

use chrono::NaiveDate;

pub use file::{Written, check_editable, is_jpeg_name, write_edit, write_edit_with};

use crate::extract::{self, extract_jpeg_bytes};
use crate::model::Extracted;

const XMP_SIG: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_EXT_SIG: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const APP1: u8 = 0xE1;

/// Longest value extraction keeps of a text (in bytes, cut at a UTF-8 boundary): a longer value is cut in the index.
pub const MAX_TEXT: usize = extract::xmp::MAX_TEXT;

/// Whether a value read from the index may have been cut to [`MAX_TEXT`] (it is that long, give or take the bytes of
/// one character): editing it would write the cut value back.
pub fn may_be_cut(v: &str) -> bool {
    v.len() + 4 > MAX_TEXT
}

/// Applies `edit` to the JPEG `data` in memory and returns the new file bytes (the same bytes when nothing changes;
/// see [`edit_jpeg`]).
pub fn edit_jpeg_bytes(data: &[u8], edit: &Edit) -> Result<Vec<u8>, EditError> {
    Ok(edit_jpeg(data, edit)?.unwrap_or_else(|| data.to_vec()))
}

/// Applies `edit` to the JPEG `data` in memory and returns the new file bytes, or `None` when the edit changes
/// nothing (every resolved value already is the current one: the file need not be written).
///
/// The current values are read like `extract_file` reads the file, `edit` is resolved against them, and the
/// resolved values are written into the XMP packet (created if missing and a value is written into it) and the IIM
/// block. The IIM block is only rewritten if the edit touches an IIM field and either an IIM value is set or an IRB
/// exists (an edit of XMP-only fields never creates an APP13). Every other segment and all bytes from the scan on
/// stay the same.
///
/// A rewritten IIM block gets a valid digest, so XMP wins the IIM/XMP merge afterwards. If the digest was stale,
/// IIM had won for some fields; these fields are written into the XMP too, with the values extraction showed, so
/// nothing but the edited fields changes.
///
/// Finally the result is read back: every edited field must show its new value (as far as extraction keeps it,
/// e.g. 1024 bytes of an XMP value), else `Invalid`.
pub fn edit_jpeg(data: &[u8], edit: &Edit) -> Result<Option<Vec<u8>>, EditError> {
    if !data.starts_with(&[0xFF, 0xD8]) {
        return Err(EditError::NotJpeg);
    }
    edit.validate()?;
    let mut parts = jpeg::split_jpeg(data)?;
    if edit.is_empty() {
        return Ok(None);
    }
    if !parts.payloads(APP1, XMP_EXT_SIG).is_empty() {
        return Err(EditError::ExtendedXmp);
    }
    let before = extract_jpeg_bytes(data).map_err(|e| EditError::Invalid(format!("unreadable metadata: {e:#}")))?;
    let r = resolve(edit, &before);
    if is_current(&r, &before) {
        return Ok(None);
    }

    let old_xmp = match parts.payloads(APP1, XMP_SIG).first() {
        Some(p) => Some(
            std::str::from_utf8(p)
                .map_err(|_| EditError::Invalid("XMP is not UTF-8".into()))?
                .to_string(),
        ),
        None => None,
    };
    let irb = parts.irb();
    let write_iim = iim::touches_iim(&r) && (iim::writes_iim(&r) || irb.is_some());
    let xmp_values = if write_iim {
        with_iim_winners(&r, &before, old_xmp.as_deref())
    } else {
        r.clone()
    };
    // a file without XMP gets a packet only when a value is written into it (not for clearing alone)
    if old_xmp.is_some() || writes_a_value(&xmp_values) {
        let packet = xmp::rewrite_xmp(old_xmp.as_deref(), &xmp_values)?;
        parts.replace_segments(APP1, XMP_SIG, &[[XMP_SIG, packet.as_bytes()].concat()]);
    }
    if write_iim {
        parts.set_irb(&iim::rewrite_iim(irb.as_deref(), &r));
    }
    let out = jpeg::join_jpeg(&parts);
    verify(&out, &r)?;
    Ok(Some(out))
}

/// Every resolved value already is the current one.
fn is_current(r: &Resolved, current: &Extracted) -> bool {
    r.texts.iter().all(|(f, v)| current_text(*f, current) == *v)
        && r.lists.iter().all(|(f, items)| current_list(*f, current) == *items)
}

/// Some field gets a value (not only cleared).
fn writes_a_value(r: &Resolved) -> bool {
    r.texts.iter().any(|(_, v)| v.is_some()) || r.lists.iter().any(|(_, items)| !items.is_empty())
}

/// `r` plus the fields where the merge took a value other than the XMP one (IIM won because of a stale digest),
/// with the value extraction showed: once the digest is valid XMP wins, so these values must be in the XMP.
fn with_iim_winners(r: &Resolved, before: &Extracted, xmp: Option<&str>) -> Resolved {
    let mut out = r.clone();
    let Some(xmp_only) = xmp.and_then(xmp_fields) else {
        return out;
    };
    for f in TextField::ALL {
        let x = current_text(f, &xmp_only);
        let shown = current_text(f, before);
        if !r.texts.iter().any(|(g, _)| *g == f) && x.is_some() && x != shown {
            out.texts.push((f, shown));
        }
    }
    for f in ListField::ALL {
        let x = current_list(f, &xmp_only);
        let shown = current_list(f, before);
        if !r.lists.iter().any(|(g, _)| *g == f) && !x.is_empty() && x != shown {
            out.lists.push((f, shown));
        }
    }
    out
}

/// The IPTC fields of an XMP packet alone (no IIM), as extraction reads them.
fn xmp_fields(xml: &str) -> Option<Extracted> {
    let (tags, starts) = extract::xmp::parse_xmp_items(xml).ok()?;
    let mut ex = Extracted::default();
    extract::normalize::apply_iptc_xmp_items(None, &tags, &starts, &mut ex);
    extract::sanitize(&mut ex);
    Some(ex)
}

/// A value as extraction reads it back: cut to the XMP parser's limit at a UTF-8 boundary, trimmed.
fn read_back(v: &str) -> String {
    let mut s = v.to_string();
    extract::tiff::truncate_utf8(&mut s, extract::xmp::MAX_TEXT);
    s.trim().to_string()
}

/// Reads `out` back and checks that every field of `r` shows its resolved value.
fn verify(out: &[u8], r: &Resolved) -> Result<(), EditError> {
    let after = extract_jpeg_bytes(out).map_err(|e| EditError::Invalid(format!("result unreadable: {e:#}")))?;
    for (f, v) in &r.texts {
        let want = v.as_deref().map(read_back).filter(|s| !s.is_empty());
        let got = current_text(*f, &after);
        if got != want {
            return Err(EditError::Invalid(format!("{f:?} reads back as {got:?}, not {want:?}")));
        }
    }
    for (f, items) in &r.lists {
        let mut want: Vec<String> = Vec::new();
        for s in items.iter().map(|s| read_back(s)).filter(|s| !s.is_empty()) {
            if !want.contains(&s) {
                want.push(s);
            }
        }
        if matches!(
            f,
            ListField::SceneCodes | ListField::SubjectCodes | ListField::Organisations
        ) {
            // stored joined by ", " in `MediaMeta`
            want = want.join(", ").split(", ").map(str::to_string).collect();
            want.retain(|s| !s.is_empty());
        }
        let got = current_list(*f, &after);
        if got != want {
            return Err(EditError::Invalid(format!("{f:?} reads back as {got:?}, not {want:?}")));
        }
    }
    Ok(())
}

/// The current value of a text field in extracted metadata.
fn current_text(f: TextField, ex: &Extracted) -> Option<String> {
    let m = &ex.meta;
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
        TextField::Urgency => return m.urgency.map(|u| u.to_string()),
        TextField::IptcCreated => &m.iptc_created,
    };
    v.clone()
}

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

impl TextField {
    pub const ALL: [TextField; 25] = [
        TextField::Title,
        TextField::Headline,
        TextField::Description,
        TextField::DescriptionWriter,
        TextField::Creator,
        TextField::CreatorTitle,
        TextField::Credit,
        TextField::Source,
        TextField::Copyright,
        TextField::UsageTerms,
        TextField::Instructions,
        TextField::JobId,
        TextField::Category,
        TextField::Genre,
        TextField::Event,
        TextField::Sublocation,
        TextField::City,
        TextField::Region,
        TextField::Country,
        TextField::CountryCode,
        TextField::DigitalSourceType,
        TextField::ModelRelease,
        TextField::PropertyRelease,
        TextField::Urgency,
        TextField::IptcCreated,
    ];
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

impl ListField {
    pub const ALL: [ListField; 6] = [
        ListField::Keywords,
        ListField::Persons,
        ListField::Categories,
        ListField::SceneCodes,
        ListField::SubjectCodes,
        ListField::Organisations,
    ];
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
    /// The original could not be replaced: another program holds it open (Windows), or replacing is not allowed.
    InUse,
    Offline,
    /// The file changed on disk since it was read, or since the index saw it (the editor was filled from the index).
    Changed,
    XmpTooLarge,
    ExtendedXmp,
    Invalid(String),
    Io(String),
    /// The file was replaced, but extraction could not read it again: the file IS changed, the index is not (the
    /// next index run updates it).
    WrittenNotReread(String),
}

impl EditError {
    /// i18n key of the message.
    pub fn key(&self) -> &'static str {
        match self {
            EditError::NotJpeg => "edit.err.not_jpeg",
            EditError::NotFound => "edit.err.not_found",
            EditError::ReadOnly => "edit.err.read_only",
            EditError::InUse => "edit.err.in_use",
            EditError::Offline => "edit.err.offline",
            EditError::Changed => "edit.err.changed",
            EditError::XmpTooLarge => "edit.err.xmp_too_large",
            EditError::ExtendedXmp => "edit.err.extended_xmp",
            EditError::Invalid(_) => "edit.err.invalid",
            EditError::Io(_) => "edit.err.io",
            EditError::WrittenNotReread(_) => "edit.err.written_not_reread",
        }
    }
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::NotJpeg => write!(f, "not a JPEG file"),
            EditError::NotFound => write!(f, "file not found"),
            EditError::ReadOnly => write!(f, "file is read-only"),
            EditError::InUse => write!(f, "file is in use by another program"),
            EditError::Offline => write!(f, "folder is offline"),
            EditError::Changed => write!(f, "file changed on disk"),
            EditError::XmpTooLarge => write!(f, "XMP packet too large"),
            EditError::ExtendedXmp => write!(f, "extended XMP is not supported"),
            EditError::Invalid(s) => write!(f, "invalid value: {s}"),
            EditError::Io(s) => write!(f, "I/O error: {s}"),
            EditError::WrittenNotReread(s) => write!(f, "written, but not readable again: {s}"),
        }
    }
}

impl std::error::Error for EditError {}

impl Edit {
    pub fn is_empty(&self) -> bool {
        self.texts.is_empty() && self.lists.is_empty()
    }

    /// Checks the values with a format: urgency a single digit 1–8, IPTC creation date `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    /// Control characters other than tab, CR and LF are refused in every written value (not allowed in XML 1.0).
    /// Empty values are fine (they clear the field).
    pub fn validate(&self) -> Result<(), EditError> {
        let written = self
            .texts
            .iter()
            .filter_map(|(_, v)| v.as_deref())
            .chain(self.lists.iter().flat_map(|(_, e)| match e {
                ListEdit::Replace(v) | ListEdit::Change { add: v, .. } => v.iter().map(String::as_str),
            }));
        for v in written {
            if v.chars().any(|c| c < ' ' && !matches!(c, '\t' | '\n' | '\r')) {
                return Err(EditError::Invalid(format!("control character in {v:?}")));
            }
        }
        for (field, value) in &self.texts {
            let Some(v) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            match field {
                TextField::Urgency if !matches!(v.as_bytes(), [b'1'..=b'8']) => {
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
        for bad in ["0", "9", "x", "1.5", "-1", "+5", "05", "１"] {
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
        assert_eq!(text(TextField::Description, "tab\there\r\nline").validate(), Ok(()));
    }

    #[test]
    fn control_characters_are_rejected() {
        // not allowed in XML 1.0: strict XMP readers would reject the whole packet
        for bad in ["a\u{1}b", "\u{8}", "x\u{b}", "\u{c}", "a\u{1f}", "\u{0}"] {
            assert!(
                matches!(text(TextField::Title, bad).validate(), Err(EditError::Invalid(_))),
                "{bad:?}"
            );
        }
        for lists in [
            ListEdit::Replace(strings(&["ok", "a\u{1}b"])),
            ListEdit::Change {
                add: strings(&["a\u{1}b"]),
                remove: vec![],
            },
        ] {
            let e = Edit {
                lists: vec![(ListField::Keywords, lists)],
                ..Edit::default()
            };
            assert!(matches!(e.validate(), Err(EditError::Invalid(_))));
        }
        // items only removed are never written
        let e = Edit {
            lists: vec![(
                ListField::Keywords,
                ListEdit::Change {
                    add: vec![],
                    remove: strings(&["a\u{1}b"]),
                },
            )],
            ..Edit::default()
        };
        assert_eq!(e.validate(), Ok(()));
    }

    #[test]
    fn error_keys() {
        assert_eq!(EditError::NotJpeg.key(), "edit.err.not_jpeg");
        assert_eq!(EditError::Invalid("x".into()).key(), "edit.err.invalid");
        assert_eq!(EditError::Io("x".into()).to_string(), "I/O error: x");
        assert_eq!(
            EditError::WrittenNotReread("x".into()).key(),
            "edit.err.written_not_reread"
        );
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

    mod jpeg_edit {
        use super::super::*;
        use super::strings;
        use crate::extract::extract_jpeg_bytes;
        use crate::model::TagNs;
        use deepdive_testkit::{ExifSpec, iptc_iim, jpeg, photoshop_irb, tiff_blob, xmp_packet};
        use md5::{Digest, Md5};

        fn exif() -> Vec<u8> {
            tiff_blob(&ExifSpec {
                make: Some("Canon".into()),
                model: Some("EOS R5".into()),
                ..Default::default()
            })
        }

        fn digest(iim: &[u8]) -> [u8; 16] {
            Md5::digest(iim).into()
        }

        fn edit(texts: &[(TextField, Option<&str>)], lists: Vec<(ListField, ListEdit)>) -> Edit {
            Edit {
                texts: texts.iter().map(|(f, v)| (*f, v.map(str::to_string))).collect(),
                lists,
            }
        }

        fn iptc(ex: &Extracted, key: &str) -> Vec<String> {
            ex.tags
                .iter()
                .filter(|t| t.ns == TagNs::Iptc && t.key == key)
                .map(|t| t.val_text.clone())
                .collect()
        }

        fn xmp(ex: &Extracted, key: &str) -> Vec<String> {
            ex.tags
                .iter()
                .filter(|t| t.ns == TagNs::Xmp && t.key == key)
                .map(|t| t.val_text.clone())
                .collect()
        }

        fn has_marker(data: &[u8], marker: u8, sig: &[u8]) -> bool {
            let parts = jpeg::split_jpeg(data).unwrap();
            !parts.payloads(marker, sig).is_empty()
        }

        /// Everything from the first SOS/DQT on (the testkit puts DQT, SOF, SOS and the scan last).
        fn tail(data: &[u8]) -> &[u8] {
            let at = data.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
            &data[at..]
        }

        fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = vec![0xFF, marker];
            out.extend((payload.len() as u16 + 2).to_be_bytes());
            out.extend(payload);
            out
        }

        #[test]
        fn rejects_non_jpeg_invalid_values_and_extended_xmp() {
            let e = edit(&[(TextField::City, Some("Rom"))], vec![]);
            assert_eq!(edit_jpeg_bytes(b"GIF89a", &e), Err(EditError::NotJpeg));
            let data = jpeg(Some(&exif()), None, None, 100);
            let bad = edit(&[(TextField::Urgency, Some("9"))], vec![]);
            assert!(matches!(edit_jpeg_bytes(&data, &bad), Err(EditError::Invalid(_))));
            // an extended XMP segment after the main packet
            let main = xmp_packet("<photoshop:City>Alt</photoshop:City>");
            let data = jpeg(Some(&exif()), None, Some(&main), 100);
            let mut ext = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
            ext.extend([b'0'; 32]);
            ext.extend([0, 0, 0, 10, 0, 0, 0, 0]);
            ext.extend(b"<x:xmpmeta");
            let mut with_ext = data[..2].to_vec();
            with_ext.extend(segment(0xE1, &ext));
            with_ext.extend(&data[2..]);
            assert_eq!(edit_jpeg_bytes(&with_ext, &e), Err(EditError::ExtendedXmp));
        }

        #[test]
        fn empty_edit_returns_the_bytes_unchanged() {
            let data = jpeg(Some(&exif()), None, Some(&xmp_packet("")), 100);
            assert_eq!(edit_jpeg_bytes(&data, &Edit::default()).unwrap(), data);
        }

        #[test]
        fn foreign_xmp_and_other_segments_survive() {
            let x = xmp_packet(
                "<crs:Exposure2012 xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\">+0.35</crs:Exposure2012>\n\
                 <unk:Thing xmlns:unk=\"urn:unknown\" unk:a=\"1\"><unk:b>2</unk:b></unk:Thing>",
            )
            .replace(
                "<rdf:Description rdf:about=\"\"",
                "<rdf:Description rdf:about=\"\" photoshop:City=\"X\" xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\" crs:Version=\"15.0\"",
            );
            let data = jpeg(Some(&exif()), None, Some(&x), 1000);
            let e = edit(
                &[(TextField::City, Some("Rom")), (TextField::Event, Some("Fest"))],
                vec![],
            );
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            let packet = String::from_utf8_lossy(&out);
            for kept in [
                "<crs:Exposure2012 xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\">+0.35</crs:Exposure2012>",
                "<unk:Thing xmlns:unk=\"urn:unknown\" unk:a=\"1\"><unk:b>2</unk:b></unk:Thing>",
                "crs:Version=\"15.0\"",
            ] {
                assert!(packet.contains(kept), "lost {kept}");
            }
            assert!(!packet.contains("photoshop:City=\"X\""));
            let ex = extract_jpeg_bytes(&out).unwrap();
            assert_eq!(ex.meta.city.as_deref(), Some("Rom"));
            assert_eq!(ex.meta.event.as_deref(), Some("Fest"));
            assert_eq!(xmp(&ex, "photoshop:City"), ["Rom"]);
            assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
            // Exif segment and everything from the tables on are byte-identical
            let exif_seg = segment(0xE1, &[b"Exif\0\0".as_slice(), &exif()].concat());
            assert!(out.starts_with(&[&[0xFF, 0xD8][..], &exif_seg].concat()));
            assert_eq!(tail(&out), tail(&data));
        }

        #[test]
        fn multilingual_title_keeps_its_languages_and_control_characters_are_refused() {
            let de = "<rdf:li xml:lang=\"de\">Deutscher Titel</rdf:li>";
            let x = xmp_packet(&format!(
                "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Alt</rdf:li>{de}</rdf:Alt></dc:title>"
            ));
            let data = jpeg(Some(&exif()), None, Some(&x), 100);
            let out = edit_jpeg_bytes(&data, &edit(&[(TextField::Title, Some("Neu"))], vec![])).unwrap();
            assert!(String::from_utf8_lossy(&out).contains(&format!(
                "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Neu</rdf:li>{de}</rdf:Alt></dc:title>"
            )));
            assert_eq!(extract_jpeg_bytes(&out).unwrap().meta.title.as_deref(), Some("Neu"));
            let bad = edit(&[(TextField::Title, Some("a\u{1}b"))], vec![]);
            assert!(matches!(edit_jpeg_bytes(&data, &bad), Err(EditError::Invalid(_))));
        }

        #[test]
        fn xmp_only_fields_create_no_app13() {
            let data = jpeg(Some(&exif()), None, None, 100);
            let e = edit(
                &[(TextField::Event, Some("Fest")), (TextField::UsageTerms, Some("Web"))],
                vec![(ListField::Persons, ListEdit::Replace(strings(&["Anna"])))],
            );
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            assert!(!has_marker(&out, 0xED, b"Photoshop 3.0\0"));
            assert!(has_marker(&out, APP1, XMP_SIG));
            let ex = extract_jpeg_bytes(&out).unwrap();
            assert_eq!(ex.meta.event.as_deref(), Some("Fest"));
            assert_eq!(ex.persons, ["Anna"]);
            // clearing an IIM field of a file without IIM creates none either
            let e = edit(&[(TextField::City, None)], vec![]);
            assert!(!has_marker(
                &edit_jpeg_bytes(&data, &e).unwrap(),
                0xED,
                b"Photoshop 3.0\0"
            ));
        }

        #[test]
        fn iim_field_creates_app13_and_xmp() {
            let data = jpeg(Some(&exif()), None, None, 100);
            let e = edit(&[(TextField::City, Some("Rom"))], vec![]);
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            let ex = extract_jpeg_bytes(&out).unwrap();
            assert_eq!(iptc(&ex, "2:90 City"), ["Rom"]);
            assert_eq!(xmp(&ex, "photoshop:City"), ["Rom"]);
            assert_eq!(tail(&out), tail(&data));
        }

        /// Review focus 3: IIM changed by a legacy tool (stale digest), IIM and XMP disagree.
        fn stale_file() -> Vec<u8> {
            let iim = iptc_iim(&[
                (1, 90, b"\x1b%G"),
                (2, 5, b"Iim Titel"),
                (2, 90, b"Alt"),
                (2, 25, b"iim1"),
                (2, 25, b"iim2"),
                (2, 110, b"Iim Credit"),
            ]);
            let x = xmp_packet(
                "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Xmp Titel</rdf:li></rdf:Alt></dc:title>\n\
                 <photoshop:City>Neu</photoshop:City>\n<photoshop:Headline>Nur XMP</photoshop:Headline>\n\
                 <dc:subject><rdf:Bag><rdf:li>xmp1</rdf:li></rdf:Bag></dc:subject>",
            );
            jpeg(Some(&exif()), Some(&photoshop_irb(&iim, Some([0; 16]))), Some(&x), 100)
        }

        #[test]
        fn stale_digest_edit_keeps_what_extraction_showed() {
            let data = stale_file();
            let before = extract_jpeg_bytes(&data).unwrap();
            assert_eq!(before.meta.title.as_deref(), Some("Iim Titel"));
            assert_eq!(before.meta.city.as_deref(), Some("Alt"));
            assert_eq!(before.keywords, ["iim1", "iim2"]);
            for e in [
                // an IIM field: the IIM block is rewritten and gets a valid digest
                edit(&[(TextField::Credit, Some("Neuer Credit"))], vec![]),
                // an XMP-only field: the IIM block stays as it is
                edit(&[(TextField::Event, Some("Fest"))], vec![]),
            ] {
                let out = edit_jpeg_bytes(&data, &e).unwrap();
                let after = extract_jpeg_bytes(&out).unwrap();
                let mut expected = before.clone();
                match e.texts[0].0 {
                    TextField::Credit => expected.meta.credit = Some("Neuer Credit".into()),
                    _ => expected.meta.event = Some("Fest".into()),
                }
                assert_eq!(after.meta, expected.meta, "{e:?}");
                assert_eq!(after.keywords, expected.keywords);
                assert_eq!(after.persons, expected.persons);
                assert_eq!(after.categories, expected.categories);
            }
        }

        #[test]
        fn stale_digest_edit_of_a_disagreeing_field() {
            let data = stale_file();
            let e = edit(&[(TextField::City, Some("Mailand"))], vec![]);
            let after = extract_jpeg_bytes(&edit_jpeg_bytes(&data, &e).unwrap()).unwrap();
            assert_eq!(after.meta.city.as_deref(), Some("Mailand"));
            assert_eq!(iptc(&after, "2:90 City"), ["Mailand"]);
            assert_eq!(xmp(&after, "photoshop:City"), ["Mailand"]);
            assert_eq!(after.meta.title.as_deref(), Some("Iim Titel"));
            assert_eq!(after.meta.headline.as_deref(), Some("Nur XMP"));
            assert_eq!(after.keywords, ["iim1", "iim2"]);
        }

        #[test]
        fn clearing_a_field_removes_it_from_iim_and_xmp() {
            let iim = iptc_iim(&[(2, 90, b"Rom"), (2, 5, b"Titel")]);
            let x = xmp_packet("<photoshop:City>Rom</photoshop:City>");
            let data = jpeg(None, Some(&photoshop_irb(&iim, Some(digest(&iim)))), Some(&x), 100);
            let e = edit(&[(TextField::City, None)], vec![]);
            let after = extract_jpeg_bytes(&edit_jpeg_bytes(&data, &e).unwrap()).unwrap();
            assert_eq!(after.meta.city, None);
            assert!(iptc(&after, "2:90 City").is_empty());
            assert!(xmp(&after, "photoshop:City").is_empty());
            assert_eq!(iptc(&after, "2:5 ObjectName"), ["Titel"]);
            assert_eq!(after.meta.title.as_deref(), Some("Titel"));
        }

        #[test]
        fn keyword_change_on_keywords_only_in_iim() {
            let iim = iptc_iim(&[(2, 25, b"Rom"), (2, 25, b"Urlaub"), (2, 25, b"Italien")]);
            let data = jpeg(Some(&exif()), Some(&photoshop_irb(&iim, None)), None, 100);
            let e = edit(
                &[],
                vec![(
                    ListField::Keywords,
                    ListEdit::Change {
                        add: strings(&["Meer"]),
                        remove: strings(&["urlaub"]),
                    },
                )],
            );
            let after = extract_jpeg_bytes(&edit_jpeg_bytes(&data, &e).unwrap()).unwrap();
            assert_eq!(after.keywords, ["Rom", "Italien", "Meer"]);
            assert_eq!(iptc(&after, "2:25 Keywords"), ["Rom", "Italien", "Meer"]);
            assert_eq!(xmp(&after, "dc:subject"), ["Rom", "Italien", "Meer"]);
        }

        /// Review focus 2: Latin-1 IIM without 1:90.
        #[test]
        fn latin1_iim_reads_back_as_utf8() {
            let iim = iptc_iim(&[(2, 90, b"M\xfcnchen"), (2, 120, b"Gr\xfc\xdfe")]);
            let data = jpeg(None, Some(&photoshop_irb(&iim, None)), None, 100);
            let before = extract_jpeg_bytes(&data).unwrap();
            assert_eq!(before.meta.city.as_deref(), Some("München"));
            let e = edit(&[(TextField::Title, Some("Über"))], vec![]);
            let after = extract_jpeg_bytes(&edit_jpeg_bytes(&data, &e).unwrap()).unwrap();
            assert_eq!(after.meta.city.as_deref(), Some("München"));
            assert_eq!(after.meta.description.as_deref(), Some("Grüße"));
            assert_eq!(iptc(&after, "2:5 ObjectName"), ["Über"]);
            assert_eq!(iptc(&after, "2:90 City"), ["München"]);
        }

        #[test]
        fn too_large_xmp_is_refused() {
            let data = jpeg(None, None, None, 100);
            let huge = "x".repeat(70_000);
            let e = edit(&[(TextField::Description, Some(&huge))], vec![]);
            assert_eq!(edit_jpeg_bytes(&data, &e), Err(EditError::XmpTooLarge));
        }

        #[test]
        fn long_values_verify_against_what_extraction_keeps() {
            // the XMP parser keeps 1024 bytes of a value: the verification accepts that
            let data = jpeg(None, None, None, 100);
            let long = "ü".repeat(1500);
            let e = edit(&[(TextField::Description, Some(&long))], vec![]);
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            assert!(String::from_utf8_lossy(&out).contains(&long), "stored in full");
        }

        /// A multi-picture file: Exif, an MPF segment pointing at a second image after the first one's EOI, XMP after
        /// the MPF segment. Returns the file and the second image.
        fn mpf_file(xmp: &str) -> (Vec<u8>, Vec<u8>) {
            let plain = jpeg(None, None, None, 100);
            let second = jpeg(None, None, None, 30);
            let tables = plain.windows(2).position(|w| w == [0xFF, 0xDB]).unwrap();
            let exif_seg = segment(0xE1, &[b"Exif\0\0".as_slice(), &exif()].concat());
            let xmp_seg = segment(0xE1, &[XMP_SIG, xmp.as_bytes()].concat());
            // MPF payload: signature, a big-endian TIFF header, then the offset of the second image (from the TIFF header)
            let mpf_len = 2 + 2 + 4 + 8 + 4;
            let mp_header = 2 + exif_seg.len() + 4 + 4;
            let second_at = 2 + exif_seg.len() + mpf_len + xmp_seg.len() + (plain.len() - tables);
            let mut mpf = b"MPF\0MM\0\x2a\0\0\0\x08".to_vec();
            mpf.extend(((second_at - mp_header) as u32).to_be_bytes());
            let mut data = vec![0xFF, 0xD8];
            data.extend(&exif_seg);
            data.extend(segment(0xE2, &mpf));
            data.extend(&xmp_seg);
            data.extend(&plain[tables..]);
            assert_eq!(data.len(), second_at);
            data.extend(&second);
            (data, second)
        }

        /// The second image of a multi-picture file, found through the MPF offset.
        fn second_image(data: &[u8]) -> &[u8] {
            let mpf = data.windows(4).position(|w| w == b"MPF\0").unwrap();
            let mp_header = mpf + 4;
            let at = u32::from_be_bytes(data[mp_header + 8..mp_header + 12].try_into().unwrap()) as usize;
            &data[mp_header + at..]
        }

        #[test]
        fn mpf_offsets_still_point_at_the_second_image() {
            let (data, second) = mpf_file(&xmp_packet("<photoshop:City>Alt</photoshop:City>"));
            assert_eq!(second_image(&data), second);
            let mpf_at = |d: &[u8]| d.windows(4).position(|w| w == b"MPF\0").unwrap();
            let long = "Fest ".repeat(1000);
            for e in [
                // the XMP grows beyond its padding
                edit(&[(TextField::Event, Some(&long))], vec![]),
                // an IIM field: a new APP13 too
                edit(&[(TextField::City, Some("Mailand"))], vec![]),
            ] {
                let out = edit_jpeg_bytes(&data, &e).unwrap();
                assert_ne!(out.len(), data.len());
                assert_eq!(second_image(&out), second, "{e:?}");
                // from the MPF segment to the end nothing changes in size
                assert_eq!(out.len() - mpf_at(&out), data.len() - mpf_at(&data));
                assert_eq!(&out[out.len() - second.len()..], second);
                let after = extract_jpeg_bytes(&out).unwrap();
                let city = if e.texts[0].0 == TextField::City {
                    "Mailand"
                } else {
                    "Alt"
                };
                assert_eq!(xmp(&after, "photoshop:City"), [city], "one XMP packet");
            }
        }

        #[test]
        fn removing_from_a_file_without_xmp_creates_no_packet() {
            let iim = iptc_iim(&[(2, 90, b"Rom"), (2, 25, b"a")]);
            let data = jpeg(Some(&exif()), Some(&photoshop_irb(&iim, Some(digest(&iim)))), None, 100);
            let e = edit(
                &[(TextField::City, None)],
                vec![(
                    ListField::Keywords,
                    ListEdit::Change {
                        add: vec![],
                        remove: strings(&["a"]),
                    },
                )],
            );
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            assert!(!has_marker(&out, APP1, XMP_SIG), "no empty XMP packet");
            let after = extract_jpeg_bytes(&out).unwrap();
            assert_eq!(after.meta.city, None);
            assert!(after.keywords.is_empty());
        }

        #[test]
        fn removing_adds_no_namespace_declarations() {
            let x = xmp_packet("<photoshop:City>Rom</photoshop:City><photoshop:Credit>c</photoshop:Credit>");
            let data = jpeg(None, None, Some(&x), 100);
            let e = edit(
                &[(TextField::City, None), (TextField::Title, None)],
                vec![(ListField::Persons, ListEdit::Replace(vec![]))],
            );
            // only the city is there to remove: title and persons are absent already
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            let count = |d: &[u8]| String::from_utf8_lossy(d).matches("xmlns:").count();
            assert_eq!(count(&out), count(&data));
            assert_eq!(extract_jpeg_bytes(&out).unwrap().meta.city, None);
        }

        #[test]
        fn an_edit_that_changes_nothing_is_none() {
            let iim = iptc_iim(&[(2, 90, b"Rom"), (2, 25, b"a"), (2, 25, b"b")]);
            let data = jpeg(Some(&exif()), Some(&photoshop_irb(&iim, None)), None, 100);
            for e in [
                edit(&[(TextField::City, Some(" Rom "))], vec![]),
                edit(&[(TextField::Credit, None)], vec![]),
                edit(
                    &[],
                    vec![(
                        ListField::Keywords,
                        ListEdit::Change {
                            add: strings(&["a"]),
                            remove: strings(&["x"]),
                        },
                    )],
                ),
                edit(&[], vec![(ListField::Persons, ListEdit::Replace(vec![]))]),
                Edit::default(),
            ] {
                assert_eq!(edit_jpeg(&data, &e), Ok(None), "{e:?}");
                assert_eq!(edit_jpeg_bytes(&data, &e).unwrap(), data);
            }
            let e = edit(&[(TextField::City, Some("Mailand"))], vec![]);
            assert!(edit_jpeg(&data, &e).unwrap().is_some());
        }

        #[test]
        fn irb_over_several_segments_round_trips() {
            // a big foreign resource (e.g. a thumbnail) makes the IRB span several APP13 segments
            let iim = iptc_iim(&[(2, 90, b"Rom")]);
            let mut irb = photoshop_irb(&iim, Some(digest(&iim)));
            irb.extend(b"8BIM");
            irb.extend(0x0409u16.to_be_bytes());
            irb.extend([0, 0]);
            irb.extend(64_000u32.to_be_bytes());
            irb.extend(vec![7u8; 64_000]);
            let data = jpeg(None, Some(&irb), None, 100);
            let big = "Stichwort".to_string();
            let e = edit(
                &[(TextField::Description, Some(&"d".repeat(1900)))],
                vec![(ListField::Keywords, ListEdit::Replace(vec![big.clone()]))],
            );
            let out = edit_jpeg_bytes(&data, &e).unwrap();
            let parts = jpeg::split_jpeg(&out).unwrap();
            assert_eq!(parts.payloads(0xED, b"Photoshop 3.0\0").len(), 2);
            let after = extract_jpeg_bytes(&out).unwrap();
            assert_eq!(after.meta.city.as_deref(), Some("Rom"));
            assert_eq!(iptc(&after, "2:25 Keywords"), [big]);
        }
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
