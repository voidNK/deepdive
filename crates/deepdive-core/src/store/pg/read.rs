//! Read path of `PgStore`: file details, search, facets, thumbnails and saved searches.

use anyhow::{Result, anyhow};
use postgres::Row;
use postgres::types::ToSql;

use super::PgStore;
use crate::model::{FileId, Mark, MediaMeta, RawTag, RootId, TagNs, Thumb, ThumbSource};
use crate::query::sql::{PgDialect, SqlValue, compile_map_clusters, compile_where};
use crate::query::{Facet, Hit, HitRef, MapCluster, MapRequest, Page, Query, SearchPage, SortField};
use crate::store::{
    FileDetail, IndexStats, META_COLS, META_DONE, META_PENDING, PendingThumb, THUMB_PENDING, file_stats_sql, kind_from,
};

type Param = Box<dyn ToSql + Sync>;

fn to_params(p: &[SqlValue]) -> Vec<Param> {
    p.iter()
        .map(|v| -> Param {
            match v {
                SqlValue::Int(i) => Box::new(*i),
                SqlValue::Real(r) => Box::new(*r),
                SqlValue::Text(t) => Box::new(t.clone()),
            }
        })
        .collect()
}

fn refs(p: &[Param]) -> Vec<&(dyn ToSql + Sync)> {
    p.iter().map(|b| &**b as &(dyn ToSql + Sync)).collect()
}

/// Unknown text (e.g. written by a newer version) falls back to `Exif`.
fn ns_from(s: &str) -> TagNs {
    s.parse().unwrap_or(TagNs::Exif)
}

/// `MediaMeta` from the `META_COLS` columns of `r`, starting at column `o`.
fn meta_from_row(r: &Row, o: usize) -> MediaMeta {
    let int = |i: usize| r.get::<_, Option<i64>>(o + i);
    let u32_ = |i: usize| int(i).and_then(|v| u32::try_from(v).ok());
    let u8_ = |i: usize| int(i).and_then(|v| u8::try_from(v).ok());
    let real = |i: usize| r.get::<_, Option<f64>>(o + i);
    let text = |i: usize| r.get::<_, Option<String>>(o + i);
    MediaMeta {
        taken_at: text(0),
        taken_utc: int(1),
        make: text(2),
        model: text(3),
        lens: text(4),
        iso: u32_(5),
        f_number: real(6),
        exposure_s: real(7),
        focal_mm: real(8),
        focal35_mm: real(9),
        flash: int(10).map(|v| v != 0),
        orientation: u8_(11),
        width: u32_(12),
        height: u32_(13),
        duration_s: real(14),
        video_codec: text(15),
        fps: real(16),
        lat: real(17),
        lon: real(18),
        alt: real(19),
        direction: real(20),
        title: text(21),
        headline: text(22),
        description: text(23),
        creator: text(24),
        creator_title: text(25),
        copyright: text(26),
        credit: text(27),
        source: text(28),
        category: text(29),
        instructions: text(30),
        job_id: text(31),
        urgency: u8_(32),
        iptc_created: text(33),
        rating: u8_(34),
        sublocation: text(35),
        city: text(36),
        region: text(37),
        country: text(38),
        country_code: text(39),
        event: text(40),
        description_writer: text(41),
        usage_terms: text(42),
        copyright_owner: text(43),
        creator_contact: text(44),
        genre: text(45),
        scene_codes: text(46),
        subject_codes: text(47),
        organisations: text(48),
        location_shown: text(49),
        location_created: text(50),
        digital_source_type: text(51),
        model_release: text(52),
        property_release: text(53),
    }
}

