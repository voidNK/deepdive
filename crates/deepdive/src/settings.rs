//! The logic behind the settings view (no drawing): parsing the text fields, the form state, finding ffprobe and
//! ffmpeg and the file dialogs on threads, and saving the config off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use deepdive_core::config::{Backend, Config, MailConfig, MailSecurity, PgConfig, SslMode, valid_tile_url};
use deepdive_core::extract::Tools;
use deepdive_core::i18n::Catalog;

use crate::connections::{
    ANTHROPIC_ACCOUNT, CHECK_TIMEOUT, Check, CheckError, Model, SMTP_ACCOUNT, anthropic_models, ollama_models,
    smtp_check,
};
use crate::secrets::Secrets;

use crate::picker::FolderPicker;
use crate::storage_move::{Target, sqlite_path};

/// Choices of the indexing interval: off, 1, 6, 12 and 24 hours.
pub const INTERVALS: [Option<u32>; 5] = [None, Some(1), Some(6), Some(12), Some(24)];
pub const META_WORKERS: std::ops::RangeInclusive<usize> = 1..=16;
pub const THUMB_WORKERS: std::ops::RangeInclusive<usize> = 1..=8;
pub const SSL_MODES: [SslMode; 3] = [SslMode::Disable, SslMode::Require, SslMode::VerifyFull];

type Notify = Arc<dyn Fn() + Send + Sync>;

/// A comma separated list of file extensions: lower case, without leading dot, without blanks and duplicates (first
/// occurrence wins).
pub fn parse_ext_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for ext in text.split(',') {
        let ext = ext.trim().trim_start_matches('.').trim().to_lowercase();
        if !ext.is_empty() && !out.contains(&ext) {
            out.push(ext);
        }
    }
    out
}

/// One exclude pattern per line; blank lines are dropped.
pub fn parse_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect()
}

/// A path field: empty means "not set" (search automatically).
pub fn parse_path(text: &str) -> Option<PathBuf> {
    let t = text.trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// A tile URL field: the trimmed text when it is a usable template, else `None` (not taken over).
pub fn parse_tile_url(text: &str) -> Option<String> {
    let t = text.trim();
    valid_tile_url(t).then(|| t.to_string())
}

/// The folder of the map tile cache.
pub fn tile_cache_dir(data_dir: &Path) -> PathBuf {
    crate::map::tile_cache_dir(data_dir)
}

/// Catalog key of the ffmpeg installation hint for this system.
pub fn install_hint_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "settings.install.windows"
    } else if cfg!(target_os = "macos") {
        "settings.install.macos"
    } else {
        "settings.install.linux"
    }
}

/// Catalog key of an SSL mode.
pub fn ssl_key(mode: SslMode) -> &'static str {
    match mode {
        SslMode::Disable => "storage.ssl.disable",
        SslMode::Require => "storage.ssl.require",
        SslMode::VerifyFull => "storage.ssl.verify_full",
    }
}

/// What a file dialog was opened for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickFor {
    Ffprobe,
    Ffmpeg,
    /// A folder for the SQLite file of the other store.
    SqliteFolder,
}

/// The tools found by [`Tools::detect`] (configured path, `PATH`, well-known folders).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToolsFound {
    pub ffprobe: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
}

/// How long the settings text fields stay quiet before what was typed is saved.
pub const SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Which kinds of text field have unsaved edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edited {
    pub indexing: bool,
    pub tools: bool,
    pub tile_url: bool,
    /// The text fields of the Connections page (never the password or key fields).
    pub connections: bool,
}

impl Edited {
    const NONE: Edited = Edited {
        indexing: false,
        tools: false,
        tile_url: false,
        connections: false,
    };
    pub const INDEXING: Edited = Edited {
        indexing: true,
        ..Edited::NONE
    };
    pub const TOOLS: Edited = Edited {
        tools: true,
        ..Edited::NONE
    };
    pub const TILE_URL: Edited = Edited {
        tile_url: true,
        ..Edited::NONE
    };
    pub const CONNECTIONS: Edited = Edited {
        connections: true,
        ..Edited::NONE
    };

    fn merge(self, other: Edited) -> Edited {
        Edited {
            indexing: self.indexing || other.indexing,
            tools: self.tools || other.tools,
            tile_url: self.tile_url || other.tile_url,
            connections: self.connections || other.connections,
        }
    }
}

/// Collects edits of the text fields and says when they are due: [`SAVE_DELAY`] after the last one (typing on
/// pushes the deadline out). Pure, so the clock is passed in.
#[derive(Debug, Default)]
pub struct SaveDebounce {
    pending: Edited,
    last: Option<std::time::Instant>,
}

impl SaveDebounce {
    /// A field of kind `what` changed at `now`.
    pub fn touch(&mut self, what: Edited, now: std::time::Instant) {
        self.pending = self.pending.merge(what);
        self.last = Some(now);
    }

    /// The edits that were quiet for [`SAVE_DELAY`] by `now`; they are no longer pending afterwards.
    pub fn take_due(&mut self, now: std::time::Instant) -> Option<Edited> {
        let last = self.last?;
        (now.saturating_duration_since(last) >= SAVE_DELAY)
            .then(|| self.take_now())
            .flatten()
    }

    /// Everything pending, at once (a field lost focus).
    pub fn take_now(&mut self) -> Option<Edited> {
        self.last.take()?;
        Some(std::mem::take(&mut self.pending))
    }

    /// How long until the pending edits are due; `None` when nothing is pending (nothing to wake up for).
    pub fn wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        let last = self.last?;
        Some(SAVE_DELAY.saturating_sub(now.saturating_duration_since(last)))
    }
}

/// The total size in bytes of the files below `path` (subfolders included). What cannot be read counts as nothing.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Text buffers of the settings view and the threads behind its buttons.
pub struct SettingsForm {
    pub image_exts: String,
    pub video_exts: String,
    pub excludes: String,
    pub ffprobe: String,
    pub ffmpeg: String,
    /// The other store: PostgreSQL (else a SQLite file).
    pub target_pg: bool,
    pub sqlite_path: String,
    pub pg_host: String,
    pub pg_port: String,
    pub pg_dbname: String,
    pub pg_user: String,
    /// Never written to the config; kept in the keychain once it worked.
    pub pg_password: String,
    pub pg_sslmode: SslMode,
    pub pg_schema: String,
    /// The tile URL as typed (taken over into the config only when valid).
    pub tile_url: String,
    /// The Connections page.
    pub connections: ConnectionsForm,
    /// Edits of the text fields that are not yet taken over.
    pub debounce: SaveDebounce,
    /// The last result of the tool search; `None` before the first one.
    pub tools: Option<ToolsFound>,
    tools_rx: Option<Receiver<ToolsFound>>,
    clear_rx: Option<Receiver<std::io::Result<()>>>,
    /// The last failure of clearing the tile cache, for display.
    pub clear_error: Option<String>,
    /// Size of the map tile cache on disk (statistics page); `None` until measured.
    pub cache_bytes: Option<u64>,
    cache_rx: Option<Receiver<u64>>,
    pick_tx: Sender<(PickFor, Option<PathBuf>)>,
    pick_rx: Receiver<(PickFor, Option<PathBuf>)>,
    picker: Arc<dyn FolderPicker>,
    /// A relative SQLite path is taken relative to this folder.
    data_dir: PathBuf,
    notify: Notify,
}

