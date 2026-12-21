pub mod containers;
pub mod ffprobe;
pub mod iptc;
pub mod jpeg;
pub mod normalize;
pub mod reader;
pub mod tiff;
pub mod tool;
pub mod xmp;

use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};

use crate::model::{Extracted, FileKind, RawTag, TagNs, is_raw_video_ext};
pub use ffprobe::Tools;
use iptc::Iim;
use jpeg::JpegSegments;
use reader::{BoundedReader, MAX_META_READ, MAX_XMP_READ, read_exact_at};
use tiff::TiffResult;

/// Version of the extraction logic. Stored per file (`file.meta_version`); raise it whenever extraction or
/// normalization changes in a way that makes old results worth recomputing: the next scan re-queues all files
/// extracted by an older version.
pub const EXTRACTOR_VERSION: i64 = 3;

/// Longest tag key stored (bytes, cut at a UTF-8 boundary). Together with the 1024-byte value cap this keeps a
/// `tag(ns, key, val_text)` index entry far below PostgreSQL's btree row limit (~2.7 KB).
pub const MAX_TAG_KEY: usize = 256;
/// Longest tag value stored (bytes); the parsers already cap their values, this is the central safety net.
pub const MAX_TAG_VALUE: usize = 1024;

/// Prefix of per-file error messages that describe an I/O-class failure (stat/open/read failed: share gone,
/// permission, network error) rather than unparseable content. Such errors are transient: the next successful
/// scan re-queues these files (see `Store::requeue_stale`).
pub const IO_ERROR_PREFIX: &str = "io: ";

/// Per-file error stored when the file no longer exists at extraction time. Transient when the whole share was
/// briefly unavailable, so `Store::requeue_stale` re-queues such rows.
pub const VANISHED_ERROR: &str = "file vanished";

/// True for an I/O-class failure: a `ToolTimeout`, or an `io::Error` in the chain whose kind is not a content /
/// read-limit kind (NotFound counts: the file is gone or the share unreachable). Callers decide what NotFound means.
pub fn is_io_class(e: &anyhow::Error) -> bool {
    use std::io::ErrorKind as K;
    e.chain().any(|c| c.is::<tool::ToolTimeout>())
        || e.chain()
            .find_map(|c| c.downcast_ref::<std::io::Error>())
            .map(std::io::Error::kind)
            .is_some_and(|k| {
                !matches!(
                    k,
                    K::UnexpectedEof | K::InvalidData | K::InvalidInput | K::Other | K::Unsupported
                )
            })
}

/// Read budget for containers that may jump to an XMP/Exif payload (TIFF family, ISO-BMFF).
const MAX_JUMP_READ: u64 = MAX_META_READ + MAX_XMP_READ;

/// Metadata sources collected from one file before normalization.
#[derive(Default)]
struct Sources {
    exif: Vec<RawTag>,
    thumb: Option<Vec<u8>>,
    xmp: Option<String>,
    irb: Option<Vec<u8>>,
    iim_raw: Option<Vec<u8>>,
    /// Full-resolution size of TIFF-based RAWs (see `TiffResult::raw_dims`).
    raw_dims: Option<(u32, u32)>,
    /// Errors of sub-parsers; only fatal when nothing at all could be parsed.
    failures: Vec<anyhow::Error>,
    parsed_any: bool,
}

impl Sources {
    fn add_tiff(&mut self, res: TiffResult) {
        self.parsed_any = true;
        self.exif.extend(res.tags);
        self.thumb = self.thumb.take().or(res.thumb);
        self.xmp = self.xmp.take().or(res.xmp);
        self.iim_raw = self.iim_raw.take().or(res.iptc);
        self.raw_dims = larger(self.raw_dims, res.raw_dims);
    }

    fn add_segments(&mut self, seg: JpegSegments) {
        // CR3 stores CMT1 in `exif` and CMT2.. in `exif_extra`; JPEG/PNG/WebP/HEIC only fill `exif`.
        for blob in seg.exif.into_iter().chain(seg.exif_extra) {
            match tiff::parse_tiff_blob(blob) {
                Ok(res) => self.add_tiff(res),
                Err(e) => self.failures.push(e.context("exif")),
            }
        }
        if seg.xmp.is_some() {
            self.xmp = seg.xmp;
        }
        self.irb = self.irb.take().or(seg.irb);
    }
}

