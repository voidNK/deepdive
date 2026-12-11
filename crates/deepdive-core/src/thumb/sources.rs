//! Where thumbnail pixels come from: RAW preview JPEGs and ffmpeg frames.

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result};

use super::THUMB_MAX_EDGE;
use crate::extract::containers::cr3_preview;
use crate::extract::reader::{BoundedReader, MAX_META_READ, MAX_XMP_READ};
use crate::extract::tiff::{PreviewRef, read_tiff_file};

/// JPEG previews of a TIFF-family RAW (all of them) or a CR3 (the PRVW box). Reads only IFD tables / box headers.
pub fn raw_previews(path: &Path, ext: &str) -> Result<Vec<PreviewRef>> {
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let len = f
        .metadata()
        .with_context(|| format!("cannot stat {}", path.display()))?
        .len();
    let mut r = BoundedReader::new(f, MAX_META_READ + MAX_XMP_READ);
    if ext.eq_ignore_ascii_case("cr3") {
        Ok(cr3_preview(&mut r, len)?.into_iter().collect())
    } else {
        Ok(read_tiff_file(&mut r, len)?.previews)
    }
}

fn long_edge(p: &PreviewRef) -> Option<u32> {
    p.width.zip(p.height).map(|(w, h)| w.max(h))
}

fn area(p: &PreviewRef) -> Option<u64> {
    p.width.zip(p.height).map(|(w, h)| u64::from(w) * u64::from(h))
}

/// The smallest preview whose long edge is at least `THUMB_MAX_EDGE`; if there is none, the largest (by pixel
/// area, without dimensions by length).
pub fn choose_preview(refs: &[PreviewRef]) -> Option<&PreviewRef> {
    refs.iter()
        .filter(|p| long_edge(p).is_some_and(|e| e >= THUMB_MAX_EDGE))
        .min_by_key(|p| area(p))
        .or_else(|| refs.iter().max_by_key(|p| (area(p), p.len)))
}

/// The preview with the largest pixel area; on a tie (or without dimensions) the longer one.
pub fn largest_preview(refs: &[PreviewRef]) -> Option<&PreviewRef> {
    refs.iter().max_by_key(|p| (area(p), p.len))
}

/// ffmpeg arguments writing one MJPEG frame at `seek_s` to stdout, scaled down to `max_edge` (never up);
/// `None` keeps the full size at high quality.
pub fn ffmpeg_args(path: &Path, seek_s: f64, max_edge: Option<u32>) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-loglevel", "error", "-ss"].map(OsString::from).into();
    a.push(seek_s.to_string().into());
    a.push("-i".into());
    a.push(path.as_os_str().to_owned());
    a.extend(["-frames:v", "1"].map(OsString::from));
    if let Some(e) = max_edge {
        a.push("-vf".into());
        // single quotes are ffmpeg filter-syntax quoting (the commas), not shell quoting; never upscales
        a.push(format!("scale='min({e},iw)':'min({e},ih)':force_original_aspect_ratio=decrease").into());
    }
    let quality = if max_edge.is_some() { "5" } else { "2" };
    a.extend(["-f", "image2pipe", "-c:v", "mjpeg", "-q:v", quality, "-"].map(OsString::from));
    a
}

/// 10 % into the video; unknown duration: 1 s; shorter than 1 s: the first frame.
pub fn seek_for(duration_s: Option<f64>) -> f64 {
    match duration_s {
        Some(d) if d.is_finite() && d < 1.0 => 0.0,
        Some(d) if d.is_finite() => d * 0.1,
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_testkit::{RawKind, cr3_with_prvw, raw_file_with_previews};

    fn p(w: u32, h: u32) -> PreviewRef {
        PreviewRef {
            offset: 0,
            len: u64::from(w) * u64::from(h) / 10,
            width: Some(w),
            height: Some(h),
        }
    }

    #[test]
    fn choose_preview_picks_smallest_at_least_320() {
        let refs = [p(160, 120), p(6000, 4000), p(640, 424)];
        let c = choose_preview(&refs).unwrap();
        assert_eq!((c.width, c.height), (Some(640), Some(424)));
    }

    #[test]
    fn choose_preview_falls_back_to_largest() {
        let refs = [p(160, 120), p(256, 170)];
        assert_eq!(choose_preview(&refs).unwrap().width, Some(256));
        assert!(choose_preview(&[]).is_none());
        let unknown = [
            PreviewRef {
                offset: 0,
                len: 10,
                width: None,
                height: None,
            },
            PreviewRef {
                offset: 0,
                len: 99,
                width: None,
                height: None,
            },
        ];
        assert_eq!(choose_preview(&unknown).unwrap().len, 99);
    }

    #[test]
    fn seek_for_is_ten_percent() {
        assert_eq!(seek_for(Some(60.0)), 6.0);
        assert_eq!(seek_for(None), 1.0);
        assert_eq!(seek_for(Some(0.5)), 0.0);
        assert_eq!(seek_for(Some(f64::NAN)), 1.0);
    }

    #[test]
    fn ffmpeg_args_shape() {
        let a = ffmpeg_args(Path::new("/m/a.mp4"), 6.0, Some(320));
        let s: Vec<String> = a.iter().map(|x| x.to_string_lossy().into_owned()).collect();
        let at = s.iter().position(|x| x == "-ss").unwrap();
        assert_eq!(s[at + 1], "6");
        assert_eq!(s[s.iter().position(|x| x == "-i").unwrap() + 1], "/m/a.mp4");
        assert!(s.contains(&"image2pipe".to_string()));
        let vf = s.iter().position(|x| x == "-vf").unwrap();
        assert_eq!(
            s[vf + 1],
            "scale='min(320,iw)':'min(320,ih)':force_original_aspect_ratio=decrease"
        );
        assert_eq!(s.last().unwrap(), "-");
    }

    #[test]
    fn ffmpeg_args_without_max_edge_do_not_scale() {
        let a = ffmpeg_args(Path::new("/m/a.heic"), 0.0, None);
        let s: Vec<String> = a.iter().map(|x| x.to_string_lossy().into_owned()).collect();
        assert!(!s.contains(&"-vf".to_string()), "{s:?}");
        assert_eq!(s[s.iter().position(|x| x == "-q:v").unwrap() + 1], "2");
        assert_eq!(s.last().unwrap(), "-");
    }

    #[test]
    fn largest_preview_prefers_area() {
        let refs = [p(160, 120), p(6000, 4000), p(640, 424)];
        let c = largest_preview(&refs).unwrap();
        assert_eq!((c.width, c.height), (Some(6000), Some(4000)));
        // same area: the longer one wins
        let mut a = p(100, 100);
        let mut b = p(100, 100);
        a.len = 5;
        b.len = 9;
        assert_eq!(largest_preview(&[a, b]).unwrap().len, 9);
        assert!(largest_preview(&[]).is_none());
    }

    #[test]
    fn raw_previews_from_tiff_and_cr3() {
        let d = tempfile::tempdir().unwrap();
        let nef = d.path().join("a.nef");
        std::fs::write(&nef, raw_file_with_previews(RawKind::Nef, &[(160, 120), (640, 424)])).unwrap();
        let refs = raw_previews(&nef, "nef").unwrap();
        assert_eq!(refs.len(), 2);
        let cr3 = d.path().join("a.cr3");
        std::fs::write(&cr3, cr3_with_prvw(1620, 1080)).unwrap();
        let refs = raw_previews(&cr3, "cr3").unwrap();
        assert_eq!((refs[0].width, refs[0].height), (Some(1620), Some(1080)));
        assert!(raw_previews(&d.path().join("missing.nef"), "nef").is_err());
    }
}
