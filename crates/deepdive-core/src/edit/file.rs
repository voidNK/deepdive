//! Writing an edit to disk: the editability check and the safe replace of the original file.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::{Edit, EditError, edit_jpeg};
use crate::extract::{Tools, extract_file};
use crate::index::scan::unix_secs;
use crate::model::{Extracted, FileKind};

/// A file that was written: its new size and mtime (as the scanner computes them) and what extraction finds in it.
#[derive(Clone, Debug)]
pub struct Written {
    pub size: u64,
    pub mtime: i64,
    pub extracted: Extracted,
}

fn io_err(e: std::io::Error) -> EditError {
    match e.kind() {
        ErrorKind::NotFound => EditError::NotFound,
        ErrorKind::PermissionDenied => EditError::ReadOnly,
        _ => EditError::Io(e.to_string()),
    }
}

/// Whether a file name ends in `.jpg` / `.jpeg` (any case): the only files the edit mode writes.
pub fn is_jpeg_name(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg"))
}

/// `<dir>/.<name>.deepdive-tmp`
fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.deepdive-tmp"))
}

fn stat(meta: &fs::Metadata) -> (u64, i64) {
    (meta.len(), meta.modified().map(unix_secs).unwrap_or(0))
}

/// The file a path names: a symbolic link is followed, so the file it points to is replaced and the link stays.
fn target(path: &Path) -> Result<PathBuf, EditError> {
    if !is_jpeg_name(path) {
        return Err(EditError::NotJpeg);
    }
    fs::canonicalize(path).map_err(io_err)
}

/// The file's size and mtime against those the caller saw (`expected`, from the index): `Changed` if they differ.
fn unchanged_since(meta: &fs::Metadata, expected: Option<(u64, i64)>) -> Result<(), EditError> {
    match expected {
        Some(e) if e != stat(meta) => Err(EditError::Changed),
        _ => Ok(()),
    }
}

/// Checks that `path` can be edited: a `.jpg`/`.jpeg` file that exists, can be opened for writing and has a folder
/// in which a temporary file can be created, and (with `expected`) still has the size and mtime the index knows.
/// Nothing of the file is changed; the probe file is removed again.
pub fn check_editable(path: &Path, expected: Option<(u64, i64)>) -> Result<(), EditError> {
    let path = target(path)?;
    let meta = fs::metadata(&path).map_err(io_err)?;
    if meta.permissions().readonly() {
        return Err(EditError::ReadOnly);
    }
    unchanged_since(&meta, expected)?;
    // write(true) without truncate or append and without writing: only the access right is tested
    OpenOptions::new().write(true).open(&path).map_err(io_err)?;
    let tmp = temp_path(&path);
    let probe = OpenOptions::new().write(true).create(true).truncate(true).open(&tmp);
    let _ = fs::remove_file(&tmp);
    probe.map_err(io_err)?;
    Ok(())
}

/// Applies `edit` to the JPEG at `path` and replaces the file safely: the new bytes go to a temporary file next to
/// it, which is synced and renamed over the original, but only if the original did not change meanwhile. With
/// `expected` (size and mtime from the index, which the editor was filled from) a file changed since then is
/// refused with `Changed`. A symbolic link is followed: the file it points to is replaced.
///
/// `None` when the edit changes nothing in the file: it is not written. On any error the original stays as it was
/// and no temporary file is left.
pub fn write_edit(
    path: &Path,
    edit: &Edit,
    tools: &Tools,
    expected: Option<(u64, i64)>,
) -> Result<Option<Written>, EditError> {
    write_edit_with(path, edit, tools, expected, || {})
}

/// [`write_edit`] with a hook that runs after the temporary file is written and before the original is checked
/// again (a seam for tests that change the file at that moment).
#[doc(hidden)]
pub fn write_edit_with(
    path: &Path,
    edit: &Edit,
    tools: &Tools,
    expected: Option<(u64, i64)>,
    before_rename: impl FnOnce(),
) -> Result<Option<Written>, EditError> {
    let path = target(path)?;
    let meta = fs::metadata(&path).map_err(io_err)?;
    if meta.permissions().readonly() {
        return Err(EditError::ReadOnly);
    }
    unchanged_since(&meta, expected)?;
    let before = stat(&meta);
    let data = fs::read(&path).map_err(io_err)?;
    let Some(new) = edit_jpeg(&data, edit)? else {
        return Ok(None);
    };
    drop(data);

    let tmp = temp_path(&path);
    let replaced = write_and_replace(&path, &tmp, &new, before, before_rename);
    if replaced.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    replaced?;

    let meta = fs::metadata(&path).map_err(io_err)?;
    let (size, mtime) = stat(&meta);
    let extracted =
        extract_file(&path, FileKind::Image, tools).map_err(|e| EditError::WrittenNotReread(format!("{e:#}")))?;
    Ok(Some(Written { size, mtime, extracted }))
}

