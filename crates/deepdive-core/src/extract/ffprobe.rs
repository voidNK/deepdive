use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::config::Config;
use crate::extract::normalize::normalize_make;
use crate::extract::tool::run_tool;
use crate::model::{Extracted, RawTag, TagNs};

const MAX_TEXT: usize = 1024;
const MAX_TAGS: usize = 400;
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
const FALLBACK_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", r"C:\ffmpeg\bin"];

#[derive(Clone, Debug)]
pub struct Tools {
    pub ffprobe: Option<PathBuf>,
    pub ffmpeg: Option<PathBuf>,
    pub timeout: Duration,
}

impl Tools {
    /// Looks for ffprobe/ffmpeg: configured path first, then `PATH`, then well-known install directories.
    pub fn detect(cfg: &Config) -> Tools {
        Tools {
            ffprobe: find_tool(cfg.ffprobe_path.as_deref(), "ffprobe"),
            ffmpeg: find_tool(cfg.ffmpeg_path.as_deref(), "ffmpeg"),
            timeout: Duration::from_secs(cfg.ffprobe_timeout_secs.max(1)),
        }
    }
}

fn find_tool(configured: Option<&Path>, name: &str) -> Option<PathBuf> {
    if let Some(p) = configured.filter(|p| p.is_file()) {
        return Some(p.to_path_buf());
    }
    let exe = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let path_dirs = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    path_dirs
        .into_iter()
        .flatten()
        .chain(FALLBACK_DIRS.iter().map(PathBuf::from))
        .map(|d| d.join(&exe))
        .find(|p| p.is_file())
}

/// Parses an ISO 6709 string like `+41.8902+012.4922+021.000/` into (lat, lon, alt).
pub fn parse_iso6709(s: &str) -> Option<(f64, f64, Option<f64>)> {
    let s = s.trim().trim_end_matches('/');
    // optional coordinate reference system suffix, e.g. `CRSWGS_84`
    let s = s.find("CRS").map_or(s, |i| &s[..i]);
    let mut parts: Vec<&str> = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices() {
        if c == '+' || c == '-' {
            if let Some(st) = start {
                parts.push(&s[st..i]);
            }
            start = Some(i);
        } else if start.is_none() {
            return None;
        }
    }
    parts.push(&s[start?..]);
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let num = |p: &str| p.parse::<f64>().ok().filter(|v| v.is_finite());
    let lat = num(parts[0])?;
    let lon = num(parts[1])?;
    let alt = match parts.get(2) {
        Some(p) => Some(num(p)?),
        None => None,
    };
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    Some((lat, lon, alt))
}

fn truncate(s: &str) -> String {
    if s.len() <= MAX_TEXT {
        return s.to_string();
    }
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn push_object(prefix: &str, obj: &serde_json::Map<String, Value>, out: &mut Vec<RawTag>) {
    for (k, v) in obj {
        if out.len() >= MAX_TAGS {
            return;
        }
        match v {
            Value::Object(inner) if k == "tags" || k == "disposition" => {
                push_object(&format!("{prefix}.{k}"), inner, out)
            }
            _ => {
                if let Some(t) = scalar_text(v) {
                    let val_num = t.parse::<f64>().ok().filter(|n| n.is_finite());
                    out.push(RawTag {
                        ns: TagNs::Ffprobe,
                        key: format!("{prefix}.{k}"),
                        val_text: truncate(&t),
                        val_num,
                    });
                }
            }
        }
    }
}

/// Case-insensitive tag lookup in a `tags` object.
fn tag<'a>(tags: Option<&'a Value>, key: &str) -> Option<&'a str> {
    tags?
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_rate(s: &str) -> Option<f64> {
    let (n, d) = s.split_once('/')?;
    let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
    if d <= 0.0 || n <= 0.0 {
        return None;
    }
    let fps = (n / d * 100.0).round() / 100.0;
    fps.is_finite().then_some(fps)
}