impl SettingsForm {
    pub fn new(cfg: &Config, data_dir: &Path, picker: Arc<dyn FolderPicker>, notify: Notify) -> SettingsForm {
        let (pick_tx, pick_rx) = channel();
        let pg = cfg.postgres.clone().unwrap_or_default();
        let path_text = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        // The other store is offered as the opposite of the current one.
        let other_sqlite = if cfg.backend == Backend::Sqlite {
            data_dir.join("deepdive-copy.sqlite")
        } else {
            sqlite_path(cfg, data_dir)
        };
        SettingsForm {
            image_exts: cfg.image_exts.join(", "),
            video_exts: cfg.video_exts.join(", "),
            excludes: cfg.exclude_dirs.join("\n"),
            ffprobe: path_text(&cfg.ffprobe_path),
            ffmpeg: path_text(&cfg.ffmpeg_path),
            target_pg: cfg.backend == Backend::Sqlite,
            sqlite_path: other_sqlite.display().to_string(),
            pg_host: pg.host,
            pg_port: pg.port.to_string(),
            pg_dbname: pg.dbname,
            pg_user: pg.user,
            pg_password: String::new(),
            pg_sslmode: pg.sslmode,
            pg_schema: pg.schema,
            tile_url: cfg.tile_url.clone(),
            connections: ConnectionsForm::new(cfg, notify.clone()),
            debounce: SaveDebounce::default(),
            tools: None,
            tools_rx: None,
            clear_rx: None,
            clear_error: None,
            cache_bytes: None,
            cache_rx: None,
            pick_tx,
            pick_rx,
            picker,
            data_dir: data_dir.to_path_buf(),
            notify,
        }
    }

    pub fn set_picker(&mut self, picker: Arc<dyn FolderPicker>) {
        self.picker = picker;
    }

    /// Looks for ffprobe and ffmpeg on a thread (it checks files on disk).
    pub fn detect_tools(&mut self, cfg: &Config) {
        let (tx, rx) = channel();
        let (cfg, notify) = (cfg.clone(), self.notify.clone());
        let spawned = std::thread::Builder::new().name("detect-tools".into()).spawn(move || {
            let tools = Tools::detect(&cfg);
            let _ = tx.send(ToolsFound {
                ffprobe: tools.ffprobe,
                ffmpeg: tools.ffmpeg,
            });
            notify();
        });
        match spawned {
            Ok(_) => self.tools_rx = Some(rx),
            Err(e) => log::error!("cannot start the tool search: {e}"),
        }
    }

    /// Deletes the tile cache folder on a thread (it can hold thousands of files).
    pub fn clear_tile_cache(&mut self) {
        if self.clear_rx.is_some() {
            return;
        }
        self.clear_error = None;
        let (tx, rx) = channel();
        let (dir, notify) = (tile_cache_dir(&self.data_dir), self.notify.clone());
        let spawned = std::thread::Builder::new().name("clear-tiles".into()).spawn(move || {
            let result = crate::map::tiles::clear_cache(&dir);
            if let Err(e) = &result {
                log::error!("cannot clear the tile cache: {e}");
            }
            let _ = tx.send(result);
            notify();
        });
        match spawned {
            Ok(_) => self.clear_rx = Some(rx),
            Err(e) => log::error!("cannot start clearing the tile cache: {e}"),
        }
    }

    /// Measures the tile cache on a thread (it can hold thousands of files); the size shows up in `cache_bytes`.
    pub fn measure_cache(&mut self) {
        if self.cache_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let (dir, notify) = (tile_cache_dir(&self.data_dir), self.notify.clone());
        let spawned = std::thread::Builder::new().name("measure-tiles".into()).spawn(move || {
            let _ = tx.send(dir_size(&dir));
            notify();
        });
        match spawned {
            Ok(_) => self.cache_rx = Some(rx),
            Err(e) => log::error!("cannot start measuring the tile cache: {e}"),
        }
    }

    pub fn measuring_cache(&self) -> bool {
        self.cache_rx.is_some()
    }

    pub fn clearing(&self) -> bool {
        self.clear_rx.is_some()
    }

    pub fn detecting(&self) -> bool {
        self.tools_rx.is_some()
    }

    /// Opens a file or folder dialog on a thread; the answer comes back through [`SettingsForm::poll`].
    pub fn pick(&self, what: PickFor) {
        let (picker, tx, notify) = (self.picker.clone(), self.pick_tx.clone(), self.notify.clone());
        let spawned = std::thread::Builder::new().name("pick".into()).spawn(move || {
            let path = match what {
                PickFor::SqliteFolder => picker.pick_folder(),
                PickFor::Ffprobe | PickFor::Ffmpeg => picker.pick_file(),
            };
            let _ = tx.send((what, path));
            notify();
        });
        if let Err(e) = spawned {
            log::error!("cannot open the file dialog: {e}");
        }
    }

    /// Collects the tool search and the chosen paths (cancelled dialogs are left out). Never blocks.
    pub fn poll(&mut self) -> Vec<(PickFor, PathBuf)> {
        self.connections.poll();
        if let Some(rx) = &self.tools_rx {
            match rx.try_recv() {
                Ok(found) => {
                    self.tools = Some(found);
                    self.tools_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.tools_rx = None,
            }
        }
        if let Some(rx) = &self.cache_rx {
            match rx.try_recv() {
                Ok(bytes) => {
                    self.cache_bytes = Some(bytes);
                    self.cache_rx = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.cache_rx = None,
            }
        }
        if let Some(rx) = &self.clear_rx {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {}
                Ok(Err(e)) => {
                    self.clear_error = Some(e.to_string());
                    self.clear_rx = None;
                }
                _ => self.clear_rx = None,
            }
        }
        let picked: Vec<_> = self
            .pick_rx
            .try_iter()
            .filter_map(|(what, path)| path.map(|p| (what, p)))
            .collect();
        for (what, path) in &picked {
            if *what == PickFor::SqliteFolder {
                self.sqlite_path = path.join("deepdive.sqlite").display().to_string();
            }
        }
        picked
    }

    /// The other store as entered; `Err` names the catalog key of the field that is wrong.
    pub fn target(&self) -> Result<Target, &'static str> {
        if !self.target_pg {
            return parse_path(&self.sqlite_path)
                .map(|p| Target::Sqlite(self.data_dir.join(p)))
                .ok_or("storage.err.path_missing");
        }
        let port = self
            .pg_port
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or("storage.err.port")?;
        let pg = PgConfig {
            host: self.pg_host.trim().to_string(),
            port,
            dbname: self.pg_dbname.trim().to_string(),
            user: self.pg_user.trim().to_string(),
            sslmode: self.pg_sslmode,
            schema: self.pg_schema.trim().to_string(),
        };
        if pg.host.is_empty() || pg.dbname.is_empty() || pg.user.is_empty() || pg.schema.is_empty() {
            return Err("storage.err.fields_missing");
        }
        Ok(Target::Postgres {
            pg,
            password: self.pg_password.clone(),
        })
    }
}

