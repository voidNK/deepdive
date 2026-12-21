use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::Config;

pub type SpaceId = i64;
pub type RootId = i64;
pub type FileId = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Image,
    Video,
}

impl FileKind {
    /// Text form used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            FileKind::Image => "image",
            FileKind::Video => "video",
        }
    }
}

impl FromStr for FileKind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "image" => Ok(FileKind::Image),
            "video" => Ok(FileKind::Video),
            _ => anyhow::bail!("unknown file kind {s:?}"),
        }
    }
}

/// Where a stored thumbnail came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbSource {
    Embedded,
    Preview,
    Decoded,
    Ffmpeg,
}

impl ThumbSource {
    /// Text form used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            ThumbSource::Embedded => "embedded",
            ThumbSource::Preview => "preview",
            ThumbSource::Decoded => "decoded",
            ThumbSource::Ffmpeg => "ffmpeg",
        }
    }
}

impl FromStr for ThumbSource {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "embedded" => Ok(ThumbSource::Embedded),
            "preview" => Ok(ThumbSource::Preview),
            "decoded" => Ok(ThumbSource::Decoded),
            "ffmpeg" => Ok(ThumbSource::Ffmpeg),
            _ => anyhow::bail!("unknown thumbnail source {s:?}"),
        }
    }
}

/// A stored JPEG thumbnail.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumb {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub source: ThumbSource,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Space {
    pub id: SpaceId,
    pub name: String,
    pub color: Option<String>,
    pub folders: Vec<SpaceFolder>,
}

/// `sub_path` "" = whole root.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceFolder {
    pub root_id: RootId,
    pub sub_path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootStatus {
    Online,
    Offline,
    Indexing,
    Incomplete,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Root {
    pub id: RootId,
    pub uuid: String,
    pub path: String,
    pub label: String,
    pub status: RootStatus,
    pub last_scan_at: Option<i64>,
    pub file_count: u64,
}

/// Colour marker of a file (keys 6, 7, 8, 9, 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkColor {
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

impl MarkColor {
    /// In the order of the keys 6, 7, 8, 9, 0.
    pub const ALL: [MarkColor; 5] = [
        MarkColor::Red,
        MarkColor::Yellow,
        MarkColor::Green,
        MarkColor::Blue,
        MarkColor::Purple,
    ];

    /// Text form used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            MarkColor::Red => "red",
            MarkColor::Yellow => "yellow",
            MarkColor::Green => "green",
            MarkColor::Blue => "blue",
            MarkColor::Purple => "purple",
        }
    }

    pub fn parse(s: &str) -> Option<MarkColor> {
        MarkColor::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

/// The user's mark on a file: stars (1..=5) and a colour, independent of each other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    pub stars: Option<u8>,
    pub color: Option<MarkColor>,
}

