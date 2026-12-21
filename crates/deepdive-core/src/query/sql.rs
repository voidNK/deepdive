//! Compiles a `Query` into a parameterized `WHERE` clause over `file f`. No user value is ever
//! concatenated into the SQL text; dialects only supply placeholders and function syntax.

use unicode_normalization::UnicodeNormalization;

use crate::model::{RAW_IMAGE_EXTS, RAW_VIDEO_EXTS};
use anyhow::{Result, bail};

use super::{GpsFilter, MAP_CLUSTER_LIMIT, MapRequest, Match, NumRange, Query, TagCond, TagOp};

#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    Int(i64),
    Real(f64),
    Text(String),
}

pub trait Dialect {
    /// Placeholder number `n` (1-based) for the value `v` (PostgreSQL needs the parameter type).
    fn ph(&self, n: usize, v: &SqlValue) -> String;
    /// Condition restricting `f` to full-text matches of the expression bound to `ph`.
    fn fts(&self, ph: &str) -> String;
    /// Search expression for the full-text index; `None` if no word has a letter or digit.
    fn fts_query(&self, text: &str) -> Option<String>;
    /// Great-circle distance in km between `f.lat/f.lon` and the bound point.
    fn haversine_km(&self, lat_ph: &str, lon_ph: &str) -> String;
    /// Case-insensitive substring test (the value is matched literally, no wildcards).
    fn contains_ci(&self, col: &str, ph: &str) -> String;
    /// Unicode case folding of a SQL expression (NULL stays NULL).
    fn fold(&self, expr: &str) -> String;
    /// Largest integer not above the SQL expression.
    fn floor(&self, expr: &str) -> String {
        format!("floor({expr})")
    }
    /// Case-insensitive equality.
    fn eq_ci(&self, col: &str, ph: &str) -> String {
        format!("{} = {}", self.fold(col), self.fold(ph))
    }
}

pub struct SqliteDialect;

impl Dialect for SqliteDialect {
    fn floor(&self, expr: &str) -> String {
        // Not every SQLite build has floor(); CAST truncates toward zero, so correct negative fractions.
        format!("(CAST({expr} AS INTEGER) - (CAST({expr} AS INTEGER) > {expr}))")
    }
    fn fold(&self, expr: &str) -> String {
        format!("dd_fold({expr})")
    }
    fn ph(&self, n: usize, _v: &SqlValue) -> String {
        format!("?{n}")
    }
    fn fts(&self, ph: &str) -> String {
        format!("f.id IN (SELECT rowid FROM file_fts WHERE file_fts MATCH {ph})")
    }
    fn fts_query(&self, text: &str) -> Option<String> {
        Some(fts_expression(text)).filter(|e| !e.is_empty())
    }
    fn haversine_km(&self, lat_ph: &str, lon_ph: &str) -> String {
        format!("dd_haversine(f.lat, f.lon, {lat_ph}, {lon_ph})")
    }
    fn contains_ci(&self, col: &str, ph: &str) -> String {
        format!("instr({}, {}) > 0", self.fold(col), self.fold(ph))
    }
}

/// PostgreSQL: no extensions, so folding is plain `lower()` and the full-text index (`file_fts.doc`) is filled
/// with text already run through [`fold_search`].
/// `to_tsquery` rejects words longer than 2046 bytes; stay far below that.
const MAX_TS_WORD: usize = 100;

pub struct PgDialect;

impl Dialect for PgDialect {
    fn ph(&self, n: usize, v: &SqlValue) -> String {
        let ty = match v {
            SqlValue::Int(_) => "int8",
            SqlValue::Real(_) => "float8",
            SqlValue::Text(_) => "text",
        };
        format!("${n}::{ty}")
    }
    fn fts(&self, ph: &str) -> String {
        format!("f.id IN (SELECT file_id FROM file_fts WHERE doc @@ to_tsquery('simple', {ph}))")
    }
    fn fts_query(&self, text: &str) -> Option<String> {
        let terms: Vec<String> = text
            .split_whitespace()
            .flat_map(|w| {
                fold_search(w)
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|r| !r.is_empty())
                    .map(|r| format!("{}:*", r.chars().take(MAX_TS_WORD).collect::<String>()))
                    .collect::<Vec<_>>()
            })
            .collect();
        (!terms.is_empty()).then(|| terms.join(" & "))
    }
    fn haversine_km(&self, lat_ph: &str, lon_ph: &str) -> String {
        // Same Earth radius as the SQLite function `dd_haversine`.
        // CASE instead of least(): PostgreSQL's least() ignores NULLs, which would turn a missing lat/lon into ~10007 km.
        let a = format!(
            "(power(sin(radians(f.lat - {lat_ph}) / 2), 2) + \
             cos(radians({lat_ph})) * cos(radians(f.lat)) * power(sin(radians(f.lon - {lon_ph}) / 2), 2))"
        );
        format!("2 * 6371.0088 * asin(sqrt(CASE WHEN {a} > 1.0 THEN 1.0 ELSE {a} END))")
    }
    fn contains_ci(&self, col: &str, ph: &str) -> String {
        format!("strpos({}, {}) > 0", self.fold(col), self.fold(ph))
    }
    fn fold(&self, expr: &str) -> String {
        format!("lower({expr})")
    }
}

