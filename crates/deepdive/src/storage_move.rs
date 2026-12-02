//! Moving the index to another store (SQLite file or PostgreSQL) and switching to it. A state machine driven by the
//! UI: every store call (opening the target, copying, deleting the old store) runs on a thread; [`Mover::poll`]
//! collects the results once per frame. The UI only draws [`Mover::state`] and calls the methods below.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Weak};

pub use deepdive_core::config::OldStore;
use deepdive_core::config::{Backend, Config, PgConfig};
use deepdive_core::i18n::Catalog;
use deepdive_core::store::{
    CopyError, CopyOptions, CopyProgress, SqliteStore, Store, StoreTarget, copy_store, pg::PgStore, read_instance_id,
};

use crate::secrets::{Secrets, pg_account};

/// The store `cfg` points to. After a move it is the "old store" that is deleted only once the user confirmed it
/// (kept in the config as `old_store` until then).
pub fn old_store_of(cfg: &Config, data_dir: &Path) -> OldStore {
    match (cfg.backend, &cfg.postgres) {
        (Backend::Postgres, Some(pg)) => OldStore::Postgres(pg.clone()),
        _ => OldStore::Sqlite(sqlite_path(cfg, data_dir)),
    }
}

/// The SQLite file of `cfg` (also when PostgreSQL is selected).
pub fn sqlite_path(cfg: &Config, data_dir: &Path) -> PathBuf {
    cfg.sqlite_path
        .clone()
        .unwrap_or_else(|| data_dir.join("deepdive.sqlite"))
}

/// Where the index should go. The password only lives here and in the keychain, never in the config.
#[derive(Clone)]
pub enum Target {
    Sqlite(PathBuf),
    Postgres { pg: PgConfig, password: String },
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Sqlite(p) => f.debug_tuple("Sqlite").field(p).finish(),
            Target::Postgres { pg, .. } => f.debug_struct("Postgres").field("pg", pg).finish_non_exhaustive(),
        }
    }
}

impl Target {
    /// A relative SQLite path made absolute against `data_dir`, once, so that the copy, the saved config and a
    /// later deletion all mean the same file (the working directory of the process plays no part).
    pub fn resolved(self, data_dir: &Path) -> Target {
        match self {
            Target::Sqlite(path) if path.is_relative() => Target::Sqlite(data_dir.join(path)),
            other => other,
        }
    }
}

/// Points `cfg` at `target` (backend, SQLite path or PostgreSQL settings). The password is not written.
pub fn apply_target(cfg: &mut Config, target: &Target) {
    match target {
        Target::Sqlite(path) => {
            cfg.backend = Backend::Sqlite;
            cfg.sqlite_path = Some(path.clone());
        }
        Target::Postgres { pg, .. } => {
            cfg.backend = Backend::Postgres;
            cfg.postgres = Some(pg.clone());
        }
    }
}

/// Where a move stands.
#[derive(Debug)]
pub enum Move {
    Idle,
    /// The target is being opened (connection test, move or switch).
    Testing,
    /// The target is open; the user confirms the copy (`target_empty == false`: "Überschreiben?").
    Confirm {
        target_empty: bool,
    },
    Copying {
        table: &'static str,
        done: u64,
        total: u64,
    },
    /// Copied and switched; the question "Alten Speicher löschen?" is open.
    Done {
        old: OldStore,
    },
    Failed(String),
}

/// What a connection test found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestOk {
    Empty,
    NotEmpty,
    /// A SQLite file that does not exist yet: the move creates it (the test does not).
    WillCreate,
}

/// What the app has to do after [`Mover::poll`].
pub enum Outcome {
    /// The old store was deleted: it is no longer remembered.
    OldDeleted(OldStore),
    /// The remembered old store is the store in use (under another spelling): forget it, delete nothing.
    OldIsLive(OldStore),
    /// Use `store` from now on and point the config at `target`.
    /// `copied`: the index was copied there (ids are the same); otherwise the target is another index ("Nur
    /// umschalten"), whose ids mean other spaces, folders and files.
    Switch {
        store: Arc<dyn Store>,
        target: Target,
        copied: bool,
    },
    /// A message for the status line.
    Message { text: String, error: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Test,
    Move,
    SwitchOnly,
}

enum Msg {
    Opened(Result<(Arc<dyn Store>, bool), String>),
    Tested(Result<TestOk, String>),
    Progress(CopyProgress),
    Copied(Result<(), CopyError>),
    Keychain(String),
    Deleted(OldStore, Result<(), String>),
    /// The "old" store turned out to be the one in use (`true`), or not; the check of `ask_delete_old`.
    Checked(OldStore, Result<bool, String>),
    /// Found out right before deleting: this is the store in use. Nothing was deleted.
    IsLive(OldStore),
}

type Notify = Arc<dyn Fn() + Send + Sync>;

/// The move state machine. Messages carry the number of the operation they belong to; those of an abandoned
/// operation are dropped.
pub struct Mover {
    state: Move,
    /// The last connection test.
    pub test: Option<Result<TestOk, String>>,
    /// The old store is being deleted.
    pub deleting: bool,
    purpose: Purpose,
    target: Option<Target>,
    /// The target, opened for the move.
    opened: Option<Arc<dyn Store>>,
    old: Option<OldStore>,
    /// The password of the old store (when known in this session), for deleting it.
    old_password: Option<String>,
    /// The old store as used until the switch: deleting waits until every handle on it is gone.
    old_handle: Option<Weak<dyn Store>>,
    /// Answers once the changes sent to the index before the move are done (see `wait_for_changes`).
    drained: Option<Receiver<()>>,
    cancel: Arc<AtomicBool>,
    op: u64,
    tx: Sender<(u64, Msg)>,
    rx: Receiver<(u64, Msg)>,
    data_dir: PathBuf,
    secrets: Arc<dyn Secrets>,
    notify: Notify,
}

impl Mover {
    pub fn new(data_dir: PathBuf, secrets: Arc<dyn Secrets>, notify: Notify) -> Mover {
        let (tx, rx) = channel();
        Mover {
            state: Move::Idle,
            test: None,
            deleting: false,
            purpose: Purpose::Test,
            target: None,
            opened: None,
            old: None,
            old_password: None,
            old_handle: None,
            drained: None,
            cancel: Arc::new(AtomicBool::new(false)),
            op: 0,
            tx,
            rx,
            data_dir,
            secrets,
            notify,
        }
    }

