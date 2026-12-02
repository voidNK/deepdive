//! The PostgreSQL password lives only in the keychain of the operating system (Windows Credential Manager,
//! macOS Keychain, Secret Service on Linux), never in `config.json`.
//!
//! macOS asks the user for permission per keychain item, and again after every update of a program that is not
//! signed by a registered developer, so there all secrets share one item. Elsewhere every account has its own
//! entry. (Ported from gridwatch.)

use std::collections::HashMap;
use std::sync::Mutex;

use deepdive_core::config::PgConfig;

const SERVICE: &str = "deepdive";
/// The account name of the item that holds all secrets, as JSON of account to secret.
const SHARED: &str = "all accounts";
const ONE_ITEM: bool = cfg!(target_os = "macos");

/// Keychain account of the password of a PostgreSQL server.
pub fn pg_account(pg: &PgConfig) -> String {
    format!("postgres:{}@{}:{}/{}", pg.user, pg.host, pg.port, pg.dbname)
}

/// Where passwords are kept. `load` tells "nothing stored" (`Ok(None)`) from "keychain not available" (`Err`).
pub trait Secrets: Send + Sync {
    fn load(&self, account: &str) -> Result<Option<String>, String>;
    fn save(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str);
}

/// The keychain of the operating system.
pub struct Keychain;

impl Secrets for Keychain {
    fn load(&self, account: &str) -> Result<Option<String>, String> {
        load_from(ONE_ITEM, account)
    }

    fn save(&self, account: &str, secret: &str) -> Result<(), String> {
        save_to(ONE_ITEM, account, secret)
    }

    fn delete(&self, account: &str) {
        delete_from(ONE_ITEM, account);
    }
}

/// Secrets in memory only; for tests, which never touch the real keychain.
#[derive(Default)]
pub struct Memory {
    map: Mutex<HashMap<String, String>>,
    unavailable: Option<String>,
}

impl Memory {
    /// A store that behaves like a keychain that cannot be reached: every call fails with `reason`.
    pub fn unavailable(reason: &str) -> Memory {
        Memory {
            map: Mutex::default(),
            unavailable: Some(reason.to_string()),
        }
    }
}

impl Secrets for Memory {
    fn load(&self, account: &str) -> Result<Option<String>, String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        Ok(self.map.lock().unwrap().get(account).cloned())
    }

    fn save(&self, account: &str, secret: &str) -> Result<(), String> {
        if let Some(reason) = &self.unavailable {
            return Err(reason.clone());
        }
        self.map.lock().unwrap().insert(account.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, account: &str) {
        self.map.lock().unwrap().remove(account);
    }
}

/// The shared item as read once per run, so the keychain is asked only one time.
enum Shared {
    Unread,
    Loaded(HashMap<String, String>),
    /// The item exists but the keychain did not hand it out (e.g. the user declined). It must not be taken for
    /// empty: the next save would replace it and lose the other secrets.
    Unavailable,
}

static SHARED_SECRETS: Mutex<Shared> = Mutex::new(Shared::Unread);

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, account).map_err(|e| e.to_string())
}

/// What is stored for the account; `None` when nothing is, an error when it cannot be read.
fn read(account: &str) -> Result<Option<String>, String> {
    match entry(account)?.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn set(account: &str, secret: &str) -> Result<(), String> {
    entry(account)?.set_password(secret).map_err(|e| e.to_string())
}

/// Forgetting something that was never stored is fine.
fn remove(account: &str) {
    if let Ok(entry) = entry(account) {
        let _ = entry.delete_credential();
    }
}

/// Run `change` on the secrets of the shared item and write them back if it says so.
/// With `retry` the keychain is asked again after it refused earlier in this run.
fn with_shared<T>(retry: bool, change: impl FnOnce(&mut HashMap<String, String>) -> (T, bool)) -> Result<T, String> {
    let mut cache = SHARED_SECRETS.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*cache, Shared::Unread) || (retry && matches!(*cache, Shared::Unavailable)) {
        *cache = match read(SHARED) {
            Ok(text) => Shared::Loaded(
                text.and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or_default(),
            ),
            Err(_) => Shared::Unavailable,
        };
    }
    let Shared::Loaded(secrets) = &mut *cache else {
        return Err("the keychain did not give access to the stored passwords".to_string());
    };
    let (result, changed) = change(secrets);
    if changed {
        if secrets.is_empty() {
            remove(SHARED);
        } else {
            set(SHARED, &serde_json::to_string(secrets).map_err(|e| e.to_string())?)?;
        }
    }
    Ok(result)
}

fn load_from(one_item: bool, account: &str) -> Result<Option<String>, String> {
    if !one_item {
        return read(account);
    }
    if let Some(secret) = with_shared(false, |all| (all.get(account).cloned(), false))? {
        return Ok(Some(secret));
    }
    // An entry of its own, written before all secrets shared one item: move it over.
    let Some(old) = read(account)? else { return Ok(None) };
    let moved = with_shared(false, |all| {
        all.insert(account.to_string(), old.clone());
        ((), true)
    });
    if moved.is_ok() {
        remove(account);
    }
    Ok(Some(old))
}

fn save_to(one_item: bool, account: &str, secret: &str) -> Result<(), String> {
    if !one_item {
        return set(account, secret);
    }
    with_shared(true, |all| {
        let changed = all.get(account).map(String::as_str) != Some(secret);
        all.insert(account.to_string(), secret.to_string());
        ((), changed)
    })
}

fn delete_from(one_item: bool, account: &str) {
    if one_item {
        let _ = with_shared(false, |all| ((), all.remove(account).is_some()));
    }
    remove(account);
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::config::PgConfig;

    #[test]
    fn secrets_account_name_for_pg() {
        let pg = PgConfig {
            host: "nas.local".into(),
            port: 5433,
            dbname: "media".into(),
            user: "ann".into(),
            ..PgConfig::default()
        };
        assert_eq!(pg_account(&pg), "postgres:ann@nas.local:5433/media");
    }

    #[test]
    fn memory_store_roundtrip() {
        let m = Memory::default();
        assert_eq!(m.load("a"), Ok(None));
        m.save("a", "s").unwrap();
        assert_eq!(m.load("a"), Ok(Some("s".to_string())));
        m.delete("a");
        assert_eq!(m.load("a"), Ok(None));
    }
}

#[cfg(test)]
mod keychain_tests {
    use super::*;

    /// Writes to the real keychain of this computer: `cargo test keychain -- --ignored`
    #[test]
    #[ignore]
    fn keychain_roundtrip() {
        let id = "deepdive-selftest";
        save_to(false, id, "s3cret").unwrap();
        assert_eq!(load_from(false, id), Ok(Some("s3cret".to_string())));
        delete_from(false, id);
        assert_eq!(load_from(false, id), Ok(None));
    }
}