/// Lower-casing plus removal of diacritics (NFKD, combining marks dropped): "Müller" becomes "muller".
pub fn fold_search(s: &str) -> String {
    s.nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Every word becomes a quoted prefix term (`"wort"*`), AND-joined. Quotes inside words are dropped,
/// as are words without any letter or digit (they cannot match anything).
pub fn fts_expression(text: &str) -> String {
    text.split_whitespace()
        .map(|w| w.replace('"', ""))
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{w}\"*"))
        .collect::<Vec<_>>()
        .join(" ")
}

struct Builder<'a> {
    d: &'a dyn Dialect,
    conds: Vec<String>,
    params: Vec<SqlValue>,
}

impl Builder<'_> {
    fn p(&mut self, v: SqlValue) -> String {
        let ph = self.d.ph(self.params.len() + 1, &v);
        self.params.push(v);
        ph
    }
    fn text(&mut self, s: &str) -> String {
        self.p(SqlValue::Text(s.to_string()))
    }
    fn real(&mut self, v: f64) -> String {
        self.p(SqlValue::Real(v))
    }
    /// Integral bounds are bound as integers so BIGINT columns can use their indexes on PostgreSQL.
    fn num(&mut self, v: f64) -> String {
        if v.fract() == 0.0 && v.abs() < 9.0e15 {
            self.p(SqlValue::Int(v as i64))
        } else {
            self.p(SqlValue::Real(v))
        }
    }
    fn eq(&mut self, col: &str, v: &Option<String>) {
        if let Some(v) = v {
            let ph = self.text(v);
            self.conds.push(self.d.eq_ci(col, &ph));
        }
    }
    fn contains(&mut self, col: &str, v: &Option<String>) {
        if let Some(v) = v {
            let ph = self.text(v);
            self.conds.push(self.d.contains_ci(col, &ph));
        }
    }
    fn range(&mut self, col: &str, r: &NumRange) {
        if let Some(min) = r.min {
            let ph = self.num(min);
            self.conds.push(format!("{col} >= {ph}"));
        }
        if let Some(max) = r.max {
            let ph = self.num(max);
            self.conds.push(format!("{col} <= {ph}"));
        }
    }
    fn lon_between(&mut self, min: f64, max: f64) {
        let (a, b) = (self.real(min), self.real(max));
        self.conds.push(format!("f.lon >= {a} AND f.lon <= {b}"));
    }

    fn gps(&mut self, g: &GpsFilter) {
        match g {
            GpsFilter::Any => {}
            GpsFilter::Has => self.conds.push("f.lat IS NOT NULL AND f.lon IS NOT NULL".into()),
            GpsFilter::Missing => self.conds.push("(f.lat IS NULL OR f.lon IS NULL)".into()),
            GpsFilter::BBox {
                min_lat,
                min_lon,
                max_lat,
                max_lon,
            } => {
                let (a, b) = (self.real(*min_lat), self.real(*max_lat));
                self.conds.push(format!("f.lat >= {a} AND f.lat <= {b}"));
                self.lon_range(*min_lon, *max_lon);
            }
            GpsFilter::Radius { lat, lon, km } => {
                let dlat = km / 111.32;
                let (lo, hi) = (lat - dlat, lat + dlat);
                let (a, b) = (self.real(lo), self.real(hi));
                self.conds.push(format!("f.lat >= {a} AND f.lat <= {b}"));
                let cos = lat.to_radians().cos().abs();
                let dlon = if cos < 1e-9 { 360.0 } else { km / (111.32 * cos) };
                // Near the poles every longitude is within reach; skip the longitude box.
                if dlon < 180.0 && lo > -90.0 && hi < 90.0 {
                    self.lon_range(lon - dlon, lon + dlon);
                }
                let (la, lo2, kmph) = (self.real(*lat), self.real(*lon), self.real(*km));
                self.conds.push(format!("{} <= {kmph}", self.d.haversine_km(&la, &lo2)));
            }
        }
    }

    /// Longitude interval that may leave [-180, 180] and then wraps around the antimeridian.
    fn lon_range(&mut self, min: f64, max: f64) {
        if min < -180.0 {
            let (a, b) = (self.real(min + 360.0), self.real(max));
            self.conds.push(format!("(f.lon >= {a} OR f.lon <= {b})"));
        } else if max > 180.0 {
            let (a, b) = (self.real(min), self.real(max - 360.0));
            self.conds.push(format!("(f.lon >= {a} OR f.lon <= {b})"));
        } else if min > max {
            // Section across the date line (both ends inside -180..180).
            let (a, b) = (self.real(min), self.real(max));
            self.conds.push(format!("(f.lon >= {a} OR f.lon <= {b})"));
        } else {
            self.lon_between(min, max);
        }
    }

    /// Driven from the tag index (`tag(ns, key, …)`): one uncorrelated `f.id IN (…)` subquery instead of a
    /// per-file `EXISTS`. Semantics are those of "some tag row of the file with this ns/key satisfies the
    /// condition" for every operator (so `Ne` never matches files that lack the tag).
    fn tag(&mut self, t: &TagCond) {
        let (ns, key) = (self.text(t.ns.as_str()), self.text(&t.key));
        let base = format!("t.ns = {ns} AND t.key = {key}");
        let extra = match t.op {
            TagOp::Exists => String::new(),
            TagOp::Eq => {
                let ph = self.text(&t.value);
                format!(" AND {}", self.d.eq_ci("t.val_text", &ph))
            }
            TagOp::Ne => {
                let ph = self.text(&t.value);
                format!(" AND NOT ({})", self.d.eq_ci("t.val_text", &ph))
            }
            TagOp::Contains => {
                let ph = self.text(&t.value);
                format!(" AND {}", self.d.contains_ci("t.val_text", &ph))
            }
            TagOp::Gt | TagOp::Lt => match t.value.trim().parse::<f64>() {
                Ok(n) if n.is_finite() => {
                    let op = if t.op == TagOp::Gt { ">" } else { "<" };
                    format!(" AND t.val_num {op} {}", self.real(n))
                }
                _ => " AND 1 = 0".to_string(),
            },
        };
        self.conds
            .push(format!("f.id IN (SELECT t.file_id FROM tag t WHERE {base}{extra})"));
    }

    fn keywords(&mut self, q: &Query) {
        let kw = "EXISTS (SELECT 1 FROM file_keyword fk WHERE fk.file_id = f.id AND fk.keyword_id IN \
                  (SELECT id FROM keyword WHERE";
        match q.keywords_match {
            Match::All => {
                for k in &q.keywords {
                    let ph = self.text(k);
                    self.conds.push(format!("{kw} {}))", self.d.eq_ci("text", &ph)));
                }
            }
            Match::Any if !q.keywords.is_empty() => {
                let alts: Vec<String> = q
                    .keywords
                    .iter()
                    .map(|k| {
                        let ph = self.text(k);
                        self.d.eq_ci("text", &ph)
                    })
                    .collect();
                self.conds.push(format!("{kw} {}))", alts.join(" OR ")));
            }
            Match::Any => {}
        }
    }
}

