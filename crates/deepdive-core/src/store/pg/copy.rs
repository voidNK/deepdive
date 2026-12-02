//! PostgreSQL side of copying the index between stores (`Store::export_table`, `import_rows`, ...).

use anyhow::{Result, bail};
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::ToSql;

use super::write::column_arrays;
use super::{PgStore, rebuild_fts};
use crate::model::FileId;
use crate::store::transfer::{Cell, ColType, ID_TABLES, Row, TableSpec, column_list, select_sql};
use crate::store::{LOCK_TIMEOUT_SECS, TABLES};

/// Rows of `file` whose full-text rows are rebuilt per transaction.
const FTS_CHUNK: usize = 1000;

pub(super) fn export_table(
    store: &PgStore,
    t: &TableSpec,
    batch: usize,
    sink: &mut dyn FnMut(Vec<Row>) -> Result<()>,
) -> Result<u64> {
    let mut c = store.conn()?;
    let no_params: [&(dyn ToSql + Sync); 0] = [];
    let mut it = c.query_raw(select_sql(t).as_str(), no_params)?;
    let (mut buf, mut n) = (Vec::with_capacity(batch.min(1024)), 0u64);
    while let Some(r) = it.next()? {
        let mut row = Vec::with_capacity(t.cols.len());
        for (i, (_, ty)) in t.cols.iter().enumerate() {
            row.push(match ty {
                ColType::Int => r.try_get::<_, Option<i64>>(i)?.map_or(Cell::Null, Cell::Int),
                ColType::Real => r.try_get::<_, Option<f64>>(i)?.map_or(Cell::Null, Cell::Real),
                ColType::Text => r.try_get::<_, Option<String>>(i)?.map_or(Cell::Null, Cell::Text),
                ColType::Blob => r.try_get::<_, Option<Vec<u8>>>(i)?.map_or(Cell::Null, Cell::Blob),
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

/// One `INSERT ... SELECT FROM unnest(...)` with one array per column, explicit ids included.
pub(super) fn import_rows(store: &PgStore, t: &TableSpec, rows: &[Row]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    if let Some(r) = rows.iter().find(|r| r.len() != t.cols.len()) {
        bail!(
            "table {}: row with {} values, expected {}",
            t.name,
            r.len(),
            t.cols.len()
        );
    }
    let types: Vec<ColType> = t.cols.iter().map(|c| c.1).collect();
    let (arrays, sql_types) = column_arrays(&types, rows);
    let unnest = sql_types
        .iter()
        .enumerate()
        .map(|(i, ty)| format!("${}::{ty}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let cols = column_list(t);
    let sql = format!(
        "INSERT INTO \"{}\" ({cols}) SELECT * FROM unnest({unnest}) AS u({cols})",
        t.name
    );
    let params: Vec<&(dyn ToSql + Sync)> = arrays.iter().map(|a| &**a as &(dyn ToSql + Sync)).collect();
    store.with_tx(|tx| {
        tx.execute(sql.as_str(), &params)?;
        Ok(())
    })
}

pub(super) fn count_rows(store: &PgStore, t: &TableSpec) -> Result<u64> {
    let n: i64 = store
        .conn()?
        .query_one(format!("SELECT COUNT(*) FROM \"{}\"", t.name).as_str(), &[])?
        .get(0);
    Ok(n as u64)
}

pub(super) fn is_empty(store: &PgStore) -> Result<bool> {
    let any: bool = store
        .conn()?
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM space) OR EXISTS (SELECT 1 FROM root) \
             OR EXISTS (SELECT 1 FROM file) OR EXISTS (SELECT 1 FROM saved_search) \
             OR EXISTS (SELECT 1 FROM keyword)",
            &[],
        )?
        .get(0);
    Ok(!any)
}

pub(super) fn has_active_locks(store: &PgStore) -> Result<bool> {
    Ok(store
        .conn()?
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM index_lock WHERE heartbeat_at >= extract(epoch from now())::int8 - $1)",
            &[&LOCK_TIMEOUT_SECS],
        )?
        .get(0))
}

pub(super) fn clear_all(store: &PgStore) -> Result<()> {
    // DELETE, not TRUNCATE: it needs no more than the DML privileges the app role has. Deleting roots cascades to
    // files, details, thumbnails, full-text rows and locks.
    store.with_tx(|tx| {
        tx.batch_execute("DELETE FROM root; DELETE FROM space; DELETE FROM keyword; DELETE FROM saved_search;")?;
        Ok(())
    })
}

pub(super) fn finish_import(store: &PgStore) -> Result<()> {
    let ids: Vec<FileId> = store
        .conn()?
        .query("SELECT id FROM file ORDER BY id", &[])?
        .iter()
        .map(|r| r.get(0))
        .collect();
    for chunk in ids.chunks(FTS_CHUNK) {
        store.with_tx(|tx| rebuild_fts(tx, chunk))?;
    }
    store.with_tx(|tx| {
        for name in ID_TABLES {
            debug_assert!(TABLES.iter().any(|t| t.name == *name));
            // An empty table starts at 1 again; otherwise the next id is max(id) + 1.
            let sql = format!(
                "SELECT setval(pg_get_serial_sequence($1, 'id'), GREATEST(COALESCE(m, 0), 1), m IS NOT NULL) \
                 FROM (SELECT MAX(id) AS m FROM \"{name}\") AS x"
            );
            tx.query_one(sql.as_str(), &[name])?;
        }
        Ok(())
    })
}
