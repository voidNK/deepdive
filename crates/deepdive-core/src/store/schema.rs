//! Portable schema DDL (spec 6.2). Only the few dialect differences are switched here;
//! SQLite specifics (FTS5, PRAGMAs, triggers) live in `sqlite.rs`, the PostgreSQL full-text table is added by `ddl`.

use anyhow::{Result, bail};

/// Current schema version; stored in `schema_version`.
pub const SCHEMA_VERSION: i64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
}

/// One schema upgrade step; the statements run in order and leave the database at version `to`.
#[derive(Debug)]
pub struct Migration {
    pub to: i64,
    pub sqlite: &'static [&'static str],
    pub postgres: &'static [&'static str],
    /// After the statements, the full-text index of every file is written anew (its fields changed).
    pub rebuild_fts: bool,
}

/// SQLite's full-text table: the searchable text of a file in a few columns (`other`: the remaining IPTC text
/// fields such as copyright, creator, credit, source, event, category, instructions and job id).
pub const SQLITE_FTS: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS file_fts USING fts5(name, title, headline, description, \
     keywords, persons, place, other, tokenize = 'unicode61 remove_diacritics 2')";

/// All upgrade steps, ascending by `to`.
pub const MIGRATIONS: &[Migration] = &[
    // 2: the free-text search also covers copyright, creator, credit, source, event, category, instructions, job id
    Migration {
        to: 2,
        sqlite: &["DROP TABLE IF EXISTS file_fts", SQLITE_FTS],
        postgres: &[],
        rebuild_fts: true,
    },
    // 3: star and colour marks of the user
    Migration {
        to: 3,
        sqlite: &[
            "ALTER TABLE file ADD COLUMN mark_stars INTEGER",
            "ALTER TABLE file ADD COLUMN mark_color TEXT",
        ],
        postgres: &[
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS mark_stars BIGINT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS mark_color TEXT",
        ],
        rebuild_fts: false,
    },
    // 4: 13 more IPTC text fields (part of the metadata; the files are read again by the newer extractor)
    Migration {
        to: 4,
        sqlite: &[
            "ALTER TABLE file ADD COLUMN description_writer TEXT",
            "ALTER TABLE file ADD COLUMN usage_terms TEXT",
            "ALTER TABLE file ADD COLUMN copyright_owner TEXT",
            "ALTER TABLE file ADD COLUMN creator_contact TEXT",
            "ALTER TABLE file ADD COLUMN genre TEXT",
            "ALTER TABLE file ADD COLUMN scene_codes TEXT",
            "ALTER TABLE file ADD COLUMN subject_codes TEXT",
            "ALTER TABLE file ADD COLUMN organisations TEXT",
            "ALTER TABLE file ADD COLUMN location_shown TEXT",
            "ALTER TABLE file ADD COLUMN location_created TEXT",
            "ALTER TABLE file ADD COLUMN digital_source_type TEXT",
            "ALTER TABLE file ADD COLUMN model_release TEXT",
            "ALTER TABLE file ADD COLUMN property_release TEXT",
        ],
        postgres: &[
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS description_writer TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS usage_terms TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS copyright_owner TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS creator_contact TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS genre TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS scene_codes TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS subject_codes TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS organisations TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS location_shown TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS location_created TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS digital_source_type TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS model_release TEXT",
            "ALTER TABLE file ADD COLUMN IF NOT EXISTS property_release TEXT",
        ],
        rebuild_fts: false,
    },
];

/// The steps to run to take a database from version `db` to `target` (in order).
/// Fails if the database is newer than `target`.
pub fn plan_migrations(db: i64, target: i64, list: &[Migration]) -> Result<Vec<&Migration>> {
    if db > target {
        bail!("this index was created by a newer deepdive (schema {db}); please update deepdive");
    }
    Ok(list.iter().filter(|m| m.to > db && m.to <= target).collect())
}

struct Types {
    /// Auto-increment primary key column definition (without the column name).
    pk: &'static str,
    /// Primary key of the `tag`, `file_person` and `file_category` tables.
    row_pk: &'static str,
    int: &'static str,
    real: &'static str,
    blob: &'static str,
}

