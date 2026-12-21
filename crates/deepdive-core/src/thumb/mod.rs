//! Thumbnail production for one file (spec 5.4).

pub mod full;
pub mod image_ops;
pub mod sources;

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

use anyhow::Context;

use crate::extract::ffprobe::{Tools, hidden_command};
use crate::extract::reader::read_exact_at;
use crate::extract::tool::{ToolTimeout, run_tool};
use crate::extract::{IO_ERROR_PREFIX, is_io_class};
use crate::model::{FileKind, Thumb, ThumbSource, is_raw_video_ext};
use crate::store::PendingThumb;

/// Longest edge of a stored thumbnail in pixels.
pub const THUMB_MAX_EDGE: u32 = 320;
/// JPEG quality of stored thumbnails.
pub const THUMB_JPEG_QUALITY: u8 = 80;

/// Largest file that is read completely for decoding.
const MAX_DECODE_FILE: u64 = 256 * 1024 * 1024;
const MAX_FFMPEG_OUTPUT: usize = 4 * 1024 * 1024;
/// TIFF family (RAW and TIFF itself): embedded JPEG previews are found via the IFDs.
const TIFF_EXTS: &[&str] = &[
    "tif", "tiff", "dng", "cr2", "nef", "arw", "sr2", "srf", "orf", "rw2", "pef", "srw",
];
const DECODE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "tif", "tiff"];
const FFMPEG_IMAGE_EXTS: &[&str] = &["heic", "heif", "avif"];

#[derive(Debug)]
pub enum ThumbOutcome {
    Made(Thumb),
    /// No usable source (broken content, too large, unsupported format, no ffmpeg): the file gets no thumbnail.
    NoSource,
}

fn full_path(t: &PendingThumb) -> PathBuf {
    let mut p = PathBuf::from(&t.root_path);
    p.extend(t.rel_path.split('/'));
    p
}

/// `Err` (io-class, prefixed) when `e` is an I/O failure, otherwise `Ok(())`: the caller goes on to the next source.
fn io_only(e: &anyhow::Error) -> Result<(), String> {
    if is_io_class(e) {
        Err(format!("{IO_ERROR_PREFIX}{e:#}"))
    } else {
        Ok(())
    }
}

fn made(r: anyhow::Result<Thumb>) -> Option<ThumbOutcome> {
    r.ok().map(ThumbOutcome::Made)
}