// ---- connections form ------------------------------------------------------------------------------------------

/// Choices of the SMTP encryption, in the order shown.
pub const MAIL_SECURITIES: [MailSecurity; 3] = [MailSecurity::StartTls, MailSecurity::Tls, MailSecurity::None];

/// Catalog key of an SMTP encryption choice.
pub fn security_key(security: MailSecurity) -> &'static str {
    match security {
        MailSecurity::StartTls => "conn.mail.starttls",
        MailSecurity::Tls => "conn.mail.tls",
        MailSecurity::None => "conn.mail.none",
    }
}

/// The Ollama address field: `http://` or `https://` with a host, without user name or password (they would end up
/// in `config.json`), query, fragment or blanks; the trimmed text without trailing `/`, else `None` (not taken over,
/// no check).
pub fn parse_ollama_url(text: &str) -> Option<String> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let scheme = ["http://", "https://"].into_iter().find(|s| lower.starts_with(s))?;
    let authority = t[scheme.len()..].split('/').next().unwrap_or("");
    let host = if authority.starts_with('[') {
        // IPv6 literal: up to the closing bracket
        authority
            .split_inclusive(']')
            .next()
            .filter(|h| h.len() > 2 && h.ends_with(']'))
    } else {
        authority.split(':').next()
    };
    if host.is_none_or(str::is_empty)
        || authority.contains('@')
        || t.contains(['?', '#'])
        || t.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(t.trim_end_matches('/').to_string())
}

/// A port field: 1 to 65535.
pub fn parse_port(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok().filter(|p| *p > 0)
}

/// A typed or pasted password or key without the blanks around it; `None` when nothing is left.
pub fn clean_secret(text: &str) -> Option<String> {
    let t = text.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The saved model is not among the models the last check fetched (`None`: not checked yet, so unknown).
pub fn model_missing(saved: &str, models: Option<&[Model]>) -> bool {
    models.is_some_and(|list| !saved.is_empty() && !list.iter().any(|m| m.id == saved))
}

/// Which secret of the Connections page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretKind {
    Smtp,
    Anthropic,
}

impl SecretKind {
    pub fn account(self) -> &'static str {
        match self {
            SecretKind::Smtp => SMTP_ACCOUNT,
            SecretKind::Anthropic => ANTHROPIC_ACCOUNT,
        }
    }
}

/// What the keychain holds for an account (never the secret itself).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretStatus {
    /// Not read yet.
    Unknown,
    Stored,
    Missing,
    /// The keychain cannot be used; the reason as it said it.
    Unavailable(String),
    /// Deleting did not take: the secret is still in the keychain.
    NotRemoved,
}

/// One secret of the page: its status and the hidden field it is typed into.
pub struct SecretSlot {
    pub status: SecretStatus,
    /// "Ersetzen" was clicked: the field is shown although a secret is stored.
    pub replacing: bool,
    /// What is typed; emptied as soon as it went to the keychain (or could not).
    pub input: String,
    rx: Option<Receiver<SecretStatus>>,
}

impl SecretSlot {
    fn new() -> SecretSlot {
        SecretSlot {
            status: SecretStatus::Unknown,
            replacing: false,
            input: String::new(),
            rx: None,
        }
    }
}

/// Why a check has no positive result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing is stored in the keychain for this secret.
    NoSecret(SecretKind),
    /// The keychain could not be read.
    Keychain(String),
    Check(CheckError),
}

/// The localized text of a failed check. Never holds a secret: [`CheckError`] texts are free of them.
pub fn failure_text(cat: &Catalog, failure: &Failure) -> String {
    match failure {
        Failure::NoSecret(SecretKind::Smtp) => cat.tr("conn.err.no_password").to_string(),
        Failure::NoSecret(SecretKind::Anthropic) => cat.tr("conn.err.no_key").to_string(),
        Failure::Keychain(e) => cat.trf("conn.err.keychain", &[("error", e)]),
        Failure::Check(e) => match e {
            CheckError::Timeout => cat.tr("conn.err.timeout").to_string(),
            CheckError::Network(d) => cat.trf("conn.err.network", &[("error", d)]),
            CheckError::Auth => cat.tr("conn.err.auth").to_string(),
            CheckError::Forbidden => cat.tr("conn.err.forbidden").to_string(),
            CheckError::Tls(d) => cat.trf("conn.err.tls", &[("error", d)]),
            CheckError::Other(d) => cat.trf("conn.err.other", &[("error", d)]),
        },
    }
}

impl From<CheckError> for Failure {
    fn from(e: CheckError) -> Failure {
        Failure::Check(e)
    }
}

/// One "Verbindung prüfen" of the page: the running check and the last result (the number of models found).
#[derive(Default)]
pub struct CheckSlot {
    check: Option<Check<Failure>>,
    pub result: Option<Result<usize, Failure>>,
}

impl CheckSlot {
    pub fn running(&self) -> bool {
        self.check.as_ref().is_some_and(Check::running)
    }

    fn start(&mut self, job: impl FnOnce() -> Result<Vec<Model>, Failure> + Send + 'static, notify: &Notify) {
        self.result = None;
        self.check = Some(Check::start_with(job, notify.clone()));
    }

    /// The outcome of a check that just ended (handed out once); it is also kept as `result`.
    fn poll(&mut self) -> Option<Result<Vec<Model>, Failure>> {
        let result = self.check.as_mut()?.poll()?;
        self.check = None;
        self.result = Some(result.as_ref().map(Vec::len).map_err(Clone::clone));
        Some(result)
    }
}

/// Text buffers, secrets and checks of the Connections page. Network only through the `start_*_check` methods.
pub struct ConnectionsForm {
    pub mail_host: String,
    pub mail_port: String,
    pub mail_user: String,
    pub mail_from_address: String,
    pub mail_from_name: String,
    /// The Ollama address as typed (taken over into the config only when valid).
    pub ollama_url: String,
    pub smtp: SecretSlot,
    pub anthropic: SecretSlot,
    pub mail_check: CheckSlot,
    pub ollama_check: CheckSlot,
    pub anthropic_check: CheckSlot,
    /// The models of the last successful check; `None` before it.
    pub ollama_models: Option<Vec<Model>>,
    pub anthropic_models: Option<Vec<Model>>,
    notify: Notify,
}