fn area(d: Option<(u32, u32)>) -> u64 {
    d.map_or(0, |(w, h)| u64::from(w) * u64::from(h))
}

/// The larger (by pixel area) of two optional sizes.
fn larger(a: Option<(u32, u32)>, b: Option<(u32, u32)>) -> Option<(u32, u32)> {
    if area(b) > area(a) { b } else { a }
}

fn ext_of(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn file_tag(key: &str, text: String, num: Option<f64>) -> RawTag {
    RawTag {
        ns: TagNs::File,
        key: key.to_string(),
        val_text: text,
        val_num: num,
    }
}

/// RAF: the metadata lives in an embedded JPEG whose offset/length are stored at bytes 84/88 (big endian).
fn read_raf(f: &mut File, file_len: u64) -> Result<JpegSegments> {
    let head = read_exact_at(f, 0, 92.min(file_len as usize))?;
    if head.len() < 92 || !head.starts_with(b"FUJIFILMCCD-RAW") {
        bail!("not a RAF file");
    }
    let be = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as u64;
    let (off, len) = (be(84), be(88));
    if off < 92 || off >= file_len {
        bail!("invalid RAF JPEG offset");
    }
    let take = len.min(file_len - off).min(MAX_META_READ) as usize;
    let bytes = read_exact_at(f, off, take)?;
    jpeg::read_jpeg_segments(&mut Cursor::new(bytes))
}

/// Extracts everything deepdive knows about one file.
///
/// Error policy: `Err` only if the file cannot be opened/read, the container itself is unreadable (e.g. a JPEG
/// without SOI), or sub-parsers failed and nothing at all could be parsed. A failing sub-parser (broken XMP, IPTC or
/// EXIF block) never discards what other sources delivered. Videos never fail because of their metadata: container
/// and ffprobe problems only leave fields empty (ffprobe failures are recorded as `File` tag `ffprobe_error`),
/// except an ffprobe timeout, which is returned as an error (`ToolTimeout`, I/O-class) so the file is retried.
/// Order: EXIF normalization, IPTC/XMP merge, ffprobe (fills only what is still missing).
pub fn extract_file(path: &Path, kind: FileKind, tools: &Tools) -> Result<Extracted> {
    let md = std::fs::metadata(path).with_context(|| format!("cannot stat {}", path.display()))?;
    let mut f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let file_len = md.len();
    let ext = ext_of(path);

    let mut ex = Extracted::default();
    ex.tags
        .push(file_tag("size", file_len.to_string(), Some(file_len as f64)));
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    if let Some(m) = mtime {
        ex.tags.push(file_tag("mtime", m.to_string(), Some(m as f64)));
    }
    ex.tags.push(file_tag("ext", ext.clone(), None));

    let mut src = Sources::default();
    match kind {
        FileKind::Image => read_image(&mut f, &ext, file_len, &mut src)?,
        FileKind::Video => {
            if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "3gp") {
                let mut r = BoundedReader::new(&mut f, MAX_JUMP_READ);
                if let Ok(seg) = containers::read_isobmff(&mut r, file_len) {
                    src.xmp = seg.xmp;
                }
            }
        }
    }
    merge_sources(src, kind, &mut ex)?;

    // video RAW (braw, r3d, ...): ffprobe cannot read it, the file keeps its file data only
    if kind == FileKind::Video && !is_raw_video_ext(&ext) && tools.ffprobe.is_some() {
        let res = ffprobe::run_ffprobe(tools, path).and_then(|json| ffprobe::parse_ffprobe_json(&json, &mut ex));
        if let Err(e) = res {
            // a timeout is I/O-class (stalled share): surface it so the file is retried, not stored as "done"
            if e.chain().any(|c| c.is::<tool::ToolTimeout>()) {
                return Err(e);
            }
            let msg = format!("{e:#}");
            ex.tags
                .push(file_tag("ffprobe_error", msg.chars().take(500).collect(), None));
        }
    }
    sanitize(&mut ex);
    Ok(ex)
}

/// The metadata of JPEG bytes in memory, read and merged exactly like [`extract_file`] reads a `.jpg` (same read
/// limit), without the file data tags and without the thumbnail.
pub(crate) fn extract_jpeg_bytes(data: &[u8]) -> Result<Extracted> {
    let mut src = Sources::default();
    let mut r = BoundedReader::new(Cursor::new(data), MAX_META_READ);
    src.add_segments(jpeg::read_jpeg_segments(&mut r)?);
    let mut ex = Extracted::default();
    merge_sources(src, FileKind::Image, &mut ex)?;
    ex.thumb = None;
    sanitize(&mut ex);
    Ok(ex)
}

