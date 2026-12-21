//! Actions on files: open with the system's default program and reveal in the file manager. Both run on their own
//! thread (starting a program can block, e.g. on a sleeping NAS); an error comes back as a message for the UI.
//! These actions never write into media folders, they only hand paths to the system (only the opt-in edit mode in
//! `editing` writes, and only into JPEG files the user edited).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};

use deepdive_core::model::{Root, RootStatus};

/// What the system is asked to do. Behind a trait so that tests never launch anything; a URL opener can join later.
pub trait Launcher: Send + Sync {
    fn open(&self, path: &Path) -> Result<(), String>;
    fn reveal(&self, path: &Path) -> Result<(), String>;
}

/// The real thing: the `opener` crate.
pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn open(&self, path: &Path) -> Result<(), String> {
        opener::open(path).map_err(|e| e.to_string())
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        opener::reveal(path).map_err(|e| e.to_string())
    }
}

/// Opens a web address in the browser. Behind a trait like [`Launcher`]: tests never start a browser, and nothing is
/// opened unless the user clicked a link.
pub trait UrlOpener: Send + Sync {
    fn open_url(&self, url: &str) -> Result<(), String>;
}

/// The real thing: the `opener` crate.
pub struct SystemUrlOpener;

impl UrlOpener for SystemUrlOpener {
    fn open_url(&self, url: &str) -> Result<(), String> {
        opener::open_browser(url).map_err(|e| e.to_string())
    }
}

/// A URL opener for tests: records the addresses and opens nothing.
#[derive(Default)]
pub struct RecordingUrlOpener {
    urls: Mutex<Vec<String>>,
}

