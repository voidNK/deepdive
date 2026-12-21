//! PostgreSQL implementation of `Store` (sync `postgres` client, `r2d2` pool, TLS via rustls). Uses the same DDL as
//! SQLite (`schema::Dialect::Postgres`) plus the full-text table `file_fts(file_id, doc tsvector)`; all times come
//! from the database clock (`extract(epoch from now())`).

mod copy;
mod read;
mod tls;
mod write;

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use postgres::{GenericClient, Transaction};
use r2d2::{Pool, PooledConnection};
use r2d2_postgres::PostgresConnectionManager;
use tokio_postgres_rustls::MakeRustlsConnect;

use super::schema::{Dialect, MIGRATIONS, SCHEMA_VERSION, ddl, plan_migrations};
use super::{
    FileDetail, FolderAdded, FolderPlan, IndexStats, LOCK_TIMEOUT_SECS, META_ERROR, META_PENDING, PendingFile,
    PendingThumb, ScannedFile, Store, THUMB_PENDING, ThumbResult, disk_spellings, kind_from, merged_sub,
    plan_add_folder, rel_under, root_label, status_from, status_str,
    transfer::{Row, TableSpec},
};
use super::{SubFolder, sort_subfolders, subfolder_prefix};
use crate::config::{PgConfig, SslMode};
use crate::extract::{EXTRACTOR_VERSION, IO_ERROR_PREFIX, VANISHED_ERROR};
use crate::model::{Extracted, FileId, Mark, Root, RootId, RootStatus, Space, SpaceFolder, SpaceId, Thumb};
use crate::paths::normalize_root;
use crate::query::sql::fold_search;
use crate::query::{Facet, HitRef, MapCluster, MapRequest, Page, Query, SearchPage};

/// Connections in the pool.
const POOL_SIZE: u32 = 8;

type Manager = PostgresConnectionManager<MakeRustlsConnect>;

pub struct PgStore {
    pool: Pool<Manager>,
}

/// `^[a-z_][a-z0-9_]{0,62}$`: a plain identifier that fits PostgreSQL's 63-byte limit (spliced into SQL only via
/// [`quoted`]).
pub(crate) fn valid_schema_name(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=63).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `schema` as a quoted identifier, so reserved words (`user`, `order`) work too. Only for names that passed
/// [`valid_schema_name`] (they cannot contain `"`), which makes splicing it into SQL safe.
pub(crate) fn quoted(schema: &str) -> String {
    debug_assert!(valid_schema_name(schema));
    format!("\"{schema}\"")
}

fn check_schema(schema: &str) -> Result<()> {
    if !valid_schema_name(schema) {
        bail!(
            "invalid schema name {schema:?}: use lower-case letters, digits and _ (at most 63, not starting with a digit)"
        );
    }
    Ok(())
}

impl PgStore {
    /// Opens a pool of 8 connections whose `search_path` is `cfg.schema` (identifier checked against
    /// `^[a-z_][a-z0-9_]{0,62}$`), creates the schema if needed and runs schema init / migrations under
    /// `pg_advisory_xact_lock`. Fails for PostgreSQL < 13 and for databases whose `lower()` does not fold non-ASCII
    /// letters (non-UTF-8 `LC_CTYPE`).
    pub fn connect(cfg: &PgConfig, password: Option<&str>) -> Result<PgStore> {
        check_schema(&cfg.schema)?;
        let mut c = postgres::Config::new();
        c.host(&cfg.host).port(cfg.port).dbname(&cfg.dbname).user(&cfg.user);
        if let Some(p) = password {
            c.password(p);
        }
        Self::open(c, &cfg.schema, cfg.sslmode)
    }

    /// Like [`PgStore::connect`] with a `postgres://` URL (used by tests); `ssl` overrides any `sslmode` in the URL.
    pub fn connect_url(url: &str, schema: &str, ssl: SslMode) -> Result<PgStore> {
        check_schema(schema)?;
        let c: postgres::Config = url.parse().context("invalid PostgreSQL URL")?;
        Self::open(c, schema, ssl)
    }

    /// The instance id of the store in `cfg.schema`, read without changing anything: no schema creation, no DDL, no
    /// advisory lock, no pool. `None` if the schema or its `store_info` does not exist (or is empty).
    pub fn read_instance_id(cfg: &PgConfig, password: Option<&str>) -> Result<Option<String>> {
        check_schema(&cfg.schema)?;
        let mut c = postgres::Config::new();
        c.host(&cfg.host).port(cfg.port).dbname(&cfg.dbname).user(&cfg.user);
        if let Some(p) = password {
            c.password(p);
        }
        configure(&mut c, &cfg.schema, cfg.sslmode);
        let mut client = c
            .connect(tls::make_tls(cfg.sslmode)?)
            .context("cannot connect to PostgreSQL")?;
        let has_table: bool = client
            .query_one(
                "SELECT to_regclass(format('%I.store_info', $1::text)) IS NOT NULL",
                &[&cfg.schema],
            )?
            .get(0);
        if !has_table {
            return Ok(None);
        }
        let sql = format!("SELECT MIN(instance_id) FROM {}.store_info", quoted(&cfg.schema));
        Ok(client.query_one(&sql, &[])?.get(0))
    }

    fn open(mut c: postgres::Config, schema: &str, ssl: SslMode) -> Result<PgStore> {
        configure(&mut c, schema, ssl);
        let tls = tls::make_tls(ssl)?;
        // Schema init runs on a direct connection: its errors keep their full cause chain (the pool only reports
        // the outermost message, e.g. "error connecting to server").
        let mut first = c.connect(tls.clone()).context("cannot connect to PostgreSQL")?;
        init(&mut first, schema)?;
        drop(first);
        let pool = Pool::builder()
            .max_size(POOL_SIZE)
            .min_idle(Some(0))
            .connection_timeout(Duration::from_secs(15))
            .build(PostgresConnectionManager::new(c, tls))
            .context("PostgreSQL connection pool")?;
        Ok(PgStore { pool })
    }

    fn conn(&self) -> Result<PooledConnection<Manager>> {
        self.pool.get().context("PostgreSQL connection")
    }
}

/// Connection settings of every connection (the first one and the pool's).
///
/// With the database on a NAS a dead peer (NAS asleep, cable pulled, Wi-Fi gone) must not leave a call blocked for
/// hours — that includes the lock heartbeat, whose loss detection (240 s) assumes calls return. TCP keepalives
/// (first probe after 30 s idle, then every 10 s, 3 probes) close a silent connection after about a minute;
/// `tcp_user_timeout` (60 s, where the OS supports it, i.e. Linux) does the same while sent data stays unacknowledged;
/// connecting gives up after 10 s, and waiting for a pooled connection after 15 s (`open`).
fn configure(c: &mut postgres::Config, schema: &str, ssl: SslMode) {
    c.application_name("deepdive")
        .connect_timeout(Duration::from_secs(10))
        .keepalives(true)
        .keepalives_idle(Duration::from_secs(30))
        .keepalives_interval(Duration::from_secs(10))
        .keepalives_retries(3)
        .tcp_user_timeout(Duration::from_secs(60))
        .options(&format!("-c search_path={}", quoted(schema)))
        .ssl_mode(match ssl {
            SslMode::Disable => postgres::config::SslMode::Disable,
            // Certificate checks (or their absence) are done by the rustls connector from `tls::make_tls`.
            SslMode::Require | SslMode::VerifyFull => postgres::config::SslMode::Require,
        });
}

