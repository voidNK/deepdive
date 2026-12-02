//! Startup logic: reading the config and opening the index store on a background thread.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use deepdive_core::config::{Backend, Config};
use deepdive_core::store::{Store, open_store};
use postgres::error::SqlState;

use crate::dirs::Dirs;
use crate::secrets::{Secrets, pg_account};

/// `NeedsPassword::reason` when no password is known yet.
pub const REASON_MISSING: &str = "missing";
/// `NeedsPassword::reason` when the server refused the password (SQLSTATE 28P01).
pub const REASON_REJECTED: &str = "rejected";

/// Where opening the index stands.
pub enum StoreState {
    Opening,
    Ready(Arc<dyn Store>),
    /// PostgreSQL needs a password. `keychain_error` is set when the keychain could not be read (so it cannot
    /// be offered for saving either).
    NeedsPassword {
        reason: String,
        keychain_error: Option<String>,
    },
    Failed(String),
}

/// Loads `config.json`. A missing file gives the defaults; an unreadable one is moved to `config.json.bad`
/// (and logged) so the next save does not destroy it.
pub fn load_config(dirs: &Dirs) -> Config {
    if !dirs.config_file.exists() {
        return Config::default();
    }
    match Config::load(&dirs.config_file) {
        Ok(cfg) => cfg,
        Err(e) => {
            let bad = dirs.config_dir.join("config.json.bad");
            let _ = std::fs::remove_file(&bad);
            match std::fs::rename(&dirs.config_file, &bad) {
                Ok(()) => log::warn!("config unreadable ({e:#}); kept as {}, using defaults", bad.display()),
                Err(re) => log::warn!("config unreadable ({e:#}) and cannot be moved aside ({re}); using defaults"),
            }
            Config::default()
        }
    }
}

/// The server rejected the password (SQLSTATE 28P01). Not 28000: PostgreSQL also uses it for an unknown role and for a
/// missing pg_hba.conf entry, which a new password does not fix; the server's message must stay visible.
fn is_login_failure(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause
            .downcast_ref::<postgres::Error>()
            .is_some_and(|pe| pe.code() == Some(&SqlState::INVALID_PASSWORD))
    })
}

/// What a connector reports when the server asks for a password and none was given.
#[derive(Debug)]
pub struct PasswordMissing;

impl std::fmt::Display for PasswordMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("password missing")
    }
}

impl std::error::Error for PasswordMissing {}

/// The server wants a password and none was given (the client library refuses before it even asks the server).
fn is_password_missing(e: &anyhow::Error) -> bool {
    // the library reports it as a configuration error whose cause (a separate link of the chain) says so
    e.chain().any(|cause| cause.to_string().contains("password missing"))
}

/// Opens (or connects to) the store with the given password.
type Connector<'a> = &'a dyn Fn(&Config, &Path, Option<&str>) -> anyhow::Result<Arc<dyn Store>>;

/// A PostgreSQL server with `trust` or `peer` authentication needs no password: when none is known, connecting
/// without one comes first, and only a refusal for lack of a password asks the keychain and then the user.
fn open_with(
    cfg: &Config,
    dirs: &Dirs,
    secrets: &dyn Secrets,
    password: Option<String>,
    connect: Connector<'_>,
) -> StoreState {
    let finish = |result: anyhow::Result<Arc<dyn Store>>, keychain_error: Option<String>| match result {
        Ok(store) => StoreState::Ready(store),
        Err(e) if is_login_failure(&e) => StoreState::NeedsPassword {
            reason: REASON_REJECTED.into(),
            keychain_error,
        },
        Err(e) => {
            log::error!("cannot open the index: {e:#}");
            StoreState::Failed(format!("{e:#}"))
        }
    };
    let Some(pg) = cfg.postgres.as_ref().filter(|_| cfg.backend == Backend::Postgres) else {
        return finish(connect(cfg, &dirs.data_dir, password.as_deref()), None);
    };
    if password.is_some() {
        return finish(connect(cfg, &dirs.data_dir, password.as_deref()), None);
    }
    let first = connect(cfg, &dirs.data_dir, None);
    match &first {
        Err(e) if is_password_missing(e) || is_login_failure(e) => {}
        _ => return finish(first, None),
    }
    let mut keychain_error = None;
    let known = match secrets.load(&pg_account(pg)) {
        Ok(found) => found,
        Err(e) => {
            keychain_error = Some(e);
            None
        }
    };
    match known {
        Some(password) => finish(connect(cfg, &dirs.data_dir, Some(&password)), keychain_error),
        None => StoreState::NeedsPassword {
            reason: REASON_MISSING.into(),
            keychain_error,
        },
    }
}

fn open(cfg: &Config, dirs: &Dirs, secrets: &dyn Secrets, password: Option<String>) -> StoreState {
    open_with(cfg, dirs, secrets, password, &|cfg, data_dir, password| {
        open_store(cfg, data_dir, password)
    })
}

