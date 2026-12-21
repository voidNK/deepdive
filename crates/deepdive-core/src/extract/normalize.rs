use chrono::{FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeZone as _};

use super::iptc::Iim;
use super::xmp::ItemStarts;
use crate::model::{Extracted, MediaMeta, RawTag};

fn find<'a>(tags: &'a [RawTag], key: &str) -> Option<&'a RawTag> {
    tags.iter().find(|t| t.key == key)
}

fn text(tags: &[RawTag], key: &str) -> Option<String> {
    find(tags, key)
        .map(|t| t.val_text.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn num(tags: &[RawTag], key: &str) -> Option<f64> {
    find(tags, key).and_then(|t| t.val_num).filter(|v| v.is_finite())
}

fn positive(v: Option<f64>) -> Option<f64> {
    v.filter(|x| *x > 0.0)
}

fn to_u32(v: Option<f64>) -> Option<u32> {
    v.filter(|x| *x >= 0.0 && *x <= f64::from(u32::MAX)).map(|x| x as u32)
}

/// Cleans up manufacturer names (`NIKON CORPORATION` -> `Nikon`).
pub fn normalize_make(raw: &str) -> String {
    let t = raw.trim();
    let l = t.to_lowercase();
    let mapped = if l.starts_with("nikon") {
        "Nikon"
    } else if l.starts_with("olympus") {
        "Olympus"
    } else if l.starts_with("om digital") {
        "OM System"
    } else if l.starts_with("sony") {
        "Sony"
    } else if l.starts_with("fujifilm") {
        "Fujifilm"
    } else if l.starts_with("panasonic") {
        "Panasonic"
    } else if l.starts_with("pentax") {
        "Pentax"
    } else if l.starts_with("ricoh") {
        "Ricoh"
    } else if l.starts_with("samsung") {
        "Samsung"
    } else if l.starts_with("leica") {
        "Leica"
    } else if l.starts_with("hasselblad") {
        "Hasselblad"
    } else if l == "dji" {
        "DJI"
    } else if l == "gopro" {
        "GoPro"
    } else {
        return t.to_string();
    };
    mapped.to_string()
}

/// Removes a leading manufacturer name from the model (`Canon EOS R5` -> `EOS R5`).
fn clean_model(model: &str, raw_make: Option<&str>) -> String {
    let m = model.trim();
    let mut prefixes: Vec<String> = Vec::new();
    if let Some(rm) = raw_make {
        let rm = rm.trim();
        prefixes.push(rm.to_string());
        prefixes.push(normalize_make(rm));
        if let Some(first) = rm.split_whitespace().next() {
            prefixes.push(first.to_string());
        }
    }
    for p in prefixes.iter().filter(|p| !p.is_empty()) {
        let n = p.chars().count();
        let head: String = m.chars().take(n).collect();
        if head.to_lowercase() == p.to_lowercase() {
            let rest: String = m.chars().skip(n).collect();
            if rest.starts_with(char::is_whitespace) {
                let rest = rest.trim();
                if !rest.is_empty() {
                    return rest.to_string();
                }
            }
        }
    }
    m.to_string()
}

/// Parses `YYYY:MM:DD HH:MM:SS` (+ optional `+HH:MM` offset) into (local ISO text, UTC unix seconds).
pub fn parse_exif_datetime(dt: &str, offset: Option<&str>) -> (Option<String>, Option<i64>) {
    let Ok(naive) = NaiveDateTime::parse_from_str(dt.trim(), "%Y:%m:%d %H:%M:%S") else {
        return (None, None);
    };
    let taken_at = naive.format("%Y-%m-%dT%H:%M:%S").to_string();
    let utc = offset
        .and_then(parse_offset)
        .and_then(|off| off.from_local_datetime(&naive).single())
        .map(|d| d.timestamp());
    (Some(taken_at), utc)
}

fn parse_offset(s: &str) -> Option<FixedOffset> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("z") {
        return FixedOffset::east_opt(0);
    }
    let sign = match s.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let (h, m) = s.get(1..)?.split_once(':')?;
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    if !(0..=14).contains(&h) || !(0..60).contains(&m) {
        return None;
    }
    FixedOffset::east_opt(sign * (h * 3600 + m * 60))
}

/// Parses kamadak's display of GPS rationals: `33 deg 52 min 7.68 sec`.
fn parse_dms(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split_whitespace().collect();
    if parts.len() != 6 || parts[1] != "deg" || parts[3] != "min" || parts[5] != "sec" {
        return None;
    }
    let v = |i: usize| parts[i].parse::<f64>().ok().filter(|x| x.is_finite());
    Some(v(0)? + v(2)? / 60.0 + v(4)? / 3600.0)
}

fn gps_coord(tags: &[RawTag], key: &str, ref_key: &str, neg: char) -> Option<f64> {
    let v = parse_dms(&find(tags, key)?.val_text)?;
    let r = text(tags, ref_key)?.chars().next()?.to_ascii_uppercase();
    Some(if r == neg { -v } else { v })
}

pub fn normalize_exif(tags: &[RawTag], meta: &mut MediaMeta) {
    let raw_make = text(tags, "Make");
    if let Some(mk) = &raw_make {
        meta.make = Some(normalize_make(mk));
    }
    if let Some(model) = text(tags, "Model") {
        meta.model = Some(clean_model(&model, raw_make.as_deref()));
    }
    meta.lens = text(tags, "LensModel");

    // First date that actually parses (placeholders like "0000:00:00 00:00:00" fall through), each with its own
    // offset tag.
    for (dt_key, off_key) in [
        ("DateTimeOriginal", "OffsetTimeOriginal"),
        ("DateTimeDigitized", "OffsetTimeDigitized"),
        ("DateTime", "OffsetTime"),
    ] {
        let Some(dt) = text(tags, dt_key) else { continue };
        let off = text(tags, off_key).or_else(|| text(tags, "OffsetTime"));
        if let (Some(at), utc) = parse_exif_datetime(&dt, off.as_deref()) {
            meta.taken_at = Some(at);
            meta.taken_utc = utc;
            break;
        }
    }

    meta.iso = to_u32(positive(num(tags, "PhotographicSensitivity")));
    meta.f_number = positive(num(tags, "FNumber"));
    meta.exposure_s = positive(num(tags, "ExposureTime"));
    meta.focal_mm = positive(num(tags, "FocalLength"));
    meta.focal35_mm = positive(num(tags, "FocalLengthIn35mmFilm"));
    meta.flash = num(tags, "Flash").map(|v| (v as u32) & 1 == 1);
    meta.orientation = num(tags, "Orientation")
        .filter(|v| (1.0..=8.0).contains(v))
        .map(|v| v as u8);
    meta.width = to_u32(positive(
        num(tags, "PixelXDimension").or_else(|| num(tags, "ImageWidth")),
    ));
    meta.height = to_u32(positive(
        num(tags, "PixelYDimension").or_else(|| num(tags, "ImageLength")),
    ));

    let void = text(tags, "GPSStatus").is_some_and(|s| s.eq_ignore_ascii_case("V"));
    let lat = gps_coord(tags, "GPSLatitude", "GPSLatitudeRef", 'S');
    let lon = gps_coord(tags, "GPSLongitude", "GPSLongitudeRef", 'W');
    if let (Some(lat), Some(lon)) = (lat, lon)
        && !(void && lat == 0.0 && lon == 0.0)
        && lat.abs() <= 90.0
        && lon.abs() <= 180.0
    {
        meta.lat = Some(lat);
        meta.lon = Some(lon);
        let below = num(tags, "GPSAltitudeRef") == Some(1.0);
        meta.alt = num(tags, "GPSAltitude").map(|a| if below { -a } else { a });
        meta.direction = num(tags, "GPSImgDirection");
    }
}

/// Parses an XMP date (ISO 8601 subset: `YYYY-MM-DD[THH:MM[:SS[.fff]]][Z|±HH:MM]`) into (local ISO text, UTC).
/// Date-only values become `T00:00:00`; partial dates (`YYYY`, `YYYY-MM`) and invalid ones (month/day 00) are
/// rejected.
fn parse_xmp_date(s: &str) -> Option<(String, Option<i64>)> {
    let s = s.trim();
    let (date, time) = match s.find(['T', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    let Some(time) = time else {
        return Some((format!("{}T00:00:00", date.format("%Y-%m-%d")), None));
    };
    let (clock, off) = match time.find(['Z', 'z', '+', '-']) {
        Some(i) => (&time[..i], Some(&time[i..])),
        None => (time, None),
    };
    let clock = NaiveTime::parse_from_str(clock, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(clock, "%H:%M"))
        .ok()?;
    let naive = NaiveDateTime::new(date, clock);
    let utc = off
        .and_then(parse_offset)
        .and_then(|o| o.from_local_datetime(&naive).single())
        .map(|d| d.timestamp());
    Some((naive.format("%Y-%m-%dT%H:%M:%S").to_string(), utc))
}

/// Parses IIM 2:55 DateCreated (`YYYYMMDD`) plus optional 2:60 TimeCreated (`HHMMSS[±HHMM]`).
fn parse_iim_date(date: &str, time: Option<&str>) -> Option<(String, Option<i64>)> {
    let date = date.trim();
    if date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let date = NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
    let parsed_time = time.map(str::trim).filter(|t| t.len() >= 6).and_then(|t| {
        let clock = NaiveTime::parse_from_str(t.get(..6)?, "%H%M%S").ok()?;
        let off = t
            .get(6..)
            .filter(|o| o.len() == 5)
            .map(|o| format!("{}:{}", &o[..3], &o[3..]));
        Some((clock, off))
    });
    let Some((clock, off)) = parsed_time else {
        return Some((format!("{}T00:00:00", date.format("%Y-%m-%d")), None));
    };
    let naive = NaiveDateTime::new(date, clock);
    let utc = off
        .as_deref()
        .and_then(parse_offset)
        .and_then(|o| o.from_local_datetime(&naive).single())
        .map(|d| d.timestamp());
    Some((naive.format("%Y-%m-%dT%H:%M:%S").to_string(), utc))
}

/// Fills `taken_at` / `taken_utc` from XMP (`exif:DateTimeOriginal`, `xmp:CreateDate`, `photoshop:DateCreated`)
/// or IIM 2:55/2:60 when EXIF delivered no usable date. Never overwrites an existing `taken_at`.
pub fn apply_date_fallback(iim: Option<&Iim>, xmp: &[RawTag], meta: &mut MediaMeta) {
    if meta.taken_at.is_some() {
        return;
    }
    let from_xmp = ["exif:DateTimeOriginal", "xmp:CreateDate", "photoshop:DateCreated"]
        .iter()
        .find_map(|k| all(xmp, k).iter().find_map(|v| parse_xmp_date(v)));
    let from_iim = || {
        let t = &iim?.tags;
        parse_iim_date(&first(t, "2:55 DateCreated")?, first(t, "2:60 TimeCreated").as_deref())
    };
    if let Some((at, utc)) = from_xmp.or_else(from_iim) {
        meta.taken_at = Some(at);
        meta.taken_utc = utc;
    }
}

/// IPTC fields from one source (IIM or XMP), before merging.
#[derive(Default)]
struct IptcFields {
    title: Option<String>,
    headline: Option<String>,
    description: Option<String>,
    creator: Option<String>,
    creator_title: Option<String>,
    copyright: Option<String>,
    credit: Option<String>,
    source: Option<String>,
    category: Option<String>,
    instructions: Option<String>,
    job_id: Option<String>,
    urgency: Option<u8>,
    iptc_created: Option<String>,
    rating: Option<u8>,
    sublocation: Option<String>,
    city: Option<String>,
    region: Option<String>,
    country: Option<String>,
    country_code: Option<String>,
    event: Option<String>,
    description_writer: Option<String>,
    usage_terms: Option<String>,
    copyright_owner: Option<String>,
    creator_contact: Option<String>,
    genre: Option<String>,
    scene_codes: Option<String>,
    subject_codes: Option<String>,
    organisations: Option<String>,
    location_shown: Option<String>,
    location_created: Option<String>,
    digital_source_type: Option<String>,
    model_release: Option<String>,
    property_release: Option<String>,
    keywords: Vec<String>,
    persons: Vec<String>,
    categories: Vec<String>,
}

fn all(tags: &[RawTag], key: &str) -> Vec<String> {
    tags.iter()
        .filter(|t| t.key == key)
        .map(|t| t.val_text.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn first(tags: &[RawTag], key: &str) -> Option<String> {
    all(tags, key).into_iter().next()
}

fn joined(tags: &[RawTag], key: &str) -> Option<String> {
    Some(all(tags, key).join(", ")).filter(|s| !s.is_empty())
}

/// Non-empty values of the struct fields `fields` below the XMP struct `base`, in the order of `fields`, joined by ", ".
fn struct_joined(tags: &[RawTag], base: &str, fields: &[&str]) -> Option<String> {
    let v: Vec<String> = fields
        .iter()
        .filter_map(|f| first(tags, &format!("{base}/{f}")))
        .collect();
    Some(v.join(", ")).filter(|s| !s.is_empty())
}

/// Like [`struct_joined`] for an array of structs (one tag per field, items one after the other). The items are
/// joined by "; ". The parser's `starts` say where an item begins; without them (none for `base`) an item ends
/// when any of its sub-keys repeats.
fn struct_array_joined(tags: &[RawTag], starts: &ItemStarts, base: &str, fields: &[&str]) -> Option<String> {
    let prefix = format!("{base}/");
    let exact = starts.iter().any(|(_, k)| k == base);
    let mut items: Vec<Vec<Option<String>>> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for (idx, t) in tags.iter().enumerate() {
        let Some(sub) = t.key.strip_prefix(&prefix) else {
            continue;
        };
        let boundary = if exact {
            starts.iter().any(|(i, k)| *i == idx && k == base)
        } else {
            seen.contains(&sub)
        };
        if boundary || items.is_empty() {
            items.push(vec![None; fields.len()]);
            seen.clear();
        }
        seen.push(sub);
        let v = t.val_text.trim();
        if let (Some(i), false, Some(it)) = (fields.iter().position(|x| *x == sub), v.is_empty(), items.last_mut()) {
            it[i] = Some(v.to_string());
        }
    }
    let items: Vec<String> = items
        .into_iter()
        .map(|it| it.into_iter().flatten().collect::<Vec<_>>().join(", "))
        .collect();
    Some(items.join("; ")).filter(|s| !s.is_empty())
}

const CONTACT_FIELDS: [&str; 8] = [
    "Iptc4xmpCore:CiAdrExtadr",
    "Iptc4xmpCore:CiAdrCity",
    "Iptc4xmpCore:CiAdrRegion",
    "Iptc4xmpCore:CiAdrPcode",
    "Iptc4xmpCore:CiAdrCtry",
    "Iptc4xmpCore:CiEmailWork",
    "Iptc4xmpCore:CiTelWork",
    "Iptc4xmpCore:CiUrlWork",
];
const LOCATION_FIELDS: [&str; 4] = [
    "Iptc4xmpExt:Sublocation",
    "Iptc4xmpExt:City",
    "Iptc4xmpExt:ProvinceState",
    "Iptc4xmpExt:CountryName",
];

fn urgency_of(s: Option<String>) -> Option<u8> {
    s.and_then(|s| s.trim().parse::<u8>().ok())
}

fn fields_from_iim(t: &[RawTag]) -> IptcFields {
    let iptc_created = first(t, "2:55 DateCreated").and_then(|d| {
        let d = d.trim();
        if d.len() != 8 || !d.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let date = format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8]);
        let time =
            first(t, "2:60 TimeCreated").filter(|x| x.len() >= 6 && x.as_bytes()[..6].iter().all(u8::is_ascii_digit));
        Some(match time {
            Some(x) => format!("{date}T{}:{}:{}", &x[..2], &x[2..4], &x[4..6]),
            None => date,
        })
    });
    IptcFields {
        title: first(t, "2:5 ObjectName"),
        headline: first(t, "2:105 Headline"),
        description: first(t, "2:120 Caption-Abstract"),
        creator: joined(t, "2:80 By-line"),
        creator_title: first(t, "2:85 By-lineTitle"),
        copyright: first(t, "2:116 CopyrightNotice"),
        credit: first(t, "2:110 Credit"),
        source: first(t, "2:115 Source"),
        category: first(t, "2:15 Category"),
        instructions: first(t, "2:40 SpecialInstructions"),
        job_id: first(t, "2:103 OriginalTransmissionReference"),
        urgency: urgency_of(first(t, "2:10 Urgency")),
        iptc_created,
        sublocation: first(t, "2:92 Sub-location"),
        city: first(t, "2:90 City"),
        region: first(t, "2:95 Province-State"),
        country: first(t, "2:101 CountryName"),
        country_code: first(t, "2:100 CountryCode"),
        keywords: all(t, "2:25 Keywords"),
        categories: all(t, "2:20 SupplementalCategories"),
        description_writer: first(t, "2:122 Writer-Editor"),
        genre: first(t, "2:4 ObjectAttributeReference"),
        subject_codes: joined(t, "2:12 SubjectReference"),
        ..IptcFields::default()
    }
}

fn fields_from_xmp(t: &[RawTag], starts: &ItemStarts) -> IptcFields {
    IptcFields {
        title: first(t, "dc:title"),
        headline: first(t, "photoshop:Headline"),
        description: first(t, "dc:description"),
        creator: joined(t, "dc:creator"),
        creator_title: first(t, "photoshop:AuthorsPosition"),
        copyright: first(t, "dc:rights"),
        credit: first(t, "photoshop:Credit"),
        source: first(t, "photoshop:Source"),
        category: first(t, "photoshop:Category"),
        instructions: first(t, "photoshop:Instructions"),
        job_id: first(t, "photoshop:TransmissionReference"),
        urgency: urgency_of(first(t, "photoshop:Urgency")),
        iptc_created: first(t, "photoshop:DateCreated"),
        rating: first(t, "xmp:Rating")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|r| (0.0..=5.0).contains(r))
            .map(|r| r.round() as u8),
        sublocation: first(t, "Iptc4xmpCore:Location"),
        city: first(t, "photoshop:City"),
        region: first(t, "photoshop:State"),
        country: first(t, "photoshop:Country"),
        country_code: first(t, "Iptc4xmpCore:CountryCode"),
        event: first(t, "Iptc4xmpExt:Event"),
        keywords: all(t, "dc:subject"),
        persons: all(t, "Iptc4xmpExt:PersonInImage"),
        categories: all(t, "photoshop:SupplementalCategories"),
        description_writer: first(t, "photoshop:CaptionWriter"),
        usage_terms: first(t, "xmpRights:UsageTerms"),
        copyright_owner: joined(t, "plus:CopyrightOwner/plus:CopyrightOwnerName"),
        creator_contact: struct_joined(t, "Iptc4xmpCore:CreatorContactInfo", &CONTACT_FIELDS),
        genre: first(t, "Iptc4xmpCore:IntellectualGenre"),
        scene_codes: joined(t, "Iptc4xmpCore:Scene"),
        subject_codes: joined(t, "Iptc4xmpCore:SubjectCode"),
        organisations: joined(t, "Iptc4xmpExt:OrganisationInImageName"),
        location_shown: struct_array_joined(t, starts, "Iptc4xmpExt:LocationShown", &LOCATION_FIELDS),
        location_created: struct_array_joined(t, starts, "Iptc4xmpExt:LocationCreated", &LOCATION_FIELDS),
        digital_source_type: first(t, "Iptc4xmpExt:DigitalSourceType"),
        model_release: first(t, "plus:ModelReleaseStatus"),
        property_release: first(t, "plus:PropertyReleaseStatus"),
    }
}

fn dedup_keep_order(v: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(v.len());
    for s in v {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Merges IPTC-IIM and XMP per the IPTC/MWG rule: XMP wins when the IIM digest matches or is
/// missing, IIM wins when the digest differs (IIM was changed by a legacy tool); a field present
/// in only one source is taken from that one. Lists (keywords, persons, categories) are taken
/// from the winning source if it has any, else from the other; they are deduplicated in order.
pub fn apply_iptc_xmp(iim: Option<&Iim>, xmp: &[RawTag], ex: &mut Extracted) {
    apply_iptc_xmp_items(iim, xmp, &ItemStarts::new(), ex);
}

/// [`apply_iptc_xmp`] with the array item starts of the XMP parser (exact items for arrays of structs).
pub fn apply_iptc_xmp_items(iim: Option<&Iim>, xmp: &[RawTag], starts: &ItemStarts, ex: &mut Extracted) {
    let x = fields_from_xmp(xmp, starts);
    let i = iim.map(|i| fields_from_iim(&i.tags)).unwrap_or_default();
    let (p, s) = if iim.is_some_and(|i| i.digest_matches == Some(false)) {
        (i, x)
    } else {
        (x, i)
    };
    macro_rules! pick {
        ($($f:ident),*) => {$(
            if let Some(v) = p.$f.or(s.$f) {
                ex.meta.$f = Some(v);
            }
        )*};
    }
    pick!(
        title,
        headline,
        description,
        creator,
        creator_title,
        copyright,
        credit,
        source,
        category,
        instructions,
        job_id,
        urgency,
        iptc_created,
        rating,
        sublocation,
        city,
        region,
        country,
        country_code,
        event,
        description_writer,
        usage_terms,
        copyright_owner,
        creator_contact,
        genre,
        scene_codes,
        subject_codes,
        organisations,
        location_shown,
        location_created,
        digital_source_type,
        model_release,
        property_release
    );
    macro_rules! pick_list {
        ($($f:ident),*) => {$(
            let v = if p.$f.is_empty() { s.$f } else { p.$f };
            if !v.is_empty() {
                let mut merged = std::mem::take(&mut ex.$f);
                merged.extend(v);
                ex.$f = dedup_keep_order(merged);
            }
        )*};
    }
    pick_list!(keywords, persons, categories);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::tiff::parse_tiff_blob;
    use deepdive_testkit::{ExifSpec, GpsSpec, tiff_blob};

    fn norm(spec: &ExifSpec) -> MediaMeta {
        let mut m = MediaMeta::default();
        normalize_exif(&parse_tiff_blob(tiff_blob(spec)).unwrap().tags, &mut m);
        m
    }

    #[test]
    fn makes_are_cleaned() {
        assert_eq!(normalize_make("NIKON CORPORATION"), "Nikon");
        assert_eq!(normalize_make("Canon"), "Canon");
        assert_eq!(normalize_make("SONY"), "Sony");
        assert_eq!(normalize_make("OLYMPUS IMAGING CORP.  "), "Olympus");
        assert_eq!(normalize_make("FUJIFILM"), "Fujifilm");
        assert_eq!(normalize_make("Apple"), "Apple");
        assert_eq!(normalize_make("OM Digital Solutions"), "OM System");
        assert_eq!(normalize_make("PENTAX Corporation"), "Pentax");
        assert_eq!(normalize_make("RICOH IMAGING COMPANY, LTD."), "Ricoh");
        assert_eq!(normalize_make("LEICA CAMERA AG"), "Leica");
        assert_eq!(normalize_make("samsung"), "Samsung");
    }

    #[test]
    fn datetime_local_and_utc() {
        assert_eq!(
            parse_exif_datetime("2024:05:12 18:31:07", None),
            (Some("2024-05-12T18:31:07".into()), None)
        );
        assert_eq!(
            parse_exif_datetime("2024:05:12 18:31:07", Some("+02:00")).1,
            Some(1715531467)
        );
        assert_eq!(parse_exif_datetime("0000:00:00 00:00:00", None), (None, None));
        assert_eq!(parse_exif_datetime("    :  :     :  :  ", None), (None, None));
        assert_eq!(parse_exif_datetime("garbage", Some("+02:00")), (None, None));
        assert_eq!(parse_exif_datetime("2024:05:12 18:31:07", Some("bogus")).1, None);
    }

    #[test]
    fn full_exif_normalized() {
        let m = norm(&ExifSpec {
            make: Some("Canon".into()),
            model: Some("Canon EOS R5".into()),
            lens: Some("RF24-70mm F2.8 L IS USM".into()),
            datetime_original: Some("2024:05:12 18:31:07".into()),
            iso: Some(200),
            f_number: Some((40, 10)),
            exposure: Some((1, 250)),
            focal: Some((500, 10)),
            focal35: Some(50),
            orientation: Some(6),
            width: Some(8192),
            height: Some(5464),
            ..Default::default()
        });
        assert_eq!(m.make.as_deref(), Some("Canon"));
        assert_eq!(m.model.as_deref(), Some("EOS R5"));
        assert_eq!(m.lens.as_deref(), Some("RF24-70mm F2.8 L IS USM"));
        assert_eq!(m.taken_at.as_deref(), Some("2024-05-12T18:31:07"));
        assert_eq!(m.taken_utc, None);
        assert_eq!(m.iso, Some(200));
        assert_eq!(m.f_number, Some(4.0));
        assert_eq!(m.exposure_s, Some(0.004));
        assert_eq!(m.focal_mm, Some(50.0));
        assert_eq!(m.focal35_mm, Some(50.0));
        assert_eq!(m.orientation, Some(6));
        assert_eq!(m.width, Some(8192));
        assert_eq!(m.height, Some(5464));
    }

    #[test]
    fn offset_time_gives_utc() {
        let m = norm(&ExifSpec {
            datetime_original: Some("2024:05:12 18:31:07".into()),
            offset_time_original: Some("+02:00".into()),
            ..Default::default()
        });
        assert_eq!(m.taken_utc, Some(1715531467));
    }

    #[test]
    fn flash_bit0() {
        assert_eq!(
            norm(&ExifSpec {
                flash: Some(0x19),
                ..Default::default()
            })
            .flash,
            Some(true)
        );
        assert_eq!(
            norm(&ExifSpec {
                flash: Some(0x10),
                ..Default::default()
            })
            .flash,
            Some(false)
        );
    }

    #[test]
    fn gps_refs_make_negative() {
        let gps = GpsSpec {
            lat: 33.8688,
            lat_ref: 'S',
            lon: 151.2093,
            lon_ref: 'E',
            alt: Some(12.5),
            dir: Some(270.0),
            status: None,
        };
        let m = norm(&ExifSpec {
            gps: Some(gps),
            ..Default::default()
        });
        assert!((m.lat.unwrap() + 33.8688).abs() < 1e-4);
        assert!((m.lon.unwrap() - 151.2093).abs() < 1e-4);
        assert_eq!(m.alt, Some(12.5));
        assert_eq!(m.direction, Some(270.0));
    }

    #[test]
    fn gps_west_is_negative() {
        let gps = GpsSpec {
            lat: 40.7,
            lat_ref: 'N',
            lon: 74.0,
            lon_ref: 'W',
            alt: None,
            dir: None,
            status: None,
        };
        let m = norm(&ExifSpec {
            gps: Some(gps),
            ..Default::default()
        });
        assert!((m.lat.unwrap() - 40.7).abs() < 1e-4);
        assert!((m.lon.unwrap() + 74.0).abs() < 1e-4);
    }

    fn iim(tags: Vec<RawTag>) -> Iim {
        Iim {
            tags,
            digest_matches: None,
        }
    }

    fn fallback(i: Option<&Iim>, xmp: &[RawTag]) -> (Option<String>, Option<i64>) {
        let mut m = MediaMeta::default();
        apply_date_fallback(i, xmp, &mut m);
        (m.taken_at, m.taken_utc)
    }

    #[test]
    fn xmp_dates_fill_missing_taken_at() {
        let x = |k: &str, v: &str| vec![t(k, v)];
        assert_eq!(
            fallback(None, &x("exif:DateTimeOriginal", "2021-07-04T10:11:12+02:00")),
            (Some("2021-07-04T10:11:12".into()), Some(1625386272))
        );
        assert_eq!(
            fallback(None, &x("xmp:CreateDate", "2021-07-04T10:11:12.345Z")),
            (Some("2021-07-04T10:11:12".into()), Some(1625393472))
        );
        assert_eq!(
            fallback(None, &x("xmp:CreateDate", "2021-07-04T10:11")),
            (Some("2021-07-04T10:11:00".into()), None)
        );
        assert_eq!(
            fallback(None, &x("photoshop:DateCreated", "2021-07-04")),
            (Some("2021-07-04T00:00:00".into()), None)
        );
        for bad in [
            "2021",
            "2021-07",
            "2021-00-04",
            "2021-07-00",
            "garbage",
            "2021-13-01T10:00:00",
        ] {
            assert_eq!(fallback(None, &x("photoshop:DateCreated", bad)), (None, None), "{bad}");
        }
        // order: exif:DateTimeOriginal before xmp:CreateDate before photoshop:DateCreated
        let xs = vec![
            t("photoshop:DateCreated", "2001-01-01"),
            t("xmp:CreateDate", "2002-02-02T02:02:02"),
            t("exif:DateTimeOriginal", "0000-00-00T00:00:00"),
        ];
        assert_eq!(fallback(None, &xs).0.as_deref(), Some("2002-02-02T02:02:02"));
    }

    #[test]
    fn iim_dates_fill_missing_taken_at_and_are_validated() {
        let i = iim(vec![
            t("2:55 DateCreated", "20200315"),
            t("2:60 TimeCreated", "101112+0100"),
        ]);
        assert_eq!(
            fallback(Some(&i), &[]),
            (Some("2020-03-15T10:11:12".into()), Some(1584263472))
        );
        let i = iim(vec![t("2:55 DateCreated", "20200315")]);
        assert_eq!(fallback(Some(&i), &[]), (Some("2020-03-15T00:00:00".into()), None));
        for bad in ["20200000", "20201300", "2020031", "abcdefgh"] {
            let i = iim(vec![t("2:55 DateCreated", bad)]);
            assert_eq!(fallback(Some(&i), &[]), (None, None), "{bad}");
        }
        // XMP wins over IIM
        let i = iim(vec![t("2:55 DateCreated", "20200315")]);
        assert_eq!(
            fallback(Some(&i), &[t("photoshop:DateCreated", "2019-01-02")])
                .0
                .as_deref(),
            Some("2019-01-02T00:00:00")
        );
    }

    #[test]
    fn date_fallback_never_overrides_exif() {
        let mut m = MediaMeta {
            taken_at: Some("2024-05-12T18:31:07".into()),
            ..MediaMeta::default()
        };
        apply_date_fallback(None, &[t("photoshop:DateCreated", "2019-01-02")], &mut m);
        assert_eq!(m.taken_at.as_deref(), Some("2024-05-12T18:31:07"));
    }

    #[test]
    fn gps_zero_with_void_status_is_none() {
        let gps = GpsSpec {
            lat: 0.0,
            lat_ref: 'N',
            lon: 0.0,
            lon_ref: 'E',
            alt: None,
            dir: None,
            status: Some('V'),
        };
        let m = norm(&ExifSpec {
            gps: Some(gps),
            ..Default::default()
        });
        assert_eq!(m.lat, None);
        assert_eq!(m.lon, None);
    }

    fn t(key: &str, v: &str) -> RawTag {
        RawTag {
            ns: crate::model::TagNs::Exif,
            key: key.into(),
            val_text: v.into(),
            val_num: None,
        }
    }

    #[test]
    fn invalid_datetime_original_falls_back_to_digitized_then_datetime() {
        let mut m = MediaMeta::default();
        let tags = [
            t("DateTimeOriginal", "0000:00:00 00:00:00"),
            t("OffsetTimeOriginal", "+05:00"),
            t("DateTimeDigitized", "2023:01:02 03:04:05"),
            t("OffsetTimeDigitized", "+01:00"),
            t("DateTime", "2022:12:31 23:59:59"),
        ];
        normalize_exif(&tags, &mut m);
        assert_eq!(m.taken_at.as_deref(), Some("2023-01-02T03:04:05"));
        assert_eq!(m.taken_utc, Some(1672625045)); // 02:04:05 UTC

        let mut m = MediaMeta::default();
        let tags = [
            t("DateTimeOriginal", "    :  :     :  :  "),
            t("DateTimeDigitized", "garbage"),
            t("DateTime", "2022:12:31 23:59:59"),
            t("OffsetTime", "+00:00"),
        ];
        normalize_exif(&tags, &mut m);
        assert_eq!(m.taken_at.as_deref(), Some("2022-12-31T23:59:59"));
        assert_eq!(m.taken_utc, Some(1672531199));

        let mut m = MediaMeta::default();
        normalize_exif(&[t("DateTimeOriginal", "0000:00:00 00:00:00")], &mut m);
        assert_eq!((m.taken_at, m.taken_utc), (None, None));
    }

    #[test]
    fn zero_denominator_is_none() {
        let m = norm(&ExifSpec {
            f_number: Some((4, 0)),
            exposure: Some((1, 0)),
            ..Default::default()
        });
        assert_eq!(m.f_number, None);
        assert_eq!(m.exposure_s, None);
    }
}