fn init(c: &mut postgres::Client, schema: &str) -> Result<()> {
    let version: i32 = c
        .query_one("SELECT current_setting('server_version_num')::int4", &[])?
        .get(0);
    if version < 130_000 {
        bail!("PostgreSQL {version} is too old; deepdive needs PostgreSQL 13 or newer");
    }
    let folds: bool = c.query_one("SELECT lower('ÄÖÜÉ') = 'äöüé'", &[])?.get(0);
    if !folds {
        bail!("PostgreSQL database must use a UTF-8 locale (LC_CTYPE); lower() does not fold non-ASCII letters here");
    }
    // An initialised, current schema needs no DDL: no CREATE privilege (a DML-only role can connect) and no table
    // locks on every client start.
    if stored_version(c, schema)? == Some(SCHEMA_VERSION) && has_instance_id(c, schema)? {
        return Ok(());
    }
    let q = quoted(schema);
    let mut tx = c.transaction()?;
    // Serializes concurrent first starts against the same schema.
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtext('deepdive.schema'), hashtext($1))",
        &[&schema],
    )?;
    let exists: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)",
            &[&schema],
        )?
        .get(0);
    if !exists {
        // CREATE SCHEMA needs the CREATE privilege on the database even with IF NOT EXISTS; only ask if missing.
        tx.batch_execute(&format!("CREATE SCHEMA {q}"))?;
    }
    // Re-read under the lock: another client may have initialised the schema meanwhile.
    // A current schema only gets here without its `store_info` row (created before that table existed, or by a
    // client that is initialising right now): the idempotent DDL below adds what is missing.
    let steps = match stored_version(&mut tx, schema)? {
        Some(v) if v == SCHEMA_VERSION && has_instance_id(&mut tx, schema)? => return Ok(tx.commit()?),
        Some(v) => Some(plan_migrations(v, SCHEMA_VERSION, MIGRATIONS)?),
        None => None,
    };
    tx.batch_execute(&format!("SET LOCAL search_path TO {q}"))?;
    for stmt in ddl(Dialect::Postgres) {
        tx.batch_execute(&stmt).with_context(|| format!("schema: {stmt}"))?;
    }
    match steps {
        None => {
            tx.execute("INSERT INTO schema_version (version) VALUES ($1)", &[&SCHEMA_VERSION])?;
        }
        Some(steps) => {
            for m in &steps {
                for stmt in m.postgres {
                    tx.batch_execute(stmt)
                        .with_context(|| format!("migration to {}: {stmt}", m.to))?;
                }
            }
            if steps.iter().any(|m| m.rebuild_fts) {
                let ids: Vec<FileId> = tx
                    .query("SELECT id FROM file ORDER BY id", &[])?
                    .iter()
                    .map(|r| r.get(0))
                    .collect();
                for chunk in ids.chunks(FTS_REBUILD_CHUNK) {
                    rebuild_fts(&mut tx, chunk)?;
                }
            }
            if let Some(last) = steps.last() {
                tx.execute("UPDATE schema_version SET version = $1", &[&last.to])?;
            }
        }
    }
    tx.execute(
        "INSERT INTO store_info (instance_id) SELECT $1 WHERE NOT EXISTS (SELECT 1 FROM store_info)",
        &[&uuid::Uuid::new_v4().simple().to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// True if `<schema>.store_info` exists and holds the instance id.
fn has_instance_id(c: &mut impl GenericClient, schema: &str) -> Result<bool> {
    let has_table: bool = c
        .query_one(
            "SELECT to_regclass(format('%I.store_info', $1::text)) IS NOT NULL",
            &[&schema],
        )?
        .get(0);
    if !has_table {
        return Ok(false);
    }
    let sql = format!("SELECT EXISTS (SELECT 1 FROM {}.store_info)", quoted(schema));
    Ok(c.query_one(&sql, &[])?.get(0))
}

/// `MAX(version)` of `<schema>.schema_version`; `None` if the table does not exist or is empty.
fn stored_version(c: &mut impl GenericClient, schema: &str) -> Result<Option<i64>> {
    let has_table: bool = c
        .query_one(
            "SELECT to_regclass(format('%I.schema_version', $1::text)) IS NOT NULL",
            &[&schema],
        )?
        .get(0);
    if !has_table {
        return Ok(None);
    }
    let sql = format!("SELECT MAX(version) FROM {}.schema_version", quoted(schema));
    Ok(c.query_one(&sql, &[])?.get(0))
}

impl PgStore {
    pub fn schema_version(&self) -> Result<i64> {
        let v: Option<i64> = self
            .conn()?
            .query_one("SELECT MAX(version) FROM schema_version", &[])?
            .get(0);
        v.context("schema_version is empty")
    }

    fn with_tx<T>(&self, f: impl FnOnce(&mut Transaction) -> Result<T>) -> Result<T> {
        let mut c = self.conn()?;
        let mut tx = c.transaction()?;
        let out = f(&mut tx)?;
        tx.commit()?;
        Ok(out)
    }

    #[cfg(test)]
    pub(crate) fn exec_for_test(&self, sql: &str) {
        self.try_exec_for_test(sql).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn try_exec_for_test(&self, sql: &str) -> Result<()> {
        Ok(self.conn()?.batch_execute(sql)?)
    }

    #[cfg(test)]
    pub(crate) fn count_for_test(&self, sql: &str) -> i64 {
        self.conn().unwrap().query_one(sql, &[]).unwrap().get(0)
    }
}

fn recount(tx: &mut Transaction, root: RootId) -> Result<()> {
    tx.execute(
        "UPDATE root SET file_count = (SELECT COUNT(*) FROM file WHERE root_id = $1) WHERE id = $1",
        &[&root],
    )?;
    Ok(())
}

fn is_orphan(tx: &mut Transaction, root: RootId) -> Result<bool> {
    let used: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM space_folder WHERE root_id = $1)",
            &[&root],
        )?
        .get(0);
    Ok(!used)
}

fn space_has(tx: &mut Transaction, space: SpaceId, root: RootId, sub: &str) -> Result<bool> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM space_folder WHERE space_id = $1 AND root_id = $2 AND sub_path = $3)",
            &[&space, &root, &sub],
        )?
        .get(0))
}

