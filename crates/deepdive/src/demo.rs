//! Demo mode: a made-up index in memory (spaces, folders, files with metadata and thumbnails), built from a fixed
//! seed so that every run shows the same library. Nothing of it is ever written to disk, and the folders it names
//! do not exist.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use chrono::{DateTime, Datelike, Timelike};
use deepdive_core::i18n::Catalog;
use deepdive_core::model::{
    Extracted, FileKind, Mark, MarkColor, MediaMeta, RawTag, RootId, RootStatus, TagNs, Thumb, ThumbSource,
};
use deepdive_core::store::{FolderAdded, ScannedFile, SqliteStore, Store, ThumbResult};
use image::ExtendedColorType;
use image::codecs::jpeg::JpegEncoder;

/// Files per database call while building.
const BATCH: usize = 2_000;
/// The seed of the demo library.
const SEED: u64 = 0xDEE9_D17E_2024_0001;
/// 2019-01-01T00:00:00Z; the files are spread over the six years from here.
const START: i64 = 1_546_300_800;
const SIX_YEARS: i64 = 6 * 365 * 86_400;
/// Share of the files without a GPS position and of the videos (percent), and of the files whose extraction
/// failed (per mille).
const NO_GPS_PERCENT: u64 = 15;
const VIDEO_PERCENT: u64 = 10;
const ERROR_PER_MILLE: u64 = 4;

/// The progress callback of [`build`] counts up to this many steps (scan, metadata and thumbnails per file).
pub fn work_units(files: usize) -> usize {
    files.saturating_mul(3)
}

/// A small deterministic generator (splitmix64); no dependency, same numbers on every platform.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len() as u64) as usize]
    }
}