/// Grouped map query: the search plus the visible section, files with GPS only, one row per grid cell
/// `(mean lat, mean lon, count, file id if count = 1)`, biggest cells first, at most `MAP_CLUSTER_LIMIT`.
pub fn compile_map_clusters(q: &Query, area: &MapRequest, d: &dyn Dialect) -> Result<(String, Vec<SqlValue>)> {
    let nums = [area.min_lat, area.min_lon, area.max_lat, area.max_lon];
    if !area.cell_deg.is_finite() || area.cell_deg <= 0.0 || nums.iter().any(|v| !v.is_finite()) {
        bail!("invalid map request");
    }
    let mut b = Builder {
        d,
        conds: Vec::new(),
        params: Vec::new(),
    };
    compile_conds(q, &mut b);
    b.conds.push("f.lat IS NOT NULL AND f.lon IS NOT NULL".into());
    let (a, c) = (b.real(area.min_lat), b.real(area.max_lat));
    b.conds.push(format!("f.lat >= {a} AND f.lat <= {c}"));
    b.lon_range(area.min_lon, area.max_lon);
    let cell = b.real(area.cell_deg);
    let limit = b.p(SqlValue::Int(MAP_CLUSTER_LIMIT as i64));
    let wh = b.conds.join(" AND ");
    let (fy, fx) = (d.floor(&format!("f.lat / {cell}")), d.floor(&format!("f.lon / {cell}")));
    let sql = format!(
        "SELECT AVG(lat), AVG(lon), COUNT(*), CASE WHEN COUNT(*) = 1 THEN MIN(id) END FROM \n         (SELECT f.id AS id, f.lat AS lat, f.lon AS lon, {fy} AS cy, {fx} AS cx FROM file f WHERE {wh}) s \n         GROUP BY cy, cx ORDER BY COUNT(*) DESC, cy, cx LIMIT {limit}"
    );
    Ok((sql, b.params))
}

