//! Full-size image loading for the lightbox: the sibling of `make_thumb` without the JPEG round trip.

use std::fs::File;
use std::path::PathBuf;

use anyhow::Context;

use super::{DECODE_EXTS, FFMPEG_IMAGE_EXTS, TIFF_EXTS, image_ops, io_only, read_whole, sources};
use crate::extract::IO_ERROR_PREFIX;
use crate::extract::ffprobe::{Tools, hidden_command};
use crate::extract::reader::read_exact_at;
use crate::extract::tool::{ToolTimeout, run_tool};
use crate::model::FileKind;

/// Largest ffmpeg frame taken as a full-size image.
const MAX_FFMPEG_FULL_OUTPUT: usize = 128 * 1024 * 1024;

/// One file to show at full size.
#[derive(Debug, Clone)]
pub struct FullSource {
    pub path: PathBuf,
    pub ext: String,
    pub kind: FileKind,
    pub orientation: Option<u8>,
}

/// Decoded pixels, orientation already applied.
#[derive(Debug)]
pub struct FullImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug)]
pub enum FullOutcome {
    Image(FullImage),
    /// No usable source (broken content, too large, unsupported format, no ffmpeg, video).
    NoSource,
}

fn decoded(bytes: &[u8], orientation: Option<u8>, max_edge: u32) -> Option<FullOutcome> {
    let img = image_ops::decode_rgba(bytes, orientation, max_edge).ok()?;
    let (width, height) = img.dimensions();
    Some(FullOutcome::Image(FullImage {
        width,
        height,
        rgba: img.into_raw(),
    }))
}

