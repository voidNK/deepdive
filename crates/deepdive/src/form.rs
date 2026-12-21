//! Search form logic: the form state (strings as typed by the user) <-> the core [`Query`], with validation,
//! plus "find similar" queries. No drawing here.

use chrono::NaiveDate;
use deepdive_core::model::{FileKind, MarkColor, SpaceId, TagNs};
use deepdive_core::query::{FolderScope, GpsFilter, Match, NumRange, Query, SortField, TagCond, TagOp};
use deepdive_core::store::FileDetail;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpsMode {
    #[default]
    Any,
    Has,
    Missing,
    Radius,
    BBox,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TagRow {
    pub ns: TagNs,
    pub key: String,
    pub op: TagOp,
    pub value: String,
}

/// One variant per input field (for marking errors).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Text,
    TakenFrom,
    TakenTo,
    IsoMin,
    IsoMax,
    FNumberMin,
    FNumberMax,
    ExposureMin,
    ExposureMax,
    FocalMin,
    FocalMax,
    SizeMbMin,
    SizeMbMax,
    MinMegapixels,
    DurationMin,
    DurationMax,
    Lat,
    Lon,
    RadiusKm,
    BoxMinLat,
    BoxMinLon,
    BoxMaxLat,
    BoxMaxLon,
    Persons,
    Event,
    Category,
    Sublocation,
    City,
    Region,
    Country,
    Creator,
    Credit,
    Caption,
    JobId,
    PathContains,
    /// Tag row at this index (key or value).
    Tag(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormError {
    pub field: Field,
    /// Catalog key (`form.err.*`).
    pub key: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchForm {
    pub text: String,
    pub iso_min: String,
    pub iso_max: String,
    pub f_min: String,
    pub f_max: String,
    pub exposure_min: String,
    pub exposure_max: String,
    pub focal_min: String,
    pub focal_max: String,
    pub size_mb_min: String,
    pub size_mb_max: String,
    pub min_mp: String,
    pub duration_min: String,
    pub duration_max: String,
    pub lat: String,
    pub lon: String,
    pub radius_km: String,
    pub bbox_min_lat: String,
    pub bbox_min_lon: String,
    pub bbox_max_lat: String,
    pub bbox_max_lon: String,
    pub persons: String,
    pub event: String,
    pub category: String,
    pub sublocation: String,
    pub city: String,
    pub region: String,
    pub country: String,
    pub creator: String,
    pub credit: String,
    pub caption: String,
    pub job_id: String,
    pub path_contains: String,
    pub taken_from: Option<NaiveDate>,
    pub taken_to: Option<NaiveDate>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub photo: bool,
    pub video: bool,
    pub gps_mode: GpsMode,
    pub keywords: Vec<String>,
    pub keywords_any: bool,
    pub tags: Vec<TagRow>,
    pub min_rating: Option<u8>,
    /// The star mark (set in the lightbox): at least this many stars.
    pub min_mark_stars: Option<u8>,
    /// The colour mark.
    pub mark_color: Option<MarkColor>,
    pub only_errors: bool,
    pub space: Option<SpaceId>,
    /// A single folder chosen in the sidebar: the space it was clicked under (for the highlight; `None` when no
    /// space lists it) and the scope. It is searched alone (the space is `None` then).
    pub folder: Option<(Option<SpaceId>, FolderScope)>,
    pub sort: SortField,
    pub sort_desc: bool,
}

impl Default for SearchForm {
    fn default() -> Self {
        Self {
            text: String::new(),
            iso_min: String::new(),
            iso_max: String::new(),
            f_min: String::new(),
            f_max: String::new(),
            exposure_min: String::new(),
            exposure_max: String::new(),
            focal_min: String::new(),
            focal_max: String::new(),
            size_mb_min: String::new(),
            size_mb_max: String::new(),
            min_mp: String::new(),
            duration_min: String::new(),
            duration_max: String::new(),
            lat: String::new(),
            lon: String::new(),
            radius_km: String::new(),
            bbox_min_lat: String::new(),
            bbox_min_lon: String::new(),
            bbox_max_lat: String::new(),
            bbox_max_lon: String::new(),
            persons: String::new(),
            event: String::new(),
            category: String::new(),
            sublocation: String::new(),
            city: String::new(),
            region: String::new(),
            country: String::new(),
            creator: String::new(),
            credit: String::new(),
            caption: String::new(),
            job_id: String::new(),
            path_contains: String::new(),
            taken_from: None,
            taken_to: None,
            make: None,
            model: None,
            lens: None,
            photo: true,
            video: true,
            gps_mode: GpsMode::Any,
            keywords: Vec::new(),
            keywords_any: false,
            tags: Vec::new(),
            min_rating: None,
            min_mark_stars: None,
            mark_color: None,
            only_errors: false,
            space: None,
            folder: None,
            sort: SortField::TakenAt,
            sort_desc: true,
        }
    }
}

const ERR_NUMBER: &str = "form.err.number";
const ERR_RANGE: &str = "form.err.range";
const ERR_NEGATIVE: &str = "form.err.negative";

/// Number as typed: trimmed, `,` allowed as decimal separator (no thousands separators); `None` = empty.
fn parse_num(s: &str) -> Result<Option<f64>, ()> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let v: f64 = s.replace(',', ".").parse().map_err(|_| ())?;
    if v.is_finite() { Ok(Some(v)) } else { Err(()) }
}

/// Exposure: decimal number or fraction `a/b` (b != 0), in seconds.
fn parse_exposure(s: &str) -> Result<Option<f64>, ()> {
    match s.trim().split_once('/') {
        None => parse_num(s),
        Some((a, b)) => match (parse_num(a)?, parse_num(b)?) {
            (Some(a), Some(b)) if b != 0.0 && a != 0.0 => Ok(Some(a / b)),
            _ => Err(()),
        },
    }
}

fn opt(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

fn fmt_num(v: f64) -> String {
    format!("{v}")
}

fn fmt_exposure(v: f64) -> String {
    if v > 0.0 && v < 1.0 {
        let x = 1.0 / v;
        let r = x.round();
        if r >= 1.0 && (x - r).abs() <= 0.005 * r {
            return format!("1/{r}");
        }
    }
    fmt_num(v)
}

type Parser = fn(&str) -> Result<Option<f64>, ()>;

struct Collector(Vec<FormError>);

impl Collector {
    fn err(&mut self, field: Field, key: &'static str) {
        self.0.push(FormError { field, key });
    }

    fn parsed(&mut self, r: Result<Option<f64>, ()>, field: Field, key: &'static str) -> Option<f64> {
        match r {
            Ok(Some(v)) if v < 0.0 => {
                self.err(field, ERR_NEGATIVE);
                None
            }
            Ok(v) => v,
            Err(()) => {
                self.err(field, key);
                None
            }
        }
    }

    /// Range of two number fields; `min > max` is reported at both fields.
    fn range(
        &mut self,
        (smin, fmin): (&str, Field),
        (smax, fmax): (&str, Field),
        parse: Parser,
        key: &'static str,
        scale: f64,
    ) -> NumRange {
        let min = self.parsed(parse(smin), fmin, key);
        let max = self.parsed(parse(smax), fmax, key);
        if let (Some(a), Some(b)) = (min, max)
            && a > b
        {
            self.err(fmin, ERR_RANGE);
            self.err(fmax, ERR_RANGE);
        }
        // scaling can overflow (1e308 MB): check again afterwards
        let mut scaled = |v: Option<f64>, field: Field| {
            let v = v.map(|v| if scale == 1.0 { v } else { (v * scale).round() });
            if v.is_some_and(|v| !v.is_finite()) {
                self.err(field, ERR_NUMBER);
                return None;
            }
            v
        };
        NumRange {
            min: scaled(min, fmin),
            max: scaled(max, fmax),
        }
    }

    /// Required number within `[-limit, limit]`; an empty or garbage value is a number error.
    fn coord(&mut self, s: &str, field: Field, limit: f64, key: &'static str) -> f64 {
        match parse_num(s) {
            Ok(Some(v)) if v.abs() <= limit => v,
            Ok(Some(_)) => {
                self.err(field, key);
                0.0
            }
            _ => {
                self.err(field, ERR_NUMBER);
                0.0
            }
        }
    }
}

impl SearchForm {
    /// Validates the form and builds the [`Query`]; invalid input is reported per field, never silently applied.
    pub fn to_query(&self) -> Result<Query, Vec<FormError>> {
        let mut c = Collector(Vec::new());
        let plain = |c: &mut Collector, a: (&str, Field), b: (&str, Field)| c.range(a, b, parse_num, ERR_NUMBER, 1.0);
        let iso = plain(&mut c, (&self.iso_min, Field::IsoMin), (&self.iso_max, Field::IsoMax));
        let f_number = plain(
            &mut c,
            (&self.f_min, Field::FNumberMin),
            (&self.f_max, Field::FNumberMax),
        );
        let exposure_s = c.range(
            (&self.exposure_min, Field::ExposureMin),
            (&self.exposure_max, Field::ExposureMax),
            parse_exposure,
            "form.err.exposure",
            1.0,
        );
        let focal_mm = plain(
            &mut c,
            (&self.focal_min, Field::FocalMin),
            (&self.focal_max, Field::FocalMax),
        );
        let size_bytes = c.range(
            (&self.size_mb_min, Field::SizeMbMin),
            (&self.size_mb_max, Field::SizeMbMax),
            parse_num,
            ERR_NUMBER,
            1_000_000.0,
        );
        let duration_s = plain(
            &mut c,
            (&self.duration_min, Field::DurationMin),
            (&self.duration_max, Field::DurationMax),
        );
        let min_megapixels = {
            let r = parse_num(&self.min_mp);
            c.parsed(r, Field::MinMegapixels, ERR_NUMBER)
        };

        if let (Some(a), Some(b)) = (self.taken_from, self.taken_to)
            && a > b
        {
            c.err(Field::TakenFrom, "form.err.date_range");
            c.err(Field::TakenTo, "form.err.date_range");
        }

        let gps = match self.gps_mode {
            GpsMode::Any => GpsFilter::Any,
            GpsMode::Has => GpsFilter::Has,
            GpsMode::Missing => GpsFilter::Missing,
            GpsMode::Radius => {
                let lat = c.coord(&self.lat, Field::Lat, 90.0, "form.err.lat");
                let lon = c.coord(&self.lon, Field::Lon, 180.0, "form.err.lon");
                let km = match parse_num(&self.radius_km) {
                    Ok(Some(v)) if v > 0.0 && v <= 20000.0 => v,
                    Ok(Some(_)) => {
                        c.err(Field::RadiusKm, "form.err.radius");
                        0.0
                    }
                    _ => {
                        c.err(Field::RadiusKm, ERR_NUMBER);
                        0.0
                    }
                };
                GpsFilter::Radius { lat, lon, km }
            }
            GpsMode::BBox => {
                let min_lat = c.coord(&self.bbox_min_lat, Field::BoxMinLat, 90.0, "form.err.lat");
                let min_lon = c.coord(&self.bbox_min_lon, Field::BoxMinLon, 180.0, "form.err.lon");
                let max_lat = c.coord(&self.bbox_max_lat, Field::BoxMaxLat, 90.0, "form.err.lat");
                let max_lon = c.coord(&self.bbox_max_lon, Field::BoxMaxLon, 180.0, "form.err.lon");
                if min_lat > max_lat {
                    c.err(Field::BoxMinLat, ERR_RANGE);
                    c.err(Field::BoxMaxLat, ERR_RANGE);
                }
                GpsFilter::BBox {
                    min_lat,
                    min_lon,
                    max_lat,
                    max_lon,
                }
            }
        };

        let mut tags = Vec::new();
        for (i, row) in self.tags.iter().enumerate() {
            let key = row.key.trim();
            let mut value = row.value.trim().to_string();
            if key.is_empty() {
                c.err(Field::Tag(i), "form.err.tag_key");
            }
            if row.op == TagOp::Exists {
                value.clear();
            } else if value.is_empty() {
                c.err(Field::Tag(i), "form.err.tag_value");
            } else if matches!(row.op, TagOp::Gt | TagOp::Lt) {
                match parse_num(&value) {
                    Ok(Some(v)) => value = fmt_num(v),
                    _ => c.err(Field::Tag(i), ERR_NUMBER),
                }
            }
            tags.push(TagCond {
                ns: row.ns,
                key: key.to_string(),
                op: row.op,
                value,
            });
        }

        if !c.0.is_empty() {
            return Err(c.0);
        }
        let kinds = match (self.photo, self.video) {
            (true, false) => vec![FileKind::Image],
            (false, true) => vec![FileKind::Video],
            _ => Vec::new(),
        };
        let o = |s: &Option<String>| s.as_deref().and_then(opt);
        Ok(Query {
            text: opt(&self.text),
            space: self.space,
            folder: self.folder.as_ref().map(|(_, scope)| scope.clone()),
            hide_raw: false, // wired to the form in a later task
            kinds,
            taken_from: self.taken_from,
            taken_to: self.taken_to,
            make: o(&self.make),
            model: o(&self.model),
            lens: o(&self.lens),
            iso,
            f_number,
            exposure_s,
            focal_mm,
            size_bytes,
            min_megapixels,
            duration_s,
            gps,
            keywords: self.keywords.clone(),
            keywords_match: if self.keywords_any { Match::Any } else { Match::All },
            persons: self
                .persons
                .split(';')
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect(),
            event: opt(&self.event),
            category: opt(&self.category),
            sublocation: opt(&self.sublocation),
            city: opt(&self.city),
            region: opt(&self.region),
            country: opt(&self.country),
            creator: opt(&self.creator),
            credit_or_source: opt(&self.credit),
            caption_contains: opt(&self.caption),
            job_id: opt(&self.job_id),
            min_rating: self.min_rating,
            min_mark_stars: self.min_mark_stars,
            mark_color: self.mark_color,
            tags,
            path_contains: opt(&self.path_contains),
            only_errors: self.only_errors,
            sort: self.sort,
            sort_desc: self.sort_desc,
            // the new IPTC filters (title, copyright, ..., max_urgency, iptc_created_*) are wired to the form in Task 3
            ..Query::default()
        })
    }

    /// Form showing `q` (numbers with a decimal point, short exposures as `1/x`).
    pub fn from_query(q: &Query) -> SearchForm {
        let n = |v: Option<f64>| v.map(fmt_num).unwrap_or_default();
        let e = |v: Option<f64>| v.map(fmt_exposure).unwrap_or_default();
        let mb = |v: Option<f64>| n(v.map(|b| b / 1_000_000.0));
        let s = |v: &Option<String>| v.clone().unwrap_or_default();
        let mut f = SearchForm {
            text: s(&q.text),
            iso_min: n(q.iso.min),
            iso_max: n(q.iso.max),
            f_min: n(q.f_number.min),
            f_max: n(q.f_number.max),
            exposure_min: e(q.exposure_s.min),
            exposure_max: e(q.exposure_s.max),
            focal_min: n(q.focal_mm.min),
            focal_max: n(q.focal_mm.max),
            size_mb_min: mb(q.size_bytes.min),
            size_mb_max: mb(q.size_bytes.max),
            min_mp: n(q.min_megapixels),
            duration_min: n(q.duration_s.min),
            duration_max: n(q.duration_s.max),
            persons: q.persons.join("; "),
            event: s(&q.event),
            category: s(&q.category),
            sublocation: s(&q.sublocation),
            city: s(&q.city),
            region: s(&q.region),
            country: s(&q.country),
            creator: s(&q.creator),
            credit: s(&q.credit_or_source),
            caption: s(&q.caption_contains),
            job_id: s(&q.job_id),
            path_contains: s(&q.path_contains),
            taken_from: q.taken_from,
            taken_to: q.taken_to,
            make: q.make.clone(),
            model: q.model.clone(),
            lens: q.lens.clone(),
            photo: q.kinds.is_empty() || q.kinds.contains(&FileKind::Image),
            video: q.kinds.is_empty() || q.kinds.contains(&FileKind::Video),
            keywords: q.keywords.clone(),
            keywords_any: q.keywords_match == Match::Any,
            tags: q
                .tags
                .iter()
                .map(|t| TagRow {
                    ns: t.ns,
                    key: t.key.clone(),
                    op: t.op,
                    value: t.value.clone(),
                })
                .collect(),
            min_rating: q.min_rating,
            min_mark_stars: q.min_mark_stars,
            mark_color: q.mark_color,
            only_errors: q.only_errors,
            // one selection only: a folder wins over a space
            space: if q.folder.is_some() { None } else { q.space },
            folder: q.folder.clone().map(|scope| (q.space, scope)),
            sort: q.sort,
            sort_desc: q.sort_desc,
            ..SearchForm::default()
        };
        match q.gps {
            GpsFilter::Any => {}
            GpsFilter::Has => f.gps_mode = GpsMode::Has,
            GpsFilter::Missing => f.gps_mode = GpsMode::Missing,
            GpsFilter::Radius { lat, lon, km } => {
                f.gps_mode = GpsMode::Radius;
                f.lat = fmt_num(lat);
                f.lon = fmt_num(lon);
                f.radius_km = fmt_num(km);
            }
            GpsFilter::BBox {
                min_lat,
                min_lon,
                max_lat,
                max_lon,
            } => {
                f.gps_mode = GpsMode::BBox;
                f.bbox_min_lat = fmt_num(min_lat);
                f.bbox_min_lon = fmt_num(min_lon);
                f.bbox_max_lat = fmt_num(max_lat);
                f.bbox_max_lon = fmt_num(max_lon);
            }
        }
        f
    }
}

impl SearchForm {
    /// Takes a box (as drawn on the map) as the GPS filter. Anything else is ignored.
    pub fn set_bbox(&mut self, area: &GpsFilter) {
        if let GpsFilter::BBox {
            min_lat,
            min_lon,
            max_lat,
            max_lon,
        } = *area
        {
            self.gps_mode = GpsMode::BBox;
            self.bbox_min_lat = fmt_num(min_lat);
            self.bbox_min_lon = fmt_num(min_lon);
            self.bbox_max_lat = fmt_num(max_lat);
            self.bbox_max_lon = fmt_num(max_lon);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Similar {
    Camera,
    Day,
    Place,
}

/// "Find similar" query for the file `detail`; `None` when the needed metadata is missing.
pub fn similar(detail: &FileDetail, by: Similar, space: Option<SpaceId>) -> Option<Query> {
    let m = &detail.meta;
    let base = Query {
        space,
        ..Query::default()
    };
    match by {
        Similar::Camera => {
            let make = m.make.as_deref().and_then(opt)?;
            let model = m.model.as_deref().and_then(opt)?;
            Some(Query {
                make: Some(make),
                model: Some(model),
                ..base
            })
        }
        Similar::Day => {
            let day = NaiveDate::parse_from_str(m.taken_at.as_deref()?.get(..10)?, "%Y-%m-%d").ok()?;
            Some(Query {
                taken_from: Some(day),
                taken_to: Some(day),
                ..base
            })
        }
        Similar::Place => Some(Query {
            gps: GpsFilter::Radius {
                lat: m.lat?,
                lon: m.lon?,
                km: 1.0,
            },
            ..base
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::MediaMeta;

    fn keys(r: Result<Query, Vec<FormError>>) -> Vec<(Field, &'static str)> {
        r.expect_err("expected errors")
            .into_iter()
            .map(|e| (e.field, e.key))
            .collect()
    }

    #[test]
    fn decimal_comma_and_point() {
        let f = SearchForm {
            f_min: "2,8".into(),
            f_max: " 4.5 ".into(),
            ..Default::default()
        };
        let q = f.to_query().unwrap();
        assert_eq!(
            q.f_number,
            NumRange {
                min: Some(2.8),
                max: Some(4.5)
            }
        );
        let g = SearchForm {
            iso_min: "1.000,5".into(),
            ..Default::default()
        };
        assert_eq!(keys(g.to_query()), [(Field::IsoMin, "form.err.number")]);
    }

    #[test]
    fn exposure_fraction_and_decimal() {
        let q = |s: &str| {
            SearchForm {
                exposure_min: s.into(),
                ..Default::default()
            }
            .to_query()
        };
        assert_eq!(q("1/250").unwrap().exposure_s.min, Some(0.004));
        assert_eq!(q("0,5").unwrap().exposure_s.min, Some(0.5));
        assert_eq!(keys(q("1/0")), [(Field::ExposureMin, "form.err.exposure")]);
        assert_eq!(keys(q("x/2")), [(Field::ExposureMin, "form.err.exposure")]);
    }

    #[test]
    fn min_greater_than_max_marks_both_fields() {
        let f = SearchForm {
            iso_min: "800".into(),
            iso_max: "100".into(),
            ..Default::default()
        };
        assert_eq!(
            keys(f.to_query()),
            [(Field::IsoMin, "form.err.range"), (Field::IsoMax, "form.err.range")]
        );
        let eq = SearchForm {
            iso_min: "100".into(),
            iso_max: "100".into(),
            ..Default::default()
        };
        assert!(eq.to_query().is_ok());
    }

    #[test]
    fn size_mb_to_bytes() {
        let f = SearchForm {
            size_mb_min: "1,5".into(),
            size_mb_max: "20".into(),
            ..Default::default()
        };
        assert_eq!(
            f.to_query().unwrap().size_bytes,
            NumRange {
                min: Some(1_500_000.0),
                max: Some(20_000_000.0)
            }
        );
        let g = SearchForm {
            size_mb_min: "1,234567".into(),
            ..Default::default()
        };
        assert_eq!(g.to_query().unwrap().size_bytes.min, Some(1_234_567.0));
    }

    #[test]
    fn date_range_reversed_is_error() {
        let d = |d| NaiveDate::from_ymd_opt(2024, 12, d);
        let f = SearchForm {
            taken_from: d(24),
            taken_to: d(1),
            ..Default::default()
        };
        assert_eq!(
            keys(f.to_query()),
            [
                (Field::TakenFrom, "form.err.date_range"),
                (Field::TakenTo, "form.err.date_range")
            ]
        );
        let ok = SearchForm {
            taken_from: d(1),
            taken_to: d(1),
            ..Default::default()
        };
        assert!(ok.to_query().is_ok());
    }

    #[test]
    fn gps_validation() {
        let radius = |lat: &str, lon: &str, km: &str| SearchForm {
            gps_mode: GpsMode::Radius,
            lat: lat.into(),
            lon: lon.into(),
            radius_km: km.into(),
            ..Default::default()
        };
        assert_eq!(keys(radius("91", "0", "5").to_query()), [(Field::Lat, "form.err.lat")]);
        assert_eq!(
            keys(radius("0", "-181", "5").to_query()),
            [(Field::Lon, "form.err.lon")]
        );
        assert_eq!(
            keys(radius("0", "0", "0").to_query()),
            [(Field::RadiusKm, "form.err.radius")]
        );
        assert_eq!(
            keys(radius("0", "0", "20001").to_query()),
            [(Field::RadiusKm, "form.err.radius")]
        );
        assert_eq!(
            radius("48,1", "11.5", "5").to_query().unwrap().gps,
            GpsFilter::Radius {
                lat: 48.1,
                lon: 11.5,
                km: 5.0
            }
        );
        let bbox = |a: &str, b: &str, c: &str, d: &str| SearchForm {
            gps_mode: GpsMode::BBox,
            bbox_min_lat: a.into(),
            bbox_min_lon: b.into(),
            bbox_max_lat: c.into(),
            bbox_max_lon: d.into(),
            ..Default::default()
        };
        assert_eq!(
            keys(bbox("50", "0", "40", "10").to_query()),
            [
                (Field::BoxMinLat, "form.err.range"),
                (Field::BoxMaxLat, "form.err.range")
            ]
        );
        // across the date line
        assert!(bbox("40", "170", "50", "-170").to_query().is_ok());
    }

    #[test]
    fn both_or_no_kinds_mean_all() {
        let k = |photo, video| {
            SearchForm {
                photo,
                video,
                ..Default::default()
            }
            .to_query()
            .unwrap()
            .kinds
        };
        assert!(k(true, true).is_empty() && k(false, false).is_empty());
        assert_eq!(k(true, false), [FileKind::Image]);
        assert_eq!(k(false, true), [FileKind::Video]);
    }

    fn row(key: &str, op: TagOp, value: &str) -> TagRow {
        TagRow {
            ns: TagNs::Exif,
            key: key.into(),
            op,
            value: value.into(),
        }
    }

    #[test]
    fn tag_rows_validation() {
        let f = SearchForm {
            tags: vec![
                row("", TagOp::Eq, "x"),
                row("K", TagOp::Contains, " "),
                row("K", TagOp::Gt, "abc"),
                row("K", TagOp::Exists, ""),
                row("K", TagOp::Lt, "2,5"),
            ],
            ..Default::default()
        };
        assert_eq!(
            keys(f.to_query()),
            [
                (Field::Tag(0), "form.err.tag_key"),
                (Field::Tag(1), "form.err.tag_value"),
                (Field::Tag(2), "form.err.number"),
            ]
        );
        let ok = SearchForm {
            tags: vec![row("K", TagOp::Exists, ""), row("K", TagOp::Lt, "2,5")],
            ..Default::default()
        };
        assert_eq!(ok.to_query().unwrap().tags[1].value, "2.5");
    }

    fn full_form() -> SearchForm {
        let d = |d| NaiveDate::from_ymd_opt(2024, 12, d);
        SearchForm {
            text: "strand".into(),
            iso_min: "100".into(),
            iso_max: "3200".into(),
            f_min: "1,8".into(),
            f_max: "2.8".into(),
            exposure_min: "1/1000".into(),
            exposure_max: "0,5".into(),
            focal_min: "24".into(),
            focal_max: "70".into(),
            size_mb_min: "1,234567".into(),
            size_mb_max: "50".into(),
            min_mp: "12".into(),
            duration_min: "1".into(),
            duration_max: "90,5".into(),
            gps_mode: GpsMode::BBox,
            bbox_min_lat: "40".into(),
            bbox_min_lon: "-10".into(),
            bbox_max_lat: "50".into(),
            bbox_max_lon: "10".into(),
            persons: "Anna;  Bob ;".into(),
            event: "Hochzeit".into(),
            category: "Familie".into(),
            sublocation: "Pier".into(),
            city: "Rom".into(),
            region: "Lazio".into(),
            country: "Italien".into(),
            creator: "Ich".into(),
            credit: "Agentur".into(),
            caption: "Sonne".into(),
            job_id: "J-1".into(),
            path_contains: "2024/".into(),
            taken_from: d(1),
            taken_to: d(24),
            make: Some("Canon".into()),
            model: Some("R5".into()),
            lens: Some("RF 24-70".into()),
            photo: true,
            video: false,
            keywords: vec!["a".into(), "b".into()],
            keywords_any: true,
            tags: vec![
                TagRow {
                    ns: TagNs::Xmp,
                    key: "Rating".into(),
                    op: TagOp::Gt,
                    value: "3".into(),
                },
                row("Flash", TagOp::Exists, ""),
            ],
            min_rating: Some(4),
            min_mark_stars: Some(2),
            mark_color: Some(MarkColor::Yellow),
            only_errors: true,
            space: Some(7),
            sort: SortField::Size,
            sort_desc: false,
            ..Default::default()
        }
    }

    #[test]
    fn form_roundtrips_every_field() {
        let q = full_form().to_query().unwrap();
        assert_eq!(q.persons, ["Anna", "Bob"]);
        assert_eq!(q.size_bytes.min, Some(1_234_567.0));
        assert_eq!((q.min_mark_stars, q.mark_color), (Some(2), Some(MarkColor::Yellow)));
        let back = SearchForm::from_query(&q);
        assert_eq!(back.exposure_min, "1/1000");
        assert_eq!(back.f_max, "2.8");
        assert_eq!(back.persons, "Anna; Bob");
        assert_eq!(back.to_query().unwrap(), q);
        let r = SearchForm {
            gps_mode: GpsMode::Radius,
            lat: "1".into(),
            lon: "2".into(),
            radius_km: "3".into(),
            ..full_form()
        };
        let q = r.to_query().unwrap();
        assert_eq!(SearchForm::from_query(&q).to_query().unwrap(), q);
        assert_eq!(SearchForm::from_query(&Query::default()), SearchForm::default());
    }

    #[test]
    fn folder_maps_to_the_query_and_back() {
        let scope = FolderScope::new(4, "2024/Rom");
        let f = SearchForm {
            folder: Some((Some(3), scope.clone())),
            ..Default::default()
        };
        let q = f.to_query().unwrap();
        assert_eq!((q.space, q.folder.clone()), (None, Some(scope.clone())));
        // the space it was clicked under is not part of the query: loading restores the scope
        assert_eq!(SearchForm::from_query(&q).folder, Some((None, scope.clone())));
        // one selection only: a query with both a space and a folder gives the folder
        let both = Query { space: Some(3), ..q };
        let back = SearchForm::from_query(&both);
        assert_eq!((back.space, back.folder), (None, Some((Some(3), scope))));
    }

    fn detail(meta: MediaMeta) -> FileDetail {
        FileDetail {
            id: 1,
            root_id: 1,
            rel_path: "a.jpg".into(),
            name: "a.jpg".into(),
            kind: FileKind::Image,
            size: 1,
            mtime: 0,
            meta,
            keywords: vec![],
            persons: vec![],
            categories: vec![],
            tags: vec![],
            error: None,
        }
    }

    #[test]
    fn similar_queries() {
        let d = detail(MediaMeta {
            make: Some("Canon".into()),
            model: Some("R5".into()),
            taken_at: Some("2024-12-24T18:30:00".into()),
            lat: Some(48.1),
            lon: Some(11.5),
            ..Default::default()
        });
        assert_eq!(
            similar(&d, Similar::Camera, Some(3)).unwrap(),
            Query {
                space: Some(3),
                make: Some("Canon".into()),
                model: Some("R5".into()),
                ..Query::default()
            }
        );
        let day = NaiveDate::from_ymd_opt(2024, 12, 24);
        let q = similar(&d, Similar::Day, None).unwrap();
        assert_eq!((q.taken_from, q.taken_to), (day, day));
        let q = similar(&d, Similar::Place, None).unwrap();
        assert_eq!(
            q.gps,
            GpsFilter::Radius {
                lat: 48.1,
                lon: 11.5,
                km: 1.0
            }
        );
        let empty = detail(MediaMeta {
            make: Some("Canon".into()),
            ..Default::default()
        });
        for by in [Similar::Camera, Similar::Day, Similar::Place] {
            assert_eq!(similar(&empty, by, None), None);
        }
    }

    #[test]
    fn negative_numbers_are_rejected() {
        let neg = |f: fn(&mut SearchForm)| {
            let mut form = SearchForm::default();
            f(&mut form);
            keys(form.to_query())
        };
        assert_eq!(
            neg(|f| f.iso_min = "-100".into()),
            [(Field::IsoMin, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.f_max = "-2,8".into()),
            [(Field::FNumberMax, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.exposure_min = "-1/250".into()),
            [(Field::ExposureMin, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.focal_max = "-5".into()),
            [(Field::FocalMax, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.size_mb_min = "-1".into()),
            [(Field::SizeMbMin, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.min_mp = "-12".into()),
            [(Field::MinMegapixels, "form.err.negative")]
        );
        assert_eq!(
            neg(|f| f.duration_max = "-3".into()),
            [(Field::DurationMax, "form.err.negative")]
        );
        // zero stays valid
        let zero = SearchForm {
            iso_min: "0".into(),
            duration_min: "0".into(),
            ..Default::default()
        };
        assert!(zero.to_query().is_ok());
    }

    #[test]
    fn scaled_values_must_stay_finite() {
        let f = SearchForm {
            size_mb_max: "1e308".into(),
            ..Default::default()
        };
        assert_eq!(keys(f.to_query()), [(Field::SizeMbMax, "form.err.number")]);
    }

    #[test]
    fn exposure_zero_fraction_is_an_error() {
        let f = SearchForm {
            exposure_min: "0/1".into(),
            ..Default::default()
        };
        assert_eq!(keys(f.to_query()), [(Field::ExposureMin, "form.err.exposure")]);
    }

    #[test]
    fn persons_are_separated_by_semicolons() {
        let f = SearchForm {
            persons: "Meier, Anna; Bob ;".into(),
            ..Default::default()
        };
        assert_eq!(f.to_query().unwrap().persons, ["Meier, Anna", "Bob"]);
        // a saved search holds a list, not text: names with a comma survive the round trip
        let back = SearchForm::from_query(&f.to_query().unwrap());
        assert_eq!(back.persons, "Meier, Anna; Bob");
        assert_eq!(back.to_query().unwrap().persons, ["Meier, Anna", "Bob"]);
    }
    #[test]
    fn garbage_is_reported_not_applied() {
        let f = SearchForm {
            iso_min: "abc".into(),
            ..Default::default()
        };
        assert_eq!(keys(f.to_query()), [(Field::IsoMin, "form.err.number")]);
    }
}