fn insert_folder(tx: &mut Transaction, space: SpaceId, root: RootId, sub: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO space_folder (space_id, root_id, sub_path) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        &[&space, &root, &sub],
    )?;
    Ok(())
}

/// Serializes changes of the root structure (add_folder, relocate_root) per schema until the transaction ends, as
/// SQLite's single writer does. An advisory lock instead of a table lock, so it never conflicts with a scanner's
/// `UPDATE root` (recount, status).
fn lock_root_changes(tx: &mut Transaction) -> Result<()> {
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtext('deepdive.roots'), hashtext(current_schema()))",
        &[],
    )?;
    Ok(())
}

/// Files per statement when the whole full-text index is written anew after a schema upgrade.
const FTS_REBUILD_CHUNK: usize = 5000;

/// Text for `file_fts.doc` (`to_tsvector('simple', <this>)`): the parts joined, run through `fold_search`, and every
/// character that is not a letter or digit replaced by a space, so the stored tokens are exactly the runs
/// `PgDialect::fts_query` searches for (e.g. `IMG_1234.jpg` gives `img 1234 jpg`).
pub(crate) fn fts_document(parts: &[Option<&str>]) -> String {
    let joined = parts.iter().flatten().copied().collect::<Vec<_>>().join(" ");
    fold_search(&joined)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect()
}

/// Replaces the `file_fts` rows of `ids` from the current file/keyword/person data — the same fields as SQLite's
/// `FTS_INSERT`: name, title, headline, description, keywords, persons, place and the other IPTC text fields
/// (event, creator, copyright, credit, source, category, instructions, job id, and the 13 newer IPTC text fields).
pub(crate) fn rebuild_fts(tx: &mut Transaction, ids: &[FileId]) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let rows = tx.query(
        "SELECT f.id, f.name, f.title, f.headline, f.description, \
         (SELECT string_agg(k.text, ' ' ORDER BY k.text) FROM file_keyword fk JOIN keyword k ON k.id = fk.keyword_id \
          WHERE fk.file_id = f.id), \
         (SELECT string_agg(p.name, ' ' ORDER BY p.id) FROM file_person p WHERE p.file_id = f.id), \
         f.sublocation, f.city, f.region, f.country, f.location, \
         f.event, f.creator, f.creator_title, f.copyright, f.credit, f.source, f.category, f.instructions, f.job_id, \
         f.description_writer, f.usage_terms, f.copyright_owner, f.creator_contact, f.genre, f.scene_codes, \
         f.subject_codes, f.organisations, f.location_shown, f.location_created, f.digital_source_type, \
         f.model_release, f.property_release, \
         (SELECT string_agg(c.category, ' ' ORDER BY c.id) FROM file_category c WHERE c.file_id = f.id) \
         FROM file f WHERE f.id = ANY($1)",
        &[&ids],
    )?;
    let mut fids = Vec::with_capacity(rows.len());
    let mut docs = Vec::with_capacity(rows.len());
    for r in &rows {
        let parts: Vec<Option<&str>> = (1..r.len()).map(|i| r.get(i)).collect();
        fids.push(r.get::<_, FileId>(0));
        docs.push(fts_document(&parts));
    }
    tx.execute(
        "INSERT INTO file_fts (file_id, doc) SELECT u.id, to_tsvector('simple', u.doc) \
         FROM unnest($1::int8[], $2::text[]) AS u(id, doc) \
         ON CONFLICT (file_id) DO UPDATE SET doc = excluded.doc",
        &[&fids, &docs],
    )?;
    Ok(())
}

impl Store for PgStore {
    fn create_space(&self, name: &str) -> Result<SpaceId> {
        self.with_tx(|tx| {
            Ok(tx
                .query_one(
                    "INSERT INTO space (name, sort, created_at) \
                     VALUES ($1, (SELECT COALESCE(MAX(sort), 0) + 1 FROM space), extract(epoch from now())::int8) \
                     RETURNING id",
                    &[&name],
                )?
                .get(0))
        })
    }

    fn rename_space(&self, id: SpaceId, name: &str) -> Result<()> {
        self.with_tx(|tx| {
            if tx.execute("UPDATE space SET name = $1 WHERE id = $2", &[&name, &id])? == 0 {
                bail!("space {id} not found");
            }
            Ok(())
        })
    }