impl Dialect {
    fn types(self) -> Types {
        match self {
            Dialect::Sqlite => Types {
                pk: "INTEGER PRIMARY KEY AUTOINCREMENT",
                row_pk: "INTEGER PRIMARY KEY",
                int: "INTEGER",
                real: "REAL",
                blob: "BLOB",
            },
            Dialect::Postgres => Types {
                pk: "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
                row_pk: "BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
                int: "BIGINT",
                real: "DOUBLE PRECISION",
                blob: "BYTEA",
            },
        }
    }
}

/// All `CREATE TABLE/INDEX` statements (idempotent), without the schema_version row.
pub fn ddl(d: Dialect) -> Vec<String> {
    let t = d.types();
    let (pk, rpk, int, real, blob) = (t.pk, t.row_pk, t.int, t.real, t.blob);
    let mut v: Vec<String> = vec![
        format!("CREATE TABLE IF NOT EXISTS schema_version (version {int} NOT NULL)"),
        // One row: a random id of this store, written at schema init and never copied (`Store::instance_id`).
        "CREATE TABLE IF NOT EXISTS store_info (instance_id TEXT NOT NULL)".to_string(),
        format!(
            "CREATE TABLE IF NOT EXISTS space (id {pk}, name TEXT NOT NULL, color TEXT, \
             sort {int} NOT NULL DEFAULT 0, created_at {int} NOT NULL DEFAULT 0)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS root (id {pk}, uuid TEXT NOT NULL UNIQUE, path TEXT NOT NULL UNIQUE, \
             label TEXT NOT NULL DEFAULT '', status TEXT NOT NULL DEFAULT 'online', last_scan_at {int}, \
             file_count {int} NOT NULL DEFAULT 0)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS root_path (root_id {int} NOT NULL REFERENCES root(id) ON DELETE CASCADE, \
             machine_id TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY (root_id, machine_id))"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS space_folder (space_id {int} NOT NULL REFERENCES space(id) ON DELETE CASCADE, \
             root_id {int} NOT NULL REFERENCES root(id) ON DELETE CASCADE, sub_path TEXT NOT NULL DEFAULT '', \
             PRIMARY KEY (space_id, root_id, sub_path))"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS file (id {pk}, root_id {int} NOT NULL REFERENCES root(id) ON DELETE CASCADE, \
             rel_path TEXT NOT NULL, name TEXT NOT NULL, ext TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL, \
             size {int} NOT NULL DEFAULT 0, mtime {int} NOT NULL DEFAULT 0, \
             meta_state {int} NOT NULL DEFAULT 0, meta_version {int} NOT NULL DEFAULT 0, \
             thumb_state {int} NOT NULL DEFAULT 0, error TEXT, \
             indexed_at {int} NOT NULL DEFAULT 0, \
             taken_at TEXT, taken_utc {int}, make TEXT, model TEXT, lens TEXT, iso {int}, \
             f_number {real}, exposure_s {real}, focal_mm {real}, focal35_mm {real}, flash {int}, \
             orientation {int}, width {int}, height {int}, duration_s {real}, video_codec TEXT, fps {real}, \
             lat {real}, lon {real}, alt {real}, direction {real}, \
             title TEXT, headline TEXT, description TEXT, creator TEXT, creator_title TEXT, copyright TEXT, \
             credit TEXT, source TEXT, category TEXT, instructions TEXT, job_id TEXT, urgency {int}, \
             iptc_created TEXT, rating {int}, sublocation TEXT, city TEXT, region TEXT, country TEXT, \
             country_code TEXT, event TEXT, description_writer TEXT, usage_terms TEXT, copyright_owner TEXT, \
             creator_contact TEXT, genre TEXT, scene_codes TEXT, subject_codes TEXT, organisations TEXT, \
             location_shown TEXT, location_created TEXT, digital_source_type TEXT, model_release TEXT, \
             property_release TEXT, location TEXT, mark_stars {int}, mark_color TEXT, \
             UNIQUE (root_id, rel_path))"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS file_person (id {rpk}, \
             file_id {int} NOT NULL REFERENCES file(id) ON DELETE CASCADE, name TEXT NOT NULL)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS file_category (id {rpk}, \
             file_id {int} NOT NULL REFERENCES file(id) ON DELETE CASCADE, category TEXT NOT NULL)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS tag (id {rpk}, file_id {int} NOT NULL REFERENCES file(id) ON DELETE CASCADE, \
             ns TEXT NOT NULL, key TEXT NOT NULL, val_text TEXT, val_num {real})"
        ),
        format!("CREATE TABLE IF NOT EXISTS keyword (id {pk}, text TEXT NOT NULL UNIQUE)"),
        format!(
            "CREATE TABLE IF NOT EXISTS file_keyword (file_id {int} NOT NULL REFERENCES file(id) ON DELETE CASCADE, \
             keyword_id {int} NOT NULL REFERENCES keyword(id) ON DELETE CASCADE, PRIMARY KEY (file_id, keyword_id))"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS thumbnail (file_id {int} PRIMARY KEY REFERENCES file(id) ON DELETE CASCADE, \
             jpeg {blob} NOT NULL, width {int} NOT NULL, height {int} NOT NULL, source TEXT NOT NULL)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS saved_search (id {pk}, name TEXT NOT NULL, query_json TEXT NOT NULL, \
             created_at {int} NOT NULL DEFAULT 0)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS index_lock (root_id {int} PRIMARY KEY REFERENCES root(id) ON DELETE CASCADE, \
             holder TEXT NOT NULL, acquired_at {int} NOT NULL, heartbeat_at {int} NOT NULL)"
        ),
    ];
    if d == Dialect::Postgres {
        v.push(
            "CREATE TABLE IF NOT EXISTS file_fts (file_id BIGINT PRIMARY KEY REFERENCES file(id) ON DELETE CASCADE, \
             doc tsvector NOT NULL)"
                .into(),
        );
        v.push("CREATE INDEX IF NOT EXISTS file_fts_doc ON file_fts USING GIN (doc)".into());
    }
    for (name, cols) in [
        ("file_taken_at", "file(taken_at)"),
        ("file_camera", "file(make, model)"),
        ("file_lens", "file(lens)"),
        ("file_iso", "file(iso)"),
        ("file_latlon", "file(lat, lon)"),
        ("file_kind", "file(kind)"),
        ("tag_ns_key_text", "tag(ns, key, val_text)"),
        ("tag_ns_key_num", "tag(ns, key, val_num)"),
        ("tag_file", "tag(file_id)"),
        ("file_person_file", "file_person(file_id)"),
        ("file_person_name", "file_person(name)"),
        ("file_category_file", "file_category(file_id)"),
        ("file_category_cat", "file_category(category)"),
        ("file_keyword_kw", "file_keyword(keyword_id, file_id)"),
        ("space_folder_root", "space_folder(root_id)"),
    ] {
        v.push(format!("CREATE INDEX IF NOT EXISTS {name} ON {cols}"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &[Migration] = &[
        Migration {
            to: 2,
            sqlite: &["a"],
            postgres: &["a"],
            rebuild_fts: false,
        },
        Migration {
            to: 3,
            sqlite: &["b"],
            postgres: &["b"],
            rebuild_fts: false,
        },
    ];

    #[test]
    fn plan_migrations_refuses_newer_db() {
        let e = plan_migrations(5, 1, MIGRATIONS).unwrap_err().to_string();
        assert!(e.contains("newer deepdive") && e.contains("schema 5"), "{e}");
    }

    #[test]
    fn plan_migrations_returns_steps_in_order() {
        let got: Vec<i64> = plan_migrations(1, 3, LIST).unwrap().iter().map(|m| m.to).collect();
        assert_eq!(got, [2, 3]);
        assert_eq!(plan_migrations(2, 3, LIST).unwrap().len(), 1);
        assert!(plan_migrations(3, 3, LIST).unwrap().is_empty());
    }

    #[test]
    fn postgres_ddl_has_no_sqlite_types() {
        let all = ddl(Dialect::Postgres).join("\n");
        for bad in ["AUTOINCREMENT", "BLOB", " REAL", "INTEGER"] {
            assert!(!all.contains(bad), "{bad} found");
        }
        assert!(all.contains("USING GIN"));
        assert!(all.contains("doc tsvector NOT NULL"));
        assert!(all.contains("BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"));
        assert!(!ddl(Dialect::Sqlite).join("\n").contains("file_fts"));
    }
}