/// Opens the index on a new thread and sends the outcome (never `Opening`) once; `notify` is called after
/// sending so the UI can repaint. PostgreSQL without a known password is tried without one first (`trust`, `peer`).
pub fn open_in_background(
    cfg: Config,
    dirs: Dirs,
    secrets: Arc<dyn Secrets>,
    password: Option<String>,
    notify: impl Fn() + Send + 'static,
) -> Receiver<StoreState> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let state = open(&cfg, &dirs, secrets.as_ref(), password);
        let _ = tx.send(state);
        notify();
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::Dirs;
    use crate::secrets::Memory;
    use deepdive_core::config::{Backend, Config, PgConfig, SslMode};
    use std::sync::Arc;
    use std::time::Duration;

    fn wait(rx: &std::sync::mpsc::Receiver<StoreState>) -> StoreState {
        rx.recv_timeout(Duration::from_secs(15)).expect("startup must not hang")
    }

    #[test]
    fn broken_config_is_kept_aside_and_defaults_used() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::in_dir(tmp.path());
        std::fs::create_dir_all(&dirs.config_dir).unwrap();
        std::fs::write(&dirs.config_file, "{ not json").unwrap();
        let cfg = load_config(&dirs);
        assert_eq!(cfg, Config::default());
        assert!(dirs.config_dir.join("config.json.bad").exists());
        assert!(!dirs.config_file.exists());
    }

    #[test]
    fn missing_config_gives_defaults_without_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::in_dir(tmp.path());
        assert_eq!(load_config(&dirs), Config::default());
        assert!(!dirs.config_dir.join("config.json.bad").exists());
    }

    #[test]
    fn startup_opens_sqlite_in_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::in_dir(tmp.path());
        let rx = open_in_background(
            Config::default(),
            dirs.clone(),
            Arc::new(Memory::default()),
            None,
            || {},
        );
        assert!(matches!(wait(&rx), StoreState::Ready(_)));
        assert!(dirs.data_dir.join("deepdive.sqlite").exists());
    }

    fn pg_config(port: u16) -> Config {
        Config {
            backend: Backend::Postgres,
            postgres: Some(PgConfig {
                host: "127.0.0.1".into(),
                port,
                sslmode: SslMode::Disable,
                ..PgConfig::default()
            }),
            ..Config::default()
        }
    }

    #[test]
    fn startup_pg_without_password_asks() {
        let tmp = tempfile::tempdir().unwrap();
        let rx = open_in_background(
            pg_config(1),
            Dirs::in_dir(tmp.path()),
            Arc::new(Memory::default()),
            None,
            || {},
        );
        assert!(matches!(
            wait(&rx),
            StoreState::NeedsPassword { .. } | StoreState::Failed(_)
        ));
    }

    #[test]
    fn startup_pg_uses_keychain_password() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = pg_config(1);
        let secrets = Memory::default();
        secrets
            .save(&crate::secrets::pg_account(cfg.postgres.as_ref().unwrap()), "pw")
            .unwrap();
        let rx = open_in_background(cfg, Dirs::in_dir(tmp.path()), Arc::new(secrets), None, || {});
        // Nothing listens on port 1: the password was found, so connecting fails instead of asking.
        assert!(matches!(wait(&rx), StoreState::Failed(_)));
    }

    /// A connector that records the passwords it was called with and answers like a server that checks them.
    type Calls = std::cell::RefCell<Vec<Option<String>>>;

    fn connector(
        calls: &Calls,
        answer: fn(Option<&str>) -> anyhow::Result<()>,
    ) -> impl Fn(&Config, &Path, Option<&str>) -> anyhow::Result<Arc<dyn Store>> + '_ {
        move |_, _, password| {
            calls.borrow_mut().push(password.map(String::from));
            answer(password)?;
            Ok(Arc::new(deepdive_core::store::SqliteStore::open_in_memory()?) as Arc<dyn Store>)
        }
    }

    #[test]
    fn trust_authentication_connects_without_a_password_and_without_the_keychain() {
        let tmp = tempfile::tempdir().unwrap();
        let calls = Calls::default();
        let connect = connector(&calls, |_| Ok(()));
        // an unavailable keychain must not matter: it is not even asked
        let secrets = Memory::unavailable("locked");
        let state = open_with(&pg_config(1), &Dirs::in_dir(tmp.path()), &secrets, None, &connect);
        assert!(matches!(state, StoreState::Ready(_)));
        assert_eq!(*calls.borrow(), [None]);
    }

    #[test]
    fn a_server_that_wants_a_password_is_tried_with_the_keychain_then_asks() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::in_dir(tmp.path());
        let cfg = pg_config(1);
        let wants_pw = |p: Option<&str>| match p {
            Some("pw") => Ok(()),
            Some(_) => Err(anyhow::anyhow!("rejected")),
            None => Err(anyhow::Error::new(PasswordMissing).context("cannot connect to PostgreSQL")),
        };
        // the keychain has it
        let secrets = Memory::default();
        secrets
            .save(&crate::secrets::pg_account(cfg.postgres.as_ref().unwrap()), "pw")
            .unwrap();
        let calls = Calls::default();
        let state = open_with(&cfg, &dirs, &secrets, None, &connector(&calls, wants_pw));
        assert!(matches!(state, StoreState::Ready(_)));
        assert_eq!(*calls.borrow(), [None, Some("pw".to_string())]);
        // it has not
        let calls = Calls::default();
        let state = open_with(&cfg, &dirs, &Memory::default(), None, &connector(&calls, wants_pw));
        assert!(
            matches!(&state, StoreState::NeedsPassword { reason, keychain_error: None } if reason == REASON_MISSING)
        );
        assert_eq!(*calls.borrow(), [None]);
        // it cannot be read: asked for, and the reason is kept for the password dialog
        let secrets = Memory::unavailable("locked");
        let state = open_with(&cfg, &dirs, &secrets, None, &connector(&Calls::default(), wants_pw));
        match state {
            StoreState::NeedsPassword { keychain_error, .. } => assert_eq!(keychain_error.as_deref(), Some("locked")),
            _ => panic!("expected NeedsPassword"),
        }
    }

    #[test]
    fn other_errors_without_a_password_are_not_a_password_question() {
        let tmp = tempfile::tempdir().unwrap();
        let calls = Calls::default();
        let connect = connector(&calls, |_| Err(anyhow::anyhow!("connection refused")));
        let state = open_with(
            &pg_config(1),
            &Dirs::in_dir(tmp.path()),
            &Memory::default(),
            None,
            &connect,
        );
        assert!(
            matches!(state, StoreState::Failed(_)),
            "an unreachable server is no password dialog"
        );
    }

    /// A config for the server of `DEEPDIVE_TEST_PG`.
    fn test_server_config() -> Option<Config> {
        let url = std::env::var("DEEPDIVE_TEST_PG").ok()?;
        let u: postgres::Config = url.parse().unwrap();
        let (host, port) = match (u.get_hosts().first(), u.get_ports().first()) {
            (Some(postgres::config::Host::Tcp(h)), Some(p)) => (h.clone(), *p),
            _ => return None,
        };
        let mut cfg = pg_config(port);
        cfg.postgres.as_mut().unwrap().host = host;
        cfg.postgres.as_mut().unwrap().user = u.get_user().unwrap().to_string();
        cfg.postgres.as_mut().unwrap().dbname = u.get_dbname().unwrap().to_string();
        Some(cfg)
    }

    #[test]
    fn startup_pg_server_with_password_authentication_asks_for_it() {
        let Some(cfg) = test_server_config() else { return };
        let tmp = tempfile::tempdir().unwrap();
        let rx = open_in_background(cfg, Dirs::in_dir(tmp.path()), Arc::new(Memory::default()), None, || {});
        assert!(
            matches!(wait(&rx), StoreState::NeedsPassword { ref reason, .. } if reason == REASON_MISSING),
            "the error of the real client library counts as a missing password"
        );
    }

    #[test]
    fn startup_pg_unknown_role_is_a_failure_with_the_server_message() {
        let Some(mut cfg) = test_server_config() else { return };
        cfg.postgres.as_mut().unwrap().user = "no_such_role_deepdive".into();
        let tmp = tempfile::tempdir().unwrap();
        let rx = open_in_background(
            cfg,
            Dirs::in_dir(tmp.path()),
            Arc::new(Memory::default()),
            Some("whatever".into()),
            || {},
        );
        // the server answers 28P01 (scram) or 28000 (trust/pg_hba): either way a wrong user name is no reason to
        // ask for a new password and hide the message when it is 28000
        match wait(&rx) {
            StoreState::Failed(message) => assert!(!message.is_empty()),
            StoreState::NeedsPassword { reason, .. } => {
                assert_eq!(reason, REASON_REJECTED, "only a password rejection may ask again");
            }
            _ => panic!("the index must not open"),
        }
    }

    #[test]
    fn startup_pg_wrong_password_asks_again() {
        let Ok(url) = std::env::var("DEEPDIVE_TEST_PG") else {
            return;
        };
        let u: postgres::Config = url.parse().unwrap();
        let (host, port) = match (u.get_hosts().first(), u.get_ports().first()) {
            (Some(postgres::config::Host::Tcp(h)), Some(p)) => (h.clone(), *p),
            _ => return,
        };
        let mut cfg = pg_config(port);
        cfg.postgres.as_mut().unwrap().host = host;
        cfg.postgres.as_mut().unwrap().user = u.get_user().unwrap().to_string();
        cfg.postgres.as_mut().unwrap().dbname = u.get_dbname().unwrap().to_string();
        let tmp = tempfile::tempdir().unwrap();
        let rx = open_in_background(
            cfg,
            Dirs::in_dir(tmp.path()),
            Arc::new(Memory::default()),
            Some("definitely-wrong".into()),
            || {},
        );
        assert!(matches!(wait(&rx), StoreState::NeedsPassword { .. }));
    }
}