impl ConnectionsForm {
    pub fn new(cfg: &Config, notify: Notify) -> ConnectionsForm {
        ConnectionsForm {
            mail_host: cfg.mail.host.clone(),
            mail_port: cfg.mail.port.to_string(),
            mail_user: cfg.mail.user.clone(),
            mail_from_address: cfg.mail.from_address.clone(),
            mail_from_name: cfg.mail.from_name.clone(),
            ollama_url: cfg.ollama.url.clone(),
            smtp: SecretSlot::new(),
            anthropic: SecretSlot::new(),
            mail_check: CheckSlot::default(),
            ollama_check: CheckSlot::default(),
            anthropic_check: CheckSlot::default(),
            ollama_models: None,
            anthropic_models: None,
            notify,
        }
    }

    pub fn secret(&mut self, kind: SecretKind) -> &mut SecretSlot {
        match kind {
            SecretKind::Smtp => &mut self.smtp,
            SecretKind::Anthropic => &mut self.anthropic,
        }
    }

    /// Takes the valid text fields over into `cfg`; true when something changed.
    pub fn apply(&mut self, cfg: &mut Config) -> bool {
        let before = (cfg.mail.clone(), cfg.ollama.url.clone());
        cfg.mail.host = self.mail_host.trim().to_string();
        if let Some(port) = parse_port(&self.mail_port) {
            cfg.mail.port = port;
        }
        cfg.mail.user = self.mail_user.trim().to_string();
        cfg.mail.from_address = self.mail_from_address.trim().to_string();
        cfg.mail.from_name = self.mail_from_name.trim().to_string();
        let new_url = parse_ollama_url(&self.ollama_url);
        if let Some(url) = &new_url {
            if *url != cfg.ollama.url {
                // the models and the verdict belong to the old address
                self.ollama_models = None;
                self.ollama_check = CheckSlot::default();
            }
            cfg.ollama.url = url.clone();
        }
        before != (cfg.mail.clone(), cfg.ollama.url.clone())
    }

    /// Shows the fields as taken over (a field was left); invalid ones stay as typed, so they stay marked.
    pub fn tidy(&mut self, cfg: &Config) {
        self.mail_host = cfg.mail.host.clone();
        self.mail_user = cfg.mail.user.clone();
        self.mail_from_address = cfg.mail.from_address.clone();
        self.mail_from_name = cfg.mail.from_name.clone();
        if parse_port(&self.mail_port).is_some() {
            self.mail_port = cfg.mail.port.to_string();
        }
        if parse_ollama_url(&self.ollama_url).is_some() {
            self.ollama_url = cfg.ollama.url.clone();
        }
    }

    /// The page is left: a keychain that was not usable is asked again the next time it is opened (a locked keychain
    /// may have been unlocked since).
    pub fn forget_unavailable(&mut self) {
        for kind in [SecretKind::Smtp, SecretKind::Anthropic] {
            let slot = self.secret(kind);
            if slot.rx.is_none() && matches!(slot.status, SecretStatus::Unavailable(_) | SecretStatus::NotRemoved) {
                slot.status = SecretStatus::Unknown;
            }
        }
    }

    /// Asks the keychain on a thread whether the secrets are stored (it may wait for the user, e.g. on macOS).
    /// Only once: afterwards the status follows what this page does.
    pub fn load_secrets(&mut self, secrets: &Arc<dyn Secrets>) {
        for kind in [SecretKind::Smtp, SecretKind::Anthropic] {
            let notify = self.notify.clone();
            let slot = self.secret(kind);
            if slot.status != SecretStatus::Unknown || slot.rx.is_some() {
                continue;
            }
            let (tx, rx) = channel();
            let secrets = secrets.clone();
            let spawned = std::thread::Builder::new().name("keychain".into()).spawn(move || {
                // only the status crosses the channel, never the secret
                let status = match secrets.load(kind.account()) {
                    Ok(Some(_)) => SecretStatus::Stored,
                    Ok(None) => SecretStatus::Missing,
                    Err(e) => SecretStatus::Unavailable(e),
                };
                let _ = tx.send(status);
                notify();
            });
            match spawned {
                Ok(_) => slot.rx = Some(rx),
                Err(e) => slot.status = SecretStatus::Unavailable(e.to_string()),
            }
        }
    }

    /// The field of `kind` was left: a typed secret (blanks around it removed) goes to the keychain, the field is
    /// emptied either way. A failing keychain is shown and nothing is kept elsewhere.
    pub fn store_secret(&mut self, kind: SecretKind, secrets: &dyn Secrets) {
        let slot = self.secret(kind);
        slot.rx = None; // an answer of the first look must not undo this
        let typed = std::mem::take(&mut slot.input);
        let Some(secret) = clean_secret(&typed) else {
            slot.replacing = false;
            return;
        };
        slot.status = match secrets.save(kind.account(), &secret) {
            Ok(()) => SecretStatus::Stored,
            Err(e) => {
                log::warn!("cannot save the {} secret in the keychain: {e}", kind.account());
                SecretStatus::Unavailable(e)
            }
        };
        slot.replacing = false;
    }

    /// "Entfernen": the secret leaves the keychain. The keychain is asked again afterwards (deleting reports no
    /// error): only a secret that is really gone counts as removed.
    pub fn remove_secret(&mut self, kind: SecretKind, secrets: &dyn Secrets) {
        secrets.delete(kind.account());
        let status = match secrets.load(kind.account()) {
            Ok(None) => SecretStatus::Missing,
            Ok(Some(_)) => {
                log::warn!(
                    "the {} secret is still in the keychain after deleting it",
                    kind.account()
                );
                SecretStatus::NotRemoved
            }
            Err(e) => SecretStatus::Unavailable(e),
        };
        let slot = self.secret(kind);
        slot.rx = None;
        slot.status = status;
        slot.replacing = false;
        slot.input.clear();
    }

    /// "Verbindung prüfen" of the mail block: on a thread, read the stored password, log in and log out.
    pub fn start_mail_check(&mut self, mail: &MailConfig, secrets: &Arc<dyn Secrets>) {
        if self.mail_check.running() {
            return;
        }
        let (mail, secrets) = (mail.clone(), secrets.clone());
        self.mail_check.start(
            move || {
                let password = secret_for_check(SecretKind::Smtp, secrets.as_ref())?;
                smtp_check(&mail, &password, CHECK_TIMEOUT)?;
                Ok(Vec::new())
            },
            &self.notify,
        );
    }

    /// "Verbindung prüfen" of the Ollama block; an invalid address starts nothing.
    pub fn start_ollama_check(&mut self, url: &str) {
        if self.ollama_check.running() {
            return;
        }
        let Some(url) = parse_ollama_url(url) else { return };
        self.ollama_check
            .start(move || Ok(ollama_models(&url, CHECK_TIMEOUT)?), &self.notify);
    }

    /// "Verbindung prüfen" of the Anthropic block, against the API at `base`; the key is read on the thread.
    pub fn start_anthropic_check(&mut self, base: &str, secrets: &Arc<dyn Secrets>) {
        if self.anthropic_check.running() {
            return;
        }
        let (base, secrets) = (base.to_string(), secrets.clone());
        self.anthropic_check.start(
            move || {
                let key = secret_for_check(SecretKind::Anthropic, secrets.as_ref())?;
                Ok(anthropic_models(&base, &key, CHECK_TIMEOUT)?)
            },
            &self.notify,
        );
    }

