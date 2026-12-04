//! The logic behind the settings view (no drawing): parsing the text fields, the form state, finding ffprobe and
//! ffmpeg and the file dialogs on threads, and saving the config off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use deepdive_core::config::{Backend, Config, PgConfig, SslMode, valid_tile_url};
use deepdive_core::extract::Tools;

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
}

impl Edited {
    pub const INDEXING: Edited = Edited {
        indexing: true,
        tools: false,
        tile_url: false,
    };
    pub const TOOLS: Edited = Edited {
        indexing: false,
        tools: true,
        tile_url: false,
    };
    pub const TILE_URL: Edited = Edited {
        indexing: false,
        tools: false,
        tile_url: true,
    };

    fn merge(self, other: Edited) -> Edited {
        Edited {
            indexing: self.indexing || other.indexing,
            tools: self.tools || other.tools,
            tile_url: self.tile_url || other.tile_url,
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
    }
}