    pub fn state(&self) -> &Move {
        &self.state
    }

    /// Work is running or waiting for an answer that the program must not be closed (or restarted) under: a test, the
    /// question before a copy, the copy, deleting the old store. (The question about deleting the old store, once the
    /// copy is done, changes nothing by itself.)
    pub fn working(&self) -> bool {
        self.deleting || matches!(self.state, Move::Testing | Move::Confirm { .. } | Move::Copying { .. })
    }

    /// Something is going on: a test, a move, its questions or the deletion of the old store.
    pub fn busy(&self) -> bool {
        self.deleting
            || matches!(
                self.state,
                Move::Testing | Move::Confirm { .. } | Move::Copying { .. } | Move::Done { .. }
            )
    }

    /// The target of the running (or last) move.
    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    /// "Verbindung testen": opens the target on a thread and reports whether it is empty (`self.test`). A
    /// PostgreSQL password that worked is saved in the keychain.
    pub fn test(&mut self, target: Target) {
        if self.busy() {
            return;
        }
        let target = target.resolved(&self.data_dir);
        self.test = None;
        self.purpose = Purpose::Test;
        self.state = Move::Testing;
        let (rep, data_dir, secrets) = (self.reporter(), self.data_dir.clone(), self.secrets.clone());
        self.spawn(move || {
            let result = test_target(&target, &data_dir);
            if matches!(result, Ok(TestOk::Empty | TestOk::NotEmpty))
                && let Some(e) = save_password(&*secrets, &target)
            {
                rep.send(Msg::Keychain(e));
            }
            rep.send(Msg::Tested(result.map_err(|e| format!("{e:#}"))));
        });
    }

    /// The next move or switch first waits for `drained` to answer (or close): the engine answers once the changes
    /// sent to the index before are done, so none of them runs during the copy (it would be lost) or after the
    /// switch (on the other index).
    pub fn wait_for_changes(&mut self, drained: Receiver<()>) {
        self.drained = Some(drained);
    }

    /// "Index dorthin verschieben": opens the target and asks for confirmation (`Confirm`). Refused (false) while an
    /// index run is active or another operation is going on; the target is then not even opened.
    pub fn start_move(&mut self, target: Target, old: OldStore, old_password: Option<String>, indexing: bool) -> bool {
        if indexing || self.busy() {
            self.drained = None;
            return false;
        }
        self.old = Some(old);
        self.old_password = old_password;
        self.open(Purpose::Move, target);
        true
    }

    /// "Nur umschalten (ohne Kopieren)": opens the target and switches to it as it is; no question about the old
    /// store afterwards. Refused (false) while an index run is active or another operation is going on.
    pub fn switch_only(&mut self, target: Target, indexing: bool) -> bool {
        if indexing || self.busy() {
            self.drained = None;
            return false;
        }
        self.open(Purpose::SwitchOnly, target);
        true
    }

    fn open(&mut self, purpose: Purpose, target: Target) {
        let target = target.resolved(&self.data_dir);
        self.purpose = purpose;
        self.state = Move::Testing;
        self.target = Some(target.clone());
        let (rep, data_dir, secrets) = (self.reporter(), self.data_dir.clone(), self.secrets.clone());
        let drained = self.drained.take();
        self.spawn(move || {
            if let Some(drained) = drained {
                // an answer, or the engine is gone: either way no earlier change runs any more
                let _ = drained.recv();
            }
            let result = open_target(&target, &data_dir).and_then(|store| {
                let empty = store.is_empty()?;
                Ok((store, empty))
            });
            if purpose == Purpose::SwitchOnly
                && result.is_ok()
                && let Some(e) = save_password(&*secrets, &target)
            {
                rep.send(Msg::Keychain(e));
            }
            rep.send(Msg::Opened(result.map_err(|e| format!("{e:#}"))));
        });
    }