impl Mark {
    /// Reads the two database columns; values that are out of range or unknown count as unset.
    pub fn from_db(stars: Option<i64>, color: Option<&str>) -> Mark {
        Mark {
            stars: stars.filter(|s| (1..=5).contains(s)).map(|s| s as u8),
            color: color.and_then(MarkColor::parse),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TagNs {
    Exif,
    Iptc,
    Xmp,
    Ffprobe,
    File,
}

impl TagNs {
    /// Text form used in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            TagNs::Exif => "exif",
            TagNs::Iptc => "iptc",
            TagNs::Xmp => "xmp",
            TagNs::Ffprobe => "ffprobe",
            TagNs::File => "file",
        }
    }
}

impl FromStr for TagNs {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        match s {
            "exif" => Ok(TagNs::Exif),
            "iptc" => Ok(TagNs::Iptc),
            "xmp" => Ok(TagNs::Xmp),
            "ffprobe" => Ok(TagNs::Ffprobe),
            "file" => Ok(TagNs::File),
            _ => anyhow::bail!("unknown tag namespace {s:?}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawTag {
    pub ns: TagNs,
    pub key: String,
    pub val_text: String,
    pub val_num: Option<f64>,
}

#[derive(Default, Clone, Debug, PartialEq)]
pub struct MediaMeta {
    pub taken_at: Option<String>,
    pub taken_utc: Option<i64>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub iso: Option<u32>,
    pub f_number: Option<f64>,
    pub exposure_s: Option<f64>,
    pub focal_mm: Option<f64>,
    pub focal35_mm: Option<f64>,
    pub flash: Option<bool>,
    pub orientation: Option<u8>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_s: Option<f64>,
    pub video_codec: Option<String>,
    pub fps: Option<f64>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub alt: Option<f64>,
    pub direction: Option<f64>,
    pub title: Option<String>,
    pub headline: Option<String>,
    pub description: Option<String>,
    pub creator: Option<String>,
    pub creator_title: Option<String>,
    pub copyright: Option<String>,
    pub credit: Option<String>,
    pub source: Option<String>,
    pub category: Option<String>,
    pub instructions: Option<String>,
    pub job_id: Option<String>,
    pub urgency: Option<u8>,
    pub iptc_created: Option<String>,
    pub rating: Option<u8>,
    pub sublocation: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub event: Option<String>,
    pub description_writer: Option<String>,
    pub usage_terms: Option<String>,
    pub copyright_owner: Option<String>,
    pub creator_contact: Option<String>,
    pub genre: Option<String>,
    pub scene_codes: Option<String>,
    pub subject_codes: Option<String>,
    pub organisations: Option<String>,
    pub location_shown: Option<String>,
    pub location_created: Option<String>,
    pub digital_source_type: Option<String>,
    pub model_release: Option<String>,
    pub property_release: Option<String>,
}

#[derive(Default, Clone, Debug)]
pub struct Extracted {
    pub meta: MediaMeta,
    pub tags: Vec<RawTag>,
    pub keywords: Vec<String>,
    pub persons: Vec<String>,
    pub categories: Vec<String>,
    pub thumb: Option<Vec<u8>>,
}

/// Still-image RAW formats (lowercase extensions).
pub const RAW_IMAGE_EXTS: [&str; 12] = [
    "dng", "cr2", "cr3", "nef", "arw", "sr2", "srf", "orf", "rw2", "raf", "srw", "pef",
];
/// Video RAW formats: neither ffprobe nor ffmpeg can read them, so they are indexed by file data only.
pub const RAW_VIDEO_EXTS: [&str; 4] = ["braw", "r3d", "crm", "ari"];

/// True for RAW photo and video extensions (case-insensitive, without leading dot).
pub fn is_raw_ext(ext: &str) -> bool {
    RAW_IMAGE_EXTS
        .iter()
        .chain(RAW_VIDEO_EXTS.iter())
        .any(|e| e.eq_ignore_ascii_case(ext))
}

/// True for video RAW extensions (case-insensitive).
pub fn is_raw_video_ext(ext: &str) -> bool {
    RAW_VIDEO_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

/// File kind by extension (case-insensitive, without leading dot).
pub fn kind_for_ext(ext: &str, cfg: &Config) -> Option<FileKind> {
    let ext = ext.to_lowercase();
    let has = |v: &[String]| v.iter().any(|e| e.eq_ignore_ascii_case(&ext));
    if has(&cfg.image_exts) {
        Some(FileKind::Image)
    } else if has(&cfg.video_exts) {
        Some(FileKind::Video)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn kind_by_extension_case_insensitive() {
        let c = Config::default();
        assert_eq!(kind_for_ext("JPG", &c), Some(FileKind::Image));
        assert_eq!(kind_for_ext("mov", &c), Some(FileKind::Video));
        assert_eq!(kind_for_ext("pdf", &c), None);
    }

    #[test]
    fn raw_ext_detection() {
        for e in ["NEF", "dng", "braw", "R3D"] {
            assert!(is_raw_ext(e), "{e}");
        }
        for e in ["jpg", "mov", "tif", ""] {
            assert!(!is_raw_ext(e), "{e}");
        }
        assert!(is_raw_video_ext("BRAW") && !is_raw_video_ext("nef"));
    }

    #[test]
    fn kind_and_ns_text_roundtrip() {
        for k in [FileKind::Image, FileKind::Video] {
            assert_eq!(k.as_str().parse::<FileKind>().unwrap(), k);
        }
        for n in [TagNs::Exif, TagNs::Iptc, TagNs::Xmp, TagNs::Ffprobe, TagNs::File] {
            assert_eq!(n.as_str().parse::<TagNs>().unwrap(), n);
        }
        assert!("bogus".parse::<FileKind>().is_err());
        assert!("bogus".parse::<TagNs>().is_err());
        assert_eq!(
            (FileKind::Video.as_str(), TagNs::Ffprobe.as_str()),
            ("video", "ffprobe")
        );
    }
}
