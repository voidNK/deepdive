//! Keeps deepdive to one running copy. The first copy listens on a local port and notes
//! it in a file; a second copy finds it there, asks the first to show its window, and ends.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::cli::Args;
use crate::dirs::Dirs;

const REQUEST: &str = "deepdive show";
const ANSWER: &str = "deepdive here";
/// Longest line read from a peer; the port may belong to anything.
const MAX_LINE: u64 = 64;

/// What the start does: hand over to a running copy, or open the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartPlan {
    /// A copy is running and was asked to come to the front: end at once, touching nothing.
    WakeAndExit,
    Run,
}

/// The file in the data dir that names the port of the running copy.
pub fn port_file(dirs: &Dirs) -> PathBuf {
    dirs.data_dir.join("instance.port")
}

/// Decides how to start. Demo and screenshots neither look for a running copy nor listen.
/// Creates nothing in the data dir.
pub fn start_plan(args: &Args, dirs: &Dirs, restarted: bool) -> StartPlan {
    // A copy started by an update never wakes the old one (it is closing, and may still answer on the port): it runs
    // normally, and its listener may fail to bind, which is not fatal.
    if restarted || args.demo || args.screenshot_dir.is_some() {
        return StartPlan::Run;
    }
    if wake_running(&port_file(dirs)) {
        StartPlan::WakeAndExit
    } else {
        StartPlan::Run
    }
}

/// Ask a copy that is already running to come to the front. `true` if one answered.
pub fn wake_running(port_file: &Path) -> bool {
    let Some(port) = std::fs::read_to_string(port_file)
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
    else {
        return false;
    };
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(400)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    if writeln!(stream, "{REQUEST}").is_err() {
        return false;
    }
    // The port in an old file may belong to some other program by now; only deepdive answers like this.
    let mut answer = String::new();
    let _ = BufReader::new(stream.take(MAX_LINE)).read_line(&mut answer);
    answer.trim() == ANSWER
}

/// Whether something accepts connections on the port noted in `port_file`. Only connects, never sends the wake
/// request, so the copy that is closing is not disturbed.
fn port_in_use(port_file: &Path) -> bool {
    let Some(port) = std::fs::read_to_string(port_file)
        .ok()
        .and_then(|p| p.trim().parse::<u16>().ok())
    else {
        return false;
    };
    TcpStream::connect_timeout(
        &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        Duration::from_millis(200),
    )
    .is_ok()
}