fn write_and_replace(
    path: &Path,
    tmp: &Path,
    new: &[u8],
    before: (u64, i64),
    before_rename: impl FnOnce(),
) -> Result<(), EditError> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(tmp)
        .map_err(io_err)?;
    f.write_all(new).map_err(io_err)?;
    f.sync_all().map_err(io_err)?;
    drop(f);
    before_rename();
    let now = fs::metadata(path).map_err(io_err)?;
    if stat(&now) != before {
        return Err(EditError::Changed);
    }
    fs::rename(tmp, path).map_err(rename_err)
}

/// An error of the final rename: access denied there (the file and its folder were writable a moment ago) means the
/// original cannot be replaced now, on Windows typically because another program has it open.
fn rename_err(e: std::io::Error) -> EditError {
    // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    let locked = cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33));
    if e.kind() == ErrorKind::PermissionDenied || locked {
        EditError::InUse
    } else {
        io_err(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::TextField;
    use std::time::Duration;

    fn tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(5),
        }
    }

    /// SOI, one APP0 segment, SOS with a few scan bytes, EOI.
    fn jpeg() -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        v.extend(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
        v.extend([0xFF, 0xDA, 0x00, 0x08, 1, 1, 0, 0, 0x3F, 0, 1, 2, 3, 4, 5, 0xFF, 0xD9]);
        v
    }

    #[test]
    fn jpeg_names_in_any_case() {
        for (p, ok) in [
            ("a.jpg", true),
            ("x/a.JPEG", true),
            ("a.Jpg", true),
            ("a.png", false),
            ("a.jpg.tif", false),
            ("jpg", false),
        ] {
            assert_eq!(is_jpeg_name(Path::new(p)), ok, "{p}");
        }
    }

    fn city(v: &str) -> Edit {
        Edit {
            texts: vec![(TextField::City, Some(v.into()))],
            ..Edit::default()
        }
    }

    fn setup(name: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(name);
        fs::write(&p, jpeg()).unwrap();
        (d, p)
    }

    fn no_temp(d: &tempfile::TempDir) {
        let left: Vec<_> = fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".deepdive-tmp"))
            .collect();
        assert!(left.is_empty(), "temp left: {left:?}");
    }

    #[test]
    fn writes_the_edit_and_reports_size_mtime_and_extraction() {
        let (d, p) = setup("a.JPG");
        let w = write_edit(&p, &city("Rom"), &tools(), None).unwrap().expect("written");
        let md = fs::metadata(&p).unwrap();
        assert_eq!(w.size, md.len());
        assert_eq!(w.mtime, md.modified().map(unix_secs).unwrap());
        assert_eq!(w.extracted.meta.city.as_deref(), Some("Rom"));
        assert!(w.size > jpeg().len() as u64);
        no_temp(&d);
    }

    #[test]
    fn check_editable_accepts_without_touching_the_file() {
        let (d, p) = setup("a.jpeg");
        let before = (fs::read(&p).unwrap(), fs::metadata(&p).unwrap().modified().unwrap());
        check_editable(&p, None).unwrap();
        assert_eq!(fs::read(&p).unwrap(), before.0);
        assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), before.1);
        no_temp(&d);
    }

    #[test]
    fn check_editable_refuses_other_files() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("a.png");
        fs::write(&png, b"x").unwrap();
        assert_eq!(check_editable(&png, None), Err(EditError::NotJpeg));
        assert_eq!(
            write_edit(&png, &city("x"), &tools(), None).unwrap_err(),
            EditError::NotJpeg
        );
        let missing = d.path().join("b.jpg");
        assert_eq!(check_editable(&missing, None), Err(EditError::NotFound));
        assert_eq!(
            write_edit(&missing, &city("x"), &tools(), None).unwrap_err(),
            EditError::NotFound
        );
        no_temp(&d);
    }

    #[test]
    fn read_only_file_is_refused_and_unchanged() {
        let (d, p) = setup("a.jpg");
        let mut perm = fs::metadata(&p).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&p, perm).unwrap();
        assert_eq!(check_editable(&p, None), Err(EditError::ReadOnly));
        assert_eq!(
            write_edit(&p, &city("x"), &tools(), None).unwrap_err(),
            EditError::ReadOnly
        );
        assert_eq!(fs::read(&p).unwrap(), jpeg());
        no_temp(&d);
        let mut perm = fs::metadata(&p).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(&p, perm).unwrap();
    }

    #[test]
    fn file_changed_before_rename_is_not_overwritten() {
        let (d, p) = setup("a.jpg");
        let other = [jpeg(), vec![0, 0, 0]].concat();
        let err = write_edit_with(&p, &city("Rom"), &tools(), None, || fs::write(&p, &other).unwrap()).unwrap_err();
        assert_eq!(err, EditError::Changed);
        assert_eq!(fs::read(&p).unwrap(), other);
        no_temp(&d);
    }

    #[test]
    fn failed_edit_leaves_original_and_no_temp() {
        let (d, p) = setup("a.jpg");
        let bad = Edit {
            texts: vec![(TextField::Urgency, Some("9".into()))],
            ..Edit::default()
        };
        assert!(matches!(
            write_edit(&p, &bad, &tools(), None),
            Err(EditError::Invalid(_))
        ));
        assert_eq!(fs::read(&p).unwrap(), jpeg());
        no_temp(&d);
    }

    #[test]
    fn stale_temp_is_overwritten() {
        let (d, p) = setup("a.jpg");
        fs::write(temp_path(&p), b"stale junk that is longer than nothing at all").unwrap();
        write_edit(&p, &city("Rom"), &tools(), None).unwrap();
        no_temp(&d);
    }

    fn stat_of(p: &Path) -> (u64, i64) {
        stat(&fs::metadata(p).unwrap())
    }

    /// The editor was filled from the index: a file changed since the index saw it is refused, unchanged.
    #[test]
    fn a_file_changed_since_the_index_saw_it_is_refused() {
        let (d, p) = setup("a.jpg");
        let (size, mtime) = stat_of(&p);
        for stale in [(size + 1, mtime), (size, mtime - 10)] {
            assert_eq!(check_editable(&p, Some(stale)), Err(EditError::Changed));
            assert_eq!(
                write_edit(&p, &city("Rom"), &tools(), Some(stale)).unwrap_err(),
                EditError::Changed
            );
        }
        assert_eq!(fs::read(&p).unwrap(), jpeg());
        no_temp(&d);
        check_editable(&p, Some((size, mtime))).unwrap();
        let w = write_edit(&p, &city("Rom"), &tools(), Some((size, mtime))).unwrap();
        assert_eq!(w.unwrap().extracted.meta.city.as_deref(), Some("Rom"));
    }

    #[test]
    fn an_edit_that_changes_nothing_does_not_touch_the_file() {
        let (d, p) = setup("a.jpg");
        write_edit(&p, &city("Rom"), &tools(), None).unwrap().unwrap();
        let (bytes, modified) = (fs::read(&p).unwrap(), fs::metadata(&p).unwrap().modified().unwrap());
        std::thread::sleep(Duration::from_millis(20));
        assert!(write_edit(&p, &city(" Rom "), &tools(), None).unwrap().is_none());
        let clear_absent = Edit {
            texts: vec![(TextField::Credit, None)],
            ..Edit::default()
        };
        assert!(write_edit(&p, &clear_absent, &tools(), None).unwrap().is_none());
        assert_eq!(fs::read(&p).unwrap(), bytes);
        assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), modified);
        no_temp(&d);
    }

    #[test]
    fn a_failed_rename_is_reported_as_in_use() {
        let denied = std::io::Error::from(ErrorKind::PermissionDenied);
        assert_eq!(rename_err(denied), EditError::InUse);
        assert_eq!(
            rename_err(std::io::Error::from(ErrorKind::NotFound)),
            EditError::NotFound
        );
        if cfg!(windows) {
            assert_eq!(rename_err(std::io::Error::from_raw_os_error(32)), EditError::InUse);
        }
    }

    /// Windows: a file another program holds open without sharing delete cannot be replaced.
    #[cfg(windows)]
    #[test]
    fn a_file_open_in_another_program_is_in_use_and_unchanged() {
        use std::os::windows::fs::OpenOptionsExt;
        let (d, p) = setup("a.jpg");
        let held = OpenOptions::new().read(true).share_mode(1).open(&p).unwrap(); // FILE_SHARE_READ only
        assert_eq!(
            write_edit(&p, &city("Rom"), &tools(), None).unwrap_err(),
            EditError::InUse
        );
        drop(held);
        assert_eq!(fs::read(&p).unwrap(), jpeg());
        no_temp(&d);
    }

    /// A symbolic link stays a link: the file it points to is replaced.
    #[test]
    fn a_symlink_is_followed_and_kept() {
        let (d, target) = setup("real.jpg");
        let link = d.path().join("link.jpg");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &link);
        if made.is_err() {
            eprintln!("symbolic links cannot be made here (Windows without developer mode): skipped");
            return;
        }
        write_edit(&link, &city("Rom"), &tools(), None).unwrap().unwrap();
        assert!(
            fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
            "still a link"
        );
        let read = extract_file(&target, FileKind::Image, &tools()).unwrap();
        assert_eq!(read.meta.city.as_deref(), Some("Rom"));
        no_temp(&d);
    }
}