/// Loads an image at full size, scaled down to `max_edge` (never up). Sources in the order of `make_thumb`:
/// RAW preview (RAW and CR3 only), direct decode, ffmpeg. `Err` only for I/O-class failures; everything else is `NoSource`.
pub fn load_full(src: &FullSource, tools: &Tools, max_edge: u32) -> Result<FullOutcome, String> {
    if src.kind != FileKind::Image {
        return Ok(FullOutcome::NoSource);
    }
    let ext = src.ext.to_ascii_lowercase();
    let ext = ext.as_str();
    let path = &src.path;
    let is_raw = ext == "cr3" || (TIFF_EXTS.contains(&ext) && !matches!(ext, "tif" | "tiff"));

    // 1. the largest preview JPEG inside a RAW file (a plain TIFF only carries a small EXIF thumbnail: decode it)
    if is_raw {
        match sources::raw_previews(path, ext) {
            Ok(refs) => {
                if let Some(p) = sources::largest_preview(&refs) {
                    let bytes = File::open(path)
                        .map_err(anyhow::Error::from)
                        .and_then(|mut f| Ok(read_exact_at(&mut f, p.offset, usize::try_from(p.len)?)?));
                    match bytes {
                        Ok(b) => {
                            if let Some(o) = decoded(&b, src.orientation, max_edge) {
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

    // 2. decode the file itself
    if DECODE_EXTS.contains(&ext) {
        match read_whole(path) {
            Ok(Some(bytes)) => {
                if let Some(o) = decoded(&bytes, src.orientation, max_edge) {
                    return Ok(o);
                }
            }
            Ok(None) => {}
            Err(e) => return Err(format!("{IO_ERROR_PREFIX}{e:#}")),
        }
    }

    // 3. ffmpeg: HEIC/AVIF (no libheif) and RAW files without a usable preview
    if (FFMPEG_IMAGE_EXTS.contains(&ext) || is_raw)
        && let Some(ffmpeg) = &tools.ffmpeg
    {
        // ffmpeg's exit status cannot tell an unreadable file from a broken one: check readability first
        if let Err(e) = File::open(path).with_context(|| format!("cannot open {}", path.display())) {
            return Err(format!("{IO_ERROR_PREFIX}{e:#}"));
        }
        let mut cmd = hidden_command(ffmpeg);
        cmd.args(sources::ffmpeg_args(path, 0.0, None));
        match run_tool(cmd, tools.timeout, MAX_FFMPEG_FULL_OUTPUT) {
            Ok(out) if out.starts_with(&[0xFF, 0xD8]) => {
                if let Some(o) = decoded(&out, None, max_edge) {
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
    Ok(FullOutcome::NoSource)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_testkit::{RawKind, jpeg_image, raw_file_with_previews, tiff_image_with_thumbnail};
    use std::path::Path;
    use std::time::Duration;

    fn no_tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(10),
        }
    }

    fn source(dir: &Path, name: &str, kind: FileKind, orientation: Option<u8>) -> FullSource {
        FullSource {
            path: dir.join(name),
            ext: name.rsplit('.').next().unwrap().to_string(),
            kind,
            orientation,
        }
    }

    fn image(o: Result<FullOutcome, String>) -> FullImage {
        match o.expect("no io error") {
            FullOutcome::Image(i) => i,
            FullOutcome::NoSource => panic!("expected an image"),
        }
    }

    #[test]
    fn full_jpeg_keeps_its_size() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.jpg"), jpeg_image(2000, 1000)).unwrap();
        let i = image(load_full(
            &source(d.path(), "a.jpg", FileKind::Image, None),
            &no_tools(),
            8192,
        ));
        assert_eq!((i.width, i.height), (2000, 1000));
        assert_eq!(i.rgba.len(), 2000 * 1000 * 4);
    }

    #[test]
    fn full_is_scaled_to_max_edge() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.jpg"), jpeg_image(2000, 1000)).unwrap();
        let i = image(load_full(
            &source(d.path(), "a.jpg", FileKind::Image, None),
            &no_tools(),
            1000,
        ));
        assert_eq!((i.width, i.height), (1000, 500));
        assert_eq!(i.rgba.len(), 1000 * 500 * 4);
    }

    #[test]
    fn full_applies_orientation() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.jpg"), jpeg_image(200, 100)).unwrap();
        let s = source(d.path(), "a.jpg", FileKind::Image, Some(6));
        let i = image(load_full(&s, &no_tools(), 8192));
        assert_eq!((i.width, i.height), (100, 200));
    }

    #[test]
    fn full_raw_uses_the_largest_preview() {
        let d = tempfile::tempdir().unwrap();
        let raw = raw_file_with_previews(RawKind::Nef, &[(160, 120), (640, 424)]);
        std::fs::write(d.path().join("a.nef"), raw).unwrap();
        let i = image(load_full(
            &source(d.path(), "a.nef", FileKind::Image, None),
            &no_tools(),
            8192,
        ));
        assert_eq!((i.width, i.height), (640, 424));
    }

    #[test]
    fn full_tiff_decodes_the_image_not_its_exif_thumbnail() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.tif"), tiff_image_with_thumbnail(600, 400, (160, 120))).unwrap();
        // the file does carry a (small) preview that a RAW would use
        let refs = sources::raw_previews(&d.path().join("a.tif"), "tif").unwrap();
        assert_eq!((refs[0].width, refs[0].height), (Some(160), Some(120)));
        let i = image(load_full(
            &source(d.path(), "a.tif", FileKind::Image, None),
            &no_tools(),
            8192,
        ));
        assert_eq!((i.width, i.height), (600, 400));
    }

    #[test]
    fn full_missing_file_is_an_io_error() {
        let d = tempfile::tempdir().unwrap();
        for name in ["gone.jpg", "gone.nef"] {
            let e = load_full(&source(d.path(), name, FileKind::Image, None), &no_tools(), 8192).unwrap_err();
            assert!(e.starts_with(IO_ERROR_PREFIX), "{e}");
        }
    }

    #[test]
    fn full_video_and_unknown_have_no_source() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.mp4"), b"x").unwrap();
        std::fs::write(d.path().join("a.xyz"), b"x").unwrap();
        for (name, kind) in [("a.mp4", FileKind::Video), ("a.xyz", FileKind::Image)] {
            let o = load_full(&source(d.path(), name, kind, None), &no_tools(), 8192);
            assert!(matches!(o, Ok(FullOutcome::NoSource)), "{o:?}");
        }
    }
}