/// Parses XMP and IPTC of `src` and merges all sources into `ex` (EXIF normalization, IPTC/XMP merge, date
/// fallback, raw tags). Errors only for an image whose sources all failed to parse.
fn merge_sources(mut src: Sources, kind: FileKind, ex: &mut Extracted) -> Result<()> {
    let mut xmp_tags = Vec::new();
    let mut xmp_starts = xmp::ItemStarts::new();
    if let Some(x) = &src.xmp {
        match xmp::parse_xmp_items(x) {
            Ok((t, s)) => {
                src.parsed_any = true;
                xmp_tags = t;
                xmp_starts = s;
            }
            Err(e) => src.failures.push(e.context("xmp")),
        }
    }
    let iim: Option<Iim> = match (&src.irb, &src.iim_raw) {
        (Some(irb), _) => match iptc::parse_irb(irb) {
            Ok(i) => Some(i),
            Err(e) => {
                src.failures.push(e.context("iptc"));
                None
            }
        },
        (None, Some(raw)) => Some(Iim {
            tags: iptc::parse_iim(raw),
            digest_matches: None,
        }),
        _ => None,
    };
    if iim.is_some() {
        src.parsed_any = true;
    }
    if kind == FileKind::Image
        && !src.parsed_any
        && let Some(e) = src.failures.pop()
    {
        return Err(e);
    }

    normalize::normalize_exif(&src.exif, &mut ex.meta);
    // RAW: IFD0 (and often the Exif pixel dimensions) describe a reduced preview; the full-resolution IFD wins.
    let exif_dims = ex.meta.width.zip(ex.meta.height);
    if let Some((w, h)) = src.raw_dims
        && area(Some((w, h))) > area(exif_dims)
    {
        (ex.meta.width, ex.meta.height) = (Some(w), Some(h));
    }
    normalize::apply_iptc_xmp_items(iim.as_ref(), &xmp_tags, &xmp_starts, ex);
    normalize::apply_date_fallback(iim.as_ref(), &xmp_tags, &mut ex.meta);
    ex.thumb = src.thumb;
    ex.tags.extend(src.exif);
    if let Some(i) = iim {
        ex.tags.extend(i.tags);
    }
    ex.tags.extend(xmp_tags);
    Ok(())
}

/// Removes NUL characters from every text value (PostgreSQL rejects them in `text`; IIM, TIFF ASCII and container
/// strings can carry them), drops list entries and meta fields that end up empty, and caps tag keys
/// (`MAX_TAG_KEY`) and values (`MAX_TAG_VALUE`) at a UTF-8 boundary.
pub(crate) fn sanitize(ex: &mut Extracted) {
    fn clean(s: &mut String) {
        if s.contains('\0') {
            s.retain(|c| c != '\0');
        }
    }
    let m = &mut ex.meta;
    for field in [
        &mut m.taken_at,
        &mut m.make,
        &mut m.model,
        &mut m.lens,
        &mut m.video_codec,
        &mut m.title,
        &mut m.headline,
        &mut m.description,
        &mut m.creator,
        &mut m.creator_title,
        &mut m.copyright,
        &mut m.credit,
        &mut m.source,
        &mut m.category,
        &mut m.instructions,
        &mut m.job_id,
        &mut m.iptc_created,
        &mut m.sublocation,
        &mut m.city,
        &mut m.region,
        &mut m.country,
        &mut m.country_code,
        &mut m.event,
        &mut m.description_writer,
        &mut m.usage_terms,
        &mut m.copyright_owner,
        &mut m.creator_contact,
        &mut m.genre,
        &mut m.scene_codes,
        &mut m.subject_codes,
        &mut m.organisations,
        &mut m.location_shown,
        &mut m.location_created,
        &mut m.digital_source_type,
        &mut m.model_release,
        &mut m.property_release,
    ] {
        if let Some(s) = field {
            clean(s);
            if s.is_empty() {
                *field = None;
            }
        }
    }
    for list in [&mut ex.keywords, &mut ex.persons, &mut ex.categories] {
        list.iter_mut().for_each(clean);
        list.retain(|s| !s.is_empty());
    }
    for t in &mut ex.tags {
        clean(&mut t.key);
        clean(&mut t.val_text);
        tiff::truncate_utf8(&mut t.key, MAX_TAG_KEY);
        tiff::truncate_utf8(&mut t.val_text, MAX_TAG_VALUE);
    }
}

