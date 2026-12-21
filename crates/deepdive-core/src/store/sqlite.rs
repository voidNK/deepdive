//! SQLite implementation of `Store` (rusqlite, WAL, FTS5). All SQLite specifics live here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{ToSql, Value};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter};

pub use super::schema::SCHEMA_VERSION;
use super::schema::{Dialect, MIGRATIONS, SQLITE_FTS, ddl, plan_migrations};
use super::{
    FileDetail, FolderAdded, FolderPlan, IndexStats, LOCK_TIMEOUT_SECS, META_COLS, META_DONE, META_ERROR, META_PENDING,
    PendingFile, PendingThumb, ScannedFile, StampedResult, Store, THUMB_DONE, THUMB_NONE, THUMB_PENDING, ThumbResult,
    disk_spellings, file_stats_sql, kind_from, merged_sub, plan_add_folder, rel_under, root_label, status_from,
    status_str,
    transfer::{Cell, ColType, Row, TableSpec, column_list, select_sql},
};
use super::{SubFolder, sort_subfolders, subfolder_prefix};
use crate::extract::{EXTRACTOR_VERSION, IO_ERROR_PREFIX, VANISHED_ERROR};
use crate::model::{
    Extracted, FileId, Mark, MediaMeta, RawTag, Root, RootId, RootStatus, Space, SpaceFolder, SpaceId, TagNs, Thumb,
    ThumbSource,
};
use crate::paths::normalize_root;
use crate::query::sql::{SqlValue, SqliteDialect, compile_map_clusters, compile_where};
use crate::query::{Facet, Hit, HitRef, MapCluster, MapRequest, Page, Query, SearchPage, SortField};

static MEM_COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct SqliteStore {
    writer: Mutex<Connection>,
    reader: Mutex<Connection>,
    /// The database file; `None` for the in-memory store.
    path: Option<PathBuf>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    m.lock().map_err(|_| anyhow!("database mutex poisoned"))
}

fn to_values(p: &[SqlValue]) -> Vec<Value> {
    p.iter()
        .map(|v| match v {
            SqlValue::Int(i) => Value::Integer(*i),
            SqlValue::Real(r) => Value::Real(*r),
            SqlValue::Text(t) => Value::Text(t.clone()),
        })
        .collect()
}

/// Great-circle distance in km (haversine).
fn haversine_km(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let (dp, dl) = ((lat2 - lat1).to_radians(), (lon2 - lon1).to_radians());
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * 6371.0088 * a.sqrt().min(1.0).asin()
}

/// Registers `dd_haversine(lat1, lon1, lat2, lon2)` (km; NULL if any argument is NULL).
fn register_functions(c: &Connection) -> Result<()> {
    c.create_scalar_function(
        "dd_haversine",
        4,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let a: [Option<f64>; 4] = [ctx.get(0)?, ctx.get(1)?, ctx.get(2)?, ctx.get(3)?];
            Ok(match a {
                [Some(a), Some(b), Some(c), Some(d)] => Some(haversine_km(a, b, c, d)),
                _ => None,
            })
        },
    )?;
    c.create_scalar_function(
        "dd_fold",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
    )?;
    Ok(())
}

