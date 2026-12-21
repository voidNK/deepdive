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
    Title,
    Headline,
    Copyright,
    CreatorTitle,
    Instructions,
    CountryCode,
    SupplementalCategory,
    DescriptionWriter,
    UsageTerms,
    CopyrightOwner,
    CreatorContact,
    Genre,
    SceneCodes,
    SubjectCodes,
    Organisations,
    LocationShown,
    LocationCreated,
    DigitalSourceType,
    ModelRelease,
    PropertyRelease,
    MaxUrgency,
    IptcCreatedFrom,
    IptcCreatedTo,
    /// "Hide RAW files" (a check box, never an error).
    HideRaw,
    /// Tag row at this index (key or value).
    Tag(usize),
}

/// One variant per value the form holds, for counting the active filters of a tab (see [`SearchForm::is_active`]).
/// Not the error marking ([`Field`]); the sort is no filter and is not listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormValue {
    Text,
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
    Title,
    Headline,
    Copyright,
    CreatorTitle,
    Instructions,
    CountryCode,
    SupplementalCategory,
    DescriptionWriter,
    UsageTerms,
    CopyrightOwner,
    CreatorContact,
    Genre,
    SceneCodes,
    SubjectCodes,
    Organisations,
    LocationShown,
    LocationCreated,
    DigitalSourceType,
    ModelRelease,
    PropertyRelease,
    TakenFrom,
    TakenTo,
    Type,
    HideRaw,
    Keywords,
    Make,
    Model,
    Lens,
    Gps,
    MaxUrgency,
    IptcCreatedFrom,
    IptcCreatedTo,
    MinRating,
    MarkStars,
    MarkColor,
    OnlyErrors,
    /// Tag condition row at this index.
    Tag(usize),
}

impl From<Field> for FormValue {
    /// The value an input field edits (the position fields of the radius and the box belong to the GPS filter).
    fn from(field: Field) -> FormValue {
        match field {
            Field::Text => FormValue::Text,
            Field::TakenFrom => FormValue::TakenFrom,
            Field::TakenTo => FormValue::TakenTo,
            Field::IsoMin => FormValue::IsoMin,
            Field::IsoMax => FormValue::IsoMax,
            Field::FNumberMin => FormValue::FNumberMin,
            Field::FNumberMax => FormValue::FNumberMax,
            Field::ExposureMin => FormValue::ExposureMin,
            Field::ExposureMax => FormValue::ExposureMax,
            Field::FocalMin => FormValue::FocalMin,
            Field::FocalMax => FormValue::FocalMax,
            Field::SizeMbMin => FormValue::SizeMbMin,
            Field::SizeMbMax => FormValue::SizeMbMax,
            Field::MinMegapixels => FormValue::MinMegapixels,
            Field::DurationMin => FormValue::DurationMin,
            Field::DurationMax => FormValue::DurationMax,
            Field::Lat
            | Field::Lon
            | Field::RadiusKm
            | Field::BoxMinLat
            | Field::BoxMinLon
            | Field::BoxMaxLat
            | Field::BoxMaxLon => FormValue::Gps,
            Field::Persons => FormValue::Persons,
            Field::Event => FormValue::Event,
            Field::Category => FormValue::Category,
            Field::Sublocation => FormValue::Sublocation,
            Field::City => FormValue::City,
            Field::Region => FormValue::Region,
            Field::Country => FormValue::Country,
            Field::Creator => FormValue::Creator,
            Field::Credit => FormValue::Credit,
            Field::Caption => FormValue::Caption,
            Field::JobId => FormValue::JobId,
            Field::PathContains => FormValue::PathContains,
            Field::Title => FormValue::Title,
            Field::Headline => FormValue::Headline,
            Field::Copyright => FormValue::Copyright,
            Field::CreatorTitle => FormValue::CreatorTitle,
            Field::Instructions => FormValue::Instructions,
            Field::CountryCode => FormValue::CountryCode,
            Field::SupplementalCategory => FormValue::SupplementalCategory,
            Field::DescriptionWriter => FormValue::DescriptionWriter,
            Field::UsageTerms => FormValue::UsageTerms,
            Field::CopyrightOwner => FormValue::CopyrightOwner,
            Field::CreatorContact => FormValue::CreatorContact,
            Field::Genre => FormValue::Genre,
            Field::SceneCodes => FormValue::SceneCodes,
            Field::SubjectCodes => FormValue::SubjectCodes,
            Field::Organisations => FormValue::Organisations,
            Field::LocationShown => FormValue::LocationShown,
            Field::LocationCreated => FormValue::LocationCreated,
            Field::DigitalSourceType => FormValue::DigitalSourceType,
            Field::ModelRelease => FormValue::ModelRelease,
            Field::PropertyRelease => FormValue::PropertyRelease,
            Field::MaxUrgency => FormValue::MaxUrgency,
            Field::IptcCreatedFrom => FormValue::IptcCreatedFrom,
            Field::IptcCreatedTo => FormValue::IptcCreatedTo,
            Field::HideRaw => FormValue::HideRaw,
            Field::Tag(i) => FormValue::Tag(i),
        }
    }
}