    /// The user confirmed the copy (and the overwrite of a non-empty target). An index run that started meanwhile
    /// stops it with the hint to end that run first.
    pub fn confirm(&mut self, src: Arc<dyn Store>, indexing: bool, cat: &Catalog) {
        let Move::Confirm { target_empty } = self.state else {
            return;
        };
        let (Some(dst), Some(target)) = (self.opened.clone(), self.target.clone()) else {
            return;
        };
        if indexing {
            drop_later(self.opened.take());
            self.state = Move::Failed(cat.tr("storage.busy_indexing").to_string());
            return;
        }
        self.state = Move::Copying {
            table: "",
            done: 0,
            total: 0,
        };
        self.cancel = Arc::new(AtomicBool::new(false));
        let (rep, cancel, secrets) = (self.reporter(), self.cancel.clone(), self.secrets.clone());
        self.spawn(move || {
            let opts = CopyOptions {
                overwrite: !target_empty,
                ..CopyOptions::default()
            };
            let progress = |p: CopyProgress| rep.send(Msg::Progress(p));
            let result = copy_store(&*src, &*dst, &opts, &progress, &cancel).map(|_| ());
            drop(dst);
            if result.is_ok()
                && let Some(e) = save_password(&*secrets, &target)
            {
                rep.send(Msg::Keychain(e));
            }
            rep.send(Msg::Copied(result));
        });
    }

    /// "Abbrechen": stops the copy (the target is cleared again), or leaves the question / the test.
    pub fn cancel(&mut self) {
        match self.state {
            Move::Copying { .. } => self.cancel.store(true, Ordering::Relaxed),
            Move::Testing | Move::Confirm { .. } | Move::Failed(_) => {
                self.op += 1; // answers of the abandoned operation are dropped
                drop_later(self.opened.take());
                self.state = Move::Idle;
            }
            Move::Idle | Move::Done { .. } => {}
        }
    }

    /// "Alten Speicher löschen ..." in the settings: the question about deleting the old store, asked again after it
    /// was skipped (or the deletion failed). Nothing holds the old store any more, so there is nothing to wait for.
    ///
    /// First the old store is compared with `live`, the store in use, by identity (`instance_id`), not by spelling:
    /// path case, `..`, `localhost` or `sslmode` can name the same store, and deleting that would destroy the index.
    pub fn ask_delete_old(&mut self, old: OldStore, live: Arc<dyn Store>) {
        if self.busy() {
            return;
        }
        self.old_handle = None;
        self.old_password = None;
        self.state = Move::Testing;
        let (rep, secrets) = (self.reporter(), self.secrets.clone());
        self.spawn(move || {
            let password = old_password(&old, None, &*secrets);
            let result = probe(&old, password.as_deref(), &*live)
                .map(|p| p.is_live)
                .map_err(|e| format!("{e:#}"));
            rep.send(Msg::Checked(old, result));
        });
    }

    /// "Behalten": the old store stays as it is.
    pub fn keep_old(&mut self) {
        if matches!(self.state, Move::Done { .. }) && !self.deleting {
            self.state = Move::Idle;
            self.old_handle = None;
        }
    }

    /// The app switched away from the old store; deleting it waits until `weak` has no strong handle left (an
    /// open SQLite file cannot be deleted on Windows, and nothing may still write into it).
    pub fn old_closing(&mut self, weak: Weak<dyn Store>) {
        self.old_handle = Some(weak);
    }

    /// "Löschen": deletes the old store on a thread. `live` is the store in use now (for the move that just ended: the
    /// new one): right before deleting, the old store is checked against it once more by identity and left alone if
    /// it is the same.
    pub fn delete(&mut self, live: Option<Arc<dyn Store>>) {
        let Move::Done { old } = &self.state else { return };
        if self.deleting {
            return;
        }
        self.deleting = true;
        let (old, handle, password) = (old.clone(), self.old_handle.take(), self.old_password.take());
        let (rep, secrets) = (self.reporter(), self.secrets.clone());
        self.spawn(move || {
            let start = std::time::Instant::now();
            let pause = || std::thread::sleep(std::time::Duration::from_millis(50));
            if let Some(handle) = handle {
                while handle.strong_count() > 0 && start.elapsed() < CLOSE_WAIT {
                    pause();
                }
            }
            let password = old_password(&old, password, &*secrets);
            if let Some(live) = &live {
                // again right before deleting, with the credentials used for deleting; read-only
                match probe(&old, password.as_deref(), &**live) {
                    Ok(p) if p.is_live => return rep.send(Msg::IsLive(old)),
                    // no such schema: nothing to delete (deleting would create it first)
                    Ok(p) if !p.exists && matches!(old, OldStore::Postgres(_)) => {
                        return rep.send(Msg::Deleted(old, Ok(())));
                    }
                    Ok(_) => {}
                    Err(e) => return rep.send(Msg::Deleted(old, Err(format!("{e:#}")))),
                }
            }
            // The last handle may still be closing its connections (the count drops before the store is dropped),
            // and on Windows a scanner may hold the file for a moment: a SQLite file is tried again for a while.
            let result = loop {
                match delete_old(&old, password.as_deref()) {
                    Err(_) if matches!(old, OldStore::Sqlite(_)) && start.elapsed() < CLOSE_WAIT => pause(),
                    result => break result.map_err(|e| format!("{e:#}")),
                }
            };
            rep.send(Msg::Deleted(old, result));
        });
    }

