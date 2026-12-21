//! Search query model (the UI's search form) and result types.

pub mod sql;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

pub use sql::{
    Dialect, PgDialect, SqlValue, SqliteDialect, compile_map_clusters, compile_where, fold_search, fts_expression,
};

use crate::model::{FileId, FileKind, Mark, MarkColor, RootId, SpaceId, TagNs};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NumRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum GpsFilter {
    #[default]
    Any,
    Has,
    Missing,
    Radius {
        lat: f64,
        lon: f64,
        km: f64,
    },
    BBox {
        min_lat: f64,
        min_lon: f64,
        max_lat: f64,
        max_lon: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Match {
    #[default]
    All,
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum TagOp {
    Eq,
    Ne,
    Contains,
    Gt,
    Lt,
    Exists,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TagCond {
    pub ns: TagNs,
    pub key: String,
    pub op: TagOp,
    pub value: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum SortField {
    #[default]
    TakenAt,
    Name,
    Size,
    Make,
    IndexedAt,
}

/// "Only this folder": one root plus a sub-path inside it (`""` = the whole root).
/// `sub_path` has the same form as `space_folder.sub_path`: forward slashes, no leading or trailing `/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderScope {
    pub root: RootId,
    pub sub_path: String,
}

impl FolderScope {
    pub fn new(root: RootId, sub_path: &str) -> FolderScope {
        FolderScope {
            root,
            sub_path: sub_path.trim_matches('/').to_string(),
        }
    }
}

/// The search form. Every field is optional / empty = no restriction.
/// Note: unlike a derived `Default`, the default sort is newest first (`sort_desc = true`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    pub text: Option<String>,
    pub space: Option<SpaceId>,
    /// Narrows to one folder (and its subfolders); combined with `space` by intersection.
    pub folder: Option<FolderScope>,
    pub kinds: Vec<FileKind>,
    /// Hide RAW files (photo and video RAW formats, by extension).
    pub hide_raw: bool,
    /// Inclusive, local calendar days.
    pub taken_from: Option<NaiveDate>,
    pub taken_to: Option<NaiveDate>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub iso: NumRange,
    pub f_number: NumRange,
    pub exposure_s: NumRange,
    pub focal_mm: NumRange,
    pub size_bytes: NumRange,
    pub min_megapixels: Option<f64>,
    pub duration_s: NumRange,
    pub gps: GpsFilter,
    pub keywords: Vec<String>,
    pub keywords_match: Match,
    pub persons: Vec<String>,
    pub event: Option<String>,
    pub category: Option<String>,
    pub sublocation: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub creator: Option<String>,
    pub credit_or_source: Option<String>,
    pub caption_contains: Option<String>,
    pub job_id: Option<String>,
    // IPTC text filters (substring, case-insensitive); `supplemental_category` looks into the supplemental categories.
    pub title: Option<String>,
    pub headline: Option<String>,
    pub copyright: Option<String>,
    pub creator_title: Option<String>,
    pub instructions: Option<String>,
    pub country_code: Option<String>,
    pub supplemental_category: Option<String>,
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
    /// Urgency 1 (most urgent) up to this value.
    pub max_urgency: Option<u8>,
    /// Inclusive, calendar days of the IPTC creation date.
    pub iptc_created_from: Option<NaiveDate>,
    pub iptc_created_to: Option<NaiveDate>,
    pub min_rating: Option<u8>,
    /// Only files the user marked with at least this many stars.
    pub min_mark_stars: Option<u8>,
    /// Only files with this colour mark.
    pub mark_color: Option<MarkColor>,
    pub tags: Vec<TagCond>,
    pub path_contains: Option<String>,
    pub only_errors: bool,
    pub sort: SortField,
    pub sort_desc: bool,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            text: None,
            space: None,
            folder: None,
            kinds: Vec::new(),
            hide_raw: false,
            taken_from: None,
            taken_to: None,
            make: None,
            model: None,
            lens: None,
            iso: NumRange::default(),
            f_number: NumRange::default(),
            exposure_s: NumRange::default(),
            focal_mm: NumRange::default(),
            size_bytes: NumRange::default(),
            min_megapixels: None,
            duration_s: NumRange::default(),
            gps: GpsFilter::default(),
            keywords: Vec::new(),
            keywords_match: Match::default(),
            persons: Vec::new(),
            event: None,
            category: None,
            sublocation: None,
            city: None,
            region: None,
            country: None,
            creator: None,
            credit_or_source: None,
            caption_contains: None,
            job_id: None,
            title: None,
            headline: None,
            copyright: None,
            creator_title: None,
            instructions: None,
            country_code: None,
            supplemental_category: None,
            description_writer: None,
            usage_terms: None,
            copyright_owner: None,
            creator_contact: None,
            genre: None,
            scene_codes: None,
            subject_codes: None,
            organisations: None,
            location_shown: None,
            location_created: None,
            digital_source_type: None,
            model_release: None,
            property_release: None,
            max_urgency: None,
            iptc_created_from: None,
            iptc_created_to: None,
            min_rating: None,
            min_mark_stars: None,
            mark_color: None,
            tags: Vec::new(),
            path_contains: None,
            only_errors: false,
            sort: SortField::default(),
            sort_desc: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub offset: u64,
    pub limit: u64,
}

/// Visible map section plus grid size. `min_lon > max_lon` means the section crosses the date line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapRequest {
    pub min_lat: f64,
    pub min_lon: f64,
    pub max_lat: f64,
    pub max_lon: f64,
    /// Edge length of a grid cell in degrees (> 0).
    pub cell_deg: f64,
}

/// Most cells returned by one map query.
pub const MAP_CLUSTER_LIMIT: usize = 4000;

/// One grid cell: mean position of its files and their number; `file_id` only for a single file.
#[derive(Clone, Debug, PartialEq)]
pub struct MapCluster {
    pub lat: f64,
    pub lon: f64,
    pub count: u64,
    pub file_id: Option<FileId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub id: FileId,
    pub name: String,
    pub rel_path: String,
    pub root_id: RootId,
    pub kind: FileKind,
    pub taken_at: Option<String>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub has_thumb: bool,
    pub mark: Mark,
}

/// Just enough of a hit to edit its file: every hit of a search at once (select all), in the order of the search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HitRef {
    pub id: FileId,
    pub root_id: RootId,
    pub rel_path: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchPage {
    pub total: u64,
    pub hits: Vec<Hit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Facet {
    Make,
    Model,
    Lens,
    Keyword,
    Person,
    Category,
    Country,
    City,
    TagKey(TagNs),
}

#[cfg(test)]
mod tests {
    use super::sql::fts_expression;
    use super::*;

    #[test]
    fn old_saved_query_without_marks_loads_and_new_filters_roundtrip() {
        let mut v = serde_json::to_value(Query::default()).unwrap();
        let o = v.as_object_mut().unwrap();
        assert!(o.remove("min_mark_stars").is_some());
        assert!(o.remove("mark_color").is_some());
        let back: Query = serde_json::from_value(v).unwrap();
        assert_eq!((back.min_mark_stars, back.mark_color), (None, None));
        let q = Query {
            min_mark_stars: Some(4),
            mark_color: Some(MarkColor::Purple),
            ..Query::default()
        };
        let json = serde_json::to_value(&q).unwrap();
        assert_eq!(json["mark_color"], "purple");
        assert_eq!(serde_json::from_value::<Query>(json).unwrap(), q);
        assert_eq!(serde_json::to_string(&MarkColor::Red).unwrap(), "\"red\"");
    }

    #[test]
    fn old_saved_query_without_iptc_filters_loads_and_new_ones_roundtrip() {
        let mut v = serde_json::to_value(Query::default()).unwrap();
        let o = v.as_object_mut().unwrap();
        for k in [
            "title",
            "usage_terms",
            "supplemental_category",
            "max_urgency",
            "iptc_created_from",
        ] {
            assert!(o.remove(k).is_some(), "{k}");
        }
        let back: Query = serde_json::from_value(v).unwrap();
        assert_eq!(back, Query::default());
        let q = Query {
            headline: Some("h".into()),
            location_shown: Some("Rom".into()),
            max_urgency: Some(3),
            iptc_created_from: NaiveDate::from_ymd_opt(2024, 1, 2),
            iptc_created_to: NaiveDate::from_ymd_opt(2024, 2, 3),
            ..Query::default()
        };
        let json = serde_json::to_value(&q).unwrap();
        assert_eq!(serde_json::from_value::<Query>(json).unwrap(), q);
        // an old file with only some keys
        let old: Query = serde_json::from_str(r#"{"city":"Rom"}"#).unwrap();
        assert_eq!(
            (old.city.as_deref(), old.title, old.max_urgency),
            (Some("Rom"), None, None)
        );
    }

    #[test]
    fn mark_colors_parse_their_database_text() {
        for c in MarkColor::ALL {
            assert_eq!(MarkColor::parse(c.as_str()), Some(c));
        }
        assert_eq!(MarkColor::parse("pink"), None);
        assert_eq!(Mark::from_db(Some(6), Some("pink")), Mark::default());
        assert_eq!(Mark::from_db(Some(0), None), Mark::default());
        assert_eq!(
            Mark::from_db(Some(2), Some("green")),
            Mark {
                stars: Some(2),
                color: Some(MarkColor::Green)
            }
        );
    }

    #[test]
    fn old_saved_query_without_folder_loads() {
        let q = Query {
            make: Some("Canon".into()),
            ..Query::default()
        };
        let mut v = serde_json::to_value(&q).unwrap();
        assert!(v.as_object_mut().unwrap().remove("folder").is_some());
        let back: Query = serde_json::from_value(v).unwrap();
        assert_eq!(back.folder, None);
        assert_eq!(back, q);
    }

    #[test]
    fn folder_scope_new_trims_slashes() {
        assert_eq!(FolderScope::new(1, "/a/b/").sub_path, "a/b");
        assert_eq!(FolderScope::new(1, "/").sub_path, "");
    }

    #[test]
    fn fts_expression_escapes_quotes() {
        assert_eq!(fts_expression(r#"a "b"#), r#""a"* "b"*"#);
        assert_eq!(fts_expression(r#" "" "#), "");
    }

    #[test]
    fn compile_where_uses_placeholders_only() {
        let (w, p) = compile_where(
            &Query {
                make: Some("Evil'; --".into()),
                ..Query::default()
            },
            &SqliteDialect,
        );
        assert!(w.starts_with("WHERE") && !w.contains("Evil"));
        assert_eq!(p.len(), 1);
        assert_eq!(compile_where(&Query::default(), &SqliteDialect).0, "");
    }
}