struct Camera {
    make: &'static str,
    model: &'static str,
    lenses: [&'static str; 2],
    hue: f32,
}

const CAMERAS: [Camera; 6] = [
    Camera {
        make: "Canon",
        model: "Canon EOS R5",
        lenses: ["RF24-70mm F2.8 L IS USM", "RF70-200mm F2.8 L IS USM"],
        hue: 8.0,
    },
    Camera {
        make: "NIKON CORPORATION",
        model: "NIKON Z 6_2",
        lenses: ["NIKKOR Z 24-70mm f/4 S", "NIKKOR Z 50mm f/1.8 S"],
        hue: 52.0,
    },
    Camera {
        make: "SONY",
        model: "ILCE-7M4",
        lenses: ["FE 24-70mm F2.8 GM", "FE 85mm F1.8"],
        hue: 140.0,
    },
    Camera {
        make: "FUJIFILM",
        model: "X-T4",
        lenses: ["XF16-55mmF2.8 R LM WR", "XF56mmF1.2 R"],
        hue: 190.0,
    },
    Camera {
        make: "Apple",
        model: "iPhone 14 Pro",
        lenses: [
            "iPhone 14 Pro back camera 6.86mm f/1.78",
            "iPhone 14 Pro back triple camera 2.22mm f/2.2",
        ],
        hue: 245.0,
    },
    Camera {
        make: "OLYMPUS CORPORATION",
        model: "E-M1MarkIII",
        lenses: ["M.Zuiko 12-40mm F2.8", "M.Zuiko 45mm F1.2"],
        hue: 300.0,
    },
];

struct City {
    city: &'static str,
    region: &'static str,
    country: &'static str,
    code: &'static str,
    lat: f64,
    lon: f64,
}

/// Eight places; Taveuni (Fiji) lies on the date line and Adak (Alaska) just east of it.
const CITIES: [City; 8] = [
    City {
        city: "Berlin",
        region: "Berlin",
        country: "Germany",
        code: "DE",
        lat: 52.52,
        lon: 13.40,
    },
    City {
        city: "Paris",
        region: "Île-de-France",
        country: "France",
        code: "FR",
        lat: 48.86,
        lon: 2.35,
    },
    City {
        city: "Lisbon",
        region: "Lisboa",
        country: "Portugal",
        code: "PT",
        lat: 38.72,
        lon: -9.14,
    },
    City {
        city: "New York",
        region: "New York",
        country: "United States",
        code: "US",
        lat: 40.71,
        lon: -74.01,
    },
    City {
        city: "Tokyo",
        region: "Tokyo",
        country: "Japan",
        code: "JP",
        lat: 35.68,
        lon: 139.69,
    },
    City {
        city: "Sydney",
        region: "New South Wales",
        country: "Australia",
        code: "AU",
        lat: -33.87,
        lon: 151.21,
    },
    City {
        city: "Taveuni",
        region: "Northern Division",
        country: "Fiji",
        code: "FJ",
        lat: -16.85,
        lon: 179.95,
    },
    City {
        city: "Adak",
        region: "Alaska",
        country: "United States",
        code: "US",
        lat: 51.87,
        lon: -176.63,
    },
];

const KEYWORDS: [&str; 24] = [
    "beach",
    "sunset",
    "mountains",
    "city",
    "architecture",
    "portrait",
    "street",
    "food",
    "nature",
    "birthday",
    "hiking",
    "museum",
    "garden",
    "lake",
    "snow",
    "night",
    "friends",
    "dog",
    "flowers",
    "forest",
    "market",
    "bridge",
    "concert",
    "boat",
];

const PERSONS: [&str; 4] = ["Anna", "Ben", "Clara", "David"];

/// Thumbnail and picture shapes: (thumbnail width, height, picture width, height).
const SHAPES: [(u32, u32, u32, u32); 4] = [
    (320, 213, 6000, 4000),
    (320, 180, 5760, 3240),
    (256, 256, 4000, 4000),
    (213, 320, 4000, 6000),
];

/// One made-up file.
struct Spec {
    /// Index of the folder in the list of roots.
    root: usize,
    scanned: ScannedFile,
    /// `Err`: the extraction "failed" (a few files, so that the error display has something to show).
    extracted: Result<Extracted, String>,
    camera: usize,
    shape: usize,
}

fn file_name(kind: FileKind, i: usize, ext: &str) -> String {
    let prefix = match kind {
        FileKind::Image => "IMG",
        FileKind::Video => "VID",
    };
    format!("{prefix}_{i:07}.{ext}")
}

/// The number of the file in its name (`IMG_0000042.jpg` is 42).
fn index_of(rel_path: &str) -> Option<usize> {
    let name = rel_path.rsplit('/').next()?;
    name.split_once('_')?.1.split_once('.')?.0.parse().ok()
}

fn spec(i: usize) -> Spec {
    let mut rng = Rng::new(SEED ^ (i as u64).wrapping_mul(0xA24B_AED4_963E_E407));
    let video = rng.below(100) < VIDEO_PERCENT;
    let kind = if video { FileKind::Video } else { FileKind::Image };
    let camera = rng.below(CAMERAS.len() as u64) as usize;
    let shape = if video { 1 } else { rng.below(4) as usize };
    let taken_utc = START + (rng.unit() * SIX_YEARS as f64) as i64;
    let dt = DateTime::from_timestamp(taken_utc, 0).unwrap_or_default().naive_utc();
    let ext = if video {
        *rng.pick(&["mp4", "mov"])
    } else {
        *rng.pick(&["jpg", "jpg", "jpg", "heic", "png"])
    };
    // some files are RAW (from the number alone, so the random stream stays as it was): a photo in twelve, a video
    // in fifteen
    let ext = match (video, i % 12, i % 15) {
        (false, 5, _) => ["nef", "dng", "cr3", "arw"][i / 12 % 4],
        (true, _, 7) => ["braw", "r3d"][i / 15 % 2],
        _ => ext,
    };
    let root = if video {
        3
    } else {
        match rng.below(10) {
            0..=4 => 0,
            5..=7 => 1,
            _ => 2,
        }
    };
    let name = file_name(kind, i, ext);
    let rel_path = format!("{}/{:02}/{name}", dt.year(), dt.month());
    let size = if video {
        20_000_000 + rng.below(900_000_000)
    } else {
        2_000_000 + rng.below(14_000_000)
    };
    let scanned = ScannedFile {
        rel_path,
        name,
        ext: ext.to_string(),
        kind,
        size,
        mtime: taken_utc,
    };
    let extracted = if rng.below(1000) < ERROR_PER_MILLE {
        Err("Demo: the file cannot be read".to_string())
    } else {
        Ok(extract(&mut rng, kind, camera, shape, taken_utc, root))
    };
    Spec {
        root,
        scanned,
        extracted,
        camera,
        shape,
    }
}

fn extract(rng: &mut Rng, kind: FileKind, camera: usize, shape: usize, taken_utc: i64, root: usize) -> Extracted {
    let cam = &CAMERAS[camera];
    let dt = DateTime::from_timestamp(taken_utc, 0).unwrap_or_default().naive_utc();
    let (_, _, width, height) = SHAPES[shape];
    let mut meta = MediaMeta {
        taken_at: Some(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        )),
        taken_utc: Some(taken_utc),
        make: Some(cam.make.to_string()),
        model: Some(cam.model.to_string()),
        width: Some(width),
        height: Some(height),
        ..MediaMeta::default()
    };
    // a tenth of the files carry the rights and context fields of IPTC (from the time alone: no random draws)
    if taken_utc.rem_euclid(10) == 3 {
        meta.title = Some("Demo title".into());
        meta.description_writer = Some("Demo Editor".into());
        meta.usage_terms = Some("Licensed for editorial use only".into());
        meta.copyright_owner = Some("Demo Photographer".into());
        meta.creator_contact = Some("Demo Street 1, Demo City, photographer@example.com".into());
        meta.genre = Some("Documentary".into());
        meta.model_release = Some("Not applicable".into());
        meta.property_release = Some("Not applicable".into());
    }
    if taken_utc.rem_euclid(20) == 3 {
        meta.scene_codes = Some("010100, 011200".into());
        meta.subject_codes = Some("01000000".into());
        meta.organisations = Some("Demo Press Agency".into());
        meta.location_shown = Some("Old Harbour, Demo City, Demo Region, Demo Country".into());
        meta.location_created = Some("Demo City, Demo Region, Demo Country".into());
        meta.digital_source_type = Some("http://cv.iptc.org/newscodes/digitalsourcetype/digitalCapture".into());
    }
    let mut tags = vec![
        RawTag {
            ns: TagNs::Exif,
            key: "Make".into(),
            val_text: cam.make.into(),
            val_num: None,
        },
        RawTag {
            ns: TagNs::Exif,
            key: "Model".into(),
            val_text: cam.model.into(),
            val_num: None,
        },
    ];
    if kind == FileKind::Video {
        meta.duration_s = Some(3.0 + rng.unit() * 600.0);
        meta.video_codec = Some(rng.pick(&["h264", "hevc"]).to_string());
        meta.fps = Some(*rng.pick(&[24.0, 25.0, 30.0, 60.0]));
        tags.push(RawTag {
            ns: TagNs::Ffprobe,
            key: "codec_name".into(),
            val_text: meta.video_codec.clone().unwrap_or_default(),
            val_num: None,
        });
    } else {
        let lens = *rng.pick(&cam.lenses);
        let iso = *rng.pick(&[100u32, 200, 400, 800, 1600, 3200, 6400]);
        meta.lens = Some(lens.to_string());
        meta.iso = Some(iso);
        meta.f_number = Some(*rng.pick(&[1.4, 1.8, 2.8, 4.0, 5.6, 8.0]));
        meta.exposure_s = Some(1.0 / *rng.pick(&[30.0, 60.0, 125.0, 250.0, 500.0, 1000.0]));
        meta.focal_mm = Some(*rng.pick(&[16.0, 24.0, 35.0, 50.0, 85.0, 135.0, 200.0]));
        meta.flash = Some(rng.below(10) == 0);
        meta.orientation = Some(if shape == 3 { 6 } else { 1 });
        meta.rating = (rng.below(10) < 3).then(|| 1 + rng.below(5) as u8);
        tags.push(RawTag {
            ns: TagNs::Exif,
            key: "ISOSpeedRatings".into(),
            val_text: iso.to_string(),
            val_num: Some(iso as f64),
        });
    }
    if rng.below(100) >= NO_GPS_PERCENT {
        let city = rng.pick(&CITIES);
        let lat = (city.lat + (rng.unit() - 0.5) * 0.5).clamp(-90.0, 90.0);
        let mut lon = city.lon + (rng.unit() - 0.5) * 0.5;
        if lon > 180.0 {
            lon -= 360.0;
        } else if lon < -180.0 {
            lon += 360.0;
        }
        meta.lat = Some(lat);
        meta.lon = Some(lon);
        if rng.below(10) < 7 {
            meta.city = Some(city.city.into());
            meta.region = Some(city.region.into());
            meta.country = Some(city.country.into());
            meta.country_code = Some(city.code.into());
        }
    } else if rng.below(5) == 0 {
        let city = rng.pick(&CITIES);
        meta.city = Some(city.city.into());
        meta.country = Some(city.country.into());
        meta.country_code = Some(city.code.into());
    }
    let keywords: Vec<String> = (0..rng.below(5))
        .map(|_| rng.pick(&KEYWORDS).to_string())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let persons = if root == 1 && rng.below(10) < 3 {
        vec![rng.pick(&PERSONS).to_string()]
    } else {
        Vec::new()
    };
    // One photo in ten carries the long list of fields a real camera file has (for the details column).
    if kind != FileKind::Video && rng.below(10) == 0 {
        tags.extend(rich_tags(&meta, cam, taken_utc, &keywords));
    }
    Extracted {
        meta,
        tags,
        keywords,
        persons,
        categories: Vec::new(),
        thumb: None,
    }
}