fn rotation(stream: &Value) -> i64 {
    let side = stream
        .get("side_data_list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|d| d.get("rotation").and_then(Value::as_f64));
    let r = side.or_else(|| tag(stream.get("tags"), "rotate").and_then(|s| s.parse::<f64>().ok()));
    r.map(|r| r.round() as i64).unwrap_or(0)
}

fn apply_time(ex: &mut Extracted, format_tags: Option<&Value>, stream_tags: Option<&Value>) {
    if ex.meta.taken_at.is_some() {
        return;
    }
    let both = |k| tag(format_tags, k).or_else(|| tag(stream_tags, k));
    if let Some(s) = both("com.apple.quicktime.creationdate")
        && let Ok(d) = DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%z").or_else(|_| DateTime::parse_from_rfc3339(s))
    {
        ex.meta.taken_at = Some(d.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string());
        ex.meta.taken_utc = Some(d.timestamp());
        return;
    }
    // `creation_time` (QuickTime/MP4 mvhd) is UTC by definition and carries no local offset. Lacking anything
    // better, the UTC wall time is stored as `taken_at` (so it may differ from the local capture time by the
    // offset of the recording location); `taken_utc` is exact.
    if let Some(s) = both("creation_time")
        && let Ok(d) = DateTime::parse_from_rfc3339(s)
    {
        let d = d.with_timezone(&Utc);
        // epoch placeholders (1904/1970) written by cameras without a clock are not a capture time
        if d.timestamp() > 86_400 * 366 {
            ex.meta.taken_at = Some(d.naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string());
            ex.meta.taken_utc = Some(d.timestamp());
        }
    }
}

/// Parses `ffprobe -show_format -show_streams -of json` output. Existing values in `ex.meta` are not overwritten
/// (EXIF/XMP data is more specific); raw values are appended to `ex.tags` with namespace `Ffprobe`.
pub fn parse_ffprobe_json(json: &str, ex: &mut Extracted) -> Result<()> {
    let root: Value = serde_json::from_str(json).context("invalid ffprobe json")?;
    let root = root
        .as_object()
        .ok_or_else(|| anyhow!("ffprobe json is not an object"))?;
    let format = root.get("format");
    let streams: &[Value] = root
        .get("streams")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if format.is_none() && streams.is_empty() {
        bail!("ffprobe json has neither format nor streams");
    }

    if let Some(f) = format.and_then(Value::as_object) {
        push_object("format", f, &mut ex.tags);
    }
    for (i, s) in streams.iter().enumerate() {
        if let Some(o) = s.as_object() {
            push_object(&format!("stream{i}"), o, &mut ex.tags);
        }
    }

    let ftags = format.and_then(|f| f.get("tags"));
    let video = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"));
    let vtags = video.and_then(|v| v.get("tags"));
    let any_tag = |k: &str| tag(ftags, k).or_else(|| tag(vtags, k));
    let m = &mut ex.meta;

    if m.make.is_none()
        && let Some(mk) = any_tag("com.apple.quicktime.make").or_else(|| any_tag("make"))
    {
        m.make = Some(normalize_make(mk));
    }
    if m.model.is_none()
        && let Some(md) = any_tag("com.apple.quicktime.model").or_else(|| any_tag("model"))
    {
        m.model = Some(md.to_string());
    }
    if m.lat.is_none()
        && let Some((lat, lon, alt)) = any_tag("com.apple.quicktime.location.ISO6709")
            .or_else(|| any_tag("location"))
            .and_then(parse_iso6709)
            // 0,0 ("null island") is what devices write when they had no fix
            .filter(|&(lat, lon, _)| !(lat == 0.0 && lon == 0.0))
    {
        (m.lat, m.lon) = (Some(lat), Some(lon));
        if m.alt.is_none() {
            m.alt = alt;
        }
    }
    apply_time(ex, ftags, vtags);
    let m = &mut ex.meta;

    if m.duration_s.is_none() {
        let dur = |v: Option<&Value>| {
            v.and_then(|v| v.get("duration"))
                .and_then(|d| d.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| d.as_f64()))
                .filter(|d| d.is_finite() && *d >= 0.0)
        };
        m.duration_s = dur(format).or_else(|| dur(video));
    }
    if let Some(v) = video {
        if m.video_codec.is_none() {
            m.video_codec = v.get("codec_name").and_then(Value::as_str).map(str::to_string);
        }
        if m.fps.is_none() {
            let rate = |k| v.get(k).and_then(Value::as_str).and_then(parse_rate);
            m.fps = rate("avg_frame_rate").or_else(|| rate("r_frame_rate"));
        }
        let dim = |k| {
            v.get(k)
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
        };
        if m.width.is_none() && m.height.is_none() {
            let (w, h) = (dim("width"), dim("height"));
            let swap = rotation(v).rem_euclid(180) == 90;
            (m.width, m.height) = if swap { (h, w) } else { (w, h) };
        }
    }
    Ok(())
}