/// The tabs of the search form, in their order. Which fields each one shows is the form's business (`ui::filters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FormTab {
    #[default]
    General,
    Content,
    Location,
    Rights,
    Technical,
    File,
    Tags,
}

impl FormTab {
    pub const ALL: [FormTab; 7] = [
        FormTab::General,
        FormTab::Content,
        FormTab::Location,
        FormTab::Rights,
        FormTab::Technical,
        FormTab::File,
        FormTab::Tags,
    ];

    /// Catalog key of the tab's name.
    pub fn key(self) -> &'static str {
        match self {
            FormTab::General => "form.tab.general",
            FormTab::Content => "form.tab.content",
            FormTab::Location => "form.tab.location",
            FormTab::Rights => "form.tab.rights",
            FormTab::Technical => "form.tab.technical",
            FormTab::File => "form.tab.file",
            FormTab::Tags => "form.tab.tags",
        }
    }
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
    pub title: String,
    pub headline: String,
    pub copyright: String,
    pub creator_title: String,
    pub instructions: String,
    pub country_code: String,
    pub supplemental_category: String,
    pub description_writer: String,
    pub usage_terms: String,
    pub copyright_owner: String,
    pub creator_contact: String,
    pub genre: String,
    pub scene_codes: String,
    pub subject_codes: String,
    pub organisations: String,
    pub location_shown: String,
    pub location_created: String,
    pub digital_source_type: String,
    pub model_release: String,
    pub property_release: String,
    /// "At most this urgency" (1-8 are offered).
    pub max_urgency: Option<u8>,
    /// The date the IPTC data was created (not the taken date).
    pub iptc_created_from: Option<NaiveDate>,
    pub iptc_created_to: Option<NaiveDate>,
    /// Leave RAW files out of the results.
    pub hide_raw: bool,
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
            title: String::new(),
            headline: String::new(),
            copyright: String::new(),
            creator_title: String::new(),
            instructions: String::new(),
            country_code: String::new(),
            supplemental_category: String::new(),
            description_writer: String::new(),
            usage_terms: String::new(),
            copyright_owner: String::new(),
            creator_contact: String::new(),
            genre: String::new(),
            scene_codes: String::new(),
            subject_codes: String::new(),
            organisations: String::new(),
            location_shown: String::new(),
            location_created: String::new(),
            digital_source_type: String::new(),
            model_release: String::new(),
            property_release: String::new(),
            max_urgency: None,
            iptc_created_from: None,
            iptc_created_to: None,
            hide_raw: false,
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

        if let (Some(a), Some(b)) = (self.iptc_created_from, self.iptc_created_to)
            && a > b
        {
            c.err(Field::IptcCreatedFrom, "form.err.date_range");
            c.err(Field::IptcCreatedTo, "form.err.date_range");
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
            hide_raw: self.hide_raw,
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
            title: opt(&self.title),
            headline: opt(&self.headline),
            copyright: opt(&self.copyright),
            creator_title: opt(&self.creator_title),
            instructions: opt(&self.instructions),
            country_code: opt(&self.country_code),
            supplemental_category: opt(&self.supplemental_category),
            description_writer: opt(&self.description_writer),
            usage_terms: opt(&self.usage_terms),
            copyright_owner: opt(&self.copyright_owner),
            creator_contact: opt(&self.creator_contact),
            genre: opt(&self.genre),
            scene_codes: opt(&self.scene_codes),
            subject_codes: opt(&self.subject_codes),
            organisations: opt(&self.organisations),
            location_shown: opt(&self.location_shown),
            location_created: opt(&self.location_created),
            digital_source_type: opt(&self.digital_source_type),
            model_release: opt(&self.model_release),
            property_release: opt(&self.property_release),
            max_urgency: self.max_urgency,
            iptc_created_from: self.iptc_created_from,
            iptc_created_to: self.iptc_created_to,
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
            title: s(&q.title),
            headline: s(&q.headline),
            copyright: s(&q.copyright),
            creator_title: s(&q.creator_title),
            instructions: s(&q.instructions),
            country_code: s(&q.country_code),
            supplemental_category: s(&q.supplemental_category),
            description_writer: s(&q.description_writer),
            usage_terms: s(&q.usage_terms),
            copyright_owner: s(&q.copyright_owner),
            creator_contact: s(&q.creator_contact),
            genre: s(&q.genre),
            scene_codes: s(&q.scene_codes),
            subject_codes: s(&q.subject_codes),
            organisations: s(&q.organisations),
            location_shown: s(&q.location_shown),
            location_created: s(&q.location_created),
            digital_source_type: s(&q.digital_source_type),
            model_release: s(&q.model_release),
            property_release: s(&q.property_release),
            // the form offers 1-8 only: anything else in a saved search is dropped
            max_urgency: q.max_urgency.filter(|n| (1..=8).contains(n)),
            iptc_created_from: q.iptc_created_from,
            iptc_created_to: q.iptc_created_to,
            hide_raw: q.hide_raw,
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
    /// Whether `value` narrows the search (for the counters on the form's tabs). Text counts when it is not blank,
    /// dates and choices when set, keywords when the list is not empty (`keywords_any` alone does not count), the
    /// type when it is not "both" (what the query does), the GPS filter in every mode but "any", a tag row when it
    /// would give a condition. The position fields of the radius and the box are part of `Gps`.
    pub fn is_active(&self, value: FormValue) -> bool {
        let t = |s: &str| !s.trim().is_empty();
        let o = |s: &Option<String>| s.as_deref().is_some_and(t);
        match value {
            FormValue::Text => t(&self.text),
            FormValue::IsoMin => t(&self.iso_min),
            FormValue::IsoMax => t(&self.iso_max),
            FormValue::FNumberMin => t(&self.f_min),
            FormValue::FNumberMax => t(&self.f_max),
            FormValue::ExposureMin => t(&self.exposure_min),
            FormValue::ExposureMax => t(&self.exposure_max),
            FormValue::FocalMin => t(&self.focal_min),
            FormValue::FocalMax => t(&self.focal_max),
            FormValue::SizeMbMin => t(&self.size_mb_min),
            FormValue::SizeMbMax => t(&self.size_mb_max),
            FormValue::MinMegapixels => t(&self.min_mp),
            FormValue::DurationMin => t(&self.duration_min),
            FormValue::DurationMax => t(&self.duration_max),
            FormValue::Persons => t(&self.persons),
            FormValue::Event => t(&self.event),
            FormValue::Category => t(&self.category),
            FormValue::Sublocation => t(&self.sublocation),
            FormValue::City => t(&self.city),
            FormValue::Region => t(&self.region),
            FormValue::Country => t(&self.country),
            FormValue::Creator => t(&self.creator),
            FormValue::Credit => t(&self.credit),
            FormValue::Caption => t(&self.caption),
            FormValue::JobId => t(&self.job_id),
            FormValue::PathContains => t(&self.path_contains),
            FormValue::Title => t(&self.title),
            FormValue::Headline => t(&self.headline),
            FormValue::Copyright => t(&self.copyright),
            FormValue::CreatorTitle => t(&self.creator_title),
            FormValue::Instructions => t(&self.instructions),
            FormValue::CountryCode => t(&self.country_code),
            FormValue::SupplementalCategory => t(&self.supplemental_category),
            FormValue::DescriptionWriter => t(&self.description_writer),
            FormValue::UsageTerms => t(&self.usage_terms),
            FormValue::CopyrightOwner => t(&self.copyright_owner),
            FormValue::CreatorContact => t(&self.creator_contact),
            FormValue::Genre => t(&self.genre),
            FormValue::SceneCodes => t(&self.scene_codes),
            FormValue::SubjectCodes => t(&self.subject_codes),
            FormValue::Organisations => t(&self.organisations),
            FormValue::LocationShown => t(&self.location_shown),
            FormValue::LocationCreated => t(&self.location_created),
            FormValue::DigitalSourceType => t(&self.digital_source_type),
            FormValue::ModelRelease => t(&self.model_release),
            FormValue::PropertyRelease => t(&self.property_release),
            FormValue::TakenFrom => self.taken_from.is_some(),
            FormValue::TakenTo => self.taken_to.is_some(),
            FormValue::Type => self.photo != self.video,
            FormValue::HideRaw => self.hide_raw,
            FormValue::Keywords => self.keywords.iter().any(|k| t(k)),
            FormValue::Make => o(&self.make),
            FormValue::Model => o(&self.model),
            FormValue::Lens => o(&self.lens),
            FormValue::Gps => self.gps_mode != GpsMode::Any,
            FormValue::MaxUrgency => self.max_urgency.is_some(),
            FormValue::IptcCreatedFrom => self.iptc_created_from.is_some(),
            FormValue::IptcCreatedTo => self.iptc_created_to.is_some(),
            FormValue::MinRating => self.min_rating.is_some(),
            FormValue::MarkStars => self.min_mark_stars.is_some(),
            FormValue::MarkColor => self.mark_color.is_some(),
            FormValue::OnlyErrors => self.only_errors,
            FormValue::Tag(i) => self
                .tags
                .get(i)
                .is_some_and(|r| t(&r.key) && (r.op == TagOp::Exists || t(&r.value))),
        }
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
    fn new_iptc_values_roundtrip_and_count_as_active() {
        let d = |d| NaiveDate::from_ymd_opt(2024, 11, d);
        let mut f = SearchForm {
            hide_raw: true,
            max_urgency: Some(3),
            iptc_created_from: d(2),
            iptc_created_to: d(9),
            ..Default::default()
        };
        f.title = " v-title ".into();
        f.headline = " v-headline ".into();
        f.copyright = " v-copyright ".into();
        f.creator_title = " v-creator_title ".into();
        f.instructions = " v-instructions ".into();
        f.country_code = " v-country_code ".into();
        f.supplemental_category = " v-supplemental_category ".into();
        f.description_writer = " v-description_writer ".into();
        f.usage_terms = " v-usage_terms ".into();
        f.copyright_owner = " v-copyright_owner ".into();
        f.creator_contact = " v-creator_contact ".into();
        f.genre = " v-genre ".into();
        f.scene_codes = " v-scene_codes ".into();
        f.subject_codes = " v-subject_codes ".into();
        f.organisations = " v-organisations ".into();
        f.location_shown = " v-location_shown ".into();
        f.location_created = " v-location_created ".into();
        f.digital_source_type = " v-digital_source_type ".into();
        f.model_release = " v-model_release ".into();
        f.property_release = " v-property_release ".into();
        let q = f.to_query().unwrap();
        assert!(q.hide_raw);
        assert_eq!(
            (q.max_urgency, q.iptc_created_from, q.iptc_created_to),
            (Some(3), d(2), d(9))
        );
        assert_eq!(q.title.as_deref(), Some("v-title"));
        assert_eq!(q.headline.as_deref(), Some("v-headline"));
        assert_eq!(q.copyright.as_deref(), Some("v-copyright"));
        assert_eq!(q.creator_title.as_deref(), Some("v-creator_title"));
        assert_eq!(q.instructions.as_deref(), Some("v-instructions"));
        assert_eq!(q.country_code.as_deref(), Some("v-country_code"));
        assert_eq!(q.supplemental_category.as_deref(), Some("v-supplemental_category"));
        assert_eq!(q.description_writer.as_deref(), Some("v-description_writer"));
        assert_eq!(q.usage_terms.as_deref(), Some("v-usage_terms"));
        assert_eq!(q.copyright_owner.as_deref(), Some("v-copyright_owner"));
        assert_eq!(q.creator_contact.as_deref(), Some("v-creator_contact"));
        assert_eq!(q.genre.as_deref(), Some("v-genre"));
        assert_eq!(q.scene_codes.as_deref(), Some("v-scene_codes"));
        assert_eq!(q.subject_codes.as_deref(), Some("v-subject_codes"));
        assert_eq!(q.organisations.as_deref(), Some("v-organisations"));
        assert_eq!(q.location_shown.as_deref(), Some("v-location_shown"));
        assert_eq!(q.location_created.as_deref(), Some("v-location_created"));
        assert_eq!(q.digital_source_type.as_deref(), Some("v-digital_source_type"));
        assert_eq!(q.model_release.as_deref(), Some("v-model_release"));
        assert_eq!(q.property_release.as_deref(), Some("v-property_release"));
        // a saved search holds the trimmed values and loads back to the same query
        let back = SearchForm::from_query(&q);
        assert_eq!(back.to_query().unwrap(), q);
        assert!(back.hide_raw);
        for value in [
            FormValue::Title,
            FormValue::Headline,
            FormValue::Copyright,
            FormValue::CreatorTitle,
            FormValue::Instructions,
            FormValue::CountryCode,
            FormValue::SupplementalCategory,
            FormValue::DescriptionWriter,
            FormValue::UsageTerms,
            FormValue::CopyrightOwner,
            FormValue::CreatorContact,
            FormValue::Genre,
            FormValue::SceneCodes,
            FormValue::SubjectCodes,
            FormValue::Organisations,
            FormValue::LocationShown,
            FormValue::LocationCreated,
            FormValue::DigitalSourceType,
            FormValue::ModelRelease,
            FormValue::PropertyRelease,
            FormValue::HideRaw,
            FormValue::MaxUrgency,
            FormValue::IptcCreatedFrom,
            FormValue::IptcCreatedTo,
        ] {
            assert!(f.is_active(value), "{value:?}");
            assert!(!SearchForm::default().is_active(value), "{value:?}");
        }
        let blank = SearchForm {
            title: "  ".into(),
            ..Default::default()
        };
        assert!(!blank.is_active(FormValue::Title));
    }

    #[test]
    fn every_value_of_the_form_counts_when_set() {
        use FormValue as V;
        let d = NaiveDate::from_ymd_opt(2024, 1, 1);
        let s = |x: &str| x.to_string();
        type Set = fn(&mut SearchForm);
        let cases: Vec<(FormValue, Set)> = vec![
            (V::Text, |f| f.text = "a".into()),
            (V::IsoMin, |f| f.iso_min = "1".into()),
            (V::FocalMax, |f| f.focal_max = "1".into()),
            (V::SizeMbMin, |f| f.size_mb_min = "1".into()),
            (V::MinMegapixels, |f| f.min_mp = "1".into()),
            (V::DurationMax, |f| f.duration_max = "1".into()),
            (V::Persons, |f| f.persons = "a".into()),
            (V::City, |f| f.city = "a".into()),
            (V::PathContains, |f| f.path_contains = "a".into()),
            (V::Make, |f| f.make = Some("a".into())),
            (V::Model, |f| f.model = Some("a".into())),
            (V::Lens, |f| f.lens = Some("a".into())),
            (V::MinRating, |f| f.min_rating = Some(3)),
            (V::MarkStars, |f| f.min_mark_stars = Some(3)),
            (V::MarkColor, |f| f.mark_color = Some(MarkColor::Red)),
            (V::OnlyErrors, |f| f.only_errors = true),
            (V::Keywords, |f| f.keywords = vec!["a".into()]),
        ];
        for (value, set) in cases {
            let mut f = SearchForm::default();
            assert!(!f.is_active(value), "{value:?} default");
            set(&mut f);
            assert!(f.is_active(value), "{value:?} set");
        }
        let f = SearchForm {
            taken_from: d,
            ..Default::default()
        };
        assert!(f.is_active(V::TakenFrom) && !f.is_active(V::TakenTo));
        // blank text and blank choices do not count
        let blank = SearchForm {
            text: s("  "),
            make: Some(s(" ")),
            ..Default::default()
        };
        assert!(!blank.is_active(V::Text) && !blank.is_active(V::Make));
        // sort and keywords_any alone are no filters
        let none = SearchForm {
            keywords_any: true,
            sort: SortField::Size,
            sort_desc: false,
            ..Default::default()
        };
        assert!(!none.is_active(V::Keywords));
    }

    #[test]
    fn type_counts_when_it_differs_from_both() {
        let t = |photo, video| SearchForm {
            photo,
            video,
            ..Default::default()
        };
        assert!(!t(true, true).is_active(FormValue::Type));
        assert!(t(true, false).is_active(FormValue::Type));
        assert!(t(false, true).is_active(FormValue::Type));
        // both off: the query takes everything
        assert!(!t(false, false).is_active(FormValue::Type));
        assert!(t(false, false).to_query().unwrap().kinds.is_empty());
    }

    #[test]
    fn gps_counts_in_every_mode_but_any() {
        for (mode, on) in [
            (GpsMode::Any, false),
            (GpsMode::Has, true),
            (GpsMode::Missing, true),
            (GpsMode::Radius, true),
            (GpsMode::BBox, true),
        ] {
            let f = SearchForm {
                gps_mode: mode,
                ..Default::default()
            };
            assert_eq!(f.is_active(FormValue::Gps), on, "{mode:?}");
        }
    }

    #[test]
    fn tag_rows_count_when_they_would_give_a_condition() {
        let f = SearchForm {
            tags: vec![
                row("K", TagOp::Exists, ""),
                row("K", TagOp::Eq, "v"),
                row("K", TagOp::Eq, " "),
                row(" ", TagOp::Exists, ""),
            ],
            ..Default::default()
        };
        let on: Vec<_> = (0..5).map(|i| f.is_active(FormValue::Tag(i))).collect();
        assert_eq!(on, [true, true, false, false, false]);
    }

    #[test]
    fn urgency_out_of_range_in_a_saved_search_is_dropped() {
        for (n, want) in [(0u8, None), (1, Some(1)), (8, Some(8)), (9, None), (200, None)] {
            let q = Query {
                max_urgency: Some(n),
                ..Query::default()
            };
            assert_eq!(SearchForm::from_query(&q).max_urgency, want, "{n}");
        }
    }

    #[test]
    fn iptc_created_range_is_checked() {
        let f = SearchForm {
            iptc_created_from: NaiveDate::from_ymd_opt(2024, 5, 2),
            iptc_created_to: NaiveDate::from_ymd_opt(2024, 5, 1),
            ..Default::default()
        };
        assert_eq!(
            keys(f.to_query()),
            [
                (Field::IptcCreatedFrom, "form.err.date_range"),
                (Field::IptcCreatedTo, "form.err.date_range")
            ]
        );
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
            extracted: true,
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