pub(super) fn pending_thumbs(
    store: &PgStore,
    after: FileId,
    limit: usize,
    roots: Option<&[RootId]>,
) -> Result<Vec<PendingThumb>> {
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let base = "SELECT f.id, f.root_id, r.path, f.rel_path, f.ext, f.kind, f.size, f.mtime, f.orientation, \
                f.duration_s, (SELECT t.jpeg FROM thumbnail t WHERE t.file_id = f.id AND t.source = 'embedded') \
                FROM file f JOIN root r ON r.id = f.root_id \
                WHERE f.thumb_state = $1 AND f.meta_state <> $2 AND f.id > $3 AND r.status <> 'offline'";
    let mut c = store.conn()?;
    let rows = match roots {
        None => c.query(
            &format!("{base} ORDER BY f.id LIMIT $4"),
            &[&THUMB_PENDING, &META_PENDING, &after, &limit],
        )?,
        Some([]) => return Ok(Vec::new()),
        Some(rs) => c.query(
            &format!("{base} AND f.root_id = ANY($5) ORDER BY f.id LIMIT $4"),
            &[&THUMB_PENDING, &META_PENDING, &after, &limit, &rs],
        )?,
    };
    Ok(rows
        .iter()
        .map(|r| PendingThumb {
            id: r.get(0),
            root_id: r.get(1),
            root_path: r.get(2),
            rel_path: r.get(3),
            ext: r.get(4),
            kind: kind_from(r.get(5)),
            size: r.get::<_, i64>(6) as u64,
            mtime: r.get(7),
            orientation: r.get::<_, Option<i64>>(8).and_then(|v| u8::try_from(v).ok()),
            duration_s: r.get(9),
            embedded: r.get(10),
        })
        .collect())
}

pub(super) fn thumbnail(store: &PgStore, id: FileId) -> Result<Option<Thumb>> {
    let row = store.conn()?.query_opt(
        "SELECT jpeg, width, height, source FROM thumbnail WHERE file_id = $1",
        &[&id],
    )?;
    Ok(row.map(|r| Thumb {
        jpeg: r.get(0),
        width: u32::try_from(r.get::<_, i64>(1)).unwrap_or(0),
        height: u32::try_from(r.get::<_, i64>(2)).unwrap_or(0),
        // Unknown text (e.g. written by a newer version) falls back to `Embedded`.
        source: r.get::<_, String>(3).parse().unwrap_or(ThumbSource::Embedded),
    }))
}

pub(super) fn file_detail(store: &PgStore, id: FileId) -> Result<FileDetail> {
    let mut c = store.conn()?;
    let cols = META_COLS.join(", ");
    let sql =
        format!("SELECT root_id, rel_path, name, kind, size, mtime, error, meta_state, {cols} FROM file WHERE id = $1");
    let r = c
        .query_opt(&sql, &[&id])?
        .ok_or_else(|| anyhow!("file {id} not found"))?;
    let mut list = |sql: &str| -> Result<Vec<String>> { Ok(c.query(sql, &[&id])?.iter().map(|r| r.get(0)).collect()) };
    let keywords = list(
        "SELECT k.text FROM file_keyword fk JOIN keyword k ON k.id = fk.keyword_id WHERE fk.file_id = $1 \
         ORDER BY k.text COLLATE \"C\"",
    )?;
    let persons = list("SELECT name FROM file_person WHERE file_id = $1 ORDER BY id")?;
    let categories = list("SELECT category FROM file_category WHERE file_id = $1 ORDER BY id")?;
    let tags = c
        .query(
            "SELECT ns, key, val_text, val_num FROM tag WHERE file_id = $1 ORDER BY id",
            &[&id],
        )?
        .iter()
        .map(|t| RawTag {
            ns: ns_from(t.get(0)),
            key: t.get(1),
            val_text: t.get::<_, Option<String>>(2).unwrap_or_default(),
            val_num: t.get(3),
        })
        .collect();
    Ok(FileDetail {
        id,
        root_id: r.get(0),
        rel_path: r.get(1),
        name: r.get(2),
        kind: kind_from(r.get(3)),
        size: r.get::<_, i64>(4) as u64,
        mtime: r.get(5),
        error: r.get(6),
        extracted: r.get::<_, i64>(7) == META_DONE,
        meta: meta_from_row(&r, 8),
        keywords,
        persons,
        categories,
        tags,
    })
}