    fn delete_space(&self, id: SpaceId) -> Result<Vec<RootId>> {
        self.with_tx(|tx| {
            let roots: Vec<RootId> = tx
                .query(
                    "SELECT DISTINCT root_id FROM space_folder WHERE space_id = $1 ORDER BY root_id",
                    &[&id],
                )?
                .iter()
                .map(|r| r.get(0))
                .collect();
            tx.execute("DELETE FROM space WHERE id = $1", &[&id])?;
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
        let mut c = self.conn()?;
        let mut spaces: Vec<Space> = c
            .query("SELECT id, name, color FROM space ORDER BY sort, id", &[])?
            .iter()
            .map(|r| Space {
                id: r.get(0),
                name: r.get(1),
                color: r.get(2),
                folders: Vec::new(),
            })
            .collect();
        // Byte order for sub paths, like SQLite's BINARY collation.
        let mut folders: HashMap<SpaceId, Vec<SpaceFolder>> = HashMap::new();
        for r in c.query(
            "SELECT space_id, root_id, sub_path FROM space_folder ORDER BY space_id, root_id, sub_path COLLATE \"C\"",
            &[],
        )? {
            folders.entry(r.get(0)).or_default().push(SpaceFolder {
                root_id: r.get(1),
                sub_path: r.get(2),
            });
        }
        for s in &mut spaces {
            s.folders = folders.remove(&s.id).unwrap_or_default();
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
            lock_root_changes(tx)?;
            let roots: Vec<(RootId, String)> = tx
                .query("SELECT id, path FROM root ORDER BY id", &[])?
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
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
            let new_root: RootId = tx
                .query_one(
                    "INSERT INTO root (uuid, path, label, status) VALUES ($1, $2, $3, 'online') RETURNING id",
                    &[&uuid::Uuid::new_v4().to_string(), &norm, &root_label(&norm)],
                )?
                .get(0);

            for (child, prefix) in &children {
                tx.execute(
                    "UPDATE file SET root_id = $1, rel_path = $2::text || rel_path WHERE root_id = $3",
                    &[&new_root, &format!("{prefix}/"), child],
                )?;
                let refs: Vec<(SpaceId, String)> = tx
                    .query(
                        "SELECT space_id, sub_path FROM space_folder WHERE root_id = $1",
                        &[child],
                    )?
                    .iter()
                    .map(|r| (r.get(0), r.get(1)))
                    .collect();
                for (sp, sub) in refs {
                    insert_folder(tx, sp, new_root, &merged_sub(prefix, &sub))?;
                }
                tx.execute("DELETE FROM root WHERE id = $1", &[child])?;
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
                "DELETE FROM space_folder WHERE space_id = $1 AND root_id = $2 AND sub_path = $3",
                &[&space, &root, &sub_path],
            )?;
            Ok(if is_orphan(tx, root)? { vec![root] } else { Vec::new() })
        })
    }

    fn delete_root(&self, root: RootId) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute("DELETE FROM root WHERE id = $1", &[&root])?;
            Ok(())
        })
    }

    fn roots(&self) -> Result<Vec<Root>> {
        Ok(self
            .conn()?
            .query(
                "SELECT id, uuid, path, label, status, last_scan_at, file_count FROM root ORDER BY id",
                &[],
            )?
            .iter()
            .map(|r| Root {
                id: r.get(0),
                uuid: r.get(1),
                path: r.get(2),
                label: r.get(3),
                status: status_from(r.get(4)),
                last_scan_at: r.get(5),
                file_count: r.get::<_, i64>(6).max(0) as u64,
            })
            .collect())
    }

    fn relocate_root(&self, root: RootId, new_path: &Path) -> Result<()> {
        let norm = normalize_root(new_path)?;
        self.with_tx(|tx| {
            lock_root_changes(tx)?;
            let others: Vec<String> = tx
                .query("SELECT path FROM root WHERE id <> $1", &[&root])?
                .iter()
                .map(|r| r.get(0))
                .collect();
            for o in others {
                if rel_under(&o, &norm).is_some() || rel_under(&norm, &o).is_some() {
                    bail!("new path {norm} overlaps existing root {o}");
                }
            }
            if tx.execute("UPDATE root SET path = $1 WHERE id = $2", &[&norm, &root])? == 0 {
                bail!("root {root} not found");
            }
            Ok(())
        })
    }

    fn set_root_status(&self, root: RootId, status: RootStatus, scanned_at: Option<i64>) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "UPDATE root SET status = $1, last_scan_at = COALESCE($2, last_scan_at) WHERE id = $3",
                &[&status_str(status), &scanned_at, &root],
            )?;
            Ok(())
        })
    }

    fn instance_id(&self) -> Result<String> {
        let id: Option<String> = self
            .conn()?
            .query_one("SELECT MIN(instance_id) FROM store_info", &[])?
            .get(0);
        id.context("store_info is empty")
    }

    fn set_offline_if_unlocked(&self, root: RootId) -> Result<bool> {
        self.with_tx(|tx| {
            let n = tx.execute(
                "UPDATE root SET status = $1 WHERE id = $2 AND NOT EXISTS (SELECT 1 FROM index_lock \
                 WHERE root_id = $2 AND heartbeat_at >= extract(epoch from now())::int8 - $3)",
                &[&status_str(RootStatus::Offline), &root, &LOCK_TIMEOUT_SECS],
            )?;
            Ok(n > 0)
        })
    }

    fn try_lock_root(&self, root: RootId, holder: &str) -> Result<bool> {
        self.with_tx(|tx| {
            // All times come from the database clock, never from the caller.
            let n = tx.execute(
                "INSERT INTO index_lock (root_id, holder, acquired_at, heartbeat_at) \
                 VALUES ($1, $2, extract(epoch from now())::int8, extract(epoch from now())::int8) \
                 ON CONFLICT (root_id) DO UPDATE SET holder = excluded.holder, \
                 acquired_at = excluded.acquired_at, heartbeat_at = excluded.heartbeat_at \
                 WHERE index_lock.holder = excluded.holder \
                 OR index_lock.heartbeat_at < extract(epoch from now())::int8 - $3",
                &[&root, &holder, &LOCK_TIMEOUT_SECS],
            )?;
            Ok(n > 0)
        })
    }

    fn heartbeat(&self, root: RootId, holder: &str) -> Result<bool> {
        self.with_tx(|tx| {
            let n = tx.execute(
                "UPDATE index_lock SET heartbeat_at = extract(epoch from now())::int8 WHERE root_id = $1 AND holder = $2",
                &[&root, &holder],
            )?;
            Ok(n > 0)
        })
    }

    fn unlock_root(&self, root: RootId, holder: &str) -> Result<()> {
        self.with_tx(|tx| {
            tx.execute(
                "DELETE FROM index_lock WHERE root_id = $1 AND holder = $2",
                &[&root, &holder],
            )?;
            Ok(())
        })
    }

    fn known_files(&self, root: RootId) -> Result<HashMap<String, (u64, i64)>> {
        Ok(self
            .conn()?
            .query("SELECT rel_path, size, mtime FROM file WHERE root_id = $1", &[&root])?
            .iter()
            .map(|r| (r.get(0), (r.get::<_, i64>(1) as u64, r.get(2))))
            .collect())
    }

    /// Set-based (a few statements per batch instead of one round trip per file). If a batch names the same
    /// path twice, the last entry wins (as when the rows are applied one by one).
    fn upsert_scanned(&self, root: RootId, files: &[ScannedFile]) -> Result<()> {
        if files.is_empty() {
            return self.with_tx(|tx| recount(tx, root));
        }
        // Keep only the last entry per path (positions of first occurrences, values of the last).
        let mut last: HashMap<&str, &ScannedFile> = HashMap::new();
        let mut order: Vec<&str> = Vec::new();
        for f in files {
            if last.insert(f.rel_path.as_str(), f).is_none() {
                order.push(&f.rel_path);
            }
        }
        let files: Vec<&ScannedFile> = order.iter().map(|p| last[p]).collect();
        self.with_tx(|tx| {
            let paths = &order;
            let current: HashMap<String, (FileId, i64, i64, String)> = tx
                .query(
                    "SELECT rel_path, id, size, mtime, name FROM file WHERE root_id = $1 AND rel_path = ANY($2)",
                    &[&root, &paths],
                )?
                .iter()
                .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3), r.get(4))))
                .collect();
            let mut new = Rows::default();
            let mut changed = Rows::default();
            let (mut renamed_ids, mut renamed_names) = (Vec::new(), Vec::new());
            for f in files {
                match current.get(&f.rel_path) {
                    None => new.push(0, f),
                    Some((id, size, mtime, _)) if *size != f.size as i64 || *mtime != f.mtime => changed.push(*id, f),
                    Some((id, _, _, name)) if *name != f.name => {
                        renamed_ids.push(*id);
                        renamed_names.push(f.name.as_str());
                    }
                    Some(_) => {}
                }
            }
            let mut touched: Vec<FileId> = changed.ids.clone();
            touched.extend_from_slice(&renamed_ids);
            if !touched.is_empty() {
                // Row locks in id order before the set-based updates (whose row order is up to the planner), so
                // a concurrent writer of the same rows (thumbnail phase) always locks in the same order.
                let mut sorted = touched.clone();
                sorted.sort_unstable();
                tx.execute(
                    "SELECT 1 FROM file WHERE id = ANY($1) ORDER BY id FOR UPDATE",
                    &[&sorted],
                )?;
            }
            if !new.rel_paths.is_empty() {
                let rows = tx.query(
                    "INSERT INTO file (root_id, rel_path, name, ext, kind, size, mtime, meta_state, thumb_state) \
                     SELECT $1, u.rel_path, u.name, u.ext, u.kind, u.size, u.mtime, $8, $9 \
                     FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::int8[], $7::int8[]) \
                     WITH ORDINALITY AS u(rel_path, name, ext, kind, size, mtime, ord) ORDER BY u.ord \
                     ON CONFLICT (root_id, rel_path) DO NOTHING RETURNING id",
                    &[
                        &root,
                        &new.rel_paths,
                        &new.names,
                        &new.exts,
                        &new.kinds,
                        &new.sizes,
                        &new.mtimes,
                        &META_PENDING,
                        &THUMB_PENDING,
                    ],
                )?;
                touched.extend(rows.iter().map(|r| r.get::<_, FileId>(0)));
            }
            if !changed.ids.is_empty() {
                tx.execute(
                    "UPDATE file f SET name = u.name, ext = u.ext, kind = u.kind, size = u.size, mtime = u.mtime, \
                     meta_state = $7, thumb_state = $8, error = NULL \
                     FROM unnest($1::int8[], $2::text[], $3::text[], $4::text[], $5::int8[], $6::int8[]) \
                     AS u(id, name, ext, kind, size, mtime) WHERE f.id = u.id",
                    &[
                        &changed.ids,
                        &changed.names,
                        &changed.exts,
                        &changed.kinds,
                        &changed.sizes,
                        &changed.mtimes,
                        &META_PENDING,
                        &THUMB_PENDING,
                    ],
                )?;
                // A thumbnail of the old content must not survive: phase 3 would otherwise save an old embedded
                // preview as DONE under the new size and mtime.
                tx.execute("DELETE FROM thumbnail WHERE file_id = ANY($1)", &[&changed.ids])?;
            }
            if !renamed_ids.is_empty() {
                tx.execute(
                    "UPDATE file f SET name = u.name FROM unnest($1::int8[], $2::text[]) AS u(id, name) \
                     WHERE f.id = u.id",
                    &[&renamed_ids, &renamed_names],
                )?;
            }
            rebuild_fts(tx, &touched)?;
            recount(tx, root)
        })
    }

    fn delete_files(&self, root: RootId, rel_paths: &[String]) -> Result<()> {
        self.with_tx(|tx| {
            // file_fts, tags, keywords etc. go with the rows (ON DELETE CASCADE).
            tx.execute(
                "DELETE FROM file WHERE root_id = $1 AND rel_path = ANY($2)",
                &[&root, &rel_paths],
            )?;
            recount(tx, root)
        })
    }

    // Vanished rows are re-queued too: the scan before this call just ran, so a row that still exists means the
    // file was seen or its deletion was withheld (e.g. after a mount gap); the latter costs one `stat` per run.
    fn requeue_stale(&self, root: RootId) -> Result<u64> {
        self.with_tx(|tx| {
            Ok(tx.execute(
                "UPDATE file SET meta_state = $1, error = NULL WHERE root_id = $2 AND meta_state <> $1 AND \
                 ((meta_state = $3 AND (left(error, length($4::text)) = $4::text OR error = $6)) OR meta_version < $5)",
                &[
                    &META_PENDING,
                    &root,
                    &META_ERROR,
                    &IO_ERROR_PREFIX,
                    &EXTRACTOR_VERSION,
                    &VANISHED_ERROR,
                ],
            )?)
        })
    }

    fn pending_meta(&self, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingFile>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let base = "SELECT f.id, f.root_id, r.path, f.rel_path, f.kind, f.size, f.mtime FROM file f \
                    JOIN root r ON r.id = f.root_id WHERE f.meta_state = $1";
        let mut c = self.conn()?;
        let rows = match roots {
            None => c.query(
                &format!("{base} AND r.status <> 'offline' ORDER BY f.id LIMIT $2"),
                &[&META_PENDING, &limit],
            )?,
            Some([]) => return Ok(Vec::new()),
            Some(rs) => c.query(
                &format!("{base} AND f.root_id = ANY($3) ORDER BY f.id LIMIT $2"),
                &[&META_PENDING, &limit, &rs],
            )?,
        };
        Ok(rows
            .iter()
            .map(|r| PendingFile {
                id: r.get(0),
                root_id: r.get(1),
                root_path: r.get(2),
                rel_path: r.get(3),
                kind: kind_from(r.get(4)),
                size: r.get::<_, i64>(5) as u64,
                mtime: r.get(6),
            })
            .collect())
    }

    fn save_extracted(&self, results: &[(FileId, std::result::Result<Extracted, String>)]) -> Result<()> {
        let all: Vec<_> = results.iter().map(|(id, r)| (*id, None, r)).collect();
        write::save_extracted(self, &all)
    }

    fn save_extracted_if_unchanged(&self, results: &[crate::store::StampedResult]) -> Result<()> {
        let all: Vec<_> = results
            .iter()
            .map(|(id, size, mtime, r)| (*id, Some((*size, *mtime)), r))
            .collect();
        write::save_extracted(self, &all)
    }

    fn save_edited(&self, id: FileId, size: u64, mtime: i64, ex: &Extracted) -> Result<()> {
        write::save_edited(self, id, size, mtime, ex)
    }

    fn pending_thumbs(&self, after: FileId, limit: usize, roots: Option<&[RootId]>) -> Result<Vec<PendingThumb>> {
        read::pending_thumbs(self, after, limit, roots)
    }

    fn save_thumbs(&self, results: &[ThumbResult]) -> Result<u64> {
        write::save_thumbs(self, results)
    }

    fn thumbnail(&self, id: FileId) -> Result<Option<Thumb>> {
        read::thumbnail(self, id)
    }

    fn requeue_thumbs_none(&self) -> Result<u64> {
        write::requeue_thumbs_none(self)
    }

    fn stats(&self) -> Result<IndexStats> {
        read::stats(self)
    }

    fn subfolders(&self, root: RootId, parent: &str) -> Result<Vec<SubFolder>> {
        let prefix = subfolder_prefix(parent);
        let rows = self.conn()?.query(
            "SELECT substr(rest, 1, strpos(rest, '/') - 1) AS child, COUNT(*), \
             bool_or(strpos(substr(rest, strpos(rest, '/') + 1), '/') > 1) FROM \
             (SELECT substr(rel_path, length($2) + 1) AS rest FROM file \
              WHERE root_id = $1 AND substr(rel_path, 1, length($2)) = $2) AS below \
             WHERE strpos(rest, '/') > 1 GROUP BY child",
            &[&root, &prefix],
        )?;
        Ok(sort_subfolders(
            rows.iter()
                .map(|r| SubFolder {
                    name: r.get(0),
                    files: r.get::<_, i64>(1) as u64,
                    has_subfolders: r.get(2),
                })
                .collect(),
        ))
    }

    fn file_detail(&self, id: FileId) -> Result<FileDetail> {
        read::file_detail(self, id)
    }

    fn update_root_count(&self, root: RootId) -> Result<()> {
        self.with_tx(|tx| recount(tx, root))
    }

    fn set_mark(&self, id: FileId, mark: Mark) -> Result<()> {
        let stars = mark.stars.map(i64::from);
        let color = mark.color.map(|c| c.as_str());
        self.with_tx(|tx| {
            tx.execute(
                "UPDATE file SET mark_stars = $1, mark_color = $2 WHERE id = $3",
                &[&stars, &color, &id],
            )?;
            Ok(())
        })
    }

    fn search(&self, q: &Query, page: Page) -> Result<SearchPage> {
        read::search(self, q, page)
    }

    fn hit_refs(&self, q: &Query) -> Result<Vec<HitRef>> {
        read::hit_refs(self, q)
    }

    fn facet(&self, q: &Query, facet: Facet, limit: usize) -> Result<Vec<(String, u64)>> {
        read::facet(self, q, facet, limit)
    }

    fn map_clusters(&self, q: &Query, area: &MapRequest) -> Result<Vec<MapCluster>> {
        read::map_clusters(self, q, area)
    }

    fn save_search(&self, name: &str, q: &Query) -> Result<i64> {
        write::save_search(self, name, &serde_json::to_string(q)?)
    }

    fn saved_searches(&self) -> Result<Vec<(i64, String, Query)>> {
        read::saved_searches(self)
    }

    fn export_table(&self, t: &TableSpec, batch: usize, sink: &mut dyn FnMut(Vec<Row>) -> Result<()>) -> Result<u64> {
        copy::export_table(self, t, batch, sink)
    }

    fn import_rows(&self, t: &TableSpec, rows: &[Row]) -> Result<()> {
        copy::import_rows(self, t, rows)
    }

    fn count_rows(&self, t: &TableSpec) -> Result<u64> {
        copy::count_rows(self, t)
    }

    fn is_empty(&self) -> Result<bool> {
        copy::is_empty(self)
    }

    fn has_active_locks(&self) -> Result<bool> {
        copy::has_active_locks(self)
    }

    fn clear_all(&self) -> Result<()> {
        copy::clear_all(self)
    }

    fn finish_import(&self) -> Result<()> {
        copy::finish_import(self)
    }

    fn delete_saved_search(&self, id: i64) -> Result<()> {
        write::delete_saved_search(self, id)
    }
}

