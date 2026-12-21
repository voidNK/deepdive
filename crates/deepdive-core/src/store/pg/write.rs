//! Write path of `PgStore` for extraction, thumbnails and saved searches. A batch is one transaction and every
//! table is written by one set-based statement (`unnest`), never row by row.

use std::collections::{BTreeSet, HashMap};

use anyhow::Result;
use postgres::Transaction;
use postgres::types::ToSql;

use super::{PgStore, rebuild_fts};
use crate::extract::EXTRACTOR_VERSION;
use crate::model::{Extracted, FileId, MediaMeta};
use crate::store::sqlite::jpeg_dimensions;
use crate::store::transfer::{Cell, ColType, Row, meta_types};
use crate::store::{META_COLS, META_DONE, META_ERROR, THUMB_DONE, THUMB_NONE, THUMB_PENDING, ThumbResult};

/// The values of `m` in the order of `META_COLS` (types as in `transfer::meta_types`).
fn meta_cells(m: &MediaMeta) -> Row {
    fn t(v: &Option<String>) -> Cell {
        v.clone().map_or(Cell::Null, Cell::Text)
    }
    fn i(v: Option<i64>) -> Cell {
        v.map_or(Cell::Null, Cell::Int)
    }
    fn r(v: Option<f64>) -> Cell {
        v.map_or(Cell::Null, Cell::Real)
    }
    vec![
        t(&m.taken_at),
        i(m.taken_utc),
        t(&m.make),
        t(&m.model),
        t(&m.lens),
        i(m.iso.map(i64::from)),
        r(m.f_number),
        r(m.exposure_s),
        r(m.focal_mm),
        r(m.focal35_mm),
        i(m.flash.map(i64::from)),
        i(m.orientation.map(i64::from)),
        i(m.width.map(i64::from)),
        i(m.height.map(i64::from)),
        r(m.duration_s),
        t(&m.video_codec),
        r(m.fps),
        r(m.lat),
        r(m.lon),
        r(m.alt),
        r(m.direction),
        t(&m.title),
        t(&m.headline),
        t(&m.description),
        t(&m.creator),
        t(&m.creator_title),
        t(&m.copyright),
        t(&m.credit),
        t(&m.source),
        t(&m.category),
        t(&m.instructions),
        t(&m.job_id),
        i(m.urgency.map(i64::from)),
        t(&m.iptc_created),
        i(m.rating.map(i64::from)),
        t(&m.sublocation),
        t(&m.city),
        t(&m.region),
        t(&m.country),
        t(&m.country_code),
        t(&m.event),
        t(&m.description_writer),
        t(&m.usage_terms),
        t(&m.copyright_owner),
        t(&m.creator_contact),
        t(&m.genre),
        t(&m.scene_codes),
        t(&m.subject_codes),
        t(&m.organisations),
        t(&m.location_shown),
        t(&m.location_created),
        t(&m.digital_source_type),
        t(&m.model_release),
        t(&m.property_release),
    ]
}

type Param<'a> = Box<dyn ToSql + Sync + 'a>;

/// Column `c` of every row as one typed array parameter; a value of another type counts as NULL.
fn array_of<'a, T: ToSql + Sync + 'a>(rows: &'a [Row], c: usize, get: impl Fn(&'a Cell) -> Option<T>) -> Param<'a> {
    Box::new(rows.iter().map(|r| r.get(c).and_then(&get)).collect::<Vec<Option<T>>>())
}

/// The columns of `rows` (one row per record, column types `types`) as one array parameter per column, plus the SQL
/// array types.
pub(super) fn column_arrays<'a>(types: &[ColType], rows: &'a [Row]) -> (Vec<Param<'a>>, Vec<&'static str>) {
    let mut params: Vec<Param<'a>> = Vec::with_capacity(types.len());
    let mut sql = Vec::with_capacity(types.len());
    for (c, ty) in types.iter().enumerate() {
        match ty {
            ColType::Text => {
                params.push(array_of(rows, c, |v| match v {
                    Cell::Text(s) => Some(s.as_str()),
                    _ => None,
                }));
                sql.push("text[]");
            }
            ColType::Int => {
                params.push(array_of(
                    rows,
                    c,
                    |v| if let Cell::Int(i) = v { Some(*i) } else { None },
                ));
                sql.push("int8[]");
            }
            ColType::Real => {
                params.push(array_of(
                    rows,
                    c,
                    |v| if let Cell::Real(f) = v { Some(*f) } else { None },
                ));
                sql.push("float8[]");
            }
            ColType::Blob => {
                params.push(array_of(rows, c, |v| match v {
                    Cell::Blob(b) => Some(b.as_slice()),
                    _ => None,
                }));
                sql.push("bytea[]");
            }
        }
    }
    (params, sql)
}