impl RecordingUrlOpener {
    pub fn urls(&self) -> Vec<String> {
        self.urls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl UrlOpener for RecordingUrlOpener {
    fn open_url(&self, url: &str) -> Result<(), String> {
        self.urls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(url.to_string());
        Ok(())
    }
}

/// What a [`RecordingLauncher`] was asked to do: `("open" | "reveal", path)`.
pub type Call = (&'static str, PathBuf);

/// A launcher for tests: records the calls and launches nothing; `fail_with` makes every call fail.
#[derive(Default)]
pub struct RecordingLauncher {
    calls: Mutex<Vec<Call>>,
    fail_with: Option<String>,
}

impl RecordingLauncher {
    /// A launcher whose every call fails with `error`.
    pub fn failing(error: &str) -> RecordingLauncher {
        RecordingLauncher {
            fail_with: Some(error.to_string()),
            ..RecordingLauncher::default()
        }
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn record(&self, what: &'static str, path: &Path) -> Result<(), String> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((what, path.to_path_buf()));
        self.fail_with.clone().map_or(Ok(()), Err)
    }
}

impl Launcher for RecordingLauncher {
    fn open(&self, path: &Path) -> Result<(), String> {
        self.record("open", path)
    }

    fn reveal(&self, path: &Path) -> Result<(), String> {
        self.record("reveal", path)
    }
}

/// Runs launcher calls on threads and collects their errors.
pub struct Actions {
    launcher: Arc<dyn Launcher>,
    url_opener: Arc<dyn UrlOpener>,
    tx: Sender<String>,
    rx: Receiver<String>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Actions {
    pub fn new(launcher: Arc<dyn Launcher>, notify: Arc<dyn Fn() + Send + Sync>) -> Actions {
        let (tx, rx) = mpsc::channel();
        Actions {
            launcher,
            url_opener: Arc::new(SystemUrlOpener),
            tx,
            rx,
            notify,
        }
    }

    pub fn set_launcher(&mut self, launcher: Arc<dyn Launcher>) {
        self.launcher = launcher;
    }

    pub fn set_url_opener(&mut self, opener: Arc<dyn UrlOpener>) {
        self.url_opener = opener;
    }

    /// Opens a web address in the browser (on a thread, like all actions).
    pub fn open_url(&self, url: &'static str) {
        let opener = self.url_opener.clone();
        self.run(move |_| opener.open_url(url));
    }

    /// Opens `path` with the system's default program.
    pub fn open(&self, path: PathBuf) {
        self.run(move |l| l.open(&path));
    }

    /// Shows `path` in the file manager.
    pub fn reveal(&self, path: PathBuf) {
        self.run(move |l| l.reveal(&path));
    }

    fn run(&self, call: impl FnOnce(&dyn Launcher) -> Result<(), String> + Send + 'static) {
        let (launcher, tx, notify) = (self.launcher.clone(), self.tx.clone(), self.notify.clone());
        let spawned = std::thread::Builder::new().name("file-action".into()).spawn(move || {
            if let Err(e) = call(&*launcher) {
                let _ = tx.send(e);
                notify();
            }
        });
        if let Err(e) = spawned {
            let _ = self.tx.send(e.to_string());
        }
    }

    /// Errors of finished actions since the last call.
    pub fn poll_errors(&self) -> Vec<String> {
        self.rx.try_iter().collect()
    }
}

/// The full path of a file: the root's folder plus the relative path (stored with `/`) in the system's notation.
pub fn full_path(root: &Root, rel_path: &str) -> PathBuf {
    let mut path = PathBuf::from(&root.path);
    path.extend(rel_path.split('/').filter(|s| !s.is_empty()));
    path
}

/// Whether files of `root` can be opened: not while the folder is offline.
/// An error status does not mean the folder is unreachable; opening reports the failure itself.
pub fn can_open(root: &Root) -> bool {
    matches!(
        root.status,
        RootStatus::Online | RootStatus::Indexing | RootStatus::Incomplete | RootStatus::Error
    )
}

/// Catalog key of the "reveal" label for this system.
pub fn reveal_key() -> &'static str {
    if cfg!(target_os = "windows") {
        "action.reveal.windows"
    } else if cfg!(target_os = "macos") {
        "action.reveal.macos"
    } else {
        "action.reveal.linux"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn root(status: RootStatus) -> Root {
        Root {
            id: 1,
            uuid: "u".into(),
            path: "photos".into(),
            label: "photos".into(),
            status,
            last_scan_at: None,
            file_count: 0,
        }
    }

    #[test]
    fn full_path_joins_with_os_separator() {
        let r = root(RootStatus::Online);
        assert_eq!(
            full_path(&r, "2024/urlaub/a.jpg"),
            Path::new("photos").join("2024").join("urlaub").join("a.jpg")
        );
        assert_eq!(full_path(&r, "a.jpg"), Path::new("photos").join("a.jpg"));
    }

    #[test]
    fn full_path_keeps_backslashes_in_names_and_works_with_absolute_roots() {
        let base = std::env::temp_dir().join("photos");
        let r = Root {
            path: base.to_string_lossy().into_owned(),
            ..root(RootStatus::Online)
        };
        let p = full_path(&r, "2024/a.jpg");
        assert!(p.is_absolute());
        assert_eq!(p, base.join("2024").join("a.jpg"));
        // '\' is a legal character in file names on Linux and macOS; only '/' separates stored paths.
        assert_eq!(full_path(&r, r"x\y.jpg"), base.join(r"x\y.jpg"));
    }

    #[test]
    fn only_offline_roots_cannot_be_opened() {
        for (status, ok) in [
            (RootStatus::Online, true),
            (RootStatus::Indexing, true),
            (RootStatus::Incomplete, true),
            (RootStatus::Offline, false),
            (RootStatus::Error, true),
        ] {
            assert_eq!(can_open(&root(status)), ok, "{status:?}");
        }
    }

    #[test]
    fn actions_run_on_a_thread_and_report_errors() {
        let launcher = Arc::new(RecordingLauncher::failing("no program"));
        let actions = Actions::new(launcher.clone(), Arc::new(|| {}));
        actions.open(PathBuf::from("a.jpg"));
        actions.reveal(PathBuf::from("b.jpg"));
        let start = Instant::now();
        let mut errors = Vec::new();
        while errors.len() < 2 {
            errors.extend(actions.poll_errors());
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(errors, ["no program", "no program"]);
        let mut calls = launcher.calls();
        calls.sort();
        assert_eq!(calls, [("open", "a.jpg".into()), ("reveal", "b.jpg".into())]);
    }
}