/// The ORDER BY of a search (and of `hit_refs`, which lists the same hits in the same order). Text columns sort
/// bytewise (COLLATE "C"), like SQLite's BINARY collation.
fn pg_order(q: &Query) -> String {
    let col = match q.sort {
        SortField::TakenAt => "f.taken_at COLLATE \"C\"",
        SortField::Name => "lower(f.name) COLLATE \"C\"",
        SortField::Size => "f.size",
        SortField::Make => "lower(f.make) COLLATE \"C\"",
        SortField::IndexedAt => "f.indexed_at",
    };
    let dir = if q.sort_desc { "DESC" } else { "ASC" };
    format!("ORDER BY ({col} IS NULL), {col} {dir}, f.id")
}

pub(super) fn hit_refs(store: &PgStore, q: &Query) -> Result<Vec<HitRef>> {
    let (wh, params) = compile_where(q, &PgDialect);
    let mut c = store.conn()?;
    let ps = to_params(&params);
    let sql = format!(
        "SELECT f.id, f.root_id, f.rel_path, f.name FROM file f {wh} {}",
        pg_order(q)
    );
    Ok(c.query(&sql, &refs(&ps))?
        .iter()
        .map(|r| HitRef {
            id: r.get(0),
            root_id: r.get(1),
            rel_path: r.get(2),
            name: r.get(3),
        })
        .collect())
}

pub(super) fn search(store: &PgStore, q: &Query, page: Page) -> Result<SearchPage> {
    let (wh, params) = compile_where(q, &PgDialect);
    let mut c = store.conn()?;
    let mut ps = to_params(&params);
    let total: i64 = c
        .query_one(&format!("SELECT COUNT(*) FROM file f {wh}"), &refs(&ps))?
        .get(0);
    let order = pg_order(q);
    let n = ps.len();
    let sql = format!(
        "SELECT f.id, f.name, f.rel_path, f.root_id, f.kind, f.taken_at, f.make, f.model, f.lat, f.lon, \
         EXISTS (SELECT 1 FROM thumbnail th WHERE th.file_id = f.id), f.mark_stars, f.mark_color FROM file f {wh} \
         {order} LIMIT ${}::int8 OFFSET ${}::int8",
        n + 1,
        n + 2
    );
    ps.push(Box::new(i64::try_from(page.limit).unwrap_or(i64::MAX)));
    ps.push(Box::new(i64::try_from(page.offset).unwrap_or(i64::MAX)));
    let hits = c
        .query(&sql, &refs(&ps))?
        .iter()
        .map(|r| Hit {
            id: r.get(0),
            name: r.get(1),
            rel_path: r.get(2),
            root_id: r.get(3),
            kind: kind_from(r.get(4)),
            taken_at: r.get(5),
            make: r.get(6),
            model: r.get(7),
            lat: r.get(8),
            lon: r.get(9),
            has_thumb: r.get(10),
            mark: Mark::from_db(r.get(11), r.get::<_, Option<String>>(12).as_deref()),
        })
        .collect();
    Ok(SearchPage {
        total: total as u64,
        hits,
    })
}