    /// Collects what the threads reported; once per frame. Never blocks.
    pub fn poll(&mut self, cat: &Catalog) -> Vec<Outcome> {
        let mut out = Vec::new();
        while let Ok((op, msg)) = self.rx.try_recv() {
            if op != self.op {
                // An abandoned operation: a store it opened is closed off the UI thread.
                if let Msg::Opened(Ok((store, _))) = msg {
                    drop_later(Some(store));
                }
                continue;
            }
            self.handle(msg, cat, &mut out);
        }
        out
    }

    fn handle(&mut self, msg: Msg, cat: &Catalog, out: &mut Vec<Outcome>) {
        match msg {
            Msg::Tested(result) => {
                self.test = Some(result);
                self.state = Move::Idle;
            }
            Msg::Opened(Err(e)) => self.state = Move::Failed(cat.trf("storage.test_failed", &[("error", &e)])),
            Msg::Opened(Ok((store, empty))) => match (self.purpose, self.target.clone()) {
                (Purpose::SwitchOnly, Some(target)) => {
                    out.push(Outcome::Switch {
                        store,
                        target,
                        copied: false,
                    });
                    out.push(message(cat.tr("storage.switched").to_string(), false));
                    self.state = Move::Idle;
                }
                _ => {
                    self.opened = Some(store);
                    self.state = Move::Confirm { target_empty: empty };
                }
            },
            Msg::Progress(p) => {
                if matches!(self.state, Move::Copying { .. }) {
                    self.state = Move::Copying {
                        table: p.table,
                        done: p.copied,
                        total: p.total,
                    };
                }
            }
            Msg::Copied(Ok(())) => match (self.opened.take(), self.target.clone(), self.old.take()) {
                (Some(store), Some(target), Some(old)) => {
                    out.push(Outcome::Switch {
                        store,
                        target,
                        copied: true,
                    });
                    self.state = Move::Done { old };
                }
                _ => self.state = Move::Idle,
            },
            Msg::Copied(Err(CopyError::TargetNotEmpty)) => self.state = Move::Confirm { target_empty: false },
            Msg::Copied(Err(CopyError::Cancelled)) => {
                drop_later(self.opened.take());
                out.push(message(cat.tr("storage.cancelled").to_string(), false));
                self.state = Move::Idle;
            }
            Msg::Copied(Err(e)) => {
                drop_later(self.opened.take());
                self.state = Move::Failed(copy_error_text(cat, &e));
            }
            Msg::Keychain(e) => out.push(message(cat.trf("storage.keychain_failed", &[("error", &e)]), true)),
            Msg::Checked(old, Ok(false)) => self.state = Move::Done { old },
            Msg::Checked(old, Ok(true)) | Msg::IsLive(old) => {
                self.deleting = false;
                self.state = Move::Idle;
                out.push(Outcome::OldIsLive(old));
                out.push(message(cat.tr("storage.old_is_live").to_string(), true));
            }
            Msg::Checked(_, Err(e)) => {
                self.state = Move::Idle;
                out.push(message(cat.trf("storage.delete_failed", &[("error", &e)]), true));
            }
            Msg::Deleted(old, result) => {
                self.deleting = false;
                self.state = Move::Idle;
                if result.is_ok() {
                    out.push(Outcome::OldDeleted(old));
                }
                out.push(match result {
                    Ok(()) => message(cat.tr("storage.deleted").to_string(), false),
                    Err(e) => message(cat.trf("storage.delete_failed", &[("error", &e)]), true),
                });
            }
        }
    }

    fn reporter(&mut self) -> Reporter {
        self.op += 1;
        Reporter {
            op: self.op,
            tx: self.tx.clone(),
            notify: self.notify.clone(),
        }
    }

    fn spawn(&mut self, f: impl FnOnce() + Send + 'static) {
        if let Err(e) = std::thread::Builder::new().name("storage-move".into()).spawn(f) {
            log::error!("cannot start the storage thread: {e}");
            self.deleting = false;
            self.state = Move::Failed(e.to_string());
        }
    }
}

/// How long deleting the old store waits for the last handle on it to go.
const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Clone)]
struct Reporter {
    op: u64,
    tx: Sender<(u64, Msg)>,
    notify: Notify,
}

impl Reporter {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send((self.op, msg));
        (self.notify)();
    }
}

fn message(text: String, error: bool) -> Outcome {
    Outcome::Message { text, error }
}

/// Closes a store on a thread (closing a PostgreSQL pool talks to the server).
pub fn drop_later(store: Option<Arc<dyn Store>>) {
    if let Some(store) = store {
        let _ = std::thread::Builder::new()
            .name("store-close".into())
            .spawn(move || drop(store));
    }
}

/// The catalog text for a failed copy.
pub fn copy_error_text(cat: &Catalog, e: &CopyError) -> String {
    match e {
        CopyError::SourceLocked => cat.tr("storage.err.source_locked").to_string(),
        CopyError::TargetLocked => cat.tr("storage.err.target_locked").to_string(),
        CopyError::SameStore => cat.tr("storage.err.same_store").to_string(),
        CopyError::TargetNotEmpty => cat.tr("storage.confirm_overwrite").to_string(),
        CopyError::Cancelled => cat.tr("storage.cancelled").to_string(),
        CopyError::CountMismatch { table, src, dst } => cat.trf(
            "storage.err.count_mismatch",
            &[("table", table), ("src", &src.to_string()), ("dst", &dst.to_string())],
        ),
        CopyError::Other(e) => cat.trf("storage.err.other", &[("error", &format!("{e:#}"))]),
    }
}