/// `"WHERE …"` over alias `f` (table `file`), or an empty string if the query has no restrictions.
pub fn compile_where(q: &Query, d: &dyn Dialect) -> (String, Vec<SqlValue>) {
    let mut b = Builder {
        d,
        conds: Vec::new(),
        params: Vec::new(),
    };
    compile_conds(q, &mut b);
    if b.conds.is_empty() {
        (String::new(), b.params)
    } else {
        (format!("WHERE {}", b.conds.join(" AND ")), b.params)
    }
}

fn compile_conds(q: &Query, b: &mut Builder) {
    let d = b.d;
    if let Some(expr) = q.text.as_deref().and_then(|t| d.fts_query(t)) {
        let ph = b.text(&expr);
        b.conds.push(d.fts(&ph));
    }
    if let Some(space) = q.space {
        let ph = b.p(SqlValue::Int(space));
        b.conds.push(format!(
            "EXISTS (SELECT 1 FROM space_folder sf WHERE sf.space_id = {ph} AND sf.root_id = f.root_id AND \
             (sf.sub_path = '' OR substr(f.rel_path, 1, length(sf.sub_path) + 1) = sf.sub_path || '/'))"
        ));
    }
    if let Some(folder) = &q.folder {
        let root = b.p(SqlValue::Int(folder.root));
        b.conds.push(format!("f.root_id = {root}"));
        if !folder.sub_path.is_empty() {
            let sub = b.text(&folder.sub_path);
            let sub2 = b.text(&folder.sub_path);
            b.conds
                .push(format!("substr(f.rel_path, 1, length({sub}) + 1) = {sub2} || '/'"));
        }
    }
    if !q.kinds.is_empty() {
        let phs: Vec<String> = q.kinds.iter().map(|k| b.text(k.as_str())).collect();
        b.conds.push(format!("f.kind IN ({})", phs.join(", ")));
    }
    if q.hide_raw {
        let phs: Vec<String> = RAW_IMAGE_EXTS
            .iter()
            .chain(RAW_VIDEO_EXTS.iter())
            .map(|e| b.text(e))
            .collect();
        b.conds.push(format!("f.ext NOT IN ({})", phs.join(", ")));
    }
    if let Some(from) = q.taken_from {
        let ph = b.text(&format!("{}T00:00:00", from.format("%Y-%m-%d")));
        b.conds.push(format!("f.taken_at >= {ph}"));
    }
    if let Some(to) = q.taken_to {
        let ph = b.text(&format!("{}T23:59:59", to.format("%Y-%m-%d")));
        b.conds.push(format!("f.taken_at <= {ph}"));
    }
    b.eq("f.make", &q.make);
    b.eq("f.model", &q.model);
    b.eq("f.lens", &q.lens);
    b.range("f.iso", &q.iso);
    b.range("f.f_number", &q.f_number);
    b.range("f.exposure_s", &q.exposure_s);
    b.range("f.focal_mm", &q.focal_mm);
    b.range("f.size", &q.size_bytes);
    if let Some(mp) = q.min_megapixels {
        let ph = b.real(mp * 1e6);
        b.conds.push(format!("f.width * f.height >= {ph}"));
    }
    b.range("f.duration_s", &q.duration_s);
    b.gps(&q.gps);
    b.keywords(q);
    for p in &q.persons {
        let ph = b.text(p);
        let c = d.contains_ci("fp.name", &ph);
        b.conds.push(format!(
            "EXISTS (SELECT 1 FROM file_person fp WHERE fp.file_id = f.id AND {c})"
        ));
    }
    b.contains("f.event", &q.event);
    if let Some(cat) = &q.category {
        let ph = b.text(cat);
        let (c1, c2) = (d.contains_ci("f.category", &ph), d.contains_ci("fc.category", &ph));
        b.conds.push(format!(
            "({c1} OR EXISTS (SELECT 1 FROM file_category fc WHERE fc.file_id = f.id AND {c2}))"
        ));
    }
    b.contains("f.sublocation", &q.sublocation);
    b.contains("f.city", &q.city);
    b.contains("f.region", &q.region);
    b.contains("f.country", &q.country);
    b.contains("f.creator", &q.creator);
    if let Some(v) = &q.credit_or_source {
        let ph = b.text(v);
        b.conds.push(format!(
            "({} OR {})",
            d.contains_ci("f.credit", &ph),
            d.contains_ci("f.source", &ph)
        ));
    }
    b.contains("f.description", &q.caption_contains);
    b.contains("f.job_id", &q.job_id);
    b.contains("f.title", &q.title);
    b.contains("f.headline", &q.headline);
    b.contains("f.copyright", &q.copyright);
    b.contains("f.creator_title", &q.creator_title);
    b.contains("f.instructions", &q.instructions);
    b.contains("f.country_code", &q.country_code);
    b.contains("f.description_writer", &q.description_writer);
    b.contains("f.usage_terms", &q.usage_terms);
    b.contains("f.copyright_owner", &q.copyright_owner);
    b.contains("f.creator_contact", &q.creator_contact);
    b.contains("f.genre", &q.genre);
    b.contains("f.scene_codes", &q.scene_codes);
    b.contains("f.subject_codes", &q.subject_codes);
    b.contains("f.organisations", &q.organisations);
    b.contains("f.location_shown", &q.location_shown);
    b.contains("f.location_created", &q.location_created);
    b.contains("f.digital_source_type", &q.digital_source_type);
    b.contains("f.model_release", &q.model_release);
    b.contains("f.property_release", &q.property_release);
    if let Some(v) = &q.supplemental_category {
        let ph = b.text(v);
        let c = d.contains_ci("fc.category", &ph);
        b.conds.push(format!(
            "EXISTS (SELECT 1 FROM file_category fc WHERE fc.file_id = f.id AND {c})"
        ));
    }
    if let Some(n) = q.max_urgency {
        let ph = b.p(SqlValue::Int(i64::from(n)));
        b.conds.push(format!("f.urgency BETWEEN 1 AND {ph}"));
    }
    // `iptc_created` is ISO text (year, month, date or date and time), so day bounds compare as text;
    // a partial date counts as its first day.
    let created = "(CASE WHEN LENGTH(f.iptc_created) = 4 THEN f.iptc_created || '-01-01' \n                   WHEN LENGTH(f.iptc_created) = 7 THEN f.iptc_created || '-01' \n                   ELSE f.iptc_created END)";
    if let Some(from) = q.iptc_created_from {
        let ph = b.text(&from.format("%Y-%m-%d").to_string());
        b.conds.push(format!("{created} >= {ph}"));
    }
    if let Some(to) = q.iptc_created_to.and_then(|t| t.succ_opt()) {
        let ph = b.text(&to.format("%Y-%m-%d").to_string());
        b.conds.push(format!("{created} < {ph}"));
    }
    if let Some(r) = q.min_rating {
        let ph = b.p(SqlValue::Int(r as i64));
        b.conds.push(format!("f.rating >= {ph}"));
    }
    if let Some(s) = q.min_mark_stars {
        let ph = b.p(SqlValue::Int(s as i64));
        b.conds.push(format!("f.mark_stars >= {ph}"));
    }
    if let Some(c) = q.mark_color {
        let ph = b.text(c.as_str());
        b.conds.push(format!("f.mark_color = {ph}"));
    }
    for t in &q.tags {
        b.tag(t);
    }
    b.contains("f.rel_path", &q.path_contains);
    if q.only_errors {
        b.conds.push("f.error IS NOT NULL".into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    #[test]
    fn pg_placeholders_are_typed() {
        let q = Query {
            taken_from: NaiveDate::from_ymd_opt(2024, 5, 1),
            iso: NumRange {
                min: Some(100.0),
                max: None,
            },
            ..Query::default()
        };
        let (w, p) = compile_where(&q, &PgDialect);
        assert_eq!(p.len(), 2);
        // Order of conditions: date first (text), then the ISO range (float).
        assert!(w.contains("f.taken_at >= $1::text"), "{w}");
        assert!(w.contains("f.iso >= $2::int8"), "{w}");
        let (w, _) = compile_where(
            &Query {
                min_rating: Some(3),
                ..Query::default()
            },
            &PgDialect,
        );
        assert!(w.contains("$1::int8"), "{w}");
    }

    #[test]
    fn iptc_filters_compile_to_conditions() {
        let q = Query {
            usage_terms: Some("terms".into()),
            supplemental_category: Some("sport".into()),
            max_urgency: Some(3),
            iptc_created_from: NaiveDate::from_ymd_opt(2024, 3, 11),
            iptc_created_to: NaiveDate::from_ymd_opt(2024, 3, 11),
            ..Query::default()
        };
        let (w, p) = compile_where(&q, &SqliteDialect);
        assert_eq!(p.len(), 5);
        assert!(w.contains("f.usage_terms"), "{w}");
        assert!(w.contains("file_category fc"), "{w}");
        assert!(w.contains("f.urgency BETWEEN 1 AND ?3"), "{w}");
        assert!(w.contains(") >= ?4"), "{w}");
        assert!(w.contains(") < ?5"), "{w}");
        assert_eq!(p[3], SqlValue::Text("2024-03-11".into()));
        assert_eq!(p[4], SqlValue::Text("2024-03-12".into()));
        let (w, _) = compile_where(&q, &PgDialect);
        assert!(w.contains("f.urgency BETWEEN 1 AND $3::int8"), "{w}");
    }

    #[test]
    fn mark_filters_compile_to_conditions() {
        use crate::model::MarkColor;
        let q = Query {
            min_mark_stars: Some(4),
            mark_color: Some(MarkColor::Red),
            ..Query::default()
        };
        let (w, p) = compile_where(&q, &SqliteDialect);
        assert_eq!(p.len(), 2);
        assert!(w.contains("f.mark_stars >= ?1"), "{w}");
        assert!(w.contains("f.mark_color = ?2"), "{w}");
        let (w, _) = compile_where(&q, &PgDialect);
        assert!(w.contains("f.mark_stars >= $1::int8"), "{w}");
        assert!(w.contains("f.mark_color = $2::text"), "{w}");
    }

    #[test]
    fn pg_fts_query_folds_and_splits() {
        assert_eq!(
            PgDialect.fts_query("Müller o'brien").as_deref(),
            Some("muller:* & o:* & brien:*")
        );
    }

    #[test]
    fn fts_query_none_for_punctuation() {
        assert_eq!(PgDialect.fts_query(" ?! -- "), None);
        assert_eq!(SqliteDialect.fts_query(" ?! -- "), None);
        assert_eq!(SqliteDialect.fts_query(r#" "" "#), None);
        assert_eq!(SqliteDialect.fts_query("a b").as_deref(), Some(r#""a"* "b"*"#));
        let q = Query {
            text: Some("?!".into()),
            ..Query::default()
        };
        assert_eq!(compile_where(&q, &PgDialect).0, "");
    }

    #[test]
    fn fold_search_strips_diacritics() {
        assert_eq!(fold_search("Müller"), "muller");
        assert_eq!(fold_search("Café ÅNGSTRÖM"), "cafe angstrom");
    }

    #[test]
    fn pg_haversine_is_null_safe_and_fts_runs_are_truncated() {
        let h = PgDialect.haversine_km("$1::float8", "$2::float8");
        assert!(!h.contains("least("), "{h}");
        assert!(h.contains("CASE WHEN"), "{h}");
        let t = PgDialect.fts_query(&"a".repeat(5000)).unwrap();
        assert_eq!(t, format!("{}:*", "a".repeat(100)));
    }

    #[test]
    fn integral_range_bounds_bind_as_integers() {
        let q = Query {
            iso: NumRange {
                min: Some(100.0),
                max: Some(3200.5),
            },
            ..Query::default()
        };
        let (_, p) = compile_where(&q, &SqliteDialect);
        assert_eq!(p, [SqlValue::Int(100), SqlValue::Real(3200.5)]);
    }

    #[test]
    fn pg_expressions() {
        assert_eq!(
            PgDialect.contains_ci("f.name", "$1::text"),
            "strpos(lower(f.name), lower($1::text)) > 0"
        );
        let h = PgDialect.haversine_km("$1::float8", "$2::float8");
        assert!(h.contains("6371.0088") && h.contains("asin"), "{h}");
    }
}