pub(super) fn facet(store: &PgStore, q: &Query, facet: Facet, limit: usize) -> Result<Vec<(String, u64)>> {
    // Single-valued facets ignore their own filter so the dropdown keeps showing the alternatives.
    let mut own = q.clone();
    match facet {
        Facet::Make => own.make = None,
        Facet::Model => own.model = None,
        Facet::Lens => own.lens = None,
        Facet::Country => own.country = None,
        Facet::City => own.city = None,
        Facet::Category => own.category = None,
        Facet::TagKey(ns) => own.tags.retain(|t| t.ns != ns),
        Facet::Keyword | Facet::Person => {}
    }
    let (wh, params) = compile_where(&own, &PgDialect);
    let mut ps = to_params(&params);
    let n = ps.len();
    let join = if wh.is_empty() { "WHERE" } else { " AND" };
    let column = |c: &str| {
        format!(
            "SELECT f.{c} AS v, COUNT(*) AS n FROM file f {wh}{join} f.{c} IS NOT NULL AND f.{c} <> '' GROUP BY f.{c}"
        )
    };
    let (sql, extra) = match facet {
        Facet::Make => (column("make"), None),
        Facet::Model => (column("model"), None),
        Facet::Lens => (column("lens"), None),
        Facet::Country => (column("country"), None),
        Facet::City => (column("city"), None),
        Facet::Keyword => (
            format!(
                "SELECT k.text AS v, COUNT(DISTINCT f.id) AS n FROM file f \
                 JOIN file_keyword fk ON fk.file_id = f.id JOIN keyword k ON k.id = fk.keyword_id {wh} GROUP BY k.text"
            ),
            None,
        ),
        Facet::Person => (
            format!(
                "SELECT p.name AS v, COUNT(DISTINCT f.id) AS n FROM file f \
                 JOIN file_person p ON p.file_id = f.id {wh} GROUP BY p.name"
            ),
            None,
        ),
        Facet::Category => (
            format!(
                "SELECT c.category AS v, COUNT(DISTINCT f.id) AS n FROM file f \
                 JOIN file_category c ON c.file_id = f.id {wh} GROUP BY c.category"
            ),
            None,
        ),
        Facet::TagKey(ns) => (
            format!(
                "SELECT t.key AS v, COUNT(DISTINCT f.id) AS n FROM file f JOIN tag t ON t.file_id = f.id \
                 {wh}{join} t.ns = ${}::text GROUP BY t.key",
                n + 1
            ),
            Some(ns.as_str().to_string()),
        ),
    };
    let lim_ph = n + 1 + usize::from(extra.is_some());
    if let Some(ns) = extra {
        ps.push(Box::new(ns));
    }
    ps.push(Box::new(i64::try_from(limit).unwrap_or(i64::MAX)));
    let sql = format!("SELECT v, n FROM ({sql}) s ORDER BY n DESC, v COLLATE \"C\" LIMIT ${lim_ph}::int8");
    let rows = store.conn()?.query(&sql, &refs(&ps))?;
    Ok(rows.iter().map(|r| (r.get(0), r.get::<_, i64>(1) as u64)).collect())
}

pub(super) fn map_clusters(store: &PgStore, q: &Query, area: &MapRequest) -> Result<Vec<MapCluster>> {
    let (sql, params) = compile_map_clusters(q, area, &PgDialect)?;
    let ps = to_params(&params);
    let rows = store.conn()?.query(&sql, &refs(&ps))?;
    Ok(rows
        .iter()
        .map(|r| MapCluster {
            lat: r.get(0),
            lon: r.get(1),
            count: r.get::<_, i64>(2) as u64,
            file_id: r.get(3),
        })
        .collect())
}

pub(super) fn saved_searches(store: &PgStore) -> Result<Vec<(i64, String, Query)>> {
    let rows = store
        .conn()?
        .query("SELECT id, name, query_json FROM saved_search ORDER BY id", &[])?;
    // Rows written by an incompatible version are skipped instead of failing the whole list.
    Ok(rows
        .iter()
        .filter_map(|r| {
            serde_json::from_str(r.get::<_, &str>(2))
                .ok()
                .map(|q| (r.get(0), r.get(1), q))
        })
        .collect())
}

pub(super) fn stats(store: &PgStore) -> Result<IndexStats> {
    let mut c = store.conn()?;
    let f = c.query_one(&file_stats_sql(), &[])?;
    let t = c.query_one(
        "SELECT COUNT(*), COALESCE(SUM(octet_length(jpeg)), 0)::bigint FROM thumbnail",
        &[],
    )?;
    // Sizes need no special rights for the schema's own tables; whatever goes wrong here is a missing number.
    let db_bytes = c
        .query_one(
            "SELECT SUM(pg_total_relation_size(c.oid))::bigint FROM pg_class c \
             WHERE c.relnamespace = current_schema()::regnamespace AND c.relkind = 'r'",
            &[],
        )
        .ok()
        .and_then(|r| r.get::<_, Option<i64>>(0))
        .and_then(|b| u64::try_from(b).ok());
    let n = |r: &Row, i: usize| u64::try_from(r.get::<_, i64>(i)).unwrap_or(0);
    Ok(IndexStats {
        db_bytes,
        files: n(&f, 0),
        photos: n(&f, 1),
        videos: n(&f, 2),
        with_errors: n(&f, 3),
        meta_pending: n(&f, 4),
        with_gps: n(&f, 5),
        thumbs: n(&t, 0),
        thumbs_pending: n(&f, 6),
        thumb_bytes: Some(n(&t, 1)),
    })
}