/// Builds a `Command` for a helper tool; on Windows the console window is suppressed so a GUI app does not flash one.
pub(crate) fn hidden_command(exe: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Runs `ffprobe -show_format -show_streams -of json` and returns its stdout. The process is killed when it
/// exceeds `tools.timeout` (error chain contains `ToolTimeout`). On failure the last stderr line is part of the
/// error message.
pub fn run_ffprobe(tools: &Tools, path: &Path) -> Result<String> {
    let exe = tools.ffprobe.as_ref().ok_or_else(|| anyhow!("ffprobe not available"))?;
    let mut cmd = hidden_command(exe);
    cmd.args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        "-i",
    ])
    .arg(path);
    let out = run_tool(cmd, tools.timeout, MAX_OUTPUT as usize)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::tool::ToolTimeout;
    use crate::model::TagNs;

    fn parse(json: &str) -> Extracted {
        let mut ex = Extracted::default();
        parse_ffprobe_json(json, &mut ex).unwrap();
        ex
    }

    #[test]
    fn iso6709() {
        assert_eq!(
            parse_iso6709("+41.8902+012.4922+021.000/"),
            Some((41.8902, 12.4922, Some(21.0)))
        );
        assert_eq!(parse_iso6709("-33.8688+151.2093/"), Some((-33.8688, 151.2093, None)));
        assert_eq!(parse_iso6709("garbage"), None);
        assert_eq!(parse_iso6709("+95.0+012.0/"), None);
    }

    #[test]
    fn ffprobe_iphone() {
        let ex = parse(include_str!("../../tests/fixtures/ffprobe/iphone.json"));
        assert_eq!(ex.meta.make.as_deref(), Some("Apple"));
        assert_eq!(ex.meta.model.as_deref(), Some("iPhone 15 Pro"));
        assert_eq!(ex.meta.video_codec.as_deref(), Some("hevc"));
        assert_eq!(ex.meta.fps, Some(29.97));
        assert!(ex.meta.lat.is_some());
        assert_eq!(ex.meta.alt, Some(21.0));
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2024-05-12T18:31:07"));
        assert_eq!(ex.meta.taken_utc, Some(1715531467));
        assert_eq!((ex.meta.width, ex.meta.height), (Some(3840), Some(2160)));
        assert!(
            ex.tags
                .iter()
                .any(|t| t.ns == TagNs::Ffprobe && t.key == "format.duration")
        );
    }

    #[test]
    fn ffprobe_rotation_and_duration() {
        let ex = parse(include_str!("../../tests/fixtures/ffprobe/gopro.json"));
        assert_eq!(ex.meta.duration_s, Some(30.03));
        assert_eq!((ex.meta.width, ex.meta.height), (Some(1080), Some(1920)));
        assert_eq!(ex.meta.lat, None);
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2023-08-01T09:00:00"));
        assert_eq!(ex.meta.taken_utc, Some(1690880400));
        assert_eq!(ex.meta.fps, Some(60.0));
    }

    #[test]
    fn ffprobe_plain_and_garbage() {
        let ex = parse(include_str!("../../tests/fixtures/ffprobe/plain.json"));
        assert_eq!(ex.meta.duration_s, Some(5.0));
        assert_eq!(ex.meta.video_codec, None);
        let mut ex = Extracted::default();
        assert!(parse_ffprobe_json("not json", &mut ex).is_err());
    }

    #[test]
    fn ffprobe_does_not_override_existing_values() {
        let mut ex = Extracted::default();
        ex.meta.make = Some("Keep".into());
        ex.meta.taken_at = Some("2020-01-01T00:00:00".into());
        parse_ffprobe_json(include_str!("../../tests/fixtures/ffprobe/iphone.json"), &mut ex).unwrap();
        assert_eq!(ex.meta.make.as_deref(), Some("Keep"));
        assert_eq!(ex.meta.taken_at.as_deref(), Some("2020-01-01T00:00:00"));
    }

    #[test]
    fn null_island_location_is_no_gps() {
        for loc in ["+00.0000+000.0000/", "+0+0+0/", "-00.0000-000.0000CRSWGS_84/"] {
            let json = format!(r#"{{"format":{{"duration":"1.0","tags":{{"location":"{loc}"}}}}}}"#);
            let m = parse(&json).meta;
            assert_eq!((m.lat, m.lon, m.alt), (None, None, None), "{loc}");
        }
        let json = r#"{"format":{"tags":{"location":"+00.0000+012.5000/"}}}"#;
        assert_eq!(parse(json).meta.lon, Some(12.5));
    }

    #[test]
    fn iso6709_accepts_crs_suffix() {
        assert_eq!(
            parse_iso6709("+41.8902+012.4922+021.000CRSWGS_84/"),
            Some((41.8902, 12.4922, Some(21.0)))
        );
        assert_eq!(parse_iso6709("+10.0+020.0CRSWGS_84/"), Some((10.0, 20.0, None)));
    }

    #[test]
    fn bogus_creation_time_is_ignored() {
        for ct in ["1904-01-01T00:00:00.000000Z", "1970-01-01T00:00:00.000000Z"] {
            let json = format!(r#"{{"format":{{"duration":"1.0","tags":{{"creation_time":"{ct}"}}}}}}"#);
            let ex = parse(&json);
            assert_eq!(ex.meta.taken_at, None, "{ct}");
            assert_eq!(ex.meta.taken_utc, None, "{ct}");
        }
    }

    #[test]
    fn fps_prefers_avg_frame_rate() {
        let json = r#"{"streams":[{"codec_type":"video","r_frame_rate":"90000/1","avg_frame_rate":"25/1"}]}"#;
        assert_eq!(parse(json).meta.fps, Some(25.0));
        let json = r#"{"streams":[{"codec_type":"video","r_frame_rate":"24/1","avg_frame_rate":"0/0"}]}"#;
        assert_eq!(parse(json).meta.fps, Some(24.0));
    }

    #[cfg(windows)]
    fn script_tools(dir: &tempfile::TempDir, body: &str, timeout: Duration) -> Tools {
        let p = dir.path().join("fake.bat");
        std::fs::write(&p, format!("@echo off\r\n{body}\r\n")).unwrap();
        Tools {
            ffprobe: Some(p),
            ffmpeg: None,
            timeout,
        }
    }

    #[cfg(windows)]
    #[test]
    fn run_ffprobe_kills_on_timeout_windows() {
        let d = tempfile::tempdir().unwrap();
        let t = script_tools(&d, "ping -n 30 127.0.0.1 >nul 2>nul", Duration::from_secs(1));
        let start = std::time::Instant::now();
        let err = run_ffprobe(&t, Path::new("x.mp4")).unwrap_err();
        assert!(err.chain().any(|c| c.is::<ToolTimeout>()));
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[cfg(windows)]
    #[test]
    fn run_ffprobe_does_not_hang_when_grandchild_holds_pipe() {
        let d = tempfile::tempdir().unwrap();
        // the script exits at once but leaves a ping holding the inherited stdout/stderr pipes
        let t = script_tools(
            &d,
            "start \"\" /b ping -n 8 127.0.0.1\r\nexit /b 0",
            Duration::from_secs(2),
        );
        let start = std::time::Instant::now();
        assert!(run_ffprobe(&t, Path::new("x.mp4")).is_err());
        assert!(start.elapsed() < Duration::from_secs(6), "{:?}", start.elapsed());
    }

    #[cfg(windows)]
    #[test]
    fn run_ffprobe_drains_large_stderr_and_succeeds() {
        let d = tempfile::tempdir().unwrap();
        let line = "x".repeat(100);
        let body = format!("for /l %%i in (1,1,1500) do @echo {line} 1>&2\r\necho {{}}\r\nexit /b 0");
        let t = script_tools(&d, &body, Duration::from_secs(20));
        assert_eq!(run_ffprobe(&t, Path::new("x.mp4")).unwrap().trim(), "{}");
    }

    #[cfg(windows)]
    #[test]
    fn run_ffprobe_reports_stderr_line_windows() {
        let d = tempfile::tempdir().unwrap();
        let t = script_tools(
            &d,
            "echo first 1>&2\r\necho boom happened 1>&2\r\nexit /b 3",
            Duration::from_secs(10),
        );
        let e = run_ffprobe(&t, Path::new("x.mp4")).unwrap_err().to_string();
        assert!(e.contains("boom happened"), "{e}");
    }

    #[test]
    fn run_ffprobe_without_tool_is_error() {
        let t = Tools {
            ffprobe: None,
            ffmpeg: None,
            timeout: Duration::from_secs(1),
        };
        assert!(run_ffprobe(&t, Path::new("x.mp4")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_ffprobe_kills_on_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let script = d.path().join("slow.sh");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Tools {
            ffprobe: Some(script),
            ffmpeg: None,
            timeout: Duration::from_millis(200),
        };
        let start = std::time::Instant::now();
        let err = run_ffprobe(&t, Path::new("x.mp4")).unwrap_err();
        assert!(err.chain().any(|c| c.is::<ToolTimeout>()));
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    #[ignore]
    fn real_ffprobe_on_generated_clip() {
        let cfg = Config::default();
        let tools = Tools::detect(&cfg);
        let (Some(ffprobe), Some(ffmpeg)) = (tools.ffprobe.clone(), tools.ffmpeg.clone()) else {
            panic!("ffmpeg/ffprobe not found");
        };
        let _ = ffprobe;
        let d = tempfile::tempdir().unwrap();
        let clip = d.path().join("t.mp4");
        let st = std::process::Command::new(ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x64:rate=10",
                "-y",
            ])
            .arg(&clip)
            .status()
            .unwrap();
        assert!(st.success());
        let json = run_ffprobe(&tools, &clip).unwrap();
        let mut ex = Extracted::default();
        parse_ffprobe_json(&json, &mut ex).unwrap();
        assert!(ex.meta.duration_s.unwrap() > 0.0);
    }
}
