//! Writing an edit to disk: the editability check and the safe replace of the original file.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use super::{Edit, EditError, edit_jpeg_bytes};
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

/// Checks that `path` can be edited: a `.jpg`/`.jpeg` file that exists, can be opened for writing and has a folder
/// in which a temporary file can be created. Nothing of the file is changed; the probe file is removed again.
pub fn check_editable(path: &Path) -> Result<(), EditError> {
    if !is_jpeg_name(path) {
        return Err(EditError::NotJpeg);
    }
    let meta = fs::metadata(path).map_err(io_err)?;
    if meta.permissions().readonly() {
        return Err(EditError::ReadOnly);
    }
    // write(true) without truncate or append and without writing: only the access right is tested
    OpenOptions::new().write(true).open(path).map_err(io_err)?;
    let tmp = temp_path(path);
    let probe = OpenOptions::new().write(true).create(true).truncate(true).open(&tmp);
    let _ = fs::remove_file(&tmp);
    probe.map_err(io_err)?;
    Ok(())
}

/// Applies `edit` to the JPEG at `path` and replaces the file safely: the new bytes go to a temporary file next to
/// it, which is synced and renamed over the original, but only if the original did not change meanwhile.
/// On any error the original stays as it was and no temporary file is left.
pub fn write_edit(path: &Path, edit: &Edit, tools: &Tools) -> Result<Written, EditError> {
    write_edit_with(path, edit, tools, || {})
}

/// [`write_edit`] with a hook that runs after the temporary file is written and before the original is checked
/// again (a seam for tests that change the file at that moment).
#[doc(hidden)]
pub fn write_edit_with(
    path: &Path,
    edit: &Edit,
    tools: &Tools,
    before_rename: impl FnOnce(),
) -> Result<Written, EditError> {
    if !is_jpeg_name(path) {
        return Err(EditError::NotJpeg);
    }
    let meta = fs::metadata(path).map_err(io_err)?;
    if meta.permissions().readonly() {
        return Err(EditError::ReadOnly);
    }
    let before = stat(&meta);
    let data = fs::read(path).map_err(io_err)?;
    let new = edit_jpeg_bytes(&data, edit)?;
    drop(data);

    let tmp = temp_path(path);
    let replaced = write_and_replace(path, &tmp, &new, before, before_rename);
    if replaced.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    replaced?;

    let meta = fs::metadata(path).map_err(io_err)?;
    let (size, mtime) = stat(&meta);
    let extracted =
        extract_file(path, FileKind::Image, tools).map_err(|e| EditError::WrittenNotReread(format!("{e:#}")))?;
    Ok(Written { size, mtime, extracted })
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
    fs::rename(tmp, path).map_err(io_err)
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
        let w = write_edit(&p, &city("Rom"), &tools()).unwrap();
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
        check_editable(&p).unwrap();
        assert_eq!(fs::read(&p).unwrap(), before.0);
        assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), before.1);
        no_temp(&d);
    }

    #[test]
    fn check_editable_refuses_other_files() {
        let d = tempfile::tempdir().unwrap();
        let png = d.path().join("a.png");
        fs::write(&png, b"x").unwrap();
        assert_eq!(check_editable(&png), Err(EditError::NotJpeg));
        assert_eq!(write_edit(&png, &city("x"), &tools()).unwrap_err(), EditError::NotJpeg);
        let missing = d.path().join("b.jpg");
        assert_eq!(check_editable(&missing), Err(EditError::NotFound));
        assert_eq!(
            write_edit(&missing, &city("x"), &tools()).unwrap_err(),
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
        assert_eq!(check_editable(&p), Err(EditError::ReadOnly));
        assert_eq!(write_edit(&p, &city("x"), &tools()).unwrap_err(), EditError::ReadOnly);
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
        let err = write_edit_with(&p, &city("Rom"), &tools(), || fs::write(&p, &other).unwrap()).unwrap_err();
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
        assert!(matches!(write_edit(&p, &bad, &tools()), Err(EditError::Invalid(_))));
        assert_eq!(fs::read(&p).unwrap(), jpeg());
        no_temp(&d);
    }

    #[test]
    fn stale_temp_is_overwritten() {
        let (d, p) = setup("a.jpg");
        fs::write(temp_path(&p), b"stale junk that is longer than nothing at all").unwrap();
        write_edit(&p, &city("Rom"), &tools()).unwrap();
        no_temp(&d);
    }
}