/// Column arrays of scanned files for one set-based statement.
#[derive(Default)]
struct Rows<'a> {
    ids: Vec<FileId>,
    rel_paths: Vec<&'a str>,
    names: Vec<&'a str>,
    exts: Vec<&'a str>,
    kinds: Vec<&'static str>,
    sizes: Vec<i64>,
    mtimes: Vec<i64>,
}

impl<'a> Rows<'a> {
    fn push(&mut self, id: FileId, f: &'a ScannedFile) {
        self.ids.push(id);
        self.rel_paths.push(&f.rel_path);
        self.names.push(&f.name);
        self.exts.push(&f.ext);
        self.kinds.push(f.kind.as_str());
        self.sizes.push(f.size as i64);
        self.mtimes.push(f.mtime);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::contract::{Harness, count, id_of, pg_harness, pg_test_url, root, sf};
    use crate::store::{META_DONE, THUMB_DONE};

    crate::store::contract::store_contract_tests!(pg_harness);

    /// `url` with its database name replaced by `db`.
    fn with_db(url: &str, db: &str) -> String {
        let (base, query) = url.split_once('?').map_or((url, None), |(b, q)| (b, Some(q)));
        let (start, _) = base.rsplit_once('/').unwrap();
        match query {
            Some(q) => format!("{start}/{db}?{q}"),
            None => format!("{start}/{db}"),
        }
    }

    #[test]
    fn schema_name_is_validated() {
        // Checked before any connection attempt (nothing listens on port 1).
        let url = "postgres://x@127.0.0.1:1/db";
        for bad in ["x; drop", "", "Public", "1abc", "a-b", &"a".repeat(64)] {
            let e = PgStore::connect_url(url, bad, SslMode::Disable)
                .err()
                .unwrap()
                .to_string();
            assert!(e.contains("invalid schema name"), "{bad}: {e}");
        }
        let cfg = PgConfig {
            schema: "x; drop".into(),
            ..PgConfig::default()
        };
        let e = PgStore::connect(&cfg, None).err().unwrap().to_string();
        assert!(e.contains("invalid schema name"), "{e}");
        for good in ["public", "_x", "dd_test_0a9", &"a".repeat(63)] {
            assert!(valid_schema_name(good), "{good}");
        }
    }

    #[test]
    fn connect_rejects_c_ctype() {
        let Some(url) = pg_test_url() else { return };
        let mut admin = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        admin.batch_execute("DROP DATABASE IF EXISTS dd_c_test").unwrap();
        admin
            .batch_execute("CREATE DATABASE dd_c_test TEMPLATE template0 LC_CTYPE 'C' LC_COLLATE 'C'")
            .unwrap();
        let res = PgStore::connect_url(&with_db(&url, "dd_c_test"), "public", SslMode::Disable);
        admin.batch_execute("DROP DATABASE IF EXISTS dd_c_test").unwrap();
        let e = res.err().expect("C ctype must be rejected").to_string();
        assert!(e.contains("UTF-8 locale"), "{e}");
    }

    /// Runs cleanup SQL on drop, also when an assertion failed; never panics (a panic while unwinding aborts).
    struct Cleanup {
        url: String,
        sql: Vec<String>,
    }

    impl Cleanup {
        fn new(url: &str, sql: &[&str]) -> Cleanup {
            Cleanup {
                url: url.to_string(),
                sql: sql.iter().map(|s| s.to_string()).collect(),
            }
        }
    }

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let res = postgres::Client::connect(&self.url, postgres::NoTls).and_then(|mut c| {
                for s in &self.sql {
                    c.batch_execute(s)?;
                }
                Ok(())
            });
            if let Err(e) = res {
                log::warn!("test cleanup failed: {e}");
            }
        }
    }

    /// `url` with user and password replaced.
    fn with_user(url: &str, user: &str, password: &str) -> String {
        let (scheme, rest) = url.split_once("://").unwrap();
        let host_part = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
        format!("{scheme}://{user}:{password}@{host_part}")
    }

    #[test]
    fn dml_only_role_can_connect_to_initialised_schema() {
        let Some(url) = pg_test_url() else { return };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (schema, role) = (format!("dd_test_{id}"), format!("dd_dml_{id}"));
        let _guard = Cleanup::new(
            &url,
            &[
                &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
                &format!("DROP ROLE IF EXISTS {role}"),
            ],
        );
        let owner = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        owner.exec_for_test(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD 'pw';
             GRANT USAGE ON SCHEMA {schema} TO {role};
             GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA {schema} TO {role};
             GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA {schema} TO {role};"
        ));
        let user = PgStore::connect_url(&with_user(&url, &role, "pw"), &schema, SslMode::Disable).unwrap();
        let a = user.create_space("A").unwrap();
        assert_eq!(user.list_spaces().unwrap()[0].id, a);
        drop(user);
        drop(owner);
    }

    #[test]
    fn reserved_word_schema_names_work() {
        let Some(url) = pg_test_url() else { return };
        let _guard = Cleanup::new(&url, &["DROP SCHEMA IF EXISTS \"user\" CASCADE"]);
        let s = PgStore::connect_url(&url, "user", SslMode::Disable).unwrap();
        let a = s.create_space("A").unwrap();
        let n = s.count_for_test("SELECT COUNT(*) FROM \"user\".space");
        assert_eq!((n, s.list_spaces().unwrap()[0].id), (1, a));
        assert_eq!(
            PgStore::connect_url(&url, "user", SslMode::Disable)
                .unwrap()
                .schema_version()
                .unwrap(),
            crate::store::SCHEMA_VERSION
        );
    }

    #[test]
    fn upsert_with_duplicate_paths_keeps_the_last_entry() {
        let Some(h) = pg_harness() else { return };
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("b.jpg", 5), sf("a.jpg", 7)])
            .unwrap();
        let known = s.known_files(r).unwrap();
        assert_eq!((known.len(), known["a.jpg"]), (2, (7, 100)));
        assert_eq!(s.roots().unwrap()[0].file_count, 2);
    }

    #[test]
    fn schema_init_is_idempotent_and_refuses_newer_versions() {
        let Some(url) = pg_test_url() else { return };
        let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
        let _guard = Cleanup::new(&url, &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]);
        let first = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let a = first.create_space("A").unwrap();
        let again = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        assert_eq!(again.schema_version().unwrap(), crate::store::SCHEMA_VERSION);
        assert_eq!(
            again.list_spaces().unwrap().iter().map(|s| s.id).collect::<Vec<_>>(),
            [a]
        );
        first.exec_for_test("UPDATE schema_version SET version = 99");
        let e = PgStore::connect_url(&url, &schema, SslMode::Disable)
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("newer deepdive"), "{e}");
    }

    #[test]
    fn upgrade_from_schema_1_puts_copyright_into_the_free_text_index() {
        let Some(url) = pg_test_url() else { return };
        let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
        let _guard = Cleanup::new(&url, &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]);
        let media = tempfile::tempdir().unwrap();
        let first = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let a = first.create_space("A").unwrap();
        let FolderAdded::NewRoot(r) = first.add_folder(a, media.path()).unwrap() else {
            panic!()
        };
        first.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(&first, r, "a.jpg");
        let mut e = Extracted::default();
        e.meta.copyright = Some("© Nando Pérez".into());
        first.save_extracted(&[(id, Ok(e))]).unwrap();
        // a 0.1.0-rc.3 index: schema 1, full-text documents without the copyright
        first.exec_for_test("UPDATE file_fts SET doc = to_tsvector('simple', 'a jpg')");
        first.exec_for_test("ALTER TABLE file DROP COLUMN mark_stars");
        first.exec_for_test("ALTER TABLE file DROP COLUMN mark_color");
        drop_schema_4_columns(&first);
        first.exec_for_test("UPDATE schema_version SET version = 1");
        drop(first);
        let s = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        assert_eq!(s.schema_version().unwrap(), crate::store::SCHEMA_VERSION);
        let q = crate::query::Query {
            text: Some("NANDO".into()),
            ..Default::default()
        };
        let page = crate::query::Page { offset: 0, limit: 10 };
        assert_eq!(s.search(&q, page).unwrap().hits.len(), 1);
    }

    /// The 13 IPTC columns of schema 4 (the `META_COLS` after the original 41), removed again.
    fn drop_schema_4_columns(s: &PgStore) {
        for col in &crate::store::META_COLS[41..] {
            s.exec_for_test(&format!("ALTER TABLE file DROP COLUMN {col}"));
        }
    }

    #[test]
    fn upgrade_from_schema_3_adds_empty_iptc_columns_and_keeps_marks() {
        let Some(url) = pg_test_url() else { return };
        let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
        let _guard = Cleanup::new(&url, &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]);
        let media = tempfile::tempdir().unwrap();
        let first = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let a = first.create_space("A").unwrap();
        let FolderAdded::NewRoot(r) = first.add_folder(a, media.path()).unwrap() else {
            panic!()
        };
        first.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let id = id_of(&first, r, "a.jpg");
        let m = Mark {
            stars: Some(4),
            color: Some(crate::model::MarkColor::Red),
        };
        first.set_mark(id, m).unwrap();
        // a schema 3 index: marks, but not the 13 IPTC columns
        drop_schema_4_columns(&first);
        first.exec_for_test("UPDATE schema_version SET version = 3");
        drop(first);
        let s = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        assert_eq!(s.schema_version().unwrap(), 4);
        let page = crate::query::Page { offset: 0, limit: 10 };
        let hits = s.search(&crate::query::Query::default(), page).unwrap().hits;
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
        assert_eq!(s.search(&crate::query::Query::default(), page).unwrap().hits[0].mark, m);
    }

    #[test]
    fn upgrade_from_schema_2_adds_empty_marks() {
        let Some(url) = pg_test_url() else { return };
        let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
        let _guard = Cleanup::new(&url, &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]);
        let media = tempfile::tempdir().unwrap();
        let first = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let a = first.create_space("A").unwrap();
        let FolderAdded::NewRoot(r) = first.add_folder(a, media.path()).unwrap() else {
            panic!()
        };
        first.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        // a schema 2 index: no mark columns
        first.exec_for_test("ALTER TABLE file DROP COLUMN mark_stars");
        first.exec_for_test("ALTER TABLE file DROP COLUMN mark_color");
        drop_schema_4_columns(&first);
        first.exec_for_test("UPDATE schema_version SET version = 2");
        drop(first);
        let s = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        assert_eq!(s.schema_version().unwrap(), crate::store::SCHEMA_VERSION);
        let page = crate::query::Page { offset: 0, limit: 10 };
        let hits = s.search(&crate::query::Query::default(), page).unwrap().hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].mark, Mark::default());
        let m = Mark {
            stars: Some(2),
            color: Some(crate::model::MarkColor::Green),
        };
        s.set_mark(hits[0].id, m).unwrap();
        assert_eq!(s.search(&crate::query::Query::default(), page).unwrap().hits[0].mark, m);
    }

    #[test]
    fn connections_use_keepalives_and_timeouts() {
        let mut c = postgres::Config::new();
        configure(&mut c, "public", SslMode::Disable);
        assert!(c.get_keepalives());
        assert_eq!(c.get_keepalives_idle(), Duration::from_secs(30));
        assert_eq!(c.get_keepalives_interval(), Some(Duration::from_secs(10)));
        assert_eq!(c.get_keepalives_retries(), Some(3));
        assert_eq!(c.get_connect_timeout(), Some(&Duration::from_secs(10)));
        assert_eq!(c.get_tcp_user_timeout(), Some(&Duration::from_secs(60)));
    }

    #[test]
    fn current_schema_without_store_info_gets_an_instance_id() {
        let Some(url) = pg_test_url() else { return };
        let schema = format!("dd_test_{}", uuid::Uuid::new_v4().simple());
        let _guard = Cleanup::new(&url, &[&format!("DROP SCHEMA IF EXISTS {schema} CASCADE")]);
        let first = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let id = first.instance_id().unwrap();
        assert_eq!(
            PgStore::connect_url(&url, &schema, SslMode::Disable)
                .unwrap()
                .instance_id()
                .unwrap(),
            id,
            "a second handle sees the same id"
        );
        first.exec_for_test("DROP TABLE store_info"); // layout from before the table existed
        let again = PgStore::connect_url(&url, &schema, SslMode::Disable).unwrap();
        let new = again.instance_id().unwrap();
        assert!(!new.is_empty() && new != id);
    }

    #[test]
    fn fts_document_matches_query_runs() {
        assert_eq!(
            fts_document(&[Some("IMG_1234.jpg"), None, Some("Müller-Lüdenscheid")]),
            "img 1234 jpg muller ludenscheid"
        );
        assert_eq!(fts_document(&[None, Some("")]), "");
    }

    fn fts_hits(h: &dyn Harness, id: FileId, tsquery: &str) -> i64 {
        count(
            h,
            &format!("SELECT COUNT(*) FROM file_fts WHERE file_id = ?1 AND doc @@ to_tsquery('simple', '{tsquery}')"),
            id,
        )
    }

    #[test]
    fn upsert_pends_new_and_changed_files_and_renames_update_fts() {
        let Some(h) = pg_harness() else { return };
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("IMG_1234.jpg", 1), sf("b.jpg", 2), sf("c.jpg", 3)])
            .unwrap();
        let a = id_of(s, r, "IMG_1234.jpg");
        assert_eq!(s.pending_meta(10, None).unwrap().len(), 3);
        assert_eq!(fts_hits(&*h, a, "img:* & 1234:*"), 1);
        assert_eq!(s.known_files(r).unwrap()["b.jpg"], (2, 100));
        h.exec(&format!(
            "UPDATE file SET meta_state = {META_DONE}, thumb_state = {THUMB_DONE}, error = 'x'"
        ));
        let mut renamed = sf("c.jpg", 3);
        renamed.name = "Neu.jpg".into();
        s.upsert_scanned(r, &[sf("IMG_1234.jpg", 1), sf("b.jpg", 99), renamed])
            .unwrap();
        let p = s.pending_meta(10, None).unwrap();
        assert_eq!(p.iter().map(|p| p.rel_path.as_str()).collect::<Vec<_>>(), ["b.jpg"]);
        let b = p[0].id;
        assert_eq!(
            count(
                &*h,
                "SELECT COUNT(*) FROM file WHERE id = ?1 AND size = 99 AND error IS NULL",
                b
            ),
            1
        );
        assert_eq!(
            count(
                &*h,
                &format!("SELECT COUNT(*) FROM file WHERE id = ?1 AND thumb_state = {THUMB_DONE}"),
                a
            ),
            1,
            "unchanged file untouched"
        );
        let c = h.count("SELECT id FROM file WHERE rel_path = 'c.jpg'");
        assert_eq!(fts_hits(&*h, c, "neu:*"), 1);
        assert_eq!(
            count(&*h, "SELECT COUNT(*) FROM file WHERE id = ?1 AND name = 'Neu.jpg'", c),
            1
        );
        assert_eq!(s.roots().unwrap()[0].file_count, 3);

        s.delete_files(r, &["b.jpg".to_string(), "missing.jpg".to_string()])
            .unwrap();
        assert_eq!(s.known_files(r).unwrap().len(), 2);
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE file_id = ?1", b), 0);
        assert_eq!(s.roots().unwrap()[0].file_count, 2);
        h.exec("UPDATE root SET file_count = 0");
        s.update_root_count(r).unwrap();
        assert_eq!(s.roots().unwrap()[0].file_count, 2);
    }

    #[test]
    fn delete_root_removes_fts_rows() {
        let Some(h) = pg_harness() else { return };
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1)]).unwrap();
        let f = id_of(s, r, "a.jpg");
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE file_id = ?1", f), 1);
        s.delete_root(r).unwrap();
        assert_eq!(count(&*h, "SELECT COUNT(*) FROM file_fts WHERE file_id = ?1", f), 0);
    }

    #[test]
    fn umlaut_fulltext_without_unaccent() {
        let Some(h) = pg_harness() else { return };
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("Müller.jpg", 1), sf("other.jpg", 1)]).unwrap();
        for text in ["muller", "MÜLLER", "müll"] {
            let q = crate::query::Query {
                text: Some(text.into()),
                ..Default::default()
            };
            let page = s.search(&q, crate::query::Page { offset: 0, limit: 10 }).unwrap();
            assert_eq!(page.total, 1, "{text}");
            assert_eq!(page.hits[0].name, "Müller.jpg", "{text}");
        }
    }

    #[test]
    fn rejected_file_gets_a_store_error_and_the_rest_of_the_batch_is_saved() {
        let Some(h) = pg_harness() else { return };
        let s = h.store();
        let (r, _d) = root(&*h);
        s.upsert_scanned(r, &[sf("a.jpg", 1), sf("bad.jpg", 1), sf("c.jpg", 1)])
            .unwrap();
        let ids: Vec<FileId> = ["a.jpg", "bad.jpg", "c.jpg"].iter().map(|p| id_of(s, r, p)).collect();
        let bad = Extracted {
            keywords: vec!["a\0b".into()],
            ..Extracted::default()
        };
        let res: Vec<_> = ids
            .iter()
            .map(|id| {
                (
                    *id,
                    Ok(if *id == ids[1] {
                        bad.clone()
                    } else {
                        Extracted::default()
                    }),
                )
            })
            .collect();
        s.save_extracted(&res).unwrap();
        let err = s.file_detail(ids[1]).unwrap().error.unwrap();
        assert!(err.starts_with("store: "), "{err}");
        for id in [ids[0], ids[2]] {
            assert_eq!(count(&*h, "SELECT meta_state FROM file WHERE id = ?1", id), META_DONE);
        }
        assert_eq!(
            count(&*h, "SELECT meta_state FROM file WHERE id = ?1", ids[1]),
            META_ERROR
        );
    }
}