/// Produces the thumbnail of one file, trying the sources in the order of spec 5.4. `Err` only for I/O-class
/// failures (the file stays PENDING); broken content, oversized images and unsupported formats are `NoSource`.
pub fn make_thumb(t: &PendingThumb, tools: &Tools) -> Result<ThumbOutcome, String> {
    let ext = t.ext.to_ascii_lowercase();
    let ext = ext.as_str();
    // video RAW: ffmpeg cannot read it, so no attempt is made (the file gets the usual placeholder)
    if t.kind == FileKind::Video && is_raw_video_ext(ext) {
        return Ok(ThumbOutcome::NoSource);
    }
    let is_image = t.kind == FileKind::Image;
    let embedded = t.embedded.as_deref().filter(|_| is_image);

    // 1. a large enough embedded preview needs no file access
    if let Some(b) = embedded
        && image_ops::dimensions(b).is_some_and(|(w, h)| w.max(h) >= THUMB_MAX_EDGE)
        && let Some(o) = made(image_ops::render(b, t.orientation, ThumbSource::Embedded))
    {
        return Ok(o);
    }

    let path = full_path(t);
    let is_raw = is_image && (ext == "cr3" || (TIFF_EXTS.contains(&ext) && !matches!(ext, "tif" | "tiff")));

    // 2. preview JPEG inside a TIFF-family file or CR3
    if is_image && (ext == "cr3" || TIFF_EXTS.contains(&ext)) {
        match sources::raw_previews(&path, ext) {
            Ok(refs) => {
                if let Some(p) = sources::choose_preview(&refs) {
                    let bytes = File::open(&path)
                        .map_err(anyhow::Error::from)
                        .and_then(|mut f| Ok(read_exact_at(&mut f, p.offset, usize::try_from(p.len)?)?));
                    match bytes {
                        Ok(b) => {
                            if let Some(o) = made(image_ops::render(&b, t.orientation, ThumbSource::Preview)) {
                                return Ok(o);
                            }
                        }
                        Err(e) => io_only(&e)?,
                    }
                }
            }
            Err(e) => io_only(&e)?,
        }
    }

    // 3. a small embedded preview is better than nothing
    if let Some(b) = embedded
        && let Some(o) = made(image_ops::render(b, t.orientation, ThumbSource::Embedded))
    {
        return Ok(o);
    }

    // 4. decode the file itself
    if is_image && DECODE_EXTS.contains(&ext) {
        match read_whole(&path) {
            Ok(Some(bytes)) => {
                if let Some(o) = made(image_ops::render(&bytes, t.orientation, ThumbSource::Decoded)) {
                    return Ok(o);
                }
            }
            Ok(None) => {}
            Err(e) => return Err(format!("{IO_ERROR_PREFIX}{e:#}")),
        }
    }

    // 5. ffmpeg: videos, HEIC/AVIF (no libheif) and RAW files without a usable preview
    let wants_ffmpeg = t.kind == FileKind::Video || (is_image && (FFMPEG_IMAGE_EXTS.contains(&ext) || is_raw));
    if wants_ffmpeg && let Some(ffmpeg) = &tools.ffmpeg {
        // ffmpeg's exit status cannot tell an unreadable file from a broken one: check readability first
        if let Err(e) = File::open(&path).with_context(|| format!("cannot open {}", path.display())) {
            return Err(format!("{IO_ERROR_PREFIX}{e:#}"));
        }
        let mut cmd = hidden_command(ffmpeg);
        cmd.args(sources::ffmpeg_args(
            &path,
            sources::seek_for(t.duration_s),
            Some(THUMB_MAX_EDGE),
        ));
        match run_tool(cmd, tools.timeout, MAX_FFMPEG_OUTPUT) {
            Ok(out) if out.starts_with(&[0xFF, 0xD8]) => {
                if let Some(o) = made(image_ops::render(&out, None, ThumbSource::Ffmpeg)) {
                    return Ok(o);
                }
            }
            Ok(_) => {}
            Err(e) if e.chain().any(|c| c.is::<ToolTimeout>()) => {
                return Err(format!("{IO_ERROR_PREFIX}{e:#}"));
            }
            Err(_) => {}
        }
    }
    Ok(ThumbOutcome::NoSource)
}