/// `UPDATE file` of all `ok` rows in one statement (thumb_state is left alone).
fn update_meta(tx: &mut Transaction, ok: &[(FileId, &Extracted)]) -> Result<()> {
    let ids: Vec<FileId> = ok.iter().map(|(id, _)| *id).collect();
    let cells: Vec<Row> = ok.iter().map(|(_, e)| meta_cells(&e.meta)).collect();
    let (cols, types) = column_arrays(&meta_types(), &cells);
    let n = META_COLS.len();
    let set = META_COLS
        .iter()
        .map(|c| format!("{c} = u.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let unnest = types
        .iter()
        .enumerate()
        .map(|(i, t)| format!("${}::{t}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let names = META_COLS.join(", ");
    let sql = format!(
        "UPDATE file f SET {set}, meta_state = ${}, meta_version = ${}, error = NULL, \
         indexed_at = extract(epoch from now())::int8 \
         FROM unnest($1::int8[], {unnest}) AS u(id, {names}) WHERE f.id = u.id",
        n + 2,
        n + 3
    );
    let (done, version) = (META_DONE, EXTRACTOR_VERSION);
    let mut params: Vec<&(dyn ToSql + Sync)> = Vec::with_capacity(n + 3);
    params.push(&ids);
    params.extend(cols.iter().map(|c| &**c as &(dyn ToSql + Sync)));
    params.extend([&done as &(dyn ToSql + Sync), &version]);
    tx.execute(&sql, &params)?;
    Ok(())
}

/// Inserts tags, keywords, persons and categories of `ok` (rows exist, old details deleted) and the embedded
/// preview of the files in `thumb_pending`.
fn insert_details(tx: &mut Transaction, ok: &[(FileId, &Extracted)], thumb_pending: &BTreeSet<FileId>) -> Result<()> {
    let (mut t_file, mut t_ns, mut t_key, mut t_text, mut t_num) = (vec![], vec![], vec![], vec![], vec![]);
    let (mut k_file, mut k_text) = (vec![], vec![]);
    let mut keywords = BTreeSet::new();
    let (mut p_file, mut p_name) = (vec![], vec![]);
    let (mut c_file, mut c_name) = (vec![], vec![]);
    let (mut b_file, mut b_jpeg, mut b_w, mut b_h) = (vec![], vec![], vec![], vec![]);
    for (id, e) in ok {
        for t in &e.tags {
            t_file.push(*id);
            t_ns.push(t.ns.as_str());
            t_key.push(t.key.as_str());
            t_text.push(t.val_text.as_str());
            t_num.push(t.val_num);
        }
        for k in &e.keywords {
            k_file.push(*id);
            k_text.push(k.as_str());
            keywords.insert(k.as_str());
        }
        for p in &e.persons {
            p_file.push(*id);
            p_name.push(p.as_str());
        }
        for c in &e.categories {
            c_file.push(*id);
            c_name.push(c.as_str());
        }
        if let Some(jpeg) = e.thumb.as_ref().filter(|_| thumb_pending.contains(id)) {
            let (w, h) = jpeg_dimensions(jpeg).unwrap_or((0, 0));
            b_file.push(*id);
            b_jpeg.push(jpeg.as_slice());
            b_w.push(i64::from(w));
            b_h.push(i64::from(h));
        }
    }
    if !t_file.is_empty() {
        // `ORDER BY ord` makes the identity ids follow the insertion order of the tags.
        tx.execute(
            "INSERT INTO tag (file_id, ns, key, val_text, val_num) SELECT u.f, u.ns, u.k, u.v, u.n \
             FROM unnest($1::int8[], $2::text[], $3::text[], $4::text[], $5::float8[]) \
             WITH ORDINALITY AS u(f, ns, k, v, n, ord) ORDER BY u.ord",
            &[&t_file, &t_ns, &t_key, &t_text, &t_num],
        )?;
    }
    if !k_file.is_empty() {
        // Sorted, so concurrent batches take the keyword row locks in the same order.
        let distinct: Vec<&str> = keywords.into_iter().collect();
        tx.execute(
            "INSERT INTO keyword (text) SELECT u.t FROM unnest($1::text[]) AS u(t) ON CONFLICT (text) DO NOTHING",
            &[&distinct],
        )?;
        tx.execute(
            "INSERT INTO file_keyword (file_id, keyword_id) SELECT u.f, k.id \
             FROM unnest($1::int8[], $2::text[]) AS u(f, t) JOIN keyword k ON k.text = u.t \
             ON CONFLICT DO NOTHING",
            &[&k_file, &k_text],
        )?;
    }
    if !p_file.is_empty() {
        tx.execute(
            "INSERT INTO file_person (file_id, name) SELECT u.f, u.n \
             FROM unnest($1::int8[], $2::text[]) WITH ORDINALITY AS u(f, n, ord) ORDER BY u.ord",
            &[&p_file, &p_name],
        )?;
    }
    if !c_file.is_empty() {
        tx.execute(
            "INSERT INTO file_category (file_id, category) SELECT u.f, u.c \
             FROM unnest($1::int8[], $2::text[]) WITH ORDINALITY AS u(f, c, ord) ORDER BY u.ord",
            &[&c_file, &c_name],
        )?;
    }
    if !b_file.is_empty() {
        tx.execute(
            "INSERT INTO thumbnail (file_id, jpeg, width, height, source) \
             SELECT u.f, u.j, u.w, u.h, 'embedded' \
             FROM unnest($1::int8[], $2::bytea[], $3::int8[], $4::int8[]) AS u(f, j, w, h) \
             ON CONFLICT (file_id) DO UPDATE SET jpeg = excluded.jpeg, width = excluded.width, \
             height = excluded.height, source = excluded.source",
            &[&b_file, &b_jpeg, &b_w, &b_h],
        )?;
    }
    Ok(())
}

type ExtractResult = std::result::Result<Extracted, String>;

/// Prefix of the per-file error stored when PostgreSQL rejected a file's extracted data.
const STORE_ERROR_PREFIX: &str = "store: ";

/// True if PostgreSQL rejected the data itself (SQLSTATE class 22 data exception, e.g. a NUL byte in text; 23
/// integrity constraint; 54 program limit, e.g. an index row that is too large). Such a failure is tied to one
/// file's content; anything else (connection, deadlock, ...) is not.
fn is_content_error(e: &anyhow::Error) -> bool {
    e.chain()
        .find_map(|c| c.downcast_ref::<postgres::Error>())
        .and_then(|e| e.code())
        .is_some_and(|c| matches!(&c.code()[..2], "22" | "23" | "54"))
}

/// A result to save: id, the size and mtime the row must still have (`None`: any), what extraction found.
pub(super) type ToSave<'a> = (FileId, Option<(u64, i64)>, &'a ExtractResult);

/// Saves the batch in one transaction. If PostgreSQL rejects the content, every file is saved in its own
/// transaction instead and a file that is rejected on its own gets a per-file error (`store: ...`), so one bad file
/// never stops the run. A result with a stamp only takes effect while its row still has that size and mtime.
pub(super) fn save_extracted(store: &PgStore, results: &[ToSave<'_>]) -> Result<()> {
    // If an id occurs more than once the last result wins (as when applied one by one).
    let mut last: HashMap<FileId, ToSave<'_>> = HashMap::new();
    for r in results {
        last.insert(r.0, *r);
    }
    let mut seen = BTreeSet::new();
    let unique: Vec<ToSave<'_>> = results
        .iter()
        .filter(|(id, ..)| seen.insert(*id))
        .map(|(id, ..)| last[id])
        .collect();
    match save_batch(store, &unique) {
        Err(e) if is_content_error(&e) && unique.len() > 1 => {} // find the culprit file by file
        Err(e) if is_content_error(&e) => return mark_store_error(store, unique[0], &e),
        other => return other,
    }
    for item in &unique {
        match save_batch(store, std::slice::from_ref(item)) {
            Err(e) if is_content_error(&e) => mark_store_error(store, *item, &e)?,
            other => other?,
        }
    }
    Ok(())
}

/// Stores the metadata read back from an edited file (see `Store::save_edited`): like `save_batch` for one file,
/// plus size and mtime, without touching the thumbnail.
pub(super) fn save_edited(store: &PgStore, id: FileId, size: u64, mtime: i64, ex: &Extracted) -> Result<()> {
    store.with_tx(|tx| {
        if tx
            .query_opt("SELECT id FROM file WHERE id = $1 FOR UPDATE", &[&id])?
            .is_none()
        {
            return Ok(()); // vanished meanwhile
        }
        update_meta(tx, &[(id, ex)])?;
        tx.execute(
            "UPDATE file SET size = $1, mtime = $2 WHERE id = $3",
            &[&(size as i64), &mtime, &id],
        )?;
        for t in [
            "DELETE FROM tag WHERE file_id = $1",
            "DELETE FROM file_keyword WHERE file_id = $1",
            "DELETE FROM file_person WHERE file_id = $1",
            "DELETE FROM file_category WHERE file_id = $1",
        ] {
            tx.execute(t, &[&id])?;
        }
        insert_details(tx, &[(id, ex)], &BTreeSet::new())?;
        rebuild_fts(tx, &[id])
    })
}

/// Stores `e` as the error of file `id` (metadata state ERROR, so it is not retried before the next extractor
/// version), unless the row no longer has the size and mtime of the result.
fn mark_store_error(store: &PgStore, item: ToSave<'_>, e: &anyhow::Error) -> Result<()> {
    let (id, stamp, _) = item;
    let msg = format!("{STORE_ERROR_PREFIX}{e:#}").replace('\0', "");
    let (any, size, mtime) = match stamp {
        Some((s, m)) => (false, s as i64, m),
        None => (true, 0, 0),
    };
    store.with_tx(|tx| {
        tx.execute(
            "UPDATE file SET meta_state = $1, meta_version = $2, error = $3, \
             indexed_at = extract(epoch from now())::int8 WHERE id = $4 AND ($5 OR (size = $6 AND mtime = $7))",
            &[&META_ERROR, &EXTRACTOR_VERSION, &msg, &id, &any, &size, &mtime],
        )?;
        Ok(())
    })
}

/// One transaction for `results` (ids unique).
fn save_batch(store: &PgStore, results: &[ToSave<'_>]) -> Result<()> {
    let mut all_ids: Vec<FileId> = results.iter().map(|(id, ..)| *id).collect();
    all_ids.sort_unstable();
    store.with_tx(|tx| {
        // Row locks first, in id order: concurrent writers (another indexer, the thumbnail phase) then always lock
        // in the same order and cannot deadlock. Rows extracted before carry old details that are replaced below;
        // only rows whose thumbnail is still to be made get (or lose) the embedded preview — a finished thumbnail
        // or placeholder of an unchanged file survives a re-extraction (changed files are PENDING already).
        let rows = tx.query(
            "SELECT id, indexed_at <> 0, thumb_state = $2, size, mtime FROM file WHERE id = ANY($1) ORDER BY id \
             FOR UPDATE",
            &[&all_ids, &THUMB_PENDING],
        )?;
        // vanished files drop out, and so do files changed since they were read (an edit saved meanwhile)
        let stamps: HashMap<FileId, (u64, i64)> = rows
            .iter()
            .map(|r| (r.get(0), (r.get::<_, i64>(3) as u64, r.get(4))))
            .collect();
        let valid =
            |id: &FileId, stamp: &Option<(u64, i64)>| stamps.get(id).is_some_and(|now| stamp.is_none_or(|s| s == *now));
        let mut ok: Vec<(FileId, &Extracted)> = Vec::new();
        let (mut err_ids, mut err_msgs): (Vec<FileId>, Vec<String>) = (Vec::new(), Vec::new());
        for (id, _, r) in results.iter().filter(|(id, stamp, _)| valid(id, stamp)) {
            match r {
                Ok(e) => ok.push((*id, e)),
                Err(m) => {
                    err_ids.push(*id);
                    // PostgreSQL text cannot hold NUL; the message is our own text, so just drop them.
                    err_msgs.push(m.replace('\0', ""));
                }
            }
        }
        let previous: Vec<FileId> = rows.iter().filter(|r| r.get(1)).map(|r| r.get(0)).collect();
        let thumb_pending: BTreeSet<FileId> = rows.iter().filter(|r| r.get(2)).map(|r| r.get(0)).collect();
        if !err_ids.is_empty() {
            tx.execute(
                "UPDATE file f SET meta_state = $1, meta_version = $2, error = u.msg, \
                 indexed_at = extract(epoch from now())::int8 \
                 FROM unnest($3::int8[], $4::text[]) AS u(id, msg) WHERE f.id = u.id",
                &[&META_ERROR, &EXTRACTOR_VERSION, &err_ids, &err_msgs],
            )?;
        }
        if ok.is_empty() {
            return Ok(());
        }
        update_meta(tx, &ok)?;
        let ok_ids: BTreeSet<FileId> = ok.iter().map(|(id, _)| *id).collect();
        let previous: Vec<FileId> = previous.into_iter().filter(|id| ok_ids.contains(id)).collect();
        if !previous.is_empty() {
            for t in [
                "DELETE FROM tag WHERE file_id = ANY($1)",
                "DELETE FROM file_keyword WHERE file_id = ANY($1)",
                "DELETE FROM file_person WHERE file_id = ANY($1)",
                "DELETE FROM file_category WHERE file_id = ANY($1)",
            ] {
                tx.execute(t, &[&previous])?;
            }
        }
        let pending: Vec<FileId> = ok
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| thumb_pending.contains(id))
            .collect();
        if !pending.is_empty() {
            tx.execute("DELETE FROM thumbnail WHERE file_id = ANY($1)", &[&pending])?;
        }
        insert_details(tx, &ok, &thumb_pending)?;
        let ids: Vec<FileId> = ok.iter().map(|(id, _)| *id).collect();
        rebuild_fts(tx, &ids)
    })
}

pub(super) fn save_thumbs(store: &PgStore, results: &[ThumbResult]) -> Result<u64> {
    // Applied in id order, so concurrent writers lock the rows in the same order and cannot deadlock (a stable sort
    // keeps "last result wins" for repeated ids).
    let mut results: Vec<&ThumbResult> = results.iter().collect();
    results.sort_by_key(|r| r.id);
    store.with_tx(|tx| {
        let set = tx.prepare("UPDATE file SET thumb_state = $1 WHERE id = $2 AND size = $3 AND mtime = $4")?;
        let del = tx.prepare("DELETE FROM thumbnail WHERE file_id = $1")?;
        let ins =
            tx.prepare("INSERT INTO thumbnail (file_id, jpeg, width, height, source) VALUES ($1, $2, $3, $4, $5)")?;
        let mut effective = 0u64;
        for r in results {
            let state = if r.thumb.is_some() { THUMB_DONE } else { THUMB_NONE };
            if tx.execute(&set, &[&state, &r.id, &(r.size as i64), &r.mtime])? == 0 {
                continue; // file changed or vanished meanwhile
            }
            effective += 1;
            tx.execute(&del, &[&r.id])?;
            if let Some(t) = &r.thumb {
                tx.execute(
                    &ins,
                    &[
                        &r.id,
                        &t.jpeg,
                        &i64::from(t.width),
                        &i64::from(t.height),
                        &t.source.as_str(),
                    ],
                )?;
            }
        }
        Ok(effective)
    })
}

pub(super) fn requeue_thumbs_none(store: &PgStore) -> Result<u64> {
    store.with_tx(|tx| {
        Ok(tx.execute(
            "UPDATE file SET thumb_state = $1 WHERE thumb_state = $2",
            &[&THUMB_PENDING, &THUMB_NONE],
        )?)
    })
}

pub(super) fn save_search(store: &PgStore, name: &str, json: &str) -> Result<i64> {
    store.with_tx(|tx| {
        Ok(tx
            .query_one(
                "INSERT INTO saved_search (name, query_json, created_at) \
                 VALUES ($1, $2, extract(epoch from now())::int8) RETURNING id",
                &[&name, &json],
            )?
            .get(0))
    })
}

pub(super) fn delete_saved_search(store: &PgStore, id: i64) -> Result<()> {
    store.with_tx(|tx| {
        tx.execute("DELETE FROM saved_search WHERE id = $1", &[&id])?;
        Ok(())
    })
}
