//! File logging: `deepdive.log` in the data dir, rotated at 1 MiB into `deepdive.log.1`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use log::{LevelFilter, Log, Metadata, Record};

/// Size at which the log file is moved to `<name>.1` (replacing an older one).
pub const MAX_BYTES: u64 = 1024 * 1024;

/// After a failed rotation (e.g. Windows: another program holds the file open), the next try waits this long, so
/// that not every line tries again (each try closes and reopens the file).
pub const ROTATE_RETRY: Duration = Duration::from_secs(60);

struct Inner {
    file: Option<File>,
    size: u64,
    /// No rotation is tried before this time (set after a failed one).
    retry_at: Option<Instant>,
    /// Rotations tried so far (for tests).
    attempts: u64,
}

/// An append-only text file that keeps at most one predecessor.
pub struct RotatingFile {
    path: PathBuf,
    inner: Mutex<Inner>,
}

fn open_append(path: &Path) -> (Option<File>, u64) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(file) => {
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            (Some(file), size)
        }
        Err(_) => (None, 0),
    }
}

impl RotatingFile {
    /// Opens (or creates) the file; a file that cannot be opened silently swallows all lines.
    pub fn open(path: PathBuf) -> RotatingFile {
        let (file, size) = open_append(&path);
        RotatingFile {
            path,
            inner: Mutex::new(Inner {
                file,
                size,
                retry_at: None,
                attempts: 0,
            }),
        }
    }

    fn rotated_name(&self) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".1");
        PathBuf::from(name)
    }

    pub fn write_line(&self, line: &str) {
        self.write_line_at(line, Instant::now());
    }

    /// `write_line` at time `now` (tests move the clock).
    fn write_line_at(&self, line: &str, now: Instant) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let len = line.len() as u64 + 1;
        if inner.size > 0 && inner.size + len > MAX_BYTES && inner.retry_at.is_none_or(|at| now >= at) {
            inner.attempts += 1;
            inner.file = None;
            let old = self.rotated_name();
            let _ = std::fs::remove_file(&old);
            let rotated = std::fs::rename(&self.path, &old).is_ok();
            // a failed rotation goes on in the same file and is tried again later, not with every line
            inner.retry_at = (!rotated).then(|| now + ROTATE_RETRY);
            let (file, size) = open_append(&self.path);
            inner.file = file;
            inner.size = size;
        }
        if let Some(file) = inner.file.as_mut()
            && writeln!(file, "{line}").is_ok()
        {
            inner.size += len;
        }
    }
}

struct Logger {
    file: RotatingFile,
    stderr: bool,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= LevelFilter::Info
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "{} {:5} {}: {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            record.level(),
            record.target(),
            record.args()
        );
        self.file.write_line(&line);
        if self.stderr {
            eprintln!("{line}");
        }
    }

    fn flush(&self) {}
}

/// Starts logging to `<data_dir>/deepdive.log` (level info, also stderr in debug builds) and makes panics
/// show up in the log. Calling it twice keeps the first logger.
pub fn init(data_dir: &Path) {
    let logger = Logger {
        file: RotatingFile::open(data_dir.join("deepdive.log")),
        stderr: cfg!(debug_assertions),
    };
    if log::set_boxed_logger(Box::new(logger)).is_err() {
        return;
    }
    log::set_max_level(LevelFilter::Info);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_rotates_at_one_mib() {
        let tmp = tempfile::tempdir().unwrap();
        let file = RotatingFile::open(tmp.path().join("deepdive.log"));
        let line = "x".repeat(1023);
        for _ in 0..2048 {
            file.write_line(&line);
        }
        let size = std::fs::metadata(tmp.path().join("deepdive.log")).unwrap().len();
        assert!(size < MAX_BYTES + 1024 + 1, "{size}");
        assert!(tmp.path().join("deepdive.log.1").exists());
        assert!(!tmp.path().join("deepdive.log.2").exists());
    }

    #[test]
    fn failed_rotation_is_retried_once_a_minute_not_per_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("deepdive.log");
        // the rotated name cannot be taken (a non-empty directory): every rotation fails
        let blocker = tmp.path().join("deepdive.log.1");
        std::fs::create_dir_all(&blocker).unwrap();
        std::fs::write(blocker.join("x"), b"x").unwrap();
        let file = RotatingFile::open(path.clone());
        let line = "x".repeat(1023);
        let t0 = Instant::now();
        for _ in 0..2048 {
            file.write_line_at(&line, t0);
        }
        let attempts = |f: &RotatingFile| f.inner.lock().unwrap().attempts;
        assert_eq!(attempts(&file), 1, "one try, then a pause");
        assert!(
            std::fs::metadata(&path).unwrap().len() > MAX_BYTES,
            "lines are not lost meanwhile"
        );
        file.write_line_at(&line, t0 + ROTATE_RETRY / 2);
        assert_eq!(attempts(&file), 1);
        // a minute later the next try; once the way is free, the rotation works and the file is small again
        std::fs::remove_dir_all(&blocker).unwrap();
        file.write_line_at(&line, t0 + ROTATE_RETRY);
        assert_eq!(attempts(&file), 2);
        assert!(blocker.is_file());
        assert!(std::fs::metadata(&path).unwrap().len() < 4096);
    }
}