/// The connection test: opens the target and says whether it is empty. A SQLite file that does not exist is not
/// opened (opening would create an empty file): the test only says the move will create it.
fn test_target(target: &Target, data_dir: &Path) -> anyhow::Result<TestOk> {
    if let Target::Sqlite(path) = target {
        let path = if path.is_absolute() {
            path.clone()
        } else {
            data_dir.join(path)
        };
        if !path.exists() {
            return Ok(TestOk::WillCreate);
        }
    }
    let empty = open_target(target, data_dir)?.is_empty()?;
    Ok(if empty { TestOk::Empty } else { TestOk::NotEmpty })
}

/// Opens (and for SQLite creates) the target store. A relative SQLite path is taken relative to the data dir.
fn open_target(target: &Target, data_dir: &Path) -> anyhow::Result<Arc<dyn Store>> {
    match target {
        Target::Sqlite(path) => {
            let path = if path.is_absolute() {
                path.clone()
            } else {
                data_dir.join(path)
            };
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)?;
            }
            Ok(Arc::new(SqliteStore::open(&path)?))
        }
        Target::Postgres { pg, password } => {
            let password = Some(password.as_str()).filter(|p| !p.is_empty());
            Ok(Arc::new(PgStore::connect(pg, password)?))
        }
    }
}

/// Saves the password of a PostgreSQL target in the keychain; the error when that is not possible.
fn save_password(secrets: &dyn Secrets, target: &Target) -> Option<String> {
    match target {
        Target::Postgres { pg, password } if !password.is_empty() => secrets.save(&pg_account(pg), password).err(),
        _ => None,
    }
}

/// The password for the old store: the one of this session, else the keychain's (SQLite has none).
fn old_password(old: &OldStore, session: Option<String>, secrets: &dyn Secrets) -> Option<String> {
    match (old, session) {
        (_, Some(p)) => Some(p),
        (OldStore::Postgres(pg), None) => secrets.load(&pg_account(pg)).ok().flatten(),
        (OldStore::Sqlite(_), None) => None,
    }
}

/// What looking at the old store found.
struct Probed {
    /// It is the store `live` (same `instance_id`).
    is_live: bool,
    /// There is a store at all (a file, a schema).
    exists: bool,
}

/// Compares `old` with the store in use by identity, reading only: the probe opens nothing for use, creates and
/// migrates nothing, and is closed again before it returns (on Windows an open file cannot be deleted).
fn probe(old: &OldStore, password: Option<&str>, live: &dyn Store) -> anyhow::Result<Probed> {
    let id = match old {
        OldStore::Sqlite(path) => read_instance_id(&StoreTarget::Sqlite(path))?,
        OldStore::Postgres(cfg) => read_instance_id(&StoreTarget::Postgres { cfg, password })?,
    };
    Ok(match id {
        None => Probed {
            is_live: false,
            exists: false,
        },
        Some(id) => Probed {
            is_live: id == live.instance_id()?,
            exists: true,
        },
    })
}