/// After a restart (see `update::restart`) the old copy may still hold the port for a moment: wait, at most
/// `timeout`, until nothing accepts connections there any more. Does not wake the old copy (a plain connection
/// that sends nothing is ignored by the listener).
pub fn wait_until_free(port_file: &Path, timeout: Duration) {
    let start = std::time::Instant::now();
    while start.elapsed() < timeout && port_in_use(port_file) {
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Become the running copy: `on_wake` is called whenever another copy is started.
pub fn listen(port_file: &Path, on_wake: impl Fn() + Send + 'static) {
    let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(listener) => listener,
        Err(e) => {
            log::warn!("single instance: cannot listen: {e}");
            return;
        }
    };
    let Ok(address) = listener.local_addr() else { return };
    if let Some(parent) = port_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = port_file.with_extension("port.tmp");
    if let Err(e) = std::fs::write(&tmp, address.port().to_string()).and_then(|()| std::fs::rename(&tmp, port_file)) {
        log::warn!("single instance: cannot write {}: {e}", port_file.display());
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    let _ = std::thread::Builder::new().name("instance".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
            let mut request = String::new();
            let mut reader = BufReader::new(stream.take(MAX_LINE));
            let _ = reader.read_line(&mut request);
            if request.trim() == REQUEST {
                // wake first, then answer: when the other copy reads the answer (and exits), the wake has happened
                on_wake();
                let _ = writeln!(reader.get_mut().get_mut(), "{ANSWER}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deepdive-instance-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn waiting_does_not_wake_the_running_copy() {
        let dir = temp("nowake");
        let file = dir.join("instance.port");
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = woken.clone();
        listen(&file, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let start = std::time::Instant::now();
        wait_until_free(&file, Duration::from_millis(700));
        assert!(
            start.elapsed() >= Duration::from_millis(600),
            "it waited while the port was in use"
        );
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(woken.load(Ordering::SeqCst), 0, "the probe is not a wake request");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn wait_until_free_returns_at_once_without_a_running_copy() {
        let dir = temp("free");
        let start = std::time::Instant::now();
        wait_until_free(&dir.join("instance.port"), Duration::from_secs(5));
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_copy_wakes_the_first() {
        let dir = temp("wake");
        let file = dir.join("instance.port");
        assert!(!wake_running(&file));
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = woken.clone();
        listen(&file, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert!(wake_running(&file));
        assert!(wake_running(&file));
        assert_eq!(woken.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_port_file_is_not_a_running_copy() {
        let dir = temp("stale");
        let file = dir.join("instance.port");
        // something else listens on the noted port
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std::fs::write(&file, other.local_addr().unwrap().port().to_string()).unwrap();
        assert!(!wake_running(&file));
        std::fs::write(&file, "not a port").unwrap();
        assert!(!wake_running(&file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_does_not_wake() {
        let dir = temp("garbage");
        let file = dir.join("instance.port");
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = woken.clone();
        listen(&file, move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        let port: u16 = std::fs::read_to_string(&file).unwrap().trim().parse().unwrap();
        for line in [
            b"hello
"
            .to_vec(),
            vec![b'x'; 10_000],
        ] {
            let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let _ = s.write_all(&line);
            let _ = s.shutdown(std::net::Shutdown::Write);
            let mut answer = String::new();
            let _ = BufReader::new(s).read_line(&mut answer);
            assert!(answer.is_empty());
        }
        assert!(wake_running(&file));
        assert_eq!(woken.load(Ordering::SeqCst), 1, "only the real request woke it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn silent_peer_does_not_block_wake_running() {
        let dir = temp("silent");
        let file = dir.join("instance.port");
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        std::fs::write(&file, silent.local_addr().unwrap().port().to_string()).unwrap();
        let start = std::time::Instant::now();
        assert!(!wake_running(&file));
        assert!(
            start.elapsed() < Duration::from_millis(1500),
            "took {:?}",
            start.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_start_opens_nothing() {
        let dir = temp("second");
        let dirs = Dirs::in_dir(&dir);
        std::fs::create_dir_all(&dirs.data_dir).unwrap();
        // no copy yet: run
        assert_eq!(start_plan(&Args::default(), &dirs, false), StartPlan::Run);
        listen(&port_file(&dirs), || {});
        assert_eq!(start_plan(&Args::default(), &dirs, false), StartPlan::WakeAndExit);
        let names: Vec<String> = std::fs::read_dir(&dirs.data_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["instance.port".to_string()],
            "only the port file: {names:?}"
        );
        assert!(!dirs.config_dir.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wake_and_exit_creates_nothing_without_data_dir() {
        let dir = temp("nodir");
        let dirs = Dirs::in_dir(&dir);
        assert_eq!(start_plan(&Args::default(), &dirs, false), StartPlan::Run);
        assert!(!dirs.data_dir.exists() && !dirs.config_dir.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restarted_copy_never_wakes_the_old_one() {
        let dir = temp("restarted");
        let dirs = Dirs::in_dir(&dir);
        listen(&port_file(&dirs), || {});
        assert_eq!(start_plan(&Args::default(), &dirs, false), StartPlan::WakeAndExit);
        assert_eq!(start_plan(&Args::default(), &dirs, true), StartPlan::Run);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn demo_ignores_running_instance() {
        let dir = temp("demo");
        let dirs = Dirs::in_dir(&dir);
        listen(&port_file(&dirs), || {});
        assert_eq!(start_plan(&Args::default(), &dirs, false), StartPlan::WakeAndExit);
        let demo = Args {
            demo: true,
            ..Args::default()
        };
        assert_eq!(start_plan(&demo, &dirs, false), StartPlan::Run);
        let shots = Args {
            screenshot_dir: Some("x".into()),
            demo: true,
            ..Args::default()
        };
        assert_eq!(start_plan(&shots, &dirs, false), StartPlan::Run);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