    /// A check that ended on the keychain also tells the status of its secret.
    fn note_keychain(&mut self, kind: SecretKind, failure: Failure) {
        let status = match failure {
            Failure::NoSecret(_) => SecretStatus::Missing,
            Failure::Keychain(e) => SecretStatus::Unavailable(e),
            _ => return,
        };
        let slot = self.secret(kind);
        if !slot.replacing {
            slot.rx = None;
            slot.status = status;
        }
    }

    /// Collects keychain answers and finished checks. Never blocks.
    pub fn poll(&mut self) {
        for slot in [&mut self.smtp, &mut self.anthropic] {
            if let Some(rx) = &slot.rx {
                match rx.try_recv() {
                    Ok(status) => {
                        slot.status = status;
                        slot.rx = None;
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => {
                        slot.status = SecretStatus::Unavailable("the keychain did not answer".into());
                        slot.rx = None;
                    }
                }
            }
        }
        if let Some(Err(failure)) = self.mail_check.poll() {
            self.note_keychain(SecretKind::Smtp, failure);
        }
        if let Some(Ok(models)) = self.ollama_check.poll() {
            self.ollama_models = Some(models);
        }
        match self.anthropic_check.poll() {
            Some(Ok(models)) => self.anthropic_models = Some(models),
            Some(Err(failure)) => self.note_keychain(SecretKind::Anthropic, failure),
            None => {}
        }
    }
}

/// The stored secret of `kind` for a check, read on the check's thread (the keychain may wait for the user).
fn secret_for_check(kind: SecretKind, secrets: &dyn Secrets) -> Result<String, Failure> {
    match secrets.load(kind.account()) {
        Ok(Some(secret)) => Ok(secret),
        Ok(None) => Err(Failure::NoSecret(kind)),
        Err(e) => Err(Failure::Keychain(e)),
    }
}

/// The temporary file of the exit save (`config.json.exit.tmp`): the saver thread may still be writing the normal one.
fn exit_tmp_name(path: &Path) -> String {
    format!("{}.exit.tmp", path.file_name().unwrap_or_default().to_string_lossy())
}

/// Writes the config on one thread; when several saves wait, only the newest is written (so an older state can
/// never overwrite a newer one).
pub struct ConfigSaver {
    tx: Option<Sender<Config>>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
    /// A save was asked for in this session.
    requested: std::sync::atomic::AtomicBool,
}

impl ConfigSaver {
    pub fn new(path: PathBuf) -> ConfigSaver {
        let (tx, rx) = channel::<Config>();
        let target = path.clone();
        let spawned = std::thread::Builder::new().name("config-save".into()).spawn(move || {
            while let Ok(mut cfg) = rx.recv() {
                if let Some(newer) = rx.try_iter().last() {
                    cfg = newer;
                }
                if let Err(e) = cfg.save(&target) {
                    log::error!("cannot save the config: {e:#}");
                }
            }
        });
        let thread = spawned
            .map_err(|e| log::error!("cannot start the config thread: {e}"))
            .ok();
        ConfigSaver {
            tx: Some(tx),
            thread,
            path,
            requested: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn save(&self, cfg: &Config) {
        self.requested.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(tx) = &self.tx {
            let _ = tx.send(cfg.clone());
        }
    }

    /// At exit (the window is gone, blocking is fine): lets the thread write what waits, for at most `wait`, then
    /// writes `cfg` (the newest state) itself, so the last change is never lost with the killed thread. Nothing is
    /// written when no save was asked for in this session. Later saves are dropped.
    pub fn shutdown(&mut self, cfg: &Config, wait: std::time::Duration) {
        self.tx = None; // the thread ends once the queue is empty
        let start = std::time::Instant::now();
        if let Some(thread) = self.thread.take() {
            while !thread.is_finished() && start.elapsed() < wait {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if thread.is_finished() {
                let _ = thread.join();
            } else {
                log::warn!("the config thread did not end in time");
            }
        }
        if self.requested.swap(false, std::sync::atomic::Ordering::Relaxed)
            && let Err(e) = cfg.save_via(&self.path, &exit_tmp_name(&self.path))
        {
            log::error!("cannot save the config at exit: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picker::FixedPicker;
    use std::time::{Duration, Instant};

    #[test]
    fn ext_list_is_normalized() {
        assert_eq!(parse_ext_list(" JPG, .png,jpg "), ["jpg", "png"]);
        assert!(parse_ext_list(" , ").is_empty());
    }

    #[test]
    fn tile_url_field_takes_only_valid_templates() {
        assert_eq!(
            parse_tile_url(" https://t.example.org/{z}/{x}/{y}.png ").as_deref(),
            Some("https://t.example.org/{z}/{x}/{y}.png")
        );
        assert_eq!(parse_tile_url("ftp://t/{z}/{x}/{y}"), None);
        assert_eq!(parse_tile_url("https://t/{z}/{x}"), None);
    }

    #[test]
    fn dir_size_sums_files_recursively() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), [0u8; 10]).unwrap();
        std::fs::create_dir_all(dir.path().join("x/y")).unwrap();
        std::fs::write(dir.path().join("x/b"), [0u8; 100]).unwrap();
        std::fs::write(dir.path().join("x/y/c"), [0u8; 1000]).unwrap();
        assert_eq!(dir_size(dir.path()), 1110);
        assert_eq!(dir_size(&dir.path().join("missing")), 0);
    }

    #[test]
    fn clearing_the_tile_cache_runs_on_a_thread() {
        let dir = tempfile::tempdir().unwrap();
        let tiles = tile_cache_dir(dir.path());
        std::fs::create_dir_all(tiles.join("3/1")).unwrap();
        std::fs::write(tiles.join("3/1/2.png"), b"x").unwrap();
        let mut f = SettingsForm::new(
            &Config::default(),
            dir.path(),
            Arc::new(FixedPicker::default()),
            Arc::new(|| {}),
        );
        f.clear_tile_cache();
        let start = Instant::now();
        while f.clearing() {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!tiles.exists());
        // a missing folder is fine
        f.clear_tile_cache();
        while f.clearing() {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn failed_cache_clearing_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // a file where the folder should be: removing it as a folder fails
        std::fs::write(tile_cache_dir(dir.path()), b"x").unwrap();
        let mut f = SettingsForm::new(
            &Config::default(),
            dir.path(),
            Arc::new(FixedPicker::default()),
            Arc::new(|| {}),
        );
        f.clear_tile_cache();
        let start = Instant::now();
        while f.clearing() {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(f.clear_error.is_some());
    }

    #[test]
    fn exclude_lines_and_paths() {
        assert_eq!(parse_lines(" @eaDir \n\n#recycle\r\n"), ["@eaDir", "#recycle"]);
        assert_eq!(parse_path("  "), None);
        assert_eq!(parse_path(" /usr/bin/ffmpeg "), Some(PathBuf::from("/usr/bin/ffmpeg")));
    }

    fn form(picker: FixedPicker) -> SettingsForm {
        SettingsForm::new(&Config::default(), Path::new("data"), Arc::new(picker), Arc::new(|| {}))
    }

    #[test]
    fn relative_sqlite_path_is_taken_relative_to_the_data_dir() {
        let mut f = form(FixedPicker::default());
        f.target_pg = false;
        f.sqlite_path = "neu.sqlite".into();
        match f.target().unwrap() {
            Target::Sqlite(p) => assert_eq!(p, Path::new("data").join("neu.sqlite")),
            Target::Postgres { .. } => panic!("sqlite expected"),
        }
    }

    #[test]
    fn target_checks_the_fields() {
        let mut f = form(FixedPicker::default());
        assert!(f.target_pg, "with SQLite in use, PostgreSQL is offered");
        f.pg_port = "abc".into();
        assert_eq!(f.target().unwrap_err(), "storage.err.port");
        f.pg_port = "5433".into();
        f.pg_host = " ".into();
        assert_eq!(f.target().unwrap_err(), "storage.err.fields_missing");
        f.pg_host = "nas".into();
        f.pg_password = "pw".into();
        match f.target().unwrap() {
            Target::Postgres { pg, password } => {
                assert_eq!((pg.host.as_str(), pg.port, password.as_str()), ("nas", 5433, "pw"))
            }
            Target::Sqlite(_) => panic!("postgres expected"),
        }
        f.target_pg = false;
        assert!(matches!(f.target().unwrap(), Target::Sqlite(_)));
    }

    #[test]
    fn picked_folder_becomes_the_sqlite_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut f = form(FixedPicker::folder(dir.path()));
        f.pick(PickFor::SqliteFolder);
        let start = Instant::now();
        let picked = loop {
            let p = f.poll();
            if !p.is_empty() {
                break p;
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(picked, [(PickFor::SqliteFolder, dir.path().to_path_buf())]);
        assert_eq!(PathBuf::from(&f.sqlite_path), dir.path().join("deepdive.sqlite"));
    }

    #[test]
    fn tools_are_detected_on_a_thread() {
        let mut f = form(FixedPicker::default());
        let cfg = Config {
            ffprobe_path: Some(std::env::current_exe().unwrap()),
            ..Config::default()
        };
        f.detect_tools(&cfg);
        assert!(f.detecting());
        let start = Instant::now();
        while f.detecting() {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            f.tools.as_ref().unwrap().ffprobe,
            cfg.ffprobe_path,
            "a configured file is taken"
        );
    }

    #[test]
    fn config_saver_writes_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let saver = ConfigSaver::new(path.clone());
        for workers in 1..=5 {
            saver.save(&Config {
                meta_workers: workers,
                ..Config::default()
            });
        }
        let start = Instant::now();
        while Config::load(&path).map(|c| c.meta_workers).ok() != Some(5) {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn shutdown_writes_the_last_change_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut saver = ConfigSaver::new(path.clone());
        let newest = Config {
            meta_workers: 7,
            ..Config::default()
        };
        saver.save(&Config::default());
        saver.save(&newest);
        saver.shutdown(&newest, Duration::from_secs(5));
        assert_eq!(
            Config::load(&path).unwrap().meta_workers,
            7,
            "written when shutdown returns"
        );
        // nothing asked for: nothing is written (a config that failed to load is not replaced by the defaults)
        let untouched = dir.path().join("untouched.json");
        let mut saver = ConfigSaver::new(untouched.clone());
        saver.shutdown(&newest, Duration::from_secs(5));
        assert!(!untouched.exists());
    }

    #[test]
    fn the_exit_save_has_its_own_tmp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        // a writer that is stuck on config.json.tmp (here the name is taken by a folder, so the thread cannot write)
        std::fs::create_dir(dir.path().join("config.json.tmp")).unwrap();
        let mut saver = ConfigSaver::new(path.clone());
        saver.save(&Config::default());
        std::thread::sleep(Duration::from_millis(100));
        let newest = Config {
            meta_workers: 9,
            ..Config::default()
        };
        saver.shutdown(&newest, Duration::from_secs(5));
        assert_eq!(
            Config::load(&path).unwrap().meta_workers,
            9,
            "the exit save does not use config.json.tmp"
        );
        assert!(!dir.path().join("config.json.exit.tmp").exists());
    }

    #[test]
    fn debounce_fires_500ms_after_the_last_change() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut d = SaveDebounce::default();
        assert_eq!(d.wait(t0), None, "nothing pending, nothing to wake for");
        d.touch(Edited::INDEXING, t0);
        assert_eq!(d.take_due(t0 + ms(499)), None);
        assert_eq!(d.wait(t0 + ms(100)), Some(ms(400)));
        // typing on pushes the deadline out
        d.touch(Edited::TOOLS, t0 + ms(400));
        assert_eq!(d.take_due(t0 + ms(899)), None);
        let due = d.take_due(t0 + ms(900)).expect("500 ms of quiet");
        assert!(
            due.indexing && due.tools && !due.tile_url,
            "both kinds are saved: {due:?}"
        );
        assert_eq!(d.take_due(t0 + ms(2000)), None, "once");
        assert_eq!(d.wait(t0 + ms(2000)), None);
        // leaving a field saves at once
        d.touch(Edited::TILE_URL, t0);
        assert!(d.take_now().is_some_and(|e| e.tile_url));
        assert_eq!(d.take_now(), None);
        d.touch(Edited::CONNECTIONS, t0);
        assert!(d.take_now().is_some_and(|e| e.connections && !e.tile_url));
    }

    // ---- connections ----------------------------------------------------------------------------------------

    use crate::connections::test_servers::HttpServer;
    use crate::secrets::{Memory, Secrets};
    use deepdive_core::config::MailSecurity;
    use deepdive_core::i18n::{Catalog, Lang};

    const KEY: &str = "sk-ant-TEST-SECRET-KEY-0123";

    fn connections(cfg: &Config) -> ConnectionsForm {
        ConnectionsForm::new(cfg, Arc::new(|| {}))
    }

    /// Polls until the running check of `slot` has a result.
    fn finish(f: &mut ConnectionsForm, slot: fn(&ConnectionsForm) -> &CheckSlot) {
        let start = Instant::now();
        while slot(f).running() {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(15), "check never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn ollama_url_takes_only_http_without_query_or_fragment() {
        assert_eq!(
            parse_ollama_url(" http://localhost:11434/ ").as_deref(),
            Some("http://localhost:11434")
        );
        assert_eq!(
            parse_ollama_url("https://nas.local/ollama").as_deref(),
            Some("https://nas.local/ollama")
        );
        assert_eq!(
            parse_ollama_url("HTTP://nas:11434").as_deref(),
            Some("HTTP://nas:11434")
        );
        assert_eq!(
            parse_ollama_url("http://[::1]:11434").as_deref(),
            Some("http://[::1]:11434")
        );
        for bad in [
            "http://user:pw@nas:11434",
            "http://user@nas",
            "https://:secret@nas/",
            "http://:11434",
            "http://[]:11434",
            "",
            "localhost:11434",
            "ftp://nas:11434",
            "file:///etc/passwd",
            "http://",
            "http:///x",
            "http://nas:11434/?x=1",
            "http://nas:11434/#top",
            "http://nas 11434",
        ] {
            assert_eq!(parse_ollama_url(bad), None, "{bad}");
        }
    }

    #[test]
    fn port_and_secret_fields() {
        assert_eq!(parse_port(" 465 "), Some(465));
        assert_eq!(parse_port("0"), None);
        assert_eq!(parse_port("70000"), None);
        assert_eq!(parse_port("abc"), None);
        assert_eq!(clean_secret("  pw 1\t\n").as_deref(), Some("pw 1"), "pasted blanks go");
        assert_eq!(clean_secret(" \t "), None);
    }

    #[test]
    fn every_check_error_has_its_own_text() {
        for lang in [Lang::En, Lang::De] {
            let cat = Catalog::load(lang);
            let errors = [
                Failure::Check(CheckError::Timeout),
                Failure::Check(CheckError::Network("refused".into())),
                Failure::Check(CheckError::Auth),
                Failure::Check(CheckError::Forbidden),
                Failure::Check(CheckError::Tls("invalid peer certificate: UnknownIssuer".into())),
                Failure::Check(CheckError::Other("the server answered HTTP 500".into())),
                Failure::NoSecret(SecretKind::Smtp),
                Failure::NoSecret(SecretKind::Anthropic),
                Failure::Keychain("no secret service".into()),
            ];
            let texts: Vec<String> = errors.iter().map(|e| failure_text(&cat, e)).collect();
            for (i, t) in texts.iter().enumerate() {
                assert!(!t.contains('{') && !t.is_empty(), "{t}");
                assert!(texts[..i].iter().all(|o| o != t), "two errors read the same: {t}");
            }
            assert!(texts[1].contains("refused") && texts[8].contains("no secret service"));
        }
        let tls = failure_text(&Catalog::load(Lang::En), &Failure::Check(CheckError::Tls("x".into())));
        assert!(tls.contains("certificate") && tls.contains("self-signed"), "{tls}");
        let tls = failure_text(&Catalog::load(Lang::De), &Failure::Check(CheckError::Tls("x".into())));
        assert!(tls.contains("Zertifikat"), "{tls}");
    }

    #[test]
    fn missing_model_is_marked_only_against_a_fetched_list() {
        let list = vec![Model {
            id: "llava:13b".into(),
            name: "llava:13b".into(),
        }];
        assert!(model_missing("llava:7b", Some(list.as_slice())));
        assert!(!model_missing("llava:13b", Some(list.as_slice())));
        assert!(
            !model_missing("", Some(list.as_slice())),
            "nothing chosen is not missing"
        );
        assert!(!model_missing("llava:7b", None), "not checked yet: unknown");
    }

    #[test]
    fn connection_fields_are_taken_only_when_valid() {
        let mut cfg = Config::default();
        let mut f = connections(&cfg);
        assert_eq!(f.mail_port, "587");
        assert_eq!(f.ollama_url, "http://localhost:11434");
        f.mail_host = " mail.example.org ".into();
        f.mail_port = "465x".into();
        f.mail_user = " me ".into();
        f.ollama_url = "http://nas:11434/?q".into();
        assert!(f.apply(&mut cfg), "the host changed");
        assert_eq!(
            (cfg.mail.host.as_str(), cfg.mail.user.as_str()),
            ("mail.example.org", "me")
        );
        assert_eq!(cfg.mail.port, 587, "an invalid port is not taken");
        assert_eq!(
            cfg.ollama.url, "http://localhost:11434",
            "an invalid address is not taken"
        );
        assert!(!f.apply(&mut cfg), "nothing new");
        f.mail_port = "465".into();
        f.ollama_url = "http://nas:11434/".into();
        assert!(f.apply(&mut cfg));
        assert_eq!((cfg.mail.port, cfg.ollama.url.as_str()), (465, "http://nas:11434"));
        f.tidy(&cfg);
        assert_eq!(
            (f.mail_host.as_str(), f.ollama_url.as_str()),
            ("mail.example.org", "http://nas:11434")
        );
    }

    #[test]
    fn secrets_go_to_the_keychain_trimmed_and_the_field_is_cleared() {
        let memory: Arc<dyn Secrets> = Arc::new(Memory::default());
        let mut f = connections(&Config::default());
        f.load_secrets(&memory);
        let start = Instant::now();
        while f.anthropic.status == SecretStatus::Unknown || f.smtp.status == SecretStatus::Unknown {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.anthropic.status, SecretStatus::Missing);
        f.anthropic.input = format!("  {KEY}\n");
        f.store_secret(SecretKind::Anthropic, memory.as_ref());
        assert_eq!(memory.load(ANTHROPIC_ACCOUNT), Ok(Some(KEY.to_string())));
        assert!(f.anthropic.input.is_empty(), "the typed key is not kept");
        assert_eq!(f.anthropic.status, SecretStatus::Stored);
        // blanks only: nothing is stored, the stored key stays
        f.anthropic.input = "   ".into();
        f.store_secret(SecretKind::Anthropic, memory.as_ref());
        assert_eq!(memory.load(ANTHROPIC_ACCOUNT), Ok(Some(KEY.to_string())));
        f.remove_secret(SecretKind::Anthropic, memory.as_ref());
        assert_eq!(memory.load(ANTHROPIC_ACCOUNT), Ok(None));
        assert_eq!(f.anthropic.status, SecretStatus::Missing);
        assert_eq!(memory.load(SMTP_ACCOUNT), Ok(None), "the other account is untouched");
    }

    #[test]
    fn unavailable_keychain_keeps_nothing() {
        let memory: Arc<dyn Secrets> = Arc::new(Memory::unavailable("no secret service"));
        let mut f = connections(&Config::default());
        f.load_secrets(&memory);
        let start = Instant::now();
        while f.smtp.status == SecretStatus::Unknown {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.smtp.status, SecretStatus::Unavailable("no secret service".into()));
        f.smtp.input = "pw".into();
        f.store_secret(SecretKind::Smtp, memory.as_ref());
        assert!(f.smtp.input.is_empty(), "not kept in memory either");
        assert!(matches!(f.smtp.status, SecretStatus::Unavailable(_)));
    }

    #[test]
    fn anthropic_check_uses_the_stored_key_and_fills_the_models() {
        let server = HttpServer::start(|_| {
            (
                200,
                r#"{"data":[{"id":"claude-opus-5-5","display_name":"Claude Opus 5.5"}],"has_more":false}"#.into(),
            )
        });
        let memory = Arc::new(Memory::default());
        let secrets: Arc<dyn Secrets> = memory.clone();
        let mut f = connections(&Config::default());
        f.start_anthropic_check(&server.url, &secrets);
        finish(&mut f, |f| &f.anthropic_check);
        assert_eq!(
            f.anthropic_check.result,
            Some(Err(Failure::NoSecret(SecretKind::Anthropic))),
            "no key: no request"
        );
        assert_eq!(f.anthropic.status, SecretStatus::Missing);
        assert!(server.requests().is_empty());
        memory.save(ANTHROPIC_ACCOUNT, KEY).unwrap();
        f.start_anthropic_check(&server.url, &secrets);
        assert!(f.anthropic_check.running());
        assert_eq!(f.anthropic_check.result, None, "the old result is gone while it runs");
        finish(&mut f, |f| &f.anthropic_check);
        assert_eq!(f.anthropic_check.result, Some(Ok(1)));
        assert_eq!(f.anthropic_models.as_ref().unwrap()[0].name, "Claude Opus 5.5");
        assert_eq!(server.requests()[0].header("x-api-key"), Some(KEY));
    }

    #[test]
    fn ollama_check_needs_a_valid_address() {
        let server = HttpServer::start(|_| (200, r#"{"models":[{"name":"llava:13b"}]}"#.into()));
        let mut f = connections(&Config::default());
        f.start_ollama_check(&format!("{}/?x", server.url));
        assert!(!f.ollama_check.running(), "invalid: not started");
        f.start_ollama_check("http://user:pw@127.0.0.1:1");
        assert!(!f.ollama_check.running(), "credentials in the address: not started");
        assert!(server.requests().is_empty());
        f.start_ollama_check(&server.url);
        finish(&mut f, |f| &f.ollama_check);
        assert_eq!(f.ollama_check.result, Some(Ok(1)));
        assert_eq!(f.ollama_models.as_ref().unwrap()[0].id, "llava:13b");
    }

    #[test]
    fn mail_check_reports_a_missing_password_without_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mail = deepdive_core::config::MailConfig {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            security: MailSecurity::None,
            ..Default::default()
        };
        let mut f = connections(&Config::default());
        f.start_mail_check(&mail, &(Arc::new(Memory::default()) as Arc<dyn Secrets>));
        finish(&mut f, |f| &f.mail_check);
        assert_eq!(f.mail_check.result, Some(Err(Failure::NoSecret(SecretKind::Smtp))));
        assert!(listener.accept().is_err(), "nobody connected");
        f.start_mail_check(&mail, &(Arc::new(Memory::unavailable("locked")) as Arc<dyn Secrets>));
        finish(&mut f, |f| &f.mail_check);
        assert_eq!(f.mail_check.result, Some(Err(Failure::Keychain("locked".into()))));
        assert_eq!(f.smtp.status, SecretStatus::Unavailable("locked".into()));
    }

    /// A keychain whose `load` waits for the test and notes the thread it ran on.
    struct GatedSecrets {
        gate: std::sync::Mutex<Receiver<()>>,
        load_thread: std::sync::Mutex<Option<std::thread::ThreadId>>,
    }

    impl Secrets for GatedSecrets {
        fn load(&self, _: &str) -> Result<Option<String>, String> {
            *self.load_thread.lock().unwrap() = Some(std::thread::current().id());
            let _ = self.gate.lock().unwrap().recv();
            Ok(None)
        }
        fn save(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _: &str) {}
    }

    #[test]
    fn checks_read_the_keychain_on_their_thread() {
        let (release, gate) = channel();
        let fake = Arc::new(GatedSecrets {
            gate: std::sync::Mutex::new(gate),
            load_thread: std::sync::Mutex::new(None),
        });
        let secrets: Arc<dyn Secrets> = fake.clone();
        let mut f = connections(&Config::default());
        // returns although the keychain does not answer yet
        f.start_mail_check(&Config::default().mail, &secrets);
        assert!(f.mail_check.running());
        release.send(()).unwrap();
        finish(&mut f, |f| &f.mail_check);
        assert_eq!(f.mail_check.result, Some(Err(Failure::NoSecret(SecretKind::Smtp))));
        let ran_on = fake.load_thread.lock().unwrap().expect("the keychain was read");
        assert_ne!(ran_on, std::thread::current().id(), "not on the calling (UI) thread");
    }

    /// A keychain that forgets nothing: `delete` does nothing (and says nothing, like the real one on failure).
    struct StickySecrets;

    impl Secrets for StickySecrets {
        fn load(&self, _: &str) -> Result<Option<String>, String> {
            Ok(Some("still here".into()))
        }
        fn save(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _: &str) {}
    }

    #[test]
    fn removing_counts_only_when_the_secret_is_gone() {
        let mut f = connections(&Config::default());
        f.anthropic.status = SecretStatus::Stored;
        f.remove_secret(SecretKind::Anthropic, &StickySecrets);
        assert!(
            f.anthropic.status == SecretStatus::NotRemoved,
            "not reported as removed: {:?}",
            f.anthropic.status
        );
        f.smtp.status = SecretStatus::Stored;
        f.remove_secret(SecretKind::Smtp, &Memory::unavailable("locked"));
        assert_eq!(f.smtp.status, SecretStatus::Unavailable("locked".into()));
    }

    #[test]
    fn an_unusable_keychain_is_asked_again_after_leaving_the_page() {
        let memory = Arc::new(Memory::unavailable("locked"));
        let secrets: Arc<dyn Secrets> = memory;
        let mut f = connections(&Config::default());
        f.load_secrets(&secrets);
        let start = Instant::now();
        while f.smtp.status == SecretStatus::Unknown || f.anthropic.status == SecretStatus::Unknown {
            f.poll();
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.smtp.status, SecretStatus::Unavailable("locked".into()));
        f.anthropic.status = SecretStatus::NotRemoved;
        f.smtp.status = SecretStatus::Stored;
        f.forget_unavailable();
        assert_eq!(
            f.anthropic.status,
            SecretStatus::Unknown,
            "asked again when the page opens"
        );
        assert_eq!(f.smtp.status, SecretStatus::Stored, "a known state stays");
        f.load_secrets(&secrets);
        assert!(f.anthropic.rx.is_some(), "the keychain is probed again");
    }

    #[test]
    fn a_new_ollama_address_drops_the_old_models_and_verdict() {
        let mut cfg = Config::default();
        let mut f = connections(&cfg);
        f.ollama_models = Some(vec![Model {
            id: "llava".into(),
            name: "llava".into(),
        }]);
        f.ollama_check.result = Some(Ok(1));
        assert!(!f.apply(&mut cfg));
        assert!(f.ollama_models.is_some(), "same address: kept");
        f.ollama_url = "http://nas:11434".into();
        assert!(f.apply(&mut cfg));
        assert!(f.ollama_models.is_none());
        assert_eq!(f.ollama_check.result, None);
    }
}