/// Deletes the old store: the SQLite file with its `-wal` and `-shm` files, or all data of the PostgreSQL schema.
pub fn delete_old(old: &OldStore, password: Option<&str>) -> anyhow::Result<()> {
    match old {
        OldStore::Sqlite(path) => {
            for suffix in ["", "-wal", "-shm"] {
                let mut name = path.as_os_str().to_owned();
                name.push(suffix);
                match std::fs::remove_file(PathBuf::from(name)) {
                    // gone already, but only if its folder is there: with the drive unplugged Windows also says
                    // "not found", and then nothing was deleted
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
                        if suffix.is_empty() && folder.is_some_and(|p| !p.exists()) {
                            anyhow::bail!("{} is not reachable", path.display());
                        }
                    }
                    Err(e) => return Err(e.into()),
                    Ok(()) => {}
                }
            }
            Ok(())
        }
        OldStore::Postgres(pg) => PgStore::connect(pg, password)?.clear_all(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::Memory;
    use deepdive_core::config::SslMode;
    use deepdive_core::i18n::Lang;
    use std::time::{Duration, Instant};

    fn mover(dir: &Path) -> Mover {
        Mover::new(dir.to_path_buf(), Arc::new(Memory::default()), Arc::new(|| {}))
    }

    fn cat() -> Catalog {
        Catalog::load(Lang::En)
    }

    /// Polls until `done` holds for the state; returns the outcomes seen on the way.
    fn run_until(m: &mut Mover, what: &str, done: impl Fn(&Move) -> bool) -> Vec<Outcome> {
        let start = Instant::now();
        let mut out = Vec::new();
        loop {
            out.extend(m.poll(&cat()));
            if done(m.state()) {
                return out;
            }
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "timed out waiting for {what}: {:?}",
                m.state()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn sqlite(path: &Path) -> Arc<dyn Store> {
        Arc::new(SqliteStore::open(path).unwrap())
    }

    /// Two spaces, one folder and a few files.
    fn fill(store: &dyn Store, dir: &Path) {
        let a = store.create_space("Urlaub").unwrap();
        store.create_space("Arbeit").unwrap();
        let deepdive_core::store::FolderAdded::NewRoot(root) = store.add_folder(a, dir).unwrap() else {
            panic!("new root expected")
        };
        let files: Vec<_> = (0..5)
            .map(|i| deepdive_core::store::ScannedFile {
                rel_path: format!("f{i}.jpg"),
                name: format!("f{i}.jpg"),
                ext: "jpg".into(),
                kind: deepdive_core::model::FileKind::Image,
                size: 10,
                mtime: 100,
            })
            .collect();
        store.upsert_scanned(root, &files).unwrap();
    }

    fn switched(out: Vec<Outcome>) -> (Arc<dyn Store>, Target) {
        out.into_iter()
            .find_map(|o| match o {
                Outcome::Switch { store, target, .. } => Some((store, target)),
                Outcome::Message { .. } | Outcome::OldDeleted(_) | Outcome::OldIsLive(_) => None,
            })
            .expect("a switch")
    }

    fn space_names(store: &dyn Store) -> Vec<String> {
        let mut names: Vec<String> = store.list_spaces().unwrap().into_iter().map(|s| s.name).collect();
        names.sort();
        names
    }

    #[test]
    fn password_never_in_config() {
        let mut cfg = Config::default();
        let target = Target::Postgres {
            pg: PgConfig {
                host: "nas".into(),
                ..PgConfig::default()
            },
            password: "geheim-4711".into(),
        };
        apply_target(&mut cfg, &target);
        let json = serde_json::to_string(&cfg).unwrap();
        assert_eq!(cfg.backend, Backend::Postgres);
        assert!(json.contains("nas"));
        assert!(!json.contains("geheim-4711"));
        assert!(!format!("{target:?}").contains("geheim-4711"));
    }

    #[test]
    fn move_sqlite_to_sqlite_switches_and_keeps_old() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a.sqlite"), tmp.path().join("sub/b.sqlite"));
        let src = sqlite(&a);
        fill(&*src, tmp.path());
        let mut m = mover(tmp.path());
        assert!(m.start_move(Target::Sqlite(b.clone()), OldStore::Sqlite(a.clone()), None, false));
        run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
        assert!(matches!(m.state(), Move::Confirm { target_empty: true }));
        m.confirm(src.clone(), false, &cat());
        let out = run_until(&mut m, "done", |s| matches!(s, Move::Done { .. } | Move::Failed(_)));
        assert!(
            matches!(m.state(), Move::Done { old: OldStore::Sqlite(p) } if *p == a),
            "{:?}",
            m.state()
        );
        let (store, target) = switched(out);
        let mut cfg = Config::default();
        apply_target(&mut cfg, &target);
        assert_eq!(
            (cfg.backend, cfg.sqlite_path.clone()),
            (Backend::Sqlite, Some(b.clone()))
        );
        assert_eq!(space_names(&*store), ["Arbeit", "Urlaub"]);
        // the old store is untouched until the user confirms deleting it
        assert!(a.exists());
        assert_eq!(space_names(&*src), ["Arbeit", "Urlaub"]);
        m.keep_old();
        assert!(matches!(m.state(), Move::Idle));
        assert!(a.exists());
    }

    #[test]
    fn relative_sqlite_target_is_copied_saved_and_deleted_at_the_same_place() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let a = data_dir.join("a.sqlite");
        std::fs::create_dir_all(&data_dir).unwrap();
        let src = sqlite(&a);
        fill(&*src, tmp.path());
        let mut m = mover(&data_dir);
        assert!(m.start_move(Target::Sqlite("neu.sqlite".into()), OldStore::Sqlite(a), None, false));
        run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
        m.confirm(src, false, &cat());
        let out = run_until(&mut m, "done", |s| matches!(s, Move::Done { .. } | Move::Failed(_)));
        let (_store, target) = switched(out);
        let mut cfg = Config::default();
        apply_target(&mut cfg, &target);
        let expected = data_dir.join("neu.sqlite");
        assert!(expected.exists(), "copied into the data dir");
        assert_eq!(
            cfg.sqlite_path.as_deref(),
            Some(expected.as_path()),
            "saved as the same absolute path"
        );
        assert_eq!(old_store_of(&cfg, &data_dir), OldStore::Sqlite(expected));
    }

    #[test]
    fn move_into_non_empty_target_asks_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a.sqlite"), tmp.path().join("b.sqlite"));
        let src = sqlite(&a);
        fill(&*src, tmp.path());
        sqlite(&b).create_space("Alt").unwrap();
        let mut m = mover(tmp.path());
        assert!(m.start_move(Target::Sqlite(b.clone()), OldStore::Sqlite(a), None, false));
        run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
        assert!(matches!(m.state(), Move::Confirm { target_empty: false }));
        m.confirm(src, false, &cat());
        let out = run_until(&mut m, "done", |s| matches!(s, Move::Done { .. } | Move::Failed(_)));
        let (store, _) = switched(out);
        assert_eq!(space_names(&*store), ["Arbeit", "Urlaub"], "overwritten");
    }

    #[test]
    fn the_target_is_only_opened_after_earlier_changes_are_done() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a.sqlite");
        for switch in [false, true] {
            let b = tmp.path().join(format!("b{switch}.sqlite"));
            let mut m = mover(tmp.path());
            // the engine's admin thread still has changes to do: it answers once they are done
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            m.wait_for_changes(done_rx);
            let started = if switch {
                m.switch_only(Target::Sqlite(b.clone()), false)
            } else {
                m.start_move(Target::Sqlite(b.clone()), OldStore::Sqlite(a.clone()), None, false)
            };
            assert!(started);
            std::thread::sleep(Duration::from_millis(200));
            m.poll(&cat());
            assert!(matches!(m.state(), Move::Testing), "{:?}", m.state());
            assert!(!b.exists(), "the target was opened before the changes were done");
            done_tx.send(()).unwrap();
            let out = run_until(&mut m, "the target", |s| !matches!(s, Move::Testing));
            assert!(b.exists());
            drop(out);
            m.cancel();
        }
    }

    #[test]
    fn testing_a_missing_sqlite_file_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("sub/new.sqlite");
        let mut m = mover(tmp.path());
        m.test(Target::Sqlite(missing.clone()));
        run_until(&mut m, "the test", |s| matches!(s, Move::Idle));
        assert!(matches!(m.test, Some(Ok(TestOk::WillCreate))), "{:?}", m.test);
        assert!(
            !missing.exists() && !tmp.path().join("sub").exists(),
            "the test left a file behind"
        );
        // an existing file is opened and judged by its content
        let existing = tmp.path().join("old.sqlite");
        sqlite(&existing).create_space("A").unwrap();
        m.test(Target::Sqlite(existing));
        run_until(&mut m, "the test", |s| matches!(s, Move::Idle));
        assert!(matches!(m.test, Some(Ok(TestOk::NotEmpty))), "{:?}", m.test);
    }

    #[test]
    fn the_old_store_can_be_deleted_later() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("old.sqlite");
        sqlite(&a).create_space("A").unwrap();
        let mut m = mover(tmp.path());
        // the question was skipped long ago; nothing holds the old file any more
        let live = sqlite(&tmp.path().join("live.sqlite"));
        m.ask_delete_old(OldStore::Sqlite(a.clone()), live.clone());
        run_until(&mut m, "the check", |s| !matches!(s, Move::Testing));
        assert!(matches!(m.state(), Move::Done { .. }), "{:?}", m.state());
        m.delete(None);
        let out = run_until(&mut m, "deleted", |s| matches!(s, Move::Idle));
        assert!(!a.exists());
        assert!(
            out.iter()
                .any(|o| matches!(o, Outcome::OldDeleted(OldStore::Sqlite(p)) if *p == a)),
            "the app is told which old store is gone"
        );
        // busy: no second question on top of a running move
        m.state = Move::Testing;
        m.ask_delete_old(OldStore::Sqlite(a), live);
        assert!(matches!(m.state(), Move::Testing));
    }

    #[test]
    fn the_store_in_use_is_never_deleted_whatever_its_spelling() {
        let tmp = tempfile::tempdir().unwrap();
        let live_path = tmp.path().join("live.sqlite");
        let live = sqlite(&live_path);
        // the same file, spelled differently
        let spelled = tmp.path().join("sub/../live.sqlite");
        std::fs::create_dir_all(tmp.path().join("sub")).unwrap();
        assert_ne!(spelled, live_path);
        let mut m = mover(tmp.path());
        m.ask_delete_old(OldStore::Sqlite(spelled.clone()), live.clone());
        let out = run_until(&mut m, "the check", |s| !matches!(s, Move::Testing));
        assert!(matches!(m.state(), Move::Idle), "{:?}", m.state());
        assert!(out.iter().any(|o| matches!(o, Outcome::OldIsLive(_))));
        assert!(live_path.exists());
        // and right before deleting (the check at the start passed, then the live store changed)
        let other = tmp.path().join("other.sqlite");
        sqlite(&other);
        m.state = Move::Done {
            old: OldStore::Sqlite(spelled),
        };
        m.delete(Some(live));
        let out = run_until(&mut m, "the refusal", |s| matches!(s, Move::Idle));
        assert!(out.iter().any(|o| matches!(o, Outcome::OldIsLive(_))), "refused");
        assert!(!out.iter().any(|o| matches!(o, Outcome::OldDeleted(_))));
        assert!(live_path.exists(), "the live file is untouched");
    }

    #[test]
    fn an_unreachable_old_sqlite_file_is_not_reported_as_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        // the folder is gone (drive unplugged): not found is not "already deleted"
        let gone = OldStore::Sqlite(tmp.path().join("unplugged/old.sqlite"));
        assert!(delete_old(&gone, None).is_err());
        // a file that is simply not there any more in a folder that is
        let missing = OldStore::Sqlite(tmp.path().join("old.sqlite"));
        assert!(delete_old(&missing, None).is_ok());
    }

    #[test]
    fn move_is_blocked_while_indexing() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a.sqlite"), tmp.path().join("b.sqlite"));
        let mut m = mover(tmp.path());
        assert!(!m.start_move(Target::Sqlite(b.clone()), OldStore::Sqlite(a.clone()), None, true));
        assert!(matches!(m.state(), Move::Idle));
        assert!(!b.exists(), "the target is not even opened");
        // an index run that started while the question was open also blocks the copy
        let src = sqlite(&a);
        assert!(m.start_move(Target::Sqlite(b.clone()), OldStore::Sqlite(a), None, false));
        run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
        m.confirm(src, true, &cat());
        assert!(matches!(m.state(), Move::Failed(_)), "{:?}", m.state());
    }

    #[test]
    fn delete_old_sqlite_removes_wal_and_shm() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("old.sqlite");
        let with = |suffix: &str| PathBuf::from(format!("{}{suffix}", a.display()));
        for suffix in ["", "-wal", "-shm"] {
            std::fs::write(with(suffix), b"x").unwrap();
        }
        std::fs::write(tmp.path().join("other.sqlite"), b"x").unwrap();
        delete_old(&OldStore::Sqlite(a.clone()), None).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            assert!(!with(suffix).exists(), "{suffix}");
        }
        assert!(tmp.path().join("other.sqlite").exists());
        // through the state machine: waits until the old store is closed, then deletes it
        let src = sqlite(&a);
        let mut m = mover(tmp.path());
        m.state = Move::Done {
            old: OldStore::Sqlite(a.clone()),
        };
        m.old_closing(Arc::downgrade(&src));
        m.delete(None);
        drop(src);
        let out = run_until(&mut m, "deleted", |s| matches!(s, Move::Idle));
        assert!(
            out.iter().any(|o| matches!(o, Outcome::Message { error: false, .. })),
            "a success message: {:?}",
            out.iter()
                .map(|o| match o {
                    Outcome::Message { text, .. } => text.clone(),
                    _ => String::new(),
                })
                .collect::<Vec<_>>()
        );
        assert!(!a.exists());
    }

    /// The test server from `DEEPDIVE_TEST_PG` with a fresh schema name; `None` without the variable.
    fn pg_target() -> Option<(String, PgConfig, String)> {
        let url = std::env::var("DEEPDIVE_TEST_PG").ok()?;
        let u: postgres::Config = url.parse().unwrap();
        let host = match u.get_hosts().first() {
            Some(postgres::config::Host::Tcp(h)) => h.clone(),
            _ => return None,
        };
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pg = PgConfig {
            host,
            port: *u.get_ports().first().unwrap_or(&5432),
            dbname: u.get_dbname().unwrap().to_string(),
            user: u.get_user().unwrap().to_string(),
            sslmode: SslMode::Disable,
            schema: format!("dd_test_{nanos:x}{:x}", std::process::id()),
        };
        let password = String::from_utf8(u.get_password().unwrap_or_default().to_vec()).unwrap();
        Some((url, pg, password))
    }

    fn drop_schema(url: &str, schema: &str) {
        let mut c = postgres::Client::connect(url, postgres::NoTls).unwrap();
        c.batch_execute(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
            .unwrap();
    }

    #[test]
    fn move_sqlite_to_pg_and_back() {
        let Some((url, pg, password)) = pg_target() else { return };
        let schema = pg.schema.clone();
        let result = std::panic::catch_unwind(|| {
            let tmp = tempfile::tempdir().unwrap();
            let a = tmp.path().join("a.sqlite");
            let src = sqlite(&a);
            fill(&*src, tmp.path());
            let secrets = Arc::new(Memory::default());
            let mut m = Mover::new(tmp.path().to_path_buf(), secrets.clone(), Arc::new(|| {}));
            let to_pg = Target::Postgres {
                pg: pg.clone(),
                password: password.clone(),
            };
            assert!(m.start_move(to_pg, OldStore::Sqlite(a.clone()), None, false));
            run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
            m.confirm(src.clone(), false, &cat());
            let out = run_until(&mut m, "done", |s| matches!(s, Move::Done { .. } | Move::Failed(_)));
            let (pg_store, target) = switched(out);
            let mut cfg = Config::default();
            apply_target(&mut cfg, &target);
            assert_eq!(cfg.postgres.as_ref(), Some(&pg), "the config holds no password field");
            assert_eq!(
                secrets.load(&pg_account(&pg)).unwrap().as_deref(),
                Some(password.as_str()),
                "the password went to the keychain"
            );
            for t in deepdive_core::store::TABLES {
                assert_eq!(
                    src.count_rows(t).unwrap(),
                    pg_store.count_rows(t).unwrap(),
                    "{}",
                    t.name
                );
            }
            m.keep_old();

            // and back into a new SQLite file
            let b = tmp.path().join("b.sqlite");
            assert!(m.start_move(Target::Sqlite(b), OldStore::Postgres(pg.clone()), None, false));
            run_until(&mut m, "confirm", |s| matches!(s, Move::Confirm { .. }));
            m.confirm(pg_store.clone(), false, &cat());
            let out = run_until(&mut m, "done", |s| matches!(s, Move::Done { .. } | Move::Failed(_)));
            let (back, _) = switched(out);
            for t in deepdive_core::store::TABLES {
                assert_eq!(src.count_rows(t).unwrap(), back.count_rows(t).unwrap(), "{}", t.name);
            }
            // deleting the old PostgreSQL store empties its schema (the password comes from the keychain)
            m.old_closing(Arc::downgrade(&pg_store));
            drop(pg_store);
            m.delete(Some(back.clone()));
            run_until(&mut m, "deleted", |s| matches!(s, Move::Idle));
            let check = PgStore::connect(&pg, Some(&password)).unwrap();
            assert!(check.is_empty().unwrap());
        });
        drop_schema(&url, &schema);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }
}