fn text_tag(ns: TagNs, key: &str, text: impl Into<String>) -> RawTag {
    RawTag {
        ns,
        key: key.into(),
        val_text: text.into(),
        val_num: None,
    }
}

fn num_tag(ns: TagNs, key: &str, value: f64, text: impl Into<String>) -> RawTag {
    RawTag {
        ns,
        key: key.into(),
        val_text: text.into(),
        val_num: Some(value),
    }
}

/// The EXIF, IPTC and XMP fields of a photo with full metadata, derived from what is already known about it.
fn rich_tags(meta: &MediaMeta, cam: &Camera, taken_utc: i64, keywords: &[String]) -> Vec<RawTag> {
    use TagNs::{Exif, Iptc, Xmp};
    let exposure = meta.exposure_s.unwrap_or(0.01);
    let f = meta.f_number.unwrap_or(2.8);
    let focal = meta.focal_mm.unwrap_or(35.0);
    let iso = meta.iso.unwrap_or(100) as f64;
    let taken = meta
        .taken_at
        .clone()
        .unwrap_or_default()
        .replacen('T', " ", 1)
        .replace('-', ":");
    let mut tags = vec![
        text_tag(Exif, "Software", format!("{} firmware 2.1.0", cam.make)),
        text_tag(Exif, "Artist", "Demo Photographer"),
        text_tag(Exif, "Copyright", "(c) Demo Photographer"),
        text_tag(Exif, "DateTimeOriginal", taken.clone()),
        text_tag(Exif, "CreateDate", taken),
        num_tag(Exif, "ExposureTime", exposure, format!("1/{:.0}", 1.0 / exposure)),
        num_tag(Exif, "FNumber", f, format!("{f:.1}")),
        num_tag(Exif, "FocalLength", focal, format!("{focal:.0} mm")),
        num_tag(Exif, "FocalLengthIn35mmFormat", focal, format!("{focal:.0} mm")),
        num_tag(Exif, "ISO", iso, format!("{iso:.0}")),
        text_tag(Exif, "LensModel", meta.lens.clone().unwrap_or_default()),
        text_tag(Exif, "ExposureProgram", "Aperture-priority AE"),
        text_tag(Exif, "ExposureMode", "Auto"),
        num_tag(Exif, "ExposureCompensation", 0.0, "0"),
        text_tag(Exif, "MeteringMode", "Multi-segment"),
        text_tag(Exif, "WhiteBalance", "Auto"),
        text_tag(Exif, "Flash", "Off, did not fire"),
        text_tag(Exif, "ColorSpace", "sRGB"),
        num_tag(
            Exif,
            "ExifImageWidth",
            meta.width.unwrap_or(0) as f64,
            meta.width.unwrap_or(0).to_string(),
        ),
        num_tag(
            Exif,
            "ExifImageHeight",
            meta.height.unwrap_or(0) as f64,
            meta.height.unwrap_or(0).to_string(),
        ),
        num_tag(Exif, "XResolution", 72.0, "72"),
        num_tag(Exif, "YResolution", 72.0, "72"),
        text_tag(Exif, "SceneCaptureType", "Standard"),
        text_tag(Exif, "SubSecTimeOriginal", format!("{:02}", taken_utc.rem_euclid(100))),
        text_tag(Exif, "OffsetTimeOriginal", "+01:00"),
        text_tag(
            Exif,
            "BodySerialNumber",
            format!("{:08}", taken_utc.rem_euclid(100_000_000)),
        ),
        text_tag(Iptc, "Credit", "Demo Photographer"),
        text_tag(Iptc, "Source", "deepdive demo"),
        text_tag(Iptc, "CopyrightNotice", "(c) Demo Photographer"),
        text_tag(Xmp, "CreatorTool", format!("{} firmware 2.1.0", cam.make)),
        text_tag(Xmp, "Rating", meta.rating.unwrap_or(0).to_string()),
        text_tag(Xmp, "Label", "Select"),
    ];
    if let (Some(lat), Some(lon)) = (meta.lat, meta.lon) {
        tags.push(num_tag(Exif, "GPSLatitude", lat, format!("{lat:.5}")));
        tags.push(num_tag(Exif, "GPSLongitude", lon, format!("{lon:.5}")));
    }
    if let Some(city) = &meta.city {
        tags.push(text_tag(Iptc, "City", city.clone()));
    }
    if let Some(country) = &meta.country {
        tags.push(text_tag(Iptc, "Country", country.clone()));
    }
    for keyword in keywords {
        tags.push(text_tag(Iptc, "Keywords", keyword.clone()));
    }
    tags
}