fn init_schema(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    for stmt in ddl(Dialect::Sqlite) {
        tx.execute_batch(&stmt).with_context(|| format!("schema: {stmt}"))?;
    }
    tx.execute_batch(SQLITE_FTS)?;
    tx.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS file_fts_ad AFTER DELETE ON file BEGIN \
         DELETE FROM file_fts WHERE rowid = old.id; END;",
    )?;
    let has_id: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('tag') WHERE name = 'id'",
        [],
        |r| r.get(0),
    )?;
    if has_id == 0 {
        bail!("index database was created by a pre-release deepdive; delete it and re-index");
    }
    tx.execute(
        "INSERT INTO store_info (instance_id) SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM store_info)",
        [uuid::Uuid::new_v4().simple().to_string()],
    )?;
    let v: Option<i64> = tx.query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))?;
    match v {
        None => {
            tx.execute("INSERT INTO schema_version (version) VALUES (?1)", [SCHEMA_VERSION])?;
        }
        Some(v) => {
            let steps = plan_migrations(v, SCHEMA_VERSION, MIGRATIONS)?;
            for m in &steps {
                for stmt in m.sqlite {
                    tx.execute_batch(stmt)
                        .with_context(|| format!("migration to {}: {stmt}", m.to))?;
                }
            }
            if steps.iter().any(|m| m.rebuild_fts) {
                let ids = tx
                    .prepare("SELECT id FROM file")?
                    .query_map([], |r| r.get::<_, FileId>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for id in ids {
                    rebuild_fts(&tx, id)?;
                }
            }
            if let Some(last) = steps.last() {
                tx.execute("UPDATE schema_version SET version = ?1", [last.to])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self> {
        let mut w = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        w.busy_timeout(std::time::Duration::from_secs(5))?;
        w.pragma_update(None, "journal_mode", "WAL")?;
        // NORMAL in WAL mode cannot corrupt the database; on power loss the last commits may be rolled back.
        // Acceptable: the index is re-derivable from the media files (the next scan re-queues what is missing).
        w.pragma_update(None, "synchronous", "NORMAL")?;
        // Negative = KiB: a page-cache ceiling of 256 MiB for the writer (only grows as pages are used).
        w.pragma_update(None, "cache_size", -262_144)?;
        w.pragma_update(None, "foreign_keys", "ON")?;
        init_schema(&mut w)?;
        register_functions(&w)?;
        let r = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI)?;
        r.busy_timeout(std::time::Duration::from_secs(5))?;
        register_functions(&r)?;
        Ok(Self {
            writer: Mutex::new(w),
            reader: Mutex::new(r),
            path: Some(path.to_path_buf()),
        })
    }

    /// The instance id of the index file `path`, read without changing anything: opened read-only (no WAL switch, no
    /// schema init or migration, nothing created). `None` if the file does not exist or holds no store.
    pub fn read_instance_id(path: &Path) -> Result<Option<String>> {
        if !path.exists() {
            return Ok(None);
        }
        let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI)
            .with_context(|| format!("open {}", path.display()))?;
        c.busy_timeout(std::time::Duration::from_secs(5))?;
        match c.query_row("SELECT MIN(instance_id) FROM store_info", [], |r| r.get(0)) {
            Ok(id) => Ok(id),
            Err(rusqlite::Error::SqliteFailure(_, Some(msg))) if msg.contains("no such table") => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn open_in_memory() -> Result<Self> {
        let n = MEM_COUNTER.fetch_add(1, Ordering::Relaxed);
        let uri = format!("file:deepdive_mem{n}?mode=memory&cache=shared");
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_URI;
        let mut w = Connection::open_with_flags(&uri, flags)?;
        w.pragma_update(None, "foreign_keys", "ON")?;
        init_schema(&mut w)?;
        register_functions(&w)?;
        let r = Connection::open_with_flags(&uri, flags)?;
        // Shared cache uses table locks; let the reader not block on the writer.
        r.pragma_update(None, "read_uncommitted", "ON")?;
        register_functions(&r)?;
        Ok(Self {
            writer: Mutex::new(w),
            reader: Mutex::new(r),
            path: None,
        })
    }

    pub fn schema_version(&self) -> Result<i64> {
        let c = lock(&self.reader)?;
        Ok(c.query_row("SELECT MAX(version) FROM schema_version", [], |r| r.get(0))?)
    }

    fn with_tx<T>(&self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut g = lock(&self.writer)?;
        let tx = g.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn exec_for_test(&self, sql: &str) {
        lock(&self.writer).unwrap().execute_batch(sql).unwrap();
    }

    #[cfg(test)]
    fn table_exists(&self, name: &str) -> Result<bool> {
        let c = lock(&self.reader)?;
        let n: i64 = c.query_row("SELECT COUNT(*) FROM sqlite_master WHERE name = ?1", [name], |r| {
            r.get(0)
        })?;
        Ok(n > 0)
    }

    #[cfg(test)]
    pub(crate) fn count_for_test(&self, sql: &str) -> i64 {
        lock(&self.reader).unwrap().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

fn recount(tx: &Transaction, root: RootId) -> Result<()> {
    tx.execute(
        "UPDATE root SET file_count = (SELECT COUNT(*) FROM file WHERE root_id = ?1) WHERE id = ?1",
        [root],
    )?;
    Ok(())
}

fn is_orphan(tx: &Transaction, root: RootId) -> Result<bool> {
    let n: i64 = tx.query_row("SELECT COUNT(*) FROM space_folder WHERE root_id = ?1", [root], |r| {
        r.get(0)
    })?;
    Ok(n == 0)
}

fn space_has(tx: &Transaction, space: SpaceId, root: RootId, sub: &str) -> Result<bool> {
    let n: i64 = tx.query_row(
        "SELECT COUNT(*) FROM space_folder WHERE space_id = ?1 AND root_id = ?2 AND sub_path = ?3",
        params![space, root, sub],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn insert_folder(tx: &Transaction, space: SpaceId, root: RootId, sub: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO space_folder (space_id, root_id, sub_path) VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
        params![space, root, sub],
    )?;
    Ok(())
}

/// Unknown text (e.g. written by a newer version) falls back to `Exif`.
fn ns_from(s: &str) -> TagNs {
    s.parse().unwrap_or(TagNs::Exif)
}

fn meta_values(m: &MediaMeta) -> Vec<&dyn ToSql> {
    vec![
        &m.taken_at,
        &m.taken_utc,
        &m.make,
        &m.model,
        &m.lens,
        &m.iso,
        &m.f_number,
        &m.exposure_s,
        &m.focal_mm,
        &m.focal35_mm,
        &m.flash,
        &m.orientation,
        &m.width,
        &m.height,
        &m.duration_s,
        &m.video_codec,
        &m.fps,
        &m.lat,
        &m.lon,
        &m.alt,
        &m.direction,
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
        &m.urgency,
        &m.iptc_created,
        &m.rating,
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
}

fn meta_from_row(r: &rusqlite::Row, o: usize) -> rusqlite::Result<MediaMeta> {
    Ok(MediaMeta {
        taken_at: r.get(o)?,
        taken_utc: r.get(o + 1)?,
        make: r.get(o + 2)?,
        model: r.get(o + 3)?,
        lens: r.get(o + 4)?,
        iso: r.get(o + 5)?,
        f_number: r.get(o + 6)?,
        exposure_s: r.get(o + 7)?,
        focal_mm: r.get(o + 8)?,
        focal35_mm: r.get(o + 9)?,
        flash: r.get(o + 10)?,
        orientation: r.get(o + 11)?,
        width: r.get(o + 12)?,
        height: r.get(o + 13)?,
        duration_s: r.get(o + 14)?,
        video_codec: r.get(o + 15)?,
        fps: r.get(o + 16)?,
        lat: r.get(o + 17)?,
        lon: r.get(o + 18)?,
        alt: r.get(o + 19)?,
        direction: r.get(o + 20)?,
        title: r.get(o + 21)?,
        headline: r.get(o + 22)?,
        description: r.get(o + 23)?,
        creator: r.get(o + 24)?,
        creator_title: r.get(o + 25)?,
        copyright: r.get(o + 26)?,
        credit: r.get(o + 27)?,
        source: r.get(o + 28)?,
        category: r.get(o + 29)?,
        instructions: r.get(o + 30)?,
        job_id: r.get(o + 31)?,
        urgency: r.get(o + 32)?,
        iptc_created: r.get(o + 33)?,
        rating: r.get(o + 34)?,
        sublocation: r.get(o + 35)?,
        city: r.get(o + 36)?,
        region: r.get(o + 37)?,
        country: r.get(o + 38)?,
        country_code: r.get(o + 39)?,
        event: r.get(o + 40)?,
        description_writer: r.get(o + 41)?,
        usage_terms: r.get(o + 42)?,
        copyright_owner: r.get(o + 43)?,
        creator_contact: r.get(o + 44)?,
        genre: r.get(o + 45)?,
        scene_codes: r.get(o + 46)?,
        subject_codes: r.get(o + 47)?,
        organisations: r.get(o + 48)?,
        location_shown: r.get(o + 49)?,
        location_created: r.get(o + 50)?,
        digital_source_type: r.get(o + 51)?,
        model_release: r.get(o + 52)?,
        property_release: r.get(o + 53)?,
    })
}

/// Width/height from the first SOF marker of a JPEG; reads headers only, never decodes pixels.
pub(crate) fn jpeg_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&m) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
            let s = b.get(i + 5..i + 9)?;
            let h = u16::from_be_bytes([s[0], s[1]]) as u32;
            let w = u16::from_be_bytes([s[2], s[3]]) as u32;
            return Some((w, h));
        }
        if m == 0xDA || m == 0xD9 {
            return None;
        }
        i += 2 + len;
    }
    None
}

fn string_list(tx: &Transaction, sql: &str, id: FileId) -> Result<Vec<String>> {
    Ok(tx
        .prepare_cached(sql)?
        .query_map([id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Writes the `file_fts` row of file `?1` with keywords `?2` and persons `?3` (each joined by spaces); `other` gets
/// the remaining IPTC text fields and the categories. The same fields as PostgreSQL's `rebuild_fts`.
const FTS_INSERT: &str = "INSERT INTO file_fts (rowid, name, title, headline, description, keywords, persons, place, \
     other) SELECT id, name, COALESCE(title, ''), COALESCE(headline, ''), COALESCE(description, ''), ?2, ?3, \
     TRIM(COALESCE(sublocation, '') || ' ' || COALESCE(city, '') || ' ' || COALESCE(region, '') || ' ' || \
     COALESCE(country, '') || ' ' || COALESCE(location, '')), \
     TRIM(COALESCE(event, '') || ' ' || COALESCE(creator, '') || ' ' || COALESCE(creator_title, '') || ' ' || \
     COALESCE(copyright, '') || ' ' || COALESCE(credit, '') || ' ' || COALESCE(source, '') || ' ' || \
     COALESCE(category, '') || ' ' || COALESCE(instructions, '') || ' ' || COALESCE(job_id, '') || ' ' || \
     COALESCE(description_writer, '') || ' ' || COALESCE(usage_terms, '') || ' ' || \
     COALESCE(copyright_owner, '') || ' ' || COALESCE(creator_contact, '') || ' ' || COALESCE(genre, '') || ' ' || \
     COALESCE(scene_codes, '') || ' ' || COALESCE(subject_codes, '') || ' ' || COALESCE(organisations, '') || ' ' || \
     COALESCE(location_shown, '') || ' ' || COALESCE(location_created, '') || ' ' || \
     COALESCE(digital_source_type, '') || ' ' || COALESCE(model_release, '') || ' ' || \
     COALESCE(property_release, '') || ' ' || \
     COALESCE((SELECT group_concat(c.category, ' ') FROM file_category c WHERE c.file_id = file.id), '')) \
     FROM file WHERE id = ?1";

/// Removes tags, keywords, persons and categories of the file.
fn delete_details(tx: &Transaction, id: FileId) -> Result<()> {
    for t in [
        "DELETE FROM tag WHERE file_id = ?1",
        "DELETE FROM file_keyword WHERE file_id = ?1",
        "DELETE FROM file_person WHERE file_id = ?1",
        "DELETE FROM file_category WHERE file_id = ?1",
    ] {
        tx.prepare_cached(t)?.execute([id])?;
    }
    Ok(())
}

/// Inserts tags, keywords, persons and categories of `e` and rebuilds the full-text row (old details are gone).
fn insert_details(tx: &Transaction, id: FileId, e: &Extracted) -> Result<()> {
    for t in &e.tags {
        tx.prepare_cached("INSERT INTO tag (file_id, ns, key, val_text, val_num) VALUES (?1, ?2, ?3, ?4, ?5)")?
            .execute(params![id, t.ns.as_str(), t.key, t.val_text, t.val_num])?;
    }
    for k in &e.keywords {
        tx.prepare_cached("INSERT OR IGNORE INTO keyword (text) VALUES (?1)")?
            .execute([k])?;
        tx.prepare_cached(
            "INSERT OR IGNORE INTO file_keyword (file_id, keyword_id) \
                 SELECT ?1, id FROM keyword WHERE text = ?2",
        )?
        .execute(params![id, k])?;
    }
    for p in &e.persons {
        tx.prepare_cached("INSERT INTO file_person (file_id, name) VALUES (?1, ?2)")?
            .execute(params![id, p])?;
    }
    for c in &e.categories {
        tx.prepare_cached("INSERT INTO file_category (file_id, category) VALUES (?1, ?2)")?
            .execute(params![id, c])?;
    }
    write_fts(tx, id, &e.keywords, &e.persons)
}

/// Writes the FTS row of a freshly extracted file from the in-memory keyword/person lists.
fn write_fts(tx: &Transaction, id: FileId, keywords: &[String], persons: &[String]) -> Result<()> {
    tx.prepare_cached("DELETE FROM file_fts WHERE rowid = ?1")?
        .execute([id])?;
    let mut kw: Vec<&str> = keywords.iter().map(String::as_str).collect();
    kw.sort_unstable();
    kw.dedup();
    tx.prepare_cached(FTS_INSERT)?
        .execute(params![id, kw.join(" "), persons.join(" ")])?;
    Ok(())
}

/// Replaces the `file_fts` row of `id` with the current file/keyword/person data.
fn rebuild_fts(tx: &Transaction, id: FileId) -> Result<()> {
    tx.prepare_cached("DELETE FROM file_fts WHERE rowid = ?1")?
        .execute([id])?;
    let keywords = string_list(
        tx,
        "SELECT k.text FROM file_keyword fk JOIN keyword k ON k.id = fk.keyword_id WHERE fk.file_id = ?1 ORDER BY k.text",
        id,
    )?;
    let persons = string_list(tx, "SELECT name FROM file_person WHERE file_id = ?1 ORDER BY id", id)?;
    tx.prepare_cached(FTS_INSERT)?
        .execute(params![id, keywords.join(" "), persons.join(" ")])?;
    Ok(())
}

/// The ORDER BY of a search (and of `hit_refs`, which lists the same hits in the same order).
fn sqlite_order(q: &Query) -> String {
    let col = match q.sort {
        SortField::TakenAt => "f.taken_at",
        SortField::Name => "dd_fold(f.name)",
        SortField::Size => "f.size",
        SortField::Make => "dd_fold(f.make)",
        SortField::IndexedAt => "f.indexed_at",
    };
    let dir = if q.sort_desc { "DESC" } else { "ASC" };
    format!("ORDER BY ({col} IS NULL), {col} {dir}, f.id")
}

impl SqliteStore {
    /// `save_extracted` and `save_extracted_if_unchanged`: a result with a stamp (size, mtime) only takes effect
    /// while the row still has them.
    fn save_results<'a>(
        &self,
        results: impl Iterator<Item = (FileId, Option<(u64, i64)>, &'a std::result::Result<Extracted, String>)>,
    ) -> Result<()> {
        let set_cols = META_COLS
            .iter()
            .map(|c| format!("{c} = ?"))
            .collect::<Vec<_>>()
            .join(", ");
        let update_sql = format!(
            "UPDATE file SET {set_cols}, meta_state = ?, meta_version = ?, error = NULL, indexed_at = ? \
             WHERE id = ?"
        );
        let now = now_secs();
        let results: Vec<_> = results.collect();
        self.with_tx(|tx| {
            for &(id, stamp, res) in &results {
                let Some((indexed_at, thumb_state, size, mtime)) = tx
                    .prepare_cached("SELECT indexed_at, thumb_state, size, mtime FROM file WHERE id = ?1")?
                    .query_row([id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)? as u64,
                            r.get::<_, i64>(3)?,
                        ))
                    })
                    .optional()?
                else {
                    continue; // file vanished meanwhile
                };
                if stamp.is_some_and(|s| s != (size, mtime)) {
                    continue; // changed since it was read (edited, or found changed again by a scan)
                }
                let e = match res {
                    Err(msg) => {
                        tx.prepare_cached(
                            "UPDATE file SET meta_state = ?1, meta_version = ?2, error = ?3, indexed_at = ?4 \
                             WHERE id = ?5",
                        )?
                        .execute(params![META_ERROR, EXTRACTOR_VERSION, msg, now, id])?;
                        continue;
                    }
                    Ok(e) => e,
                };
                // Only a file whose thumbnail is still to be made gets the embedded preview (a quick first look; the
                // thumbnail phase still makes the real one). A finished thumbnail or placeholder of an unchanged file
                // survives a re-extraction (newer extractor, I/O retry); changed files are PENDING already.
                let thumb_pending = thumb_state == THUMB_PENDING;
                let mut vals = meta_values(&e.meta);
                vals.extend_from_slice(&[&META_DONE, &EXTRACTOR_VERSION, &now, &id]);
                tx.prepare_cached(&update_sql)?.execute(vals.as_slice())?;
                if indexed_at != 0 {
                    delete_details(tx, id)?;
                }
                if thumb_pending {
                    tx.prepare_cached("DELETE FROM thumbnail WHERE file_id = ?1")?
                        .execute([id])?;
                }
                insert_details(tx, id, e)?;
                if let Some(jpeg) = e.thumb.as_ref().filter(|_| thumb_pending) {
                    let (w, h) = jpeg_dimensions(jpeg).unwrap_or((0, 0));
                    tx.prepare_cached(
                        "INSERT INTO thumbnail (file_id, jpeg, width, height, source) VALUES (?1, ?2, ?3, ?4, 'embedded')",
                    )?
                    .execute(params![id, jpeg, w, h])?;
                }
            }
            Ok(())
        })
    }
}

impl Store for SqliteStore {
    fn create_space(&self, name: &str) -> Result<SpaceId> {
        self.with_tx(|tx| {
            tx.execute(
                "INSERT INTO space (name, sort, created_at) VALUES (?1, (SELECT COALESCE(MAX(sort), 0) + 1 FROM space), ?2)",
                params![name, now_secs()],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    fn rename_space(&self, id: SpaceId, name: &str) -> Result<()> {
        self.with_tx(|tx| {
            if tx.execute("UPDATE space SET name = ?1 WHERE id = ?2", params![name, id])? == 0 {
                bail!("space {id} not found");
            }
            Ok(())
        })
    }

    fn delete_space(&self, id: SpaceId) -> Result<Vec<RootId>> {
        self.with_tx(|tx| {
            let roots: Vec<RootId> = tx
                .prepare("SELECT DISTINCT root_id FROM space_folder WHERE space_id = ?1 ORDER BY root_id")?
                .query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            tx.execute("DELETE FROM space WHERE id = ?1", [id])?;
            let mut orphans = Vec::new();
            for r in roots {
                if is_orphan(tx, r)? {
                    orphans.push(r);
                }
            }
            Ok(orphans)
        })
    }

    fn list_spaces(&self) -> Result<Vec<Space>> {
        let c = lock(&self.reader)?;
        let mut spaces: Vec<Space> = c
            .prepare("SELECT id, name, color FROM space ORDER BY sort, id")?
            .query_map([], |r| {
                Ok(Space {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    color: r.get(2)?,
                    folders: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut st =
            c.prepare("SELECT root_id, sub_path FROM space_folder WHERE space_id = ?1 ORDER BY root_id, sub_path")?;
        for s in &mut spaces {
            s.folders = st
                .query_map([s.id], |r| {
                    Ok(SpaceFolder {
                        root_id: r.get(0)?,
                        sub_path: r.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
        }
        Ok(spaces)
    }

    fn add_folder(&self, space: SpaceId, path: &Path) -> Result<FolderAdded> {
        let norm = normalize_root(path)?;
        // Sub paths and merge prefixes must use the on-disk spelling that the scanner will produce. Resolved outside
        // the write transaction; a root added concurrently in between just keeps the given spelling.
        let paths: Vec<String> = self.roots()?.into_iter().map(|r| r.path).collect();
        let spelled = disk_spellings(&paths, &norm);
        self.with_tx(|tx| {
            let roots: Vec<(RootId, String)> = tx
                .prepare("SELECT id, path FROM root ORDER BY id")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let children = match plan_add_folder(&norm, &roots, &spelled) {
                FolderPlan::Inside { root, sub_path } => {
                    if space_has(tx, space, root, &sub_path)? {
                        return Ok(FolderAdded::AlreadyInSpace);
                    }
                    insert_folder(tx, space, root, &sub_path)?;
                    return Ok(FolderAdded::InsideExisting { root, sub_path });
                }
                FolderPlan::NewRoot { children } => children,
            };
            tx.execute(
                "INSERT INTO root (uuid, path, label, status) VALUES (?1, ?2, ?3, 'online')",
                params![uuid::Uuid::new_v4().to_string(), norm, root_label(&norm)],
            )?;
            let new_root = tx.last_insert_rowid();

            for (child, prefix) in &children {
                tx.execute(
                    "UPDATE file SET root_id = ?1, rel_path = ?2 || rel_path WHERE root_id = ?3",
                    params![new_root, format!("{prefix}/"), child],
                )?;
                let refs: Vec<(SpaceId, String)> = tx
                    .prepare("SELECT space_id, sub_path FROM space_folder WHERE root_id = ?1")?
                    .query_map([child], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                for (sp, sub) in refs {
                    insert_folder(tx, sp, new_root, &merged_sub(prefix, &sub))?;
                }
                tx.execute("DELETE FROM root WHERE id = ?1", [child])?;
            }
            insert_folder(tx, space, new_root, "")?;
            if children.is_empty() {
                return Ok(FolderAdded::NewRoot(new_root));
            }
            recount(tx, new_root)?;
            Ok(FolderAdded::MergedChildren {
                root: new_root,
                merged: children.into_iter().map(|(id, _)| id).collect(),
            })
        })
    }

    fn remove_folder(&self, space: SpaceId, root: RootId, sub_path: &str) -> Result<Vec<RootId>> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM space_folder WHERE space_id = ?1 AND root_id = ?2 AND sub_path = ?3",
                params![space, root, sub_path],
            )?;
            Ok(if is_orphan(tx, root)? { vec![root] } else { Vec::new() })
        })
    }

    fn delete_root(&self, root: RootId) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute("DELETE FROM root WHERE id = ?1", [root])?;
            Ok(())
        })
    }

    fn roots(&self) -> Result<Vec<Root>> {
        let c = lock(&self.reader)?;
        let v = c
            .prepare("SELECT id, uuid, path, label, status, last_scan_at, file_count FROM root ORDER BY id")?
            .query_map([], |r| {
                Ok(Root {
                    id: r.get(0)?,
                    uuid: r.get(1)?,
                    path: r.get(2)?,
                    label: r.get(3)?,
                    status: status_from(&r.get::<_, String>(4)?),
                    last_scan_at: r.get(5)?,
                    file_count: r.get::<_, i64>(6)?.max(0) as u64,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    fn relocate_root(&self, root: RootId, new_path: &Path) -> Result<()> {
        let norm = normalize_root(new_path)?;
        self.with_tx(|tx| {
            let others: Vec<String> = tx
                .prepare("SELECT path FROM root WHERE id <> ?1")?
                .query_map([root], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for o in others {
                if rel_under(&o, &norm).is_some() || rel_under(&norm, &o).is_some() {
                    bail!("new path {norm} overlaps existing root {o}");
                }
            }
            if tx.execute("UPDATE root SET path = ?1 WHERE id = ?2", params![norm, root])? == 0 {
                bail!("root {root} not found");
            }
            Ok(())
        })
    }

    fn set_root_status(&self, root: RootId, status: RootStatus, scanned_at: Option<i64>) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "UPDATE root SET status = ?1, last_scan_at = COALESCE(?2, last_scan_at) WHERE id = ?3",
                params![status_str(status), scanned_at, root],
            )?;
            Ok(())
        })
    }

    fn instance_id(&self) -> Result<String> {
        let c = lock(&self.reader)?;
        Ok(c.query_row("SELECT MIN(instance_id) FROM store_info", [], |r| r.get(0))?)
    }

    fn set_offline_if_unlocked(&self, root: RootId) -> Result<bool> {
        self.with_tx(|tx| {
            let n = tx.execute(
                "UPDATE root SET status = ?1 WHERE id = ?2 AND NOT EXISTS (SELECT 1 FROM index_lock \
                 WHERE root_id = ?2 AND heartbeat_at >= unixepoch() - ?3)",
                params![status_str(RootStatus::Offline), root, LOCK_TIMEOUT_SECS],
            )?;
            Ok(n > 0)
        })
    }

    fn try_lock_root(&self, root: RootId, holder: &str) -> Result<bool> {
        self.with_tx(|tx| {
            // All times come from the database clock (`unixepoch()`), never from the caller.
            let n = tx.execute(
                "INSERT INTO index_lock (root_id, holder, acquired_at, heartbeat_at) \
                 VALUES (?1, ?2, unixepoch(), unixepoch()) \
                 ON CONFLICT (root_id) DO UPDATE SET holder = excluded.holder, \
                 acquired_at = excluded.acquired_at, heartbeat_at = excluded.heartbeat_at \
                 WHERE index_lock.holder = excluded.holder OR index_lock.heartbeat_at < unixepoch() - ?3",
                params![root, holder, LOCK_TIMEOUT_SECS],
            )?;
            Ok(n > 0)
        })
    }

    fn heartbeat(&self, root: RootId, holder: &str) -> Result<bool> {
        self.with_tx(|tx| {
            let n = tx.execute(
                "UPDATE index_lock SET heartbeat_at = unixepoch() WHERE root_id = ?1 AND holder = ?2",
                params![root, holder],
            )?;
            Ok(n > 0)
        })
    }

    fn unlock_root(&self, root: RootId, holder: &str) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM index_lock WHERE root_id = ?1 AND holder = ?2",
                params![root, holder],
            )?;
            Ok(())
        })
    }

    fn known_files(&self, root: RootId) -> Result<HashMap<String, (u64, i64)>> {
        let c = lock(&self.reader)?;
        let mut st = c.prepare("SELECT rel_path, size, mtime FROM file WHERE root_id = ?1")?;
        let rows = st.query_map([root], |r| {
            Ok((r.get::<_, String>(0)?, (r.get::<_, i64>(1)? as u64, r.get(2)?)))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn upsert_scanned(&self, root: RootId, files: &[ScannedFile]) -> Result<()> {
        self.with_tx(|tx| {
            for f in files {
                let cur: Option<(FileId, i64, i64, String)> = tx
                    .prepare_cached("SELECT id, size, mtime, name FROM file WHERE root_id = ?1 AND rel_path = ?2")?
                    .query_row(params![root, f.rel_path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                    .optional()?;
                let id = match cur {
                    None => {
                        tx.prepare_cached(
                            "INSERT INTO file (root_id, rel_path, name, ext, kind, size, mtime, meta_state, thumb_state) \
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                        )?
                        .execute(params![
                            root,
                            f.rel_path,
                            f.name,
                            f.ext,
                            f.kind.as_str(),
                            f.size as i64,
                            f.mtime,
                            META_PENDING,
                            THUMB_PENDING
                        ])?;
                        tx.last_insert_rowid()
                    }
                    Some((id, size, mtime, name)) => {
                        if size != f.size as i64 || mtime != f.mtime {
                            tx.prepare_cached(
                                "UPDATE file SET name = ?1, ext = ?2, kind = ?3, size = ?4, mtime = ?5, \
                                 meta_state = ?6, thumb_state = ?7, error = NULL WHERE id = ?8",
                            )?
                            .execute(params![
                                f.name,
                                f.ext,
                                f.kind.as_str(),
                                f.size as i64,
                                f.mtime,
                                META_PENDING,
                                THUMB_PENDING,
                                id
                            ])?;
                            // A thumbnail of the old content must not survive: phase 3 would otherwise save an old
                            // embedded preview as DONE under the new size and mtime.
                            tx.prepare_cached("DELETE FROM thumbnail WHERE file_id = ?1")?
                                .execute([id])?;
                        } else if name != f.name {
                            tx.prepare_cached("UPDATE file SET name = ?1 WHERE id = ?2")?
                                .execute(params![f.name, id])?;
                        } else {
                            continue;
                        }
                        id
                    }
                };
                rebuild_fts(tx, id)?;
            }
            recount(tx, root)
        })
    }

    fn delete_files(&self, root: RootId, rel_paths: &[String]) -> Result<()> {
        self.with_tx(|tx| {
            for p in rel_paths {
                tx.prepare_cached("DELETE FROM file WHERE root_id = ?1 AND rel_path = ?2")?
                    .execute(params![root, p])?;
            }
            recount(tx, root)
        })
    }

    // Vanished rows are re-queued too: the scan before this call just ran, so a row that still exists means the
    // file was seen or its deletion was withheld (e.g. after a mount gap); the latter costs one `stat` per run.
    fn requeue_stale(&self, root: RootId) -> Result<u64> {
        self.with_tx(|tx| {
            let n = tx.execute(
                "UPDATE file SET meta_state = ?1, error = NULL WHERE root_id = ?2 AND meta_state <> ?1 AND \
                 ((meta_state = ?3 AND (substr(error, 1, length(?4)) = ?4 OR error = ?6)) OR meta_version < ?5)",
                params![
                    META_PENDING,
                    root,
                    META_ERROR,
                    IO_ERROR_PREFIX,
                    EXTRACTOR_VERSION,
                    VANISHED_ERROR
                ],
            )?;
            Ok(n as u64)
        })
    }

    fn pending_meta(&self, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingFile>> {
        let mut vals = vec![Value::Integer(META_PENDING), Value::Integer(limit as i64)];
        let root_filter = match roots {
            None => " AND r.status <> 'offline'".to_string(),
            Some([]) => return Ok(Vec::new()),
            Some(rs) => {
                let phs: Vec<String> = (0..rs.len()).map(|i| format!("?{}", i + 3)).collect();
                vals.extend(rs.iter().map(|r| Value::Integer(*r)));
                format!(" AND f.root_id IN ({})", phs.join(", "))
            }
        };
        let c = lock(&self.reader)?;
        let mut st = c.prepare(&format!(
            "SELECT f.id, f.root_id, r.path, f.rel_path, f.kind, f.size, f.mtime FROM file f \
             JOIN root r ON r.id = f.root_id WHERE f.meta_state = ?1{root_filter} ORDER BY f.id LIMIT ?2"
        ))?;
        let rows = st.query_map(params_from_iter(vals), |r| {
            Ok(PendingFile {
                id: r.get(0)?,
                root_id: r.get(1)?,
                root_path: r.get(2)?,
                rel_path: r.get(3)?,
                kind: kind_from(&r.get::<_, String>(4)?),
                size: r.get::<_, i64>(5)? as u64,
                mtime: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn save_extracted(&self, results: &[(FileId, std::result::Result<Extracted, String>)]) -> Result<()> {
        self.save_results(results.iter().map(|(id, r)| (*id, None, r)))
    }

    fn save_extracted_if_unchanged(&self, results: &[StampedResult]) -> Result<()> {
        self.save_results(
            results
                .iter()
                .map(|(id, size, mtime, r)| (*id, Some((*size, *mtime)), r)),
        )
    }

    fn save_edited(&self, id: FileId, size: u64, mtime: i64, ex: &Extracted) -> Result<()> {
        let set_cols = META_COLS
            .iter()
            .map(|c| format!("{c} = ?"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "UPDATE file SET {set_cols}, size = ?, mtime = ?, meta_state = ?, meta_version = ?, error = NULL, \
             indexed_at = ? WHERE id = ?"
        );
        let (size, now) = (size as i64, now_secs());
        self.with_tx(|tx| {
            let mut vals = meta_values(&ex.meta);
            vals.extend_from_slice(&[&size, &mtime, &META_DONE, &EXTRACTOR_VERSION, &now, &id]);
            if tx.prepare_cached(&sql)?.execute(vals.as_slice())? == 0 {
                return Ok(()); // file vanished meanwhile
            }
            delete_details(tx, id)?;
            insert_details(tx, id, ex)
        })
    }

    fn pending_thumbs(&self, after: FileId, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingThumb>> {
        let mut vals = vec![
            Value::Integer(THUMB_PENDING),
            Value::Integer(META_PENDING),
            Value::Integer(after),
            Value::Integer(limit as i64),
        ];
        let root_filter = match roots {
            None => String::new(),
            Some([]) => return Ok(Vec::new()),
            Some(rs) => {
                let phs: Vec<String> = (0..rs.len()).map(|i| format!("?{}", i + 5)).collect();
                vals.extend(rs.iter().map(|r| Value::Integer(*r)));
                format!(" AND f.root_id IN ({})", phs.join(", "))
            }
        };
        let c = lock(&self.reader)?;
        let mut st = c.prepare(&format!(
            "SELECT f.id, f.root_id, r.path, f.rel_path, f.ext, f.kind, f.size, f.mtime, f.orientation, f.duration_s, \
             (SELECT t.jpeg FROM thumbnail t WHERE t.file_id = f.id AND t.source = 'embedded') \
             FROM file f JOIN root r ON r.id = f.root_id \
             WHERE f.thumb_state = ?1 AND f.meta_state <> ?2 AND f.id > ?3 AND r.status <> 'offline'{root_filter} \
             ORDER BY f.id LIMIT ?4"
        ))?;
        let rows = st.query_map(params_from_iter(vals), |r| {
            Ok(PendingThumb {
                id: r.get(0)?,
                root_id: r.get(1)?,
                root_path: r.get(2)?,
                rel_path: r.get(3)?,
                ext: r.get(4)?,
                kind: kind_from(&r.get::<_, String>(5)?),
                size: r.get::<_, i64>(6)? as u64,
                mtime: r.get(7)?,
                orientation: r.get(8)?,
                duration_s: r.get(9)?,
                embedded: r.get(10)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn stats(&self) -> Result<IndexStats> {
        let c = lock(&self.reader)?;
        let (files, photos, videos, with_errors, meta_pending, with_gps, thumbs_pending) =
            c.query_row(&file_stats_sql(), [], |r| {
                let n = |i: usize| r.get::<_, i64>(i).map(|v| u64::try_from(v).unwrap_or(0));
                Ok((n(0)?, n(1)?, n(2)?, n(3)?, n(4)?, n(5)?, n(6)?))
            })?;
        let (thumbs, thumb_bytes) = c.query_row(
            "SELECT COUNT(*), COALESCE(SUM(length(jpeg)), 0) FROM thumbnail",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        // File database: main file + `-wal`. In-memory store: the pages in use.
        let db_bytes = match &self.path {
            Some(p) => {
                let mut wal = p.as_os_str().to_owned();
                wal.push("-wal");
                std::fs::metadata(p)
                    .ok()
                    .map(|m| m.len() + std::fs::metadata(&wal).map_or(0, |m| m.len()))
            }
            None => c
                .query_row(
                    "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
                .and_then(|b| u64::try_from(b).ok()),
        };
        Ok(IndexStats {
            db_bytes,
            files,
            photos,
            videos,
            with_errors,
            meta_pending,
            with_gps,
            thumbs: u64::try_from(thumbs).unwrap_or(0),
            thumbs_pending,
            thumb_bytes: Some(u64::try_from(thumb_bytes).unwrap_or(0)),
        })
    }

    fn save_thumbs(&self, results: &[ThumbResult]) -> Result<u64> {
        self.with_tx(|tx| {
            let mut effective = 0u64;
            for r in results {
                let state = if r.thumb.is_some() { THUMB_DONE } else { THUMB_NONE };
                let n = tx
                    .prepare_cached("UPDATE file SET thumb_state = ?1 WHERE id = ?2 AND size = ?3 AND mtime = ?4")?
                    .execute(params![state, r.id, r.size as i64, r.mtime])?;
                if n == 0 {
                    continue; // file changed or vanished meanwhile
                }
                effective += 1;
                tx.prepare_cached("DELETE FROM thumbnail WHERE file_id = ?1")?
                    .execute([r.id])?;
                if let Some(t) = &r.thumb {
                    tx.prepare_cached(
                        "INSERT INTO thumbnail (file_id, jpeg, width, height, source) VALUES (?1, ?2, ?3, ?4, ?5)",
                    )?
                    .execute(params![r.id, t.jpeg, t.width, t.height, t.source.as_str()])?;
                }
            }
            Ok(effective)
        })
    }

    fn thumbnail(&self, id: FileId) -> Result<Option<Thumb>> {
        let c = lock(&self.reader)?;
        let row = c
            .query_row(
                "SELECT jpeg, width, height, source FROM thumbnail WHERE file_id = ?1",
                [id],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, u32>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(jpeg, width, height, source)| Thumb {
            jpeg,
            width,
            height,
            // Unknown text (e.g. written by a newer version) falls back to `Embedded`.
            source: source.parse().unwrap_or(ThumbSource::Embedded),
        }))
    }

    fn requeue_thumbs_none(&self) -> Result<u64> {
        self.with_tx(|tx| {
            let n = tx
                .prepare_cached("UPDATE file SET thumb_state = ?1 WHERE thumb_state = ?2")?
                .execute(params![THUMB_PENDING, THUMB_NONE])?;
            Ok(n as u64)
        })
    }

    fn subfolders(&self, root: RootId, parent: &str) -> Result<Vec<SubFolder>> {
        let prefix = subfolder_prefix(parent);
        let c = lock(&self.reader)?;
        let mut st = c.prepare_cached(
            "SELECT substr(rest, 1, instr(rest, '/') - 1) AS child, COUNT(*), \
             MAX(instr(substr(rest, instr(rest, '/') + 1), '/') > 1) FROM \
             (SELECT substr(rel_path, length(?2) + 1) AS rest FROM file \
              WHERE root_id = ?1 AND substr(rel_path, 1, length(?2)) = ?2) \
             WHERE instr(rest, '/') > 1 GROUP BY child",
        )?;
        let rows = st
            .query_map(params![root, prefix], |r| {
                Ok(SubFolder {
                    name: r.get(0)?,
                    files: r.get::<_, i64>(1)? as u64,
                    has_subfolders: r.get::<_, i64>(2)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(sort_subfolders(rows))
    }

    fn file_detail(&self, id: FileId) -> Result<FileDetail> {
        let c = lock(&self.reader)?;
        let cols = META_COLS.join(", ");
        let sql = format!(
            "SELECT root_id, rel_path, name, kind, size, mtime, error, meta_state, {cols} FROM file WHERE id = ?1"
        );
        let mut d = c
            .query_row(&sql, [id], |r| {
                Ok(FileDetail {
                    id,
                    root_id: r.get(0)?,
                    rel_path: r.get(1)?,
                    name: r.get(2)?,
                    kind: kind_from(&r.get::<_, String>(3)?),
                    size: r.get::<_, i64>(4)? as u64,
                    mtime: r.get(5)?,
                    error: r.get(6)?,
                    extracted: r.get::<_, i64>(7)? == META_DONE,
                    meta: meta_from_row(r, 8)?,
                    keywords: Vec::new(),
                    persons: Vec::new(),
                    categories: Vec::new(),
                    tags: Vec::new(),
                })
            })
            .optional()?
            .ok_or_else(|| anyhow!("file {id} not found"))?;
        let list = |sql: &str| -> Result<Vec<String>> {
            Ok(c.prepare(sql)?
                .query_map([id], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        };
        d.keywords = list(
            "SELECT k.text FROM file_keyword fk JOIN keyword k ON k.id = fk.keyword_id WHERE fk.file_id = ?1 ORDER BY k.text",
        )?;
        d.persons = list("SELECT name FROM file_person WHERE file_id = ?1 ORDER BY id")?;
        d.categories = list("SELECT category FROM file_category WHERE file_id = ?1 ORDER BY id")?;
        d.tags = c
            .prepare("SELECT ns, key, val_text, val_num FROM tag WHERE file_id = ?1 ORDER BY id")?
            .query_map([id], |r| {
                Ok(RawTag {
                    ns: ns_from(&r.get::<_, String>(0)?),
                    key: r.get(1)?,
                    val_text: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    val_num: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(d)
    }

    fn update_root_count(&self, root: RootId) -> Result<()> {
        self.with_tx(|tx| recount(tx, root))
    }

    fn set_mark(&self, id: FileId, mark: Mark) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "UPDATE file SET mark_stars = ?1, mark_color = ?2 WHERE id = ?3",
                rusqlite::params![mark.stars.map(i64::from), mark.color.map(|c| c.as_str()), id],
            )?;
            Ok(())
        })
    }

    fn search(&self, q: &Query, page: Page) -> Result<SearchPage> {
        let (wh, params) = compile_where(q, &SqliteDialect);
        let c = lock(&self.reader)?;
        let total: i64 = c.query_row(
            &format!("SELECT COUNT(*) FROM file f {wh}"),
            params_from_iter(to_values(&params)),
            |r| r.get(0),
        )?;
        let order = sqlite_order(q);
        let n = params.len();
        let sql = format!(
            "SELECT f.id, f.name, f.rel_path, f.root_id, f.kind, f.taken_at, f.make, f.model, f.lat, f.lon, \
             EXISTS (SELECT 1 FROM thumbnail th WHERE th.file_id = f.id), f.mark_stars, f.mark_color FROM file f {wh} \
             {order} LIMIT ?{} OFFSET ?{}",
            n + 1,
            n + 2
        );
        let mut vals = to_values(&params);
        vals.push(Value::Integer(i64::try_from(page.limit).unwrap_or(i64::MAX)));
        vals.push(Value::Integer(i64::try_from(page.offset).unwrap_or(i64::MAX)));
        let hits = c
            .prepare(&sql)?
            .query_map(params_from_iter(vals), |r| {
                Ok(Hit {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    rel_path: r.get(2)?,
                    root_id: r.get(3)?,
                    kind: kind_from(&r.get::<_, String>(4)?),
                    taken_at: r.get(5)?,
                    make: r.get(6)?,
                    model: r.get(7)?,
                    lat: r.get(8)?,
                    lon: r.get(9)?,
                    has_thumb: r.get(10)?,
                    mark: Mark::from_db(r.get(11)?, r.get::<_, Option<String>>(12)?.as_deref()),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(SearchPage {
            total: total as u64,
            hits,
        })
    }

    fn hit_refs(&self, q: &Query) -> Result<Vec<HitRef>> {
        let (wh, params) = compile_where(q, &SqliteDialect);
        let sql = format!(
            "SELECT f.id, f.root_id, f.rel_path, f.name FROM file f {wh} {}",
            sqlite_order(q)
        );
        let c = lock(&self.reader)?;
        let refs = c
            .prepare(&sql)?
            .query_map(params_from_iter(to_values(&params)), |r| {
                Ok(HitRef {
                    id: r.get(0)?,
                    root_id: r.get(1)?,
                    rel_path: r.get(2)?,
                    name: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(refs)
    }

    fn facet(&self, q: &Query, facet: Facet, limit: usize) -> Result<Vec<(String, u64)>> {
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
        let (wh, params) = compile_where(&own, &SqliteDialect);
        let mut vals = to_values(&params);
        let n = vals.len();
        let join = if wh.is_empty() { "WHERE" } else { " AND" };
        let column = |c: &str| {
            format!(
                "SELECT f.{c}, COUNT(*) AS n FROM file f {wh}{join} f.{c} IS NOT NULL AND f.{c} <> '' GROUP BY f.{c}"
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
                    "SELECT k.text, COUNT(DISTINCT f.id) AS n FROM file f \
                     JOIN file_keyword fk ON fk.file_id = f.id JOIN keyword k ON k.id = fk.keyword_id {wh} GROUP BY k.text"
                ),
                None,
            ),
            Facet::Person => (
                format!(
                    "SELECT p.name, COUNT(DISTINCT f.id) AS n FROM file f \
                     JOIN file_person p ON p.file_id = f.id {wh} GROUP BY p.name"
                ),
                None,
            ),
            Facet::Category => (
                format!(
                    "SELECT c.category, COUNT(DISTINCT f.id) AS n FROM file f \
                     JOIN file_category c ON c.file_id = f.id {wh} GROUP BY c.category"
                ),
                None,
            ),
            Facet::TagKey(ns) => (
                format!(
                    "SELECT t.key, COUNT(DISTINCT f.id) AS n FROM file f JOIN tag t ON t.file_id = f.id \
                     {wh}{join} t.ns = ?{} GROUP BY t.key",
                    n + 1
                ),
                Some(Value::Text(ns.as_str().to_string())),
            ),
        };
        let lim_ph = n + 1 + usize::from(extra.is_some());
        vals.extend(extra);
        vals.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));
        let sql = format!("{sql} ORDER BY n DESC, 1 LIMIT ?{lim_ph}");
        let c = lock(&self.reader)?;
        let rows = c
            .prepare(&sql)?
            .query_map(params_from_iter(vals), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn map_clusters(&self, q: &Query, area: &MapRequest) -> Result<Vec<MapCluster>> {
        let (sql, params) = compile_map_clusters(q, area, &SqliteDialect)?;
        let c = lock(&self.reader)?;
        let rows = c
            .prepare(&sql)?
            .query_map(params_from_iter(to_values(&params)), |r| {
                Ok(MapCluster {
                    lat: r.get(0)?,
                    lon: r.get(1)?,
                    count: r.get::<_, i64>(2)? as u64,
                    file_id: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn save_search(&self, name: &str, q: &Query) -> Result<i64> {
        let json = serde_json::to_string(q)?;
        self.with_tx(|tx| {
            tx.execute(
                "INSERT INTO saved_search (name, query_json, created_at) VALUES (?1, ?2, ?3)",
                params![name, json, now_secs()],
            )?;
            Ok(tx.last_insert_rowid())
        })
    }

    fn saved_searches(&self) -> Result<Vec<(i64, String, Query)>> {
        let c = lock(&self.reader)?;
        let rows = c
            .prepare("SELECT id, name, query_json FROM saved_search ORDER BY id")?
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        // Rows written by an incompatible version are skipped instead of failing the whole list.
        Ok(rows
            .into_iter()
            .filter_map(|(id, name, json)| serde_json::from_str(&json).ok().map(|q| (id, name, q)))
            .collect())
    }

    fn delete_saved_search(&self, id: i64) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute("DELETE FROM saved_search WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    fn export_table(&self, t: &TableSpec, batch: usize, sink: &mut dyn FnMut(Vec<Row>) -> Result<()>) -> Result<u64> {
        let c = lock(&self.reader)?;
        let mut st = c.prepare(&select_sql(t))?;
        let mut rows = st.query([])?;
        let (mut buf, mut n) = (Vec::with_capacity(batch.min(1024)), 0u64);
        while let Some(r) = rows.next()? {
            let mut row = Vec::with_capacity(t.cols.len());
            for (i, (_, ty)) in t.cols.iter().enumerate() {
                row.push(match ty {
                    ColType::Int => r.get::<_, Option<i64>>(i)?.map_or(Cell::Null, Cell::Int),
                    ColType::Real => r.get::<_, Option<f64>>(i)?.map_or(Cell::Null, Cell::Real),
                    ColType::Text => r.get::<_, Option<String>>(i)?.map_or(Cell::Null, Cell::Text),
                    ColType::Blob => r.get::<_, Option<Vec<u8>>>(i)?.map_or(Cell::Null, Cell::Blob),
                });
            }
            buf.push(row);
            n += 1;
            if buf.len() >= batch {
                sink(std::mem::take(&mut buf))?;
            }
        }
        if !buf.is_empty() {
            sink(buf)?;
        }
        Ok(n)
    }

    fn import_rows(&self, t: &TableSpec, rows: &[Row]) -> Result<()> {
        let marks = (1..=t.cols.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", t.name, column_list(t));
        self.with_tx(|tx| {
            let mut st = tx.prepare_cached(&sql)?;
            for r in rows {
                if r.len() != t.cols.len() {
                    bail!(
                        "table {}: row with {} values, expected {}",
                        t.name,
                        r.len(),
                        t.cols.len()
                    );
                }
                st.execute(params_from_iter(r.iter().map(|c| match c {
                    Cell::Null => Value::Null,
                    Cell::Int(i) => Value::Integer(*i),
                    Cell::Real(f) => Value::Real(*f),
                    Cell::Text(s) => Value::Text(s.clone()),
                    Cell::Blob(b) => Value::Blob(b.clone()),
                })))?;
            }
            Ok(())
        })
    }

    fn count_rows(&self, t: &TableSpec) -> Result<u64> {
        let c = lock(&self.reader)?;
        let n: i64 = c.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", t.name), [], |r| r.get(0))?;
        Ok(n as u64)
    }

    fn is_empty(&self) -> Result<bool> {
        let c = lock(&self.reader)?;
        let any: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM space) OR EXISTS (SELECT 1 FROM root) \
             OR EXISTS (SELECT 1 FROM file) OR EXISTS (SELECT 1 FROM saved_search) \
             OR EXISTS (SELECT 1 FROM keyword)",
            [],
            |r| r.get(0),
        )?;
        Ok(!any)
    }

    fn has_active_locks(&self) -> Result<bool> {
        let c = lock(&self.reader)?;
        Ok(c.query_row(
            "SELECT EXISTS (SELECT 1 FROM index_lock WHERE heartbeat_at >= unixepoch() - ?1)",
            [LOCK_TIMEOUT_SECS],
            |r| r.get(0),
        )?)
    }

    fn clear_all(&self) -> Result<()> {
        self.with_tx(|tx| {
            // Deleting roots cascades to files, details, thumbnails and locks.
            tx.execute_batch(
                "DELETE FROM root; DELETE FROM space; DELETE FROM keyword; DELETE FROM saved_search; \
                 DELETE FROM file_fts; DELETE FROM sqlite_sequence;",
            )?;
            Ok(())
        })
    }

    fn finish_import(&self) -> Result<()> {
        // The AUTOINCREMENT counters follow the explicit ids on insert, so only the full-text index is left.
        self.with_tx(|tx| {
            let ids: Vec<FileId> = tx
                .prepare("SELECT id FROM file")?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            tx.execute("DELETE FROM file_fts", [])?;
            for id in ids {
                rebuild_fts(tx, id)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::model::{Extracted, TagNs};
    use tempfile::tempdir;

    fn mem() -> SqliteStore {
        SqliteStore::open_in_memory().unwrap()
    }

    #[test]
    fn stats_db_bytes_of_a_file_store_is_main_plus_wal() {
        let d = tempdir().unwrap();
        let p = d.path().join("index.db");
        let s = SqliteStore::open(&p).unwrap();
        s.create_space("A").unwrap();
        let wal = d.path().join("index.db-wal");
        let expect = std::fs::metadata(&p).unwrap().len() + std::fs::metadata(&wal).map_or(0, |m| m.len());
        assert!(expect > 0);
        assert_eq!(s.stats().unwrap().db_bytes, Some(expect));
    }

    #[test]
    fn schema_version_set_and_reopen_is_idempotent() {
        let d = tempdir().unwrap();
        let p = d.path().join("i.sqlite");
        SqliteStore::open(&p).unwrap();
        let s = SqliteStore::open(&p).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn opening_newer_schema_fails() {
        let d = tempdir().unwrap();
        let p = d.path().join("n.sqlite");
        SqliteStore::open(&p).unwrap();
        Connection::open(&p)
            .unwrap()
            .execute("UPDATE schema_version SET version = 99", [])
            .unwrap();
        let e = SqliteStore::open(&p).err().expect("must fail").to_string();
        assert!(e.contains("newer deepdive"), "{e}");
    }

    #[test]
    fn opening_pre_release_layout_fails_clearly() {
        let d = tempdir().unwrap();
        let p = d.path().join("old.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(
            "CREATE TABLE tag (file_id INTEGER NOT NULL, ns TEXT NOT NULL, key TEXT NOT NULL, val_text TEXT, val_num REAL);
             CREATE TABLE schema_version (version INTEGER NOT NULL); INSERT INTO schema_version VALUES (1);",
        )
        .unwrap();
        drop(c);
        let e = SqliteStore::open(&p).err().expect("must fail").to_string();
        assert!(e.contains("pre-release deepdive"), "{e}");
    }

    #[test]
    fn schema_has_fts_and_all_tables() {
        let s = mem();
        for t in [
            "space",
            "root",
            "root_path",
            "space_folder",
            "file",
            "file_person",
            "file_category",
            "tag",
            "keyword",
            "file_keyword",
            "thumbnail",
            "saved_search",
            "index_lock",
            "schema_version",
            "file_fts",
        ] {
            assert!(s.table_exists(t).unwrap(), "missing table {t}");
        }
    }

    use crate::store::contract::{count, id_of, jpeg_5x3, root, sf, sqlite_harness, tag};

    crate::store::contract::store_contract_tests!(|| Some(sqlite_harness()));

    #[test]
    fn fts_follows_extraction_and_reextraction() {
        let h = sqlite_harness();
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        e.meta.city = Some("Berlin".into());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        let q = "SELECT COUNT(*) FROM file_fts WHERE rowid = ?1 AND place = 'Berlin'";
        assert_eq!(count(&*h, q, id), 1);
        s.save_extracted(&[(id, Ok(Extracted::default()))]).unwrap();
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE rowid = ?1", id), 1);
        assert_eq!(count(&*h, q, id), 0);
    }

    #[test]
    fn upgrade_from_schema_1_puts_copyright_into_the_free_text_index() {
        let d = tempdir().unwrap();
        let p = d.path().join("v1.sqlite");
        let media = d.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        {
            let s = SqliteStore::open(&p).unwrap();
            let a = s.create_space("A").unwrap();
            let FolderAdded::NewRoot(r) = s.add_folder(a, &media).unwrap() else {
                panic!()
            };
            s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
            let id = id_of(&s, r, "a.jpg");
            let mut e = Extracted::default();
            e.meta.copyright = Some("© Nando Pérez".into());
            s.save_extracted(&[(id, Ok(e))]).unwrap();
        }
        // what a 0.1.0-rc.3 index looks like: the full-text table without `other`, schema 1
        Connection::open(&p)
            .unwrap()
            .execute_batch(
                "DROP TABLE file_fts;
                 CREATE VIRTUAL TABLE file_fts USING fts5(name, title, headline, description, keywords, persons, \
                 place, tokenize = 'unicode61 remove_diacritics 2');
                 INSERT INTO file_fts (rowid, name) SELECT id, name FROM file;
                 ALTER TABLE file DROP COLUMN mark_stars;
                 ALTER TABLE file DROP COLUMN mark_color;
                 UPDATE schema_version SET version = 1;",
            )
            .unwrap();
        drop_schema_4_columns(&p);
        let s = SqliteStore::open(&p).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        let q = Query {
            text: Some("NANDO".into()),
            ..Query::default()
        };
        let page = Page { offset: 0, limit: 10 };
        assert_eq!(s.search(&q, page).unwrap().hits.len(), 1);
        assert_eq!(
            s.count_for_test("SELECT COUNT(*) FROM file_fts WHERE file_fts MATCH 'perez'"),
            1
        );
    }

    /// The 13 IPTC columns of schema 4 (the `META_COLS` after the original 41), removed again.
    fn drop_schema_4_columns(p: &std::path::Path) {
        let c = Connection::open(p).unwrap();
        for col in &META_COLS[41..] {
            c.execute_batch(&format!("ALTER TABLE file DROP COLUMN {col}")).unwrap();
        }
    }

    #[test]
    fn upgrade_from_schema_3_adds_empty_iptc_columns_and_keeps_marks() {
        let d = tempdir().unwrap();
        let p = d.path().join("v3.sqlite");
        let media = d.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        let m = Mark {
            stars: Some(4),
            color: Some(crate::model::MarkColor::Red),
        };
        let id = {
            let s = SqliteStore::open(&p).unwrap();
            let a = s.create_space("A").unwrap();
            let FolderAdded::NewRoot(r) = s.add_folder(a, &media).unwrap() else {
                panic!()
            };
            s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
            let id = id_of(&s, r, "a.jpg");
            s.set_mark(id, m).unwrap();
            id
        };
        // a schema 3 index: marks, but not the 13 IPTC columns
        drop_schema_4_columns(&p);
        Connection::open(&p)
            .unwrap()
            .execute_batch("UPDATE schema_version SET version = 3")
            .unwrap();
        let s = SqliteStore::open(&p).unwrap();
        assert_eq!(s.schema_version().unwrap(), 4);
        let page = Page { offset: 0, limit: 10 };
        let hits = s.search(&Query::default(), page).unwrap().hits;
        assert_eq!((hits.len(), hits[0].mark), (1, m));
        let d = s.file_detail(id).unwrap();
        assert_eq!(
            (d.meta.usage_terms, d.meta.location_shown, d.meta.property_release),
            (None, None, None)
        );
        // the new columns work after the upgrade
        let mut e = Extracted::default();
        e.meta.usage_terms = Some("Nur Redaktion".into());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        assert_eq!(
            s.file_detail(id).unwrap().meta.usage_terms.as_deref(),
            Some("Nur Redaktion")
        );
        assert_eq!(s.search(&Query::default(), page).unwrap().hits[0].mark, m);
    }

    #[test]
    fn upgrade_from_schema_2_adds_empty_marks() {
        let d = tempdir().unwrap();
        let p = d.path().join("v2.sqlite");
        let media = d.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        {
            let s = SqliteStore::open(&p).unwrap();
            let a = s.create_space("A").unwrap();
            let FolderAdded::NewRoot(r) = s.add_folder(a, &media).unwrap() else {
                panic!()
            };
            s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        }
        // what a schema 2 index looks like: no mark columns
        Connection::open(&p)
            .unwrap()
            .execute_batch(
                "ALTER TABLE file DROP COLUMN mark_stars;
                 ALTER TABLE file DROP COLUMN mark_color;
                 UPDATE schema_version SET version = 2;",
            )
            .unwrap();
        drop_schema_4_columns(&p);
        let s = SqliteStore::open(&p).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        let page = Page { offset: 0, limit: 10 };
        let hits = s.search(&Query::default(), page).unwrap().hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "a.jpg");
        assert_eq!(hits[0].mark, Mark::default());
        let m = Mark {
            stars: Some(2),
            color: None,
        };
        s.set_mark(hits[0].id, m).unwrap();
        assert_eq!(s.search(&Query::default(), page).unwrap().hits[0].mark, m);
    }

    #[test]
    fn delete_files_removes_fts_row() {
        let h = sqlite_harness();
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        let mut e = Extracted::default();
        e.keywords = vec!["k".into()];
        e.tags = vec![tag("A", "1")];
        e.thumb = Some(jpeg_5x3());
        s.save_extracted(&[(id, Ok(e))]).unwrap();
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE rowid = ?1", id), 1);
        s.delete_files(r, &["a.jpg".to_string()]).unwrap();
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE rowid = ?1", id), 0);
    }

    #[test]
    fn rename_on_upsert_updates_fts_name() {
        let h = sqlite_harness();
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(s, r, "a.jpg");
        s.save_extracted(&[(id, Ok(Extracted::default()))]).unwrap();
        let mut f = sf("a.jpg", 2);
        f.name = "neu.jpg".into();
        s.upsert_scanned(r, &[f]).unwrap();
        let q = "SELECT COUNT(*) FROM file_fts WHERE rowid = ?1 AND name = 'neu.jpg'";
        assert_eq!(count(&*h, q, id), 1);
    }

    /// Tag conditions must be driven from the tag index (one uncorrelated subquery), not evaluated per file.
    #[test]
    fn tag_conditions_use_the_tag_index_uncorrelated() {
        use crate::query::{TagCond, TagOp};
        let s = mem();
        for op in [
            TagOp::Eq,
            TagOp::Ne,
            TagOp::Contains,
            TagOp::Gt,
            TagOp::Lt,
            TagOp::Exists,
        ] {
            let q = Query {
                tags: vec![TagCond {
                    ns: TagNs::Exif,
                    key: "LensSerialNumber".into(),
                    op,
                    value: "5".into(),
                }],
                ..Query::default()
            };
            let (wh, params) = compile_where(&q, &SqliteDialect);
            let c = lock(&s.reader).unwrap();
            let plan: Vec<String> = c
                .prepare(&format!("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM file f {wh}"))
                .unwrap()
                .query_map(params_from_iter(to_values(&params)), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let plan = plan.join(" | ");
            assert!(!plan.contains("CORRELATED"), "{op:?}: {plan}");
            assert!(plan.contains("tag_ns_key"), "{op:?}: {plan}");
        }
    }
}
