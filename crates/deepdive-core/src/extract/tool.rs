use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use wait_timeout::ChildExt;

const MAX_STDERR: usize = 512;

/// A helper tool (ffprobe, ffmpeg) did not finish in time and was killed. Counts as an I/O-class failure: a slow
/// or stalled share is the usual cause, so the file is retried by a later scan.
#[derive(Debug)]
pub struct ToolTimeout {
    pub tool: String,
    pub after: Duration,
}

impl std::fmt::Display for ToolTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} timed out after {:?}", self.tool, self.after)
    }
}

impl std::error::Error for ToolTimeout {}

/// Last non-empty line of a tool's stderr, if any.
fn last_line(buf: &[u8]) -> String {
    String::from_utf8_lossy(buf)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Runs `cmd` (stdin closed, stdout/stderr piped) and returns its stdout (at most `max_stdout` bytes, otherwise
/// the error "output too large"). Both pipes are drained to EOF; the process is killed after `timeout` and the
/// error then contains a `ToolTimeout`. On a non-zero exit the last stderr line is part of the error message.
pub fn run_tool(mut cmd: Command, timeout: Duration, max_stdout: usize) -> Result<Vec<u8>> {
    let name = Path::new(cmd.get_program())
        .file_stem()
        .map_or_else(|| "tool".to_string(), |s| s.to_string_lossy().into_owned());
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot start {}", cmd.get_program().to_string_lossy()))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("no stderr"))?;
    // Drain both pipes to EOF concurrently so a full pipe cannot block the child (and closing the read end early
    // cannot cause a broken pipe); bytes beyond the caps are read and discarded. Results come back over channels so
    // the caller never waits unboundedly: a pipe stays open while ANY process holds it (e.g. a grandchild), and the
    // reader threads end only once every pipe holder has exited.
    let started = Instant::now();
    let (out_tx, out_rx) = mpsc::channel::<(Vec<u8>, bool)>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut stdout = stdout;
        let mut overflow = false;
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if buf.len() + n <= max_stdout {
                buf.extend_from_slice(&chunk[..n]);
            } else {
                overflow = true;
            }
        }
        let _ = out_tx.send((buf, overflow));
    });
    let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        // drain to EOF, retain only the last MAX_STDERR bytes
        let mut tail: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut stderr = stderr;
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&chunk[..n]);
            if tail.len() > MAX_STDERR {
                tail.drain(..tail.len() - MAX_STDERR);
            }
        }
        let _ = err_tx.send(tail);
    });
    let timed_out = || ToolTimeout {
        tool: name.clone(),
        after: timeout,
    };
    let status = match child.wait_timeout(timeout)? {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            // reader threads are detached; they end once every pipe holder has exited (EOF)
            return Err(timed_out().into());
        }
    };
    let remaining = timeout.saturating_sub(started.elapsed()).max(Duration::from_secs(1));
    let (buf, overflow) = out_rx
        .recv_timeout(remaining)
        .map_err(|_| anyhow::Error::new(timed_out()).context("output pipe still open after exit"))?;
    let err = err_rx.recv_timeout(Duration::from_millis(200)).unwrap_or_default();
    if overflow {
        bail!("{name} output too large");
    }
    if !status.success() {
        let line = last_line(&err);
        if line.is_empty() {
            bail!("{name} exited with {status}");
        }
        bail!("{name} exited with {status}: {line}");
    }
    Ok(buf)
}