/// Hue (degrees), saturation and value to RGB.
fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// A JPEG with a diagonal colour gradient; the colours follow the camera, the shape follows the picture format.
fn gradient_jpeg(camera: usize, shape: usize) -> anyhow::Result<Thumb> {
    let (w, h, _, _) = SHAPES[shape];
    let hue = CAMERAS[camera].hue + shape as f32 * 14.0;
    let (from, to) = (hsv(hue, 0.55, 0.95), hsv(hue + 40.0, 0.75, 0.45));
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let t = (x as f32 / w as f32 + y as f32 / h as f32) / 2.0;
            for c in 0..3 {
                rgb.push(((from[c] + (to[c] - from[c]) * t) * 255.0) as u8);
            }
        }
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 80).encode(&rgb, w, h, ExtendedColorType::Rgb8)?;
    Ok(Thumb {
        jpeg,
        width: w,
        height: h,
        source: ThumbSource::Decoded,
    })
}

/// Builds the demo index with `files` files. The three spaces are named in the language of `cat`. `progress` is
/// called after every batch with the steps done so far (at most [`work_units`]).
pub fn build(files: usize, cat: &Catalog, progress: impl Fn(usize)) -> anyhow::Result<Arc<dyn Store>> {
    let store = SqliteStore::open_in_memory()?;
    let holiday = store.create_space(cat.tr("demo.space.holiday"))?;
    let family = store.create_space(cat.tr("demo.space.family"))?;
    let work = store.create_space(cat.tr("demo.space.work"))?;
    // invented folders, never created
    let folders = [
        (holiday, "/demo/Photos/Holiday"),
        (family, "/demo/Photos/Family"),
        (work, "/demo/Work/Projects"),
        (holiday, "/demo/Videos"),
    ];
    let mut roots: Vec<RootId> = Vec::new();
    for (space, path) in folders {
        match store.add_folder(space, Path::new(path))? {
            FolderAdded::NewRoot(root) => roots.push(root),
            other => anyhow::bail!("unexpected result of adding a demo folder: {other:?}"),
        }
    }

    // 1. the files as a scan finds them
    for start in (0..files).step_by(BATCH) {
        let end = (start + BATCH).min(files);
        let mut per_root: Vec<Vec<ScannedFile>> = vec![Vec::new(); roots.len()];
        for i in start..end {
            let s = spec(i);
            per_root[s.root].push(s.scanned);
        }
        for (root, found) in roots.iter().zip(&per_root) {
            store.upsert_scanned(*root, found)?;
        }
        progress(end);
    }

    // 2. their metadata
    let mut done = 0;
    loop {
        let pending = store.pending_meta(BATCH, None)?;
        if pending.is_empty() {
            break;
        }
        let results: Vec<_> = pending
            .iter()
            .map(|p| {
                let i = index_of(&p.rel_path).context("demo file without a number")?;
                Ok((p.id, spec(i).extracted))
            })
            .collect::<anyhow::Result<_>>()?;
        store.save_extracted(&results)?;
        for p in &pending {
            let i = index_of(&p.rel_path).context("demo file without a number")?;
            let mark = demo_mark(i);
            if mark != Mark::default() {
                store.set_mark(p.id, mark)?;
            }
        }
        done += pending.len();
        progress(files + done.min(files));
    }

    // 3. thumbnails: a few gradients shared by all files
    let mut shared: Vec<Option<Thumb>> = vec![None; CAMERAS.len() * SHAPES.len()];
    let (mut after, mut done) = (0, 0);
    loop {
        let pending = store.pending_thumbs(after, BATCH, None)?;
        let Some(last) = pending.last() else { break };
        after = last.id;
        let mut results = Vec::with_capacity(pending.len());
        for p in &pending {
            let i = index_of(&p.rel_path).context("demo file without a number")?;
            let s = spec(i);
            let thumb = if s.extracted.is_ok() {
                let slot = &mut shared[s.camera * SHAPES.len() + s.shape];
                if slot.is_none() {
                    *slot = Some(gradient_jpeg(s.camera, s.shape)?);
                }
                slot.clone()
            } else {
                None
            };
            results.push(ThumbResult {
                id: p.id,
                size: p.size,
                mtime: p.mtime,
                thumb,
            });
        }
        store.save_thumbs(&results)?;
        done += pending.len();
        progress(2 * files + done.min(files));
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(START, |d| d.as_secs() as i64);
    for root in &roots {
        store.update_root_count(*root)?;
        store.set_root_status(*root, RootStatus::Online, Some(now))?;
    }
    Ok(Arc::new(store))
}

/// The mark of demo file `i`: about 15 % have stars, about 10 % a colour (independent of each other). Derived from
/// the number alone, so every build marks the same files.
fn demo_mark(i: usize) -> Mark {
    let h = (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let h = (h ^ (h >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let h = h ^ (h >> 32);
    let stars = (h % 100 < 15).then(|| (h / 100 % 5) as u8 + 1);
    let color = (h / 500 % 100 < 10).then(|| MarkColor::ALL[(h / 50_000 % 5) as usize]);
    Mark { stars, color }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::i18n::Lang;
    use deepdive_core::query::{Facet, MapRequest, Page, Query};

    fn built(files: usize) -> Arc<dyn Store> {
        build(files, &Catalog::load(Lang::En), |_| {}).unwrap()
    }

    #[test]
    fn demo_build_is_deterministic() {
        let (a, b) = (built(500), built(500));
        for facet in [Facet::Make, Facet::Model, Facet::Lens, Facet::Keyword, Facet::City] {
            let fa = a.facet(&Query::default(), facet, 100).unwrap();
            assert!(!fa.is_empty(), "{facet:?}");
            assert_eq!(fa, b.facet(&Query::default(), facet, 100).unwrap(), "{facet:?}");
        }
        let makes = a.facet(&Query::default(), Facet::Make, 100).unwrap();
        assert_eq!(makes.len(), 6, "six makers: {makes:?}");
        let page = Page { offset: 0, limit: 600 };
        let (pa, pb) = (
            a.search(&Query::default(), page).unwrap(),
            b.search(&Query::default(), page).unwrap(),
        );
        assert_eq!(pa.total, 500);
        let names = |p: &deepdive_core::query::SearchPage| p.hits.iter().map(|h| h.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&pa), names(&pb));
        // spaces, roots and thumbnails
        let spaces = a.list_spaces().unwrap();
        assert_eq!(
            spaces.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Holiday", "Family", "Work"]
        );
        let roots = a.roots().unwrap();
        assert_eq!(roots.len(), 4);
        assert!(roots.iter().all(|r| r.status == RootStatus::Online && r.file_count > 0));
        assert_eq!(roots.iter().map(|r| r.file_count).sum::<u64>(), 500);
        let with_thumb = pa
            .hits
            .iter()
            .filter(|h| {
                a.thumbnail(h.id)
                    .unwrap()
                    .is_some_and(|t| t.jpeg.starts_with(&[0xFF, 0xD8]))
            })
            .count();
        assert!(with_thumb >= 490, "{with_thumb} of 500 have a thumbnail");
    }

    #[test]
    fn demo_marks_some_files_the_same_way_every_time() {
        let page = Page { offset: 0, limit: 1000 };
        let marks = |s: &Arc<dyn Store>| {
            let mut v: Vec<_> = s
                .search(&Query::default(), page)
                .unwrap()
                .hits
                .into_iter()
                .map(|h| (h.name, h.mark))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let (a, b) = (marks(&built(1000)), marks(&built(1000)));
        assert_eq!(a, b);
        let stars = a.iter().filter(|(_, m)| m.stars.is_some()).count();
        let colors = a.iter().filter(|(_, m)| m.color.is_some()).count();
        assert!((100..200).contains(&stars), "{stars} files with stars");
        assert!((50..150).contains(&colors), "{colors} files with a colour");
    }

    #[test]
    fn demo_names_follow_the_language() {
        let de = build(20, &Catalog::load(Lang::De), |_| {}).unwrap();
        let names: Vec<_> = de.list_spaces().unwrap().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["Urlaub", "Familie", "Arbeit"]);
    }

    #[test]
    fn demo_has_gps_across_dateline_and_without_gps() {
        let files = 2000;
        let store = built(files);
        let world = MapRequest {
            min_lat: -90.0,
            min_lon: -180.0,
            max_lat: 90.0,
            max_lon: 180.0,
            cell_deg: 1.0,
        };
        let clusters = store.map_clusters(&Query::default(), &world).unwrap();
        assert!(clusters.iter().any(|c| c.lon > 170.0), "points east of 170");
        assert!(clusters.iter().any(|c| c.lon < -170.0), "points west of -170");
        let with_gps: u64 = clusters.iter().map(|c| c.count).sum();
        let without = files as u64 - with_gps;
        let share = without as f64 / files as f64;
        assert!((0.10..=0.20).contains(&share), "{without} of {files} without GPS");
        // videos exist and have a duration
        let videos = Query {
            kinds: vec![FileKind::Video],
            ..Query::default()
        };
        let found = store.search(&videos, Page { offset: 0, limit: 5 }).unwrap();
        assert!((100..=300).contains(&found.total), "{} videos", found.total);
        let detail = store.file_detail(found.hits[0].id).unwrap();
        assert!(detail.meta.duration_s.is_some_and(|d| d > 0.0));
    }

    #[test]
    fn index_of_reads_the_number_back() {
        assert_eq!(index_of("2021/07/IMG_0000042.jpg"), Some(42));
        assert_eq!(index_of("VID_0100000.mov"), Some(100_000));
        assert_eq!(index_of("nothing.jpg"), None);
    }

    /// `cargo test -p deepdive --release -- --ignored --nocapture demo_build_time`
    #[test]
    #[ignore = "timing of 100 000 files; run by hand in release mode"]
    fn demo_build_time() {
        let start = std::time::Instant::now();
        let store = build(100_000, &Catalog::load(Lang::En), |_| {}).unwrap();
        let built = start.elapsed();
        let total = store
            .search(&Query::default(), Page { offset: 0, limit: 1 })
            .unwrap()
            .total;
        println!("demo::build(100000): {built:.1?}, {total} files");
        assert_eq!(total, 100_000);
        assert!(built.as_secs() < 90, "{built:?}");
    }
}