/// The whole file, or `None` when it is larger than `MAX_DECODE_FILE`. Read-only.
fn read_whole(path: &std::path::Path) -> anyhow::Result<Option<Vec<u8>>> {
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    // refuse oversized files up front, without pulling them over the share; `take` still guards files that grow
    if f.metadata()
        .with_context(|| format!("cannot stat {}", path.display()))?
        .len()
        > MAX_DECODE_FILE
    {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    f.take(MAX_DECODE_FILE + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok((bytes.len() as u64 <= MAX_DECODE_FILE).then_some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::IO_ERROR_PREFIX;
    use crate::model::{FileKind, ThumbSource};
    use deepdive_testkit::{RawKind, cr3_with_prvw, jpeg_image, png_image, raw_file_with_previews};
    use std::path::Path;
    use std::time::Duration;

    fn no_tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(10),
        }
    }

    fn pending(root: &Path, rel: &str, kind: FileKind) -> PendingThumb {
        PendingThumb {
            id: 1,
            root_id: 1,
            root_path: root.to_string_lossy().into_owned(),
            rel_path: rel.to_string(),
            ext: rel.rsplit('.').next().unwrap().to_string(),
            kind,
            size: 0,
            mtime: 0,
            orientation: None,
            duration_s: None,
            embedded: None,
        }
    }

    fn made(o: Result<ThumbOutcome, String>) -> Thumb {
        match o.expect("no io error") {
            ThumbOutcome::Made(t) => t,
            ThumbOutcome::NoSource => panic!("expected a thumbnail"),
        }
    }

    fn no_source(o: Result<ThumbOutcome, String>) {
        match o {
            Ok(ThumbOutcome::NoSource) => {}
            other => panic!("expected NoSource, got {other:?}"),
        }
    }

    fn write(d: &tempfile::TempDir, name: &str, bytes: &[u8]) {
        std::fs::write(d.path().join(name), bytes).unwrap();
    }

    #[test]
    fn video_raw_gets_no_source_without_starting_ffmpeg() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.braw", b"any bytes");
        // an ffmpeg that cannot be started would be an error or ignored; the outcome must be a plain NoSource
        let tools = Tools {
            ffprobe: None,
            ffmpeg: Some(PathBuf::from("definitely/not/ffmpeg")),
            timeout: Duration::from_secs(10),
        };
        no_source(make_thumb(&pending(d.path(), "a.braw", FileKind::Video), &tools));
        // even when the file is missing: nothing is read
        no_source(make_thumb(&pending(d.path(), "gone.r3d", FileKind::Video), &tools));
    }

    #[test]
    fn nef_uses_medium_preview() {
        let d = tempfile::tempdir().unwrap();
        write(
            &d,
            "a.nef",
            &raw_file_with_previews(RawKind::Nef, &[(160, 120), (640, 424)]),
        );
        let t = made(make_thumb(&pending(d.path(), "a.nef", FileKind::Image), &no_tools()));
        assert_eq!(t.source, ThumbSource::Preview);
        assert_eq!((t.width, t.height), (320, 212));
    }

    #[test]
    fn cr3_prvw_preview_found() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.cr3", &cr3_with_prvw(1620, 1080));
        let t = made(make_thumb(&pending(d.path(), "a.cr3", FileKind::Image), &no_tools()));
        assert_eq!(t.source, ThumbSource::Preview);
        assert_eq!((t.width, t.height), (320, 213));
    }

    #[test]
    fn large_embedded_is_used_without_file_access() {
        let mut p = pending(Path::new("/does/not/exist"), "a.jpg", FileKind::Image);
        p.embedded = Some(jpeg_image(400, 300));
        let t = made(make_thumb(&p, &no_tools()));
        assert_eq!(t.source, ThumbSource::Embedded);
        assert_eq!((t.width, t.height), (320, 240));
    }

    #[test]
    fn small_embedded_yields_to_raw_preview_but_is_the_fallback() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.nef", &raw_file_with_previews(RawKind::Nef, &[(640, 424)]));
        let mut p = pending(d.path(), "a.nef", FileKind::Image);
        p.embedded = Some(jpeg_image(160, 120));
        assert_eq!(made(make_thumb(&p, &no_tools())).source, ThumbSource::Preview);
        // RAW without any preview: the small embedded thumbnail is used
        write(&d, "b.nef", &raw_file_with_previews(RawKind::Nef, &[]));
        let mut p = pending(d.path(), "b.nef", FileKind::Image);
        p.embedded = Some(jpeg_image(160, 120));
        let t = made(make_thumb(&p, &no_tools()));
        assert_eq!((t.source, t.width, t.height), (ThumbSource::Embedded, 160, 120));
    }

    #[test]
    fn plain_png_is_decoded() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.png", &png_image(800, 400));
        let t = made(make_thumb(&pending(d.path(), "a.png", FileKind::Image), &no_tools()));
        assert_eq!(t.source, ThumbSource::Decoded);
        assert_eq!((t.width, t.height), (320, 160));
    }

    #[test]
    fn jpeg_truncated_inside_headers_is_no_source() {
        let d = tempfile::tempdir().unwrap();
        let j = jpeg_image(300, 300);
        // cut inside the headers: the decoder tolerates missing scan data but not missing tables
        write(&d, "a.jpg", &j[..120]);
        no_source(make_thumb(&pending(d.path(), "a.jpg", FileKind::Image), &no_tools()));
    }

    #[test]
    fn jpeg_truncated_mid_scan_still_yields_a_decoded_thumbnail() {
        // the decoder tolerates missing scan data: a partial thumbnail is kept (pinned behaviour)
        let d = tempfile::tempdir().unwrap();
        let j = jpeg_image(300, 300);
        write(&d, "a.jpg", &j[..j.len() * 2 / 3]);
        let t = made(make_thumb(&pending(d.path(), "a.jpg", FileKind::Image), &no_tools()));
        assert_eq!((t.source, t.width, t.height), (ThumbSource::Decoded, 300, 300));
    }

    #[test]
    fn bomb_png_is_no_source() {
        let d = tempfile::tempdir().unwrap();
        let mut png = png_image(8, 8);
        png[16..20].copy_from_slice(&30_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&30_000u32.to_be_bytes());
        write(&d, "a.png", &png);
        no_source(make_thumb(&pending(d.path(), "a.png", FileKind::Image), &no_tools()));
    }

    #[test]
    fn preview_offset_beyond_eof_is_no_source() {
        let d = tempfile::tempdir().unwrap();
        let mut f = raw_file_with_previews(RawKind::Nef, &[(640, 424)]);
        f.truncate(f.len() - 200);
        write(&d, "a.nef", &f);
        no_source(make_thumb(&pending(d.path(), "a.nef", FileKind::Image), &no_tools()));
    }

    #[test]
    fn missing_file_is_io_error() {
        let d = tempfile::tempdir().unwrap();
        let e = make_thumb(&pending(d.path(), "gone.jpg", FileKind::Image), &no_tools()).unwrap_err();
        assert!(e.starts_with(IO_ERROR_PREFIX), "{e}");
        let e = make_thumb(&pending(d.path(), "gone.nef", FileKind::Image), &no_tools()).unwrap_err();
        assert!(e.starts_with(IO_ERROR_PREFIX), "{e}");
        let tools = fake_ffmpeg(&d, &jpeg_image(64, 64), Duration::from_secs(20));
        let e = make_thumb(&pending(d.path(), "gone.mp4", FileKind::Video), &tools).unwrap_err();
        assert!(e.starts_with(IO_ERROR_PREFIX), "{e}");
    }

    #[test]
    fn video_without_ffmpeg_is_no_source() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.mp4", b"not really a video");
        no_source(make_thumb(&pending(d.path(), "a.mp4", FileKind::Video), &no_tools()));
        write(&d, "a.heic", b"not really a heic");
        no_source(make_thumb(&pending(d.path(), "a.heic", FileKind::Image), &no_tools()));
    }

    fn fake_ffmpeg(d: &tempfile::TempDir, jpeg: &[u8], timeout: Duration) -> Tools {
        write(d, "frame.jpg", jpeg);
        let frame = d.path().join("frame.jpg");
        #[cfg(unix)]
        let script = {
            use std::os::unix::fs::PermissionsExt;
            let p = d.path().join("ffmpeg.sh");
            std::fs::write(&p, format!("#!/bin/sh\ncat '{}'\n", frame.display())).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        #[cfg(windows)]
        let script = {
            let p = d.path().join("ffmpeg.bat");
            std::fs::write(&p, format!("@echo off\r\ntype \"{}\"\r\n", frame.display())).unwrap();
            p
        };
        Tools {
            ffprobe: None,
            ffmpeg: Some(script),
            timeout,
        }
    }

    #[test]
    fn video_thumb_via_fake_ffmpeg() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.mp4", b"not really a video");
        let tools = fake_ffmpeg(&d, &jpeg_image(320, 180), Duration::from_secs(20));
        let mut p = pending(d.path(), "a.mp4", FileKind::Video);
        p.duration_s = Some(60.0);
        let t = made(make_thumb(&p, &tools));
        assert_eq!((t.source, t.width, t.height), (ThumbSource::Ffmpeg, 320, 180));
    }

    #[test]
    fn ffmpeg_output_that_is_not_a_jpeg_is_no_source() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.mp4", b"x");
        let tools = fake_ffmpeg(&d, b"hello, not an image", Duration::from_secs(20));
        no_source(make_thumb(&pending(d.path(), "a.mp4", FileKind::Video), &tools));
    }

    #[cfg(windows)]
    #[test]
    fn ffmpeg_timeout_is_io_error() {
        let d = tempfile::tempdir().unwrap();
        write(&d, "a.mp4", b"x");
        let p = d.path().join("slow.bat");
        std::fs::write(&p, "@echo off\r\nping -n 30 127.0.0.1 >nul 2>nul\r\n").unwrap();
        let tools = Tools {
            ffprobe: None,
            ffmpeg: Some(p),
            timeout: Duration::from_secs(1),
        };
        let e = make_thumb(&pending(d.path(), "a.mp4", FileKind::Video), &tools).unwrap_err();
        assert!(e.starts_with(IO_ERROR_PREFIX) && e.contains("timed out"), "{e}");
    }
}