fn read_image(f: &mut File, ext: &str, file_len: u64, src: &mut Sources) -> Result<()> {
    match ext {
        "jpg" | "jpeg" => {
            let mut r = BoundedReader::new(&mut *f, MAX_META_READ);
            src.add_segments(jpeg::read_jpeg_segments(&mut r)?);
        }
        "png" => {
            let mut r = BoundedReader::new(&mut *f, MAX_META_READ);
            src.add_segments(containers::read_png(&mut r)?);
        }
        "webp" => {
            let mut r = BoundedReader::new(&mut *f, MAX_META_READ);
            src.add_segments(containers::read_webp(&mut r)?);
        }
        "heic" | "heif" | "avif" | "cr3" => {
            let mut r = BoundedReader::new(&mut *f, MAX_JUMP_READ);
            src.add_segments(containers::read_isobmff(&mut r, file_len)?);
        }
        "tif" | "tiff" | "dng" | "cr2" | "nef" | "arw" | "sr2" | "srf" | "orf" | "rw2" | "srw" | "pef" => {
            let mut r = BoundedReader::new(&mut *f, MAX_JUMP_READ);
            src.add_tiff(tiff::read_tiff_file(&mut r, file_len)?);
        }
        "raf" => src.add_segments(read_raf(f, file_len)?),
        // gif and unknown extensions: file data only
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::model::TagNs;
    use deepdive_testkit::{
        ExifSpec, RawKind, cr3, heic_with_exif, iptc_iim, jpeg, mp4_with_xmp, photoshop_irb, png_with_exif, raw_file,
        tiff_blob, tiff_file, tiny_jpeg, webp, xmp_packet,
    };
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn no_tools() -> Tools {
        Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(1),
        }
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn spec() -> ExifSpec {
        ExifSpec {
            make: Some("Canon".into()),
            model: Some("EOS R5".into()),
            datetime_original: Some("2024:05:12 18:31:07".into()),
            thumbnail: Some(tiny_jpeg()),
            ..Default::default()
        }
    }

    fn kw_xmp(kw: &str) -> String {
        xmp_packet(&format!(
            "<dc:subject><rdf:Bag><rdf:li>{kw}</rdf:li></rdf:Bag></dc:subject>"
        ))
    }

    fn has_file_tag(ex: &Extracted, key: &str) -> bool {
        ex.tags.iter().any(|t| t.ns == TagNs::File && t.key == key)
    }

    #[test]
    fn extract_jpeg_end_to_end() {
        let d = tempfile::tempdir().unwrap();
        let iim = iptc_iim(&[(2, 25, b"beach")]);
        let bytes = jpeg(
            Some(&tiff_blob(&spec())),
            Some(&photoshop_irb(&iim, None)),
            Some(&kw_xmp("sunset")),
            1_000_000,
        );
        let p = write(&d, "a.JPG", &bytes);
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
        assert!(ex.meta.make.is_some());
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2024-05-12T18:31:07"));
        assert_eq!(ex.keywords, vec!["sunset".to_string()]);
        assert!(ex.thumb.is_some());
        assert!(ex.tags.iter().any(|t| t.ns == TagNs::Exif && t.key == "Model"));
        assert!(ex.tags.iter().any(|t| t.ns == TagNs::Iptc));
        assert!(ex.tags.iter().any(|t| t.ns == TagNs::Xmp));
        let size = ex.tags.iter().find(|t| t.ns == TagNs::File && t.key == "size").unwrap();
        assert_eq!(size.val_num, Some(bytes.len() as f64));
        assert!(has_file_tag(&ex, "mtime"));
        let e = ex.tags.iter().find(|t| t.ns == TagNs::File && t.key == "ext").unwrap();
        assert_eq!(e.val_text, "jpg");
    }

    #[test]
    fn date_only_in_xmp_or_iim_gives_taken_at() {
        let d = tempfile::tempdir().unwrap();
        let x = xmp_packet("<photoshop:DateCreated>2021-07-04T10:11:12+02:00</photoshop:DateCreated>");
        let p = write(&d, "x.jpg", &jpeg(None, None, Some(&x), 10));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2021-07-04T10:11:12"));
        assert_eq!(ex.meta.taken_utc, Some(1625386272));

        let iim = iptc_iim(&[(2, 55, b"20200315"), (2, 60, b"101112")]);
        let p = write(&d, "i.jpg", &jpeg(None, Some(&photoshop_irb(&iim, None)), None, 10));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2020-03-15T10:11:12"));
        assert_eq!(ex.meta.taken_utc, None);
    }

    /// Every text value of `ex` (meta fields, keywords, persons, categories, tag keys and values).
    fn all_text(ex: &Extracted) -> Vec<String> {
        let m = &ex.meta;
        let mut v: Vec<String> = [
            &m.taken_at,
            &m.make,
            &m.model,
            &m.lens,
            &m.video_codec,
            &m.title,
            &m.headline,
            &m.description,
            &m.creator,
            &m.creator_title,
            &m.copyright,
            &m.credit,
            &m.source,
            &m.category,
            &m.instructions,
            &m.job_id,
            &m.iptc_created,
            &m.sublocation,
            &m.city,
            &m.region,
            &m.country,
            &m.country_code,
            &m.event,
            &m.description_writer,
            &m.usage_terms,
            &m.copyright_owner,
            &m.creator_contact,
            &m.genre,
            &m.scene_codes,
            &m.subject_codes,
            &m.organisations,
            &m.location_shown,
            &m.location_created,
            &m.digital_source_type,
            &m.model_release,
            &m.property_release,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
        v.extend(ex.keywords.iter().chain(&ex.persons).chain(&ex.categories).cloned());
        v.extend(ex.tags.iter().flat_map(|t| [t.key.clone(), t.val_text.clone()]));
        v
    }

    #[test]
    fn nul_bytes_never_reach_the_extracted_text() {
        let d = tempfile::tempdir().unwrap();
        // IIM values are taken byte by byte: keyword, headline, city, by-line and category with NULs
        let iim = iptc_iim(&[
            (2, 25, b"a\0b"),
            (2, 25, b"\0"),
            (2, 105, b"Head\0line"),
            (2, 90, b"Rom\0"),
            (2, 80, b"\0Anna"),
            (2, 15, b"cat\0"),
            (2, 122, b"Wri\0ter"),
            (2, 4, b"gen\0"),
            (2, 12, b"\0code"),
        ]);
        let p = write(&d, "n.jpg", &jpeg(None, Some(&photoshop_irb(&iim, None)), None, 10));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        let bad: Vec<String> = all_text(&ex).into_iter().filter(|s| s.contains('\0')).collect();
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(ex.meta.description_writer.as_deref(), Some("Writer"));
        assert_eq!(ex.meta.genre.as_deref(), Some("gen"));
        assert_eq!(ex.meta.subject_codes.as_deref(), Some("code"));
        assert!(ex.keywords.contains(&"ab".to_string()), "{:?}", ex.keywords);
        assert!(!ex.keywords.iter().any(|k| k.is_empty()), "{:?}", ex.keywords);
    }

    #[test]
    fn sanitize_strips_nul_everywhere_and_caps_tag_keys() {
        let mut ex = Extracted::default();
        ex.meta.title = Some("T\0itle".into());
        ex.meta.city = Some("\0".into());
        ex.meta.event = Some("e\0".into());
        ex.keywords = vec!["a\0b".into(), "\0".into()];
        ex.persons = vec!["\0Anna".into()];
        ex.categories = vec!["c\0".into()];
        ex.tags = vec![RawTag {
            ns: TagNs::Xmp,
            key: format!("k\0{}", "é".repeat(400)),
            val_text: format!("v\0{}", "x".repeat(2000)),
            val_num: None,
        }];
        sanitize(&mut ex);
        assert!(all_text(&ex).iter().all(|s| !s.contains('\0')));
        assert_eq!(ex.meta.title.as_deref(), Some("Title"));
        assert_eq!(ex.meta.city, None, "empty after stripping");
        assert_eq!(ex.meta.event.as_deref(), Some("e"));
        assert_eq!(ex.keywords, vec!["ab"]);
        assert_eq!(ex.persons, vec!["Anna"]);
        assert_eq!(ex.categories, vec!["c"]);
        let t = &ex.tags[0];
        assert!(
            t.key.len() <= MAX_TAG_KEY && t.key.len() >= MAX_TAG_KEY - 1,
            "{}",
            t.key.len()
        );
        assert!(t.key.starts_with("ké"));
        assert_eq!(t.val_text.len(), MAX_TAG_VALUE);
    }

    #[test]
    fn long_tag_keys_from_xmp_are_capped() {
        let d = tempfile::tempdir().unwrap();
        let long = "k".repeat(1700);
        let x = xmp_packet(&format!(
            "<rdf:Description xmlns:z=\"http://z/\"><z:{long}>v</z:{long}></rdf:Description>"
        ));
        let p = write(&d, "k.jpg", &jpeg(None, None, Some(&x), 10));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert!(ex.tags.iter().all(|t| t.key.len() <= MAX_TAG_KEY));
    }

    #[test]
    fn extract_jpeg_iim_only_without_xmp() {
        let d = tempfile::tempdir().unwrap();
        let iim = iptc_iim(&[(2, 25, b"beach")]);
        let p = write(&d, "a.jpg", &jpeg(None, Some(&photoshop_irb(&iim, None)), None, 10));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.keywords, vec!["beach".to_string()]);
    }

    #[test]
    fn extract_jpeg_with_broken_xmp_keeps_exif() {
        let d = tempfile::tempdir().unwrap();
        let bytes = jpeg(
            Some(&tiff_blob(&spec())),
            None,
            Some("<x:xmpmeta><rdf:RDF><unclosed"),
            100,
        );
        let p = write(&d, "a.jpg", &bytes);
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
    }

    #[test]
    fn extract_jpeg_only_broken_xmp_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "a.jpg", &jpeg(None, None, Some("<x:xmpmeta><unclosed"), 100));
        assert!(extract_file(&p, FileKind::Image, &no_tools()).is_err());
    }

    #[test]
    fn extract_garbage_jpeg_is_error_and_empty_jpeg_ok() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "bad.jpg", b"this is not a jpeg at all");
        assert!(extract_file(&p, FileKind::Image, &no_tools()).is_err());
        let p = write(&d, "plain.jpg", &jpeg(None, None, None, 100));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert!(has_file_tag(&ex, "size"));
    }

    #[test]
    fn extract_png_webp_heic() {
        let d = tempfile::tempdir().unwrap();
        let t = tiff_blob(&spec());
        for (name, bytes) in [
            ("a.png", png_with_exif(&t, 100_000)),
            ("a.webp", webp(Some(&t), Some(&kw_xmp("w")), 100_000)),
            ("a.heic", heic_with_exif(&t, 100_000)),
        ] {
            let p = write(&d, name, &bytes);
            let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
            assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"), "{name}");
        }
    }

    #[test]
    fn extract_cr3_merges_cmt1_and_cmt2() {
        let d = tempfile::tempdir().unwrap();
        let cmt1 = tiff_blob(&ExifSpec {
            make: Some("Canon".into()),
            model: Some("EOS R5".into()),
            ..Default::default()
        });
        let cmt2 = tiff_blob(&ExifSpec {
            iso: Some(400),
            datetime_original: Some("2024:05:12 18:31:07".into()),
            ..Default::default()
        });
        let p = write(&d, "a.cr3", &cr3(&cmt1, &cmt2, 1000));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
        assert_eq!(ex.meta.iso, Some(400));
    }

    #[test]
    fn extract_tiff_and_raw() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "a.tif", &tiff_file(&spec(), 500_000));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
        let p = write(&d, "a.nef", &raw_file(RawKind::Nef, &spec(), 0x180000, 0x200000));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
    }

    #[test]
    fn raw_dimensions_come_from_the_full_resolution_ifd() {
        let d = tempfile::tempdir().unwrap();
        // IFD0 of NEF/ARW/DNG is a reduced image; the size lives in the NewSubfileType 0 IFD (DNG: DefaultCropSize)
        let reduced = ExifSpec {
            width: Some(160),
            height: Some(120),
            ..spec()
        };
        for (kind, ext, s, dims) in [
            (RawKind::Nef, "nef", spec(), (4000, 3000)),
            (RawKind::Nef, "nef", reduced.clone(), (4000, 3000)),
            (RawKind::Arw, "arw", reduced, (6000, 4000)),
            (RawKind::Dng, "dng", spec(), (5976, 3984)),
            (RawKind::Cr2, "cr2", spec(), (5184, 3456)),
        ] {
            let p = write(&d, &format!("a.{ext}"), &raw_file(kind, &s, 0x180000, 0x200000));
            let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
            assert_eq!(
                (ex.meta.width, ex.meta.height),
                (Some(dims.0), Some(dims.1)),
                "{kind:?}"
            );
        }
        // plain TIFF keeps its own size
        let s = ExifSpec {
            width: Some(800),
            height: Some(600),
            ..spec()
        };
        let p = write(&d, "b.tif", &tiff_file(&s, 1000));
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!((ex.meta.width, ex.meta.height), (Some(800), Some(600)));
    }

    #[test]
    fn extract_raf_uses_embedded_jpeg() {
        let d = tempfile::tempdir().unwrap();
        let jpg = jpeg(Some(&tiff_blob(&spec())), None, None, 1000);
        let mut raf = b"FUJIFILMCCD-RAW 0201FF129502".to_vec();
        raf.resize(84, 0);
        raf.extend(148u32.to_be_bytes());
        raf.extend((jpg.len() as u32).to_be_bytes());
        raf.resize(148, 0);
        raf.extend(&jpg);
        raf.resize(raf.len() + 100_000, 0);
        let p = write(&d, "a.raf", &raf);
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert_eq!(ex.meta.model.as_deref(), Some("EOS R5"));
    }

    #[test]
    fn extract_gif_and_unknown_ext_only_file_data() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "a.gif", b"GIF89a\x01\x00\x01\x00");
        let ex = extract_file(&p, FileKind::Image, &no_tools()).unwrap();
        assert!(has_file_tag(&ex, "size") && ex.tags.len() == 3);
        let p = write(&d, "a.xyz", b"data");
        assert!(extract_file(&p, FileKind::Image, &no_tools()).is_ok());
    }

    #[test]
    fn extract_video_without_ffprobe_still_ok() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "v.mp4", &mp4_with_xmp(&kw_xmp("holiday"), 100_000, false));
        let ex = extract_file(&p, FileKind::Video, &no_tools()).unwrap();
        assert_eq!(ex.keywords, vec!["holiday".to_string()]);
        assert_eq!(ex.meta.video_codec, None);
    }

    #[test]
    fn extract_video_with_failing_ffprobe_still_ok() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "v.mkv", b"garbage");
        let t = Tools {
            ffprobe: Some(PathBuf::from("definitely/not/ffprobe")),
            ffmpeg: None,
            timeout: Duration::from_secs(1),
        };
        let ex = extract_file(&p, FileKind::Video, &t).unwrap();
        assert!(has_file_tag(&ex, "ffprobe_error"));
    }

    #[test]
    fn extract_video_raw_does_not_call_ffprobe() {
        let d = tempfile::tempdir().unwrap();
        let t = Tools {
            ffprobe: Some(PathBuf::from("definitely/not/ffprobe")),
            ffmpeg: None,
            timeout: Duration::from_secs(1),
        };
        // a failing ffprobe would leave an `ffprobe_error` tag (see the test above)
        let p = write(&d, "a.braw", b"any bytes");
        let ex = extract_file(&p, FileKind::Video, &t).unwrap();
        assert!(!has_file_tag(&ex, "ffprobe_error"));
        assert!(has_file_tag(&ex, "size"));
    }

    #[cfg(any(windows, unix))]
    #[test]
    fn extract_video_with_ffprobe_timeout_is_error() {
        let d = tempfile::tempdir().unwrap();
        let p = write(&d, "v.mkv", b"garbage");
        #[cfg(windows)]
        let (script, body) = ("fake.bat", "@echo off\r\nping -n 30 127.0.0.1 >nul 2>nul\r\n");
        #[cfg(unix)]
        let (script, body) = ("slow.sh", "#!/bin/sh\nsleep 30\n");
        let exe = write(&d, script, body.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let t = Tools {
            ffprobe: Some(exe),
            ffmpeg: None,
            timeout: Duration::from_millis(300),
        };
        let err = extract_file(&p, FileKind::Video, &t).unwrap_err();
        assert!(err.chain().any(|c| c.is::<tool::ToolTimeout>()), "{err:#}");
    }

    #[test]
    fn extract_missing_file_is_error() {
        assert!(
            extract_file(
                Path::new("does/not/exist.jpg"),
                FileKind::Image,
                &Tools::detect(&Config::default())
            )
            .is_err()
        );
    }
}
