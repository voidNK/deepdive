//! Looks for a newer release on GitHub and, when the user asks for it, downloads it and
//! replaces the running program. Nothing is ever installed without a click, and nothing is installed
//! whose SHA-256 (the `digest` GitHub publishes for the asset) is missing or does not match.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const LATEST: &str = "https://api.github.com/repos/voidNK/deepdive/releases/latest";
/// Larger than any release so far, small enough to stop a runaway download.
pub const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;
const USER_AGENT: &str = concat!("deepdive/", env!("CARGO_PKG_VERSION"));
/// Set for the copy started by a restart, so that it waits until the old one has let go of the single-instance port.
pub const RESTART_ENV: &str = "DEEPDIVE_RESTARTED";

/// The platform part of a release archive's name, e.g. `deepdive-v0.2.0-windows-x86_64.zip`.
pub const PLATFORM: Option<&str> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some("windows-x86_64")
} else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some("linux-x86_64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-arm64")
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    Some("macos-x86_64")
} else {
    None
};

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Without the leading `v`.
    pub version: String,
    /// What changed, as written on the release page (Markdown marks removed).
    pub notes: String,
    /// Name of the archive for this platform; its top folder has the same name.
    archive: String,
    url: String,
    /// `sha256:<hex>` as published by GitHub, if it reports one.
    digest: Option<String>,
}

#[cfg(test)]
impl Release {
    pub(crate) fn sample() -> Release {
        Release {
            version: "99.0.0".into(),
            notes: String::new(),
            archive: String::new(),
            url: String::new(),
            digest: None,
        }
    }
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// All network access of the updater (tests use a fake that never reaches the internet).
pub trait Http: Send + Sync {
    /// The body of `url`; more than `limit` bytes is an error.
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>>;
}

/// The real transport, `ureq`.
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub fn new() -> Self {
        Self::with_timeout(Duration::from_secs(15 * 60))
    }

    /// A transport whose requests give up after `global` (a download may take long, a question should not).
    pub fn with_timeout(global: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15).min(global)))
            .timeout_global(Some(global))
            .build();
        UreqHttp {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Default for UreqHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl Http for UreqHttp {
    fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
        let mut request = self.agent.get(url).header("User-Agent", USER_AGENT);
        if url.starts_with("https://api.github.com/") {
            request = request.header("Accept", "application/vnd.github+json");
        }
        let mut response = request.call().with_context(|| format!("cannot reach {url}"))?;
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .context("the download was interrupted or is too large")
    }
}

/// `0.10.0` is newer than `0.9.3`: compare number by number, not as text. Missing parts count as 0 (`0.5` is
/// `0.5.0`); a pre-release (`0.6.0-rc.1`) is never offered, and a build suffix of the running version is ignored.
pub fn newer(candidate: &str, current: &str) -> bool {
    if candidate.contains('-') {
        return false;
    }
    let parts = |v: &str| -> Vec<u64> {
        let v = v.trim_start_matches('v');
        let v = v.split(['-', '+']).next().unwrap_or(v);
        let mut parts: Vec<u64> = v.split('.').map(|p| p.trim().parse().unwrap_or(0)).collect();
        while parts.last() == Some(&0) {
            parts.pop();
        }
        parts
    };
    let (c, r) = (parts(candidate), parts(current));
    // the final release is newer than the release candidate that is running
    c > r || (c == r && current.contains('-'))
}

fn release_for(api: ApiRelease, platform: &str) -> Option<Release> {
    let version = api.tag_name.trim_start_matches('v').to_string();
    // exactly the archive of this release for this platform: no `-musl` look-alikes, no other kind of archive
    let ext = if platform.starts_with("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    let wanted = format!("deepdive-v{version}-{platform}.{ext}");
    let asset = api.assets.into_iter().find(|a| a.name == wanted)?;
    Some(Release {
        version,
        // The notes are Markdown; shown as plain text they read better without its marks.
        notes: api
            .body
            .unwrap_or_default()
            .replace("**", "")
            .replace('`', "")
            .trim()
            .to_string(),
        archive: asset.name,
        url: asset.browser_download_url,
        digest: asset.digest,
    })
}

/// The latest published release for this platform, whatever its version.
pub fn latest(http: &dyn Http) -> Result<Option<Release>> {
    let Some(platform) = PLATFORM else { return Ok(None) };
    let bytes = http.get(LATEST, 4 * 1024 * 1024)?;
    let api: ApiRelease = serde_json::from_slice(&bytes).context("unexpected answer from GitHub")?;
    Ok(release_for(api, platform))
}

/// A release that is newer than the running program, if there is one.
pub fn check(http: &dyn Http) -> Result<Option<Release>> {
    Ok(latest(http)?.filter(|r| newer(&r.version, env!("CARGO_PKG_VERSION"))))
}

/// Take the program out of a release archive. Archives hold one folder named like the
/// archive, with `deepdive` (or `deepdive.exe`) inside; on macOS it sits in an
/// application bundle, `deepdive.app/Contents/MacOS/deepdive`.
/// The program is at most `cap` bytes unpacked (an archive may expand far beyond its size).
fn extract(archive: &str, bytes: &[u8], cap: u64) -> Result<Vec<u8>> {
    let mut program = Vec::new();
    if let Some(folder) = archive.strip_suffix(".zip") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).context("the download is not a zip archive")?;
        // older Compress-Archive writes backslashes in the entry names
        let wanted = format!("{folder}/deepdive.exe");
        let name = zip
            .file_names()
            .filter_map(Result::ok)
            .find(|n| n.replace('\\', "/") == wanted)
            .map(|n| n.into_owned())
            .context("the archive does not contain deepdive.exe")?;
        let mut file = zip.by_name(&name)?;
        (&mut file).take(cap + 1).read_to_end(&mut program)?;
    } else if let Some(folder) = archive.strip_suffix(".tar.gz") {
        let wanted = [
            format!("{folder}/deepdive"),
            format!("{folder}/deepdive.app/Contents/MacOS/deepdive"),
        ];
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
        for entry in tar.entries().context("the download is not a tar archive")? {
            let mut entry = entry?;
            if wanted
                .iter()
                .any(|w| entry.path().is_ok_and(|p| p.to_string_lossy() == *w))
            {
                (&mut entry).take(cap + 1).read_to_end(&mut program)?;
                break;
            }
        }
    }
    if program.len() as u64 > cap {
        bail!("the program in {archive} is too large when unpacked; nothing was installed");
    }
    if program.is_empty() {
        bail!("the archive {archive} does not contain the program");
    }
    Ok(program)
}

/// What the installer is doing, for the progress display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Download,
    Verify,
    Unpack,
    Replace,
}

/// Puts the file at the given path in place of the running program.
pub type ReplaceFn = Arc<dyn Fn(&Path) -> Result<()> + Send + Sync>;

/// Deletes the file when dropped (the staged program).
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Downloads a release and puts it in place of the running program.
pub struct Installer {
    pub http: Arc<dyn Http>,
    /// Largest download accepted.
    pub limit: u64,
    /// Where the new program is written before it replaces the old one; `None` (the real thing) is next to the
    /// running program, so that replacing it is a rename on the same disk.
    pub staged: Option<PathBuf>,
    /// Puts the file at the given path in place of the running program.
    pub replace: ReplaceFn,
}

impl Installer {
    /// Replaces the running program, with the real network.
    pub fn system() -> Installer {
        Installer {
            http: Arc::new(UreqHttp::new()),
            limit: MAX_DOWNLOAD,
            staged: None,
            replace: Arc::new(|staged| {
                self_replace::self_replace(staged).context("cannot replace the program (is its folder writable?)")
            }),
        }
    }

    /// Download the release, compare it with the checksum GitHub publishes for it, and only then replace the
    /// program. Any failure leaves the running program as it was. The new version runs from the next start on.
    pub fn install(&self, release: &Release, progress: &dyn Fn(Step)) -> Result<()> {
        let Some(expected) = release.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) else {
            bail!("GitHub published no checksum for this download, so it is not installed");
        };
        progress(Step::Download);
        let bytes = self.http.get(&release.url, self.limit).context("download failed")?;
        if bytes.len() as u64 > self.limit {
            bail!("the download is too large; nothing was installed");
        }
        progress(Step::Verify);
        let actual: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if !actual.eq_ignore_ascii_case(expected) {
            bail!("the download does not match its checksum; nothing was installed");
        }
        progress(Step::Unpack);
        let program = extract(&release.archive, &bytes, self.limit)?;
        progress(Step::Replace);
        let current = std::env::current_exe()?;
        let staged = self.staged.clone().unwrap_or_else(|| current.with_extension("update"));
        // removed on every way out, also when writing or the permissions fail halfway
        let _staged = RemoveOnDrop(staged.clone());
        std::fs::write(&staged, program).with_context(|| format!("cannot write {}", staged.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        }
        let replaced = (self.replace)(&staged);
        replaced?;
        // Inside an application bundle the signature covers the program; sign the bundle
        // again so macOS keeps accepting it. Failing here does not undo the update.
        #[cfg(target_os = "macos")]
        if self.staged.is_none()
            && let Some(bundle) = bundle(&current)
        {
            write_bundle_version(bundle, &release.version);
            sign(bundle);
        }
        Ok(())
    }
}

/// The application bundle the program sits in, if it does.
#[cfg(target_os = "macos")]
fn bundle(program: &Path) -> Option<&Path> {
    program.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"))
}

#[cfg(target_os = "macos")]
fn sign(bundle: &Path) {
    let _ = std::process::Command::new("codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(bundle)
        .output();
}

/// `Info.plist` with another version number in it.
#[cfg(any(target_os = "macos", test))]
fn plist_with_version(plist: &str, version: &str) -> String {
    let mut text = plist.to_string();
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let Some(key_at) = text.find(&format!("<key>{key}</key>")) else {
            continue;
        };
        let Some(open) = text[key_at..].find("<string>").map(|i| key_at + i + "<string>".len()) else {
            continue;
        };
        let Some(close) = text[open..].find("</string>").map(|i| open + i) else {
            continue;
        };
        text.replace_range(open..close, version);
    }
    text
}

/// Put the version into the bundle's `Info.plist`; says whether it changed anything.
#[cfg(target_os = "macos")]
fn write_bundle_version(bundle: &Path, version: &str) -> bool {
    let path = bundle.join("Contents").join("Info.plist");
    let Ok(plist) = std::fs::read_to_string(&path) else {
        return false;
    };
    let wanted = plist_with_version(&plist, version);
    wanted != plist && std::fs::write(&path, wanted).is_ok()
}

/// macOS takes the version it shows under "About deepdive" and in Finder from the bundle's `Info.plist`, and an
/// update replaces only the program inside the bundle: the file is set right at start.
#[cfg(target_os = "macos")]
pub fn sync_bundle_version() {
    let Ok(current) = std::env::current_exe() else {
        return;
    };
    if let Some(bundle) = bundle(&current)
        && write_bundle_version(bundle, env!("CARGO_PKG_VERSION"))
    {
        sign(bundle);
    }
}

/// The command that starts `exe` again with the arguments of this run. `exe` must be the path taken before the
/// update replaced the program: afterwards Linux reports the running program as `... (deleted)`.
pub fn restart_command(exe: &Path) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.args(std::env::args_os().skip(1)).env(RESTART_ENV, "1");
    command
}

/// Start the program again; the caller closes this instance (after `App::shutdown`).
pub fn restart(exe: &Path) -> Result<()> {
    restart_command(exe).spawn().context("cannot start the new version")?;
    Ok(())
}

/// `deepdive --update`: the text for stdout and the exit code (0: newest version or installed, 1: error).
pub fn command(installer: &Installer) -> (String, i32) {
    match latest(installer.http.as_ref()) {
        Ok(None) => (
            format!(
                "There is no deepdive build for this platform ({}).",
                std::env::consts::OS
            ),
            1,
        ),
        Ok(Some(release)) if !newer(&release.version, env!("CARGO_PKG_VERSION")) => (
            format!("deepdive {} is the newest version.", env!("CARGO_PKG_VERSION")),
            0,
        ),
        Ok(Some(release)) => match installer.install(&release, &|_| {}) {
            Ok(()) => (
                format!(
                    "Updated deepdive from {} to {}. The new version runs from the next start.",
                    env!("CARGO_PKG_VERSION"),
                    release.version
                ),
                0,
            ),
            Err(e) => (format!("Update to {} failed: {e:#}", release.version), 1),
        },
        Err(e) => (format!("Cannot look for updates: {e:#}"), 1),
    }
}

/// Where the update of the running app stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    /// No newer version known (not checked, up to date, or the check failed).
    None,
    Available(Release),
    Installing(Release, Step),
    /// The install failed; the running program is unchanged.
    Failed(Release, String),
    /// The new program is in place; the app restarts.
    Installed(Release),
}

enum Msg {
    Checked(Result<Option<Release>>),
    Step(Step),
    Installed(Result<()>),
}

/// The update check and install of the app, on threads; `poll` brings their results to the UI thread.
pub struct Updater {
    pub phase: Phase,
    /// The dialog is open.
    pub open: bool,
    http: Arc<dyn Http>,
    installer: Arc<Installer>,
    notify: Arc<dyn Fn() + Send + Sync>,
    rx: Option<Receiver<Msg>>,
}

impl Updater {
    /// The real thing: GitHub over the network, replacing the running program.
    pub fn system(notify: Arc<dyn Fn() + Send + Sync>) -> Updater {
        let installer = Installer::system();
        Updater::with(installer.http.clone(), installer, notify)
    }

    /// With another transport and another way to replace (tests).
    pub fn with(http: Arc<dyn Http>, installer: Installer, notify: Arc<dyn Fn() + Send + Sync>) -> Updater {
        Updater {
            phase: Phase::None,
            open: false,
            http,
            installer: Arc::new(installer),
            notify,
            rx: None,
        }
    }

    /// Looks for a newer version on a thread, if the user allows it and this is no demo. Says whether it started.
    /// A failing check leaves only a log line.
    pub fn start_check(&mut self, enabled: bool, demo: bool) -> bool {
        if !enabled || demo || self.rx.is_some() {
            return false;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let (http, notify) = (self.http.clone(), self.notify.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Checked(check(http.as_ref())));
            notify();
        });
        true
    }

    /// Installs the offered release on a thread (after the user's click).
    pub fn start_install(&mut self) {
        let release = match &self.phase {
            Phase::Available(r) | Phase::Failed(r, _) => r.clone(),
            _ => return,
        };
        let (tx, rx): (Sender<Msg>, Receiver<Msg>) = mpsc::channel();
        self.rx = Some(rx);
        self.phase = Phase::Installing(release.clone(), Step::Download);
        let (installer, notify) = (self.installer.clone(), self.notify.clone());
        std::thread::spawn(move || {
            let step_tx = tx.clone();
            let step_notify = notify.clone();
            let result = installer.install(&release, &move |step| {
                let _ = step_tx.send(Msg::Step(step));
                step_notify();
            });
            let _ = tx.send(Msg::Installed(result));
            notify();
        });
    }

    /// Takes over what the threads have done since the last frame.
    pub fn poll(&mut self) {
        let Some(rx) = &self.rx else { return };
        loop {
            match rx.try_recv() {
                Ok(Msg::Checked(Ok(Some(release)))) => {
                    log::info!("deepdive {} is available", release.version);
                    self.phase = Phase::Available(release);
                }
                Ok(Msg::Checked(Ok(None))) => {}
                Ok(Msg::Checked(Err(e))) => log::warn!("update check failed: {e:#}"),
                Ok(Msg::Step(step)) => {
                    if let Phase::Installing(release, _) = &self.phase {
                        self.phase = Phase::Installing(release.clone(), step);
                    }
                }
                Ok(Msg::Installed(result)) => {
                    if let Phase::Installing(release, _) = &self.phase {
                        let release = release.clone();
                        self.phase = match result {
                            Ok(()) => Phase::Installed(release),
                            Err(e) => {
                                log::warn!("update to {} failed: {e:#}", release.version);
                                Phase::Failed(release, format!("{e:#}"))
                            }
                        };
                    }
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The archive kind of the platform the tests run on.
    const EXT: &str = if cfg!(windows) { "zip" } else { "tar.gz" };

    #[derive(Default)]
    struct Fake {
        routes: Vec<(String, Result<Vec<u8>, String>)>,
        calls: Mutex<Vec<(String, u64)>>,
    }

    impl Fake {
        fn with(mut self, url: &str, answer: Result<Vec<u8>, &str>) -> Fake {
            self.routes.push((url.into(), answer.map_err(String::from)));
            self
        }
        fn count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

    impl Http for Fake {
        fn get(&self, url: &str, limit: u64) -> Result<Vec<u8>> {
            self.calls.lock().unwrap().push((url.into(), limit));
            match self.routes.iter().find(|(u, _)| u == url) {
                Some((_, Ok(bytes))) => Ok(bytes.clone()),
                Some((_, Err(e))) => Err(anyhow::anyhow!(e.clone())),
                None => Err(anyhow::anyhow!("no route for {url}")),
            }
        }
    }

    fn zip_with(program: &[u8]) -> Vec<u8> {
        let mut zipped = Vec::new();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zipped));
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("deepdive-v1-windows-x86_64/README.md", options).unwrap();
        zip.write_all(b"readme").unwrap();
        zip.start_file("deepdive-v1-windows-x86_64/deepdive.exe", options)
            .unwrap();
        zip.write_all(program).unwrap();
        zip.finish().unwrap();
        zipped
    }

    fn tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (path, content) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, path, *content).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn sha(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let hex: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
        format!("sha256:{hex}")
    }

    fn release(digest: Option<String>) -> Release {
        Release {
            version: "9.9.9".into(),
            notes: "notes".into(),
            archive: "deepdive-v1-windows-x86_64.zip".into(),
            url: "https://example.org/a.zip".into(),
            digest,
        }
    }

    /// An installer that "replaces" by copying the staged file over `target` (a temp file).
    fn installer(http: Arc<Fake>, dir: &Path, target: &Path, limit: u64, replaced: Arc<AtomicUsize>) -> Installer {
        let target = target.to_path_buf();
        Installer {
            http,
            limit,
            staged: Some(dir.join("deepdive.update")),
            replace: Arc::new(move |staged| {
                replaced.fetch_add(1, Ordering::SeqCst);
                std::fs::copy(staged, &target)?;
                Ok(())
            }),
        }
    }

    #[test]
    fn compares_versions_by_number() {
        assert!(newer("0.10.0", "0.9.3"));
        assert!(newer("v1.0.0", "0.99.99"));
        assert!(newer("0.5.1", "0.5"));
        assert!(!newer("0.5.0", "0.5.0"));
        assert!(!newer("0.4.9", "0.5.0"));
    }

    #[test]
    fn prereleases_and_missing_parts_in_versions() {
        assert!(!newer("0.6.0-rc.1", "0.6.0"));
        assert!(!newer("v0.7.0-beta", "0.6.0"), "a pre-release is never offered");
        assert!(!newer("0.6.0-rc.1", "0.5.0"));
        assert!(!newer("0.5.0", "0.5"));
        assert!(!newer("0.5", "0.5.0"));
        assert!(newer("0.5.1", "0.5"));
        assert!(newer("0.6.0", "0.6.0-rc.1"), "the final release follows its candidate");
        assert!(!newer("0.6.0", "0.6.0+build5"));
    }

    #[test]
    fn asset_must_match_the_exact_name_and_kind() {
        let json = r#"{"tag_name":"v0.6.0","assets":[
            {"name":"deepdive-v0.6.0-linux-x86_64-musl.tar.gz","browser_download_url":"https://example.org/musl"},
            {"name":"deepdive-v0.6.0-linux-x86_64.zip","browser_download_url":"https://example.org/wrongext"},
            {"name":"deepdive-v0.6.0-windows-x86_64.tar.gz","browser_download_url":"https://example.org/wrongext2"},
            {"name":"deepdive-v0.5.0-linux-x86_64.tar.gz","browser_download_url":"https://example.org/old"},
            {"name":"deepdive-v0.6.0-linux-x86_64.tar.gz.sig","browser_download_url":"https://example.org/sig"},
            {"name":"deepdive-v0.6.0-linux-x86_64.tar.gz","browser_download_url":"https://example.org/right"},
            {"name":"deepdive-v0.6.0-windows-x86_64.zip","browser_download_url":"https://example.org/winright"}]}"#;
        let linux = release_for(serde_json::from_str(json).unwrap(), "linux-x86_64").unwrap();
        assert_eq!(linux.url, "https://example.org/right");
        let win = release_for(serde_json::from_str(json).unwrap(), "windows-x86_64").unwrap();
        assert_eq!(win.url, "https://example.org/winright");
        let only_decoys = r#"{"tag_name":"v0.6.0","assets":[
            {"name":"deepdive-v0.6.0-linux-x86_64-musl.tar.gz","browser_download_url":"https://example.org/musl"}]}"#;
        assert!(release_for(serde_json::from_str(only_decoys).unwrap(), "linux-x86_64").is_none());
    }

    #[test]
    fn unpacked_size_is_capped() {
        let big = vec![7u8; 5000];
        let zipped = zip_with(&big);
        assert_eq!(
            extract("deepdive-v1-windows-x86_64.zip", &zipped, 5000).unwrap().len(),
            5000
        );
        let err = extract("deepdive-v1-windows-x86_64.zip", &zipped, 4999).unwrap_err();
        assert!(format!("{err:#}").contains("too large"), "{err:#}");
        let tarred = tar_gz(&[("deepdive-v1-linux-x86_64/deepdive", &big)]);
        assert!(extract("deepdive-v1-linux-x86_64.tar.gz", &tarred, 5000).is_ok());
        let err = extract("deepdive-v1-linux-x86_64.tar.gz", &tarred, 100).unwrap_err();
        assert!(format!("{err:#}").contains("too large"), "{err:#}");
    }

    #[test]
    fn staged_file_is_removed_when_replacing_or_writing_fails() {
        let dir = tempfile::tempdir().unwrap();
        let zipped = zip_with(b"new program");
        let rel = release(Some(sha(&zipped)));
        let fake = Arc::new(Fake::default().with(&rel.url, Ok(zipped)));
        // replacing fails
        let failing = Installer {
            http: fake.clone(),
            limit: MAX_DOWNLOAD,
            staged: Some(dir.path().join("deepdive.update")),
            replace: Arc::new(|_| anyhow::bail!("folder is read-only")),
        };
        assert!(failing.install(&rel, &|_| {}).is_err());
        assert!(!dir.path().join("deepdive.update").exists());
        // writing fails (the staged name is taken by a folder): nothing else is damaged, the error says so
        std::fs::create_dir(dir.path().join("taken")).unwrap();
        let unwritable = Installer {
            staged: Some(dir.path().join("taken")),
            replace: Arc::new(|_| panic!("must not be called")),
            ..failing
        };
        let err = unwritable.install(&rel, &|_| {}).unwrap_err();
        assert!(format!("{err:#}").contains("cannot write"), "{err:#}");
        assert!(dir.path().join("taken").is_dir());
    }

    #[test]
    fn restart_starts_the_path_taken_before_the_replacement() {
        // the path of a program that is gone from there (Linux names the replaced running file "... (deleted)")
        let captured = std::path::PathBuf::from("/opt/deepdive/deepdive");
        let command = restart_command(&captured);
        assert_eq!(command.get_program(), captured.as_os_str());
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == RESTART_ENV && v == Some("1".as_ref()))
        );
    }

    #[test]
    fn command_without_a_build_for_the_platform_is_an_error() {
        let json = r#"{"tag_name":"v99.0.0","assets":[{"name":"deepdive-v99.0.0-plan9-mips.zip","browser_download_url":"https://example.org/x"}]}"#;
        let (text, code) = command(&test_installer(
            Fake::default().with(LATEST, Ok(json.as_bytes().to_vec())),
        ));
        assert_eq!(code, 1);
        assert!(text.contains("no deepdive build"), "{text}");
    }

    #[test]
    fn picks_the_archive_for_the_platform() {
        let json = r#"{"tag_name":"v0.6.0","body":"- **news** with `code`\n","assets":[
            {"name":"deepdive-v0.6.0-linux-x86_64.tar.gz","browser_download_url":"https://example.org/l","digest":"sha256:ab"},
            {"name":"other-v0.6.0-windows-x86_64.zip","browser_download_url":"https://example.org/o"},
            {"name":"deepdive-v0.6.0-windows-x86_64.zip","browser_download_url":"https://example.org/w"}]}"#;
        let release = release_for(serde_json::from_str(json).unwrap(), "windows-x86_64").unwrap();
        assert_eq!(
            (release.version.as_str(), release.notes.as_str()),
            ("0.6.0", "- news with code")
        );
        assert_eq!((release.url.as_str(), release.digest), ("https://example.org/w", None));
        let linux = release_for(serde_json::from_str(json).unwrap(), "linux-x86_64").unwrap();
        assert_eq!(linux.digest.as_deref(), Some("sha256:ab"));
        assert!(release_for(serde_json::from_str(json).unwrap(), "macos-arm64").is_none());
    }

    #[test]
    fn latest_reads_the_api_answer_and_check_filters_by_version() {
        let platform = PLATFORM.expect("tests run on a supported platform");
        let json = |v: &str| {
            format!(
                r#"{{"tag_name":"v{v}","assets":[{{"name":"deepdive-v{v}-{platform}.{EXT}","browser_download_url":"https://example.org/x"}}]}}"#
            )
        };
        let newer_fake = Fake::default().with(LATEST, Ok(json("99.0.0").into_bytes()));
        assert_eq!(check(&newer_fake).unwrap().unwrap().version, "99.0.0");
        let calls = newer_fake.calls.lock().unwrap().clone();
        assert_eq!(calls[0].0, LATEST);
        let same = Fake::default().with(LATEST, Ok(json(env!("CARGO_PKG_VERSION")).into_bytes()));
        assert!(latest(&same).unwrap().is_some());
        assert!(check(&same).unwrap().is_none());
        let garbage = Fake::default().with(LATEST, Ok(b"<html>".to_vec()));
        assert!(check(&garbage).is_err());
    }

    #[test]
    fn extracts_the_program_from_zip_and_tar_gz() {
        let zipped = zip_with(b"windows program");
        assert_eq!(
            extract("deepdive-v1-windows-x86_64.zip", &zipped, MAX_DOWNLOAD).unwrap(),
            b"windows program"
        );
        let tarred = tar_gz(&[
            ("deepdive-v1-linux-x86_64/README.md", b"readme"),
            ("deepdive-v1-linux-x86_64/deepdive", b"linux program"),
        ]);
        assert_eq!(
            extract("deepdive-v1-linux-x86_64.tar.gz", &tarred, MAX_DOWNLOAD).unwrap(),
            b"linux program"
        );
        assert!(extract("deepdive-v1-linux-x86_64.tar.gz", &zipped, MAX_DOWNLOAD).is_err());
        let bundled = tar_gz(&[
            ("deepdive-v1-macos-arm64/deepdive.app/Contents/Info.plist", b"plist"),
            (
                "deepdive-v1-macos-arm64/deepdive.app/Contents/MacOS/deepdive",
                b"mac program",
            ),
        ]);
        assert_eq!(
            extract("deepdive-v1-macos-arm64.tar.gz", &bundled, MAX_DOWNLOAD).unwrap(),
            b"mac program"
        );
    }

    #[test]
    fn zip_entry_with_backslashes_is_found() {
        let mut zipped = Vec::new();
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zipped));
        zip.start_file(
            "deepdive-v1-windows-x86_64\\deepdive.exe",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"backslash program").unwrap();
        zip.finish().unwrap();
        assert_eq!(
            extract("deepdive-v1-windows-x86_64.zip", &zipped, MAX_DOWNLOAD).unwrap(),
            b"backslash program"
        );
    }

    #[test]
    fn good_download_replaces_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deepdive.exe");
        std::fs::write(&target, b"old").unwrap();
        let zipped = zip_with(b"new program");
        let rel = release(Some(sha(&zipped)));
        let fake = Arc::new(Fake::default().with(&rel.url, Ok(zipped)));
        let replaced = Arc::new(AtomicUsize::new(0));
        let steps = Mutex::new(Vec::new());
        installer(fake.clone(), dir.path(), &target, MAX_DOWNLOAD, replaced.clone())
            .install(&rel, &|s| steps.lock().unwrap().push(s))
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new program");
        assert_eq!(replaced.load(Ordering::SeqCst), 1);
        assert_eq!(
            *steps.lock().unwrap(),
            vec![Step::Download, Step::Verify, Step::Unpack, Step::Replace]
        );
        assert_eq!(fake.calls.lock().unwrap()[0].1, MAX_DOWNLOAD);
        assert!(
            !dir.path().join("deepdive.update").exists(),
            "staged file is cleaned up"
        );
    }

    #[test]
    fn wrong_digest_does_not_replace() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deepdive.exe");
        std::fs::write(&target, b"old").unwrap();
        let zipped = zip_with(b"evil program");
        let rel = release(Some(sha(b"something else")));
        let fake = Arc::new(Fake::default().with(&rel.url, Ok(zipped)));
        let replaced = Arc::new(AtomicUsize::new(0));
        let err = installer(fake, dir.path(), &target, MAX_DOWNLOAD, replaced.clone())
            .install(&rel, &|_| {})
            .unwrap_err();
        assert!(format!("{err:#}").contains("checksum"), "{err:#}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        assert!(!dir.path().join("deepdive.update").exists());
    }

    #[test]
    fn missing_digest_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deepdive.exe");
        std::fs::write(&target, b"old").unwrap();
        let zipped = zip_with(b"new program");
        let rel = release(None);
        let fake = Arc::new(Fake::default().with(&rel.url, Ok(zipped)));
        let replaced = Arc::new(AtomicUsize::new(0));
        let err = installer(fake.clone(), dir.path(), &target, MAX_DOWNLOAD, replaced.clone())
            .install(&rel, &|_| {})
            .unwrap_err();
        assert!(format!("{err:#}").contains("checksum"), "{err:#}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        assert_eq!(fake.count(), 0, "nothing is even downloaded without a checksum");
    }

    #[test]
    fn oversized_download_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deepdive.exe");
        std::fs::write(&target, b"old").unwrap();
        let zipped = zip_with(b"new program");
        let rel = release(Some(sha(&zipped)));
        // a transport that ignores the limit still must not get through
        let fake = Arc::new(Fake::default().with(&rel.url, Ok(zipped.clone())));
        let replaced = Arc::new(AtomicUsize::new(0));
        let limit = zipped.len() as u64 - 1;
        let err = installer(fake, dir.path(), &target, limit, replaced.clone())
            .install(&rel, &|_| {})
            .unwrap_err();
        assert!(format!("{err:#}").contains("too large"), "{err:#}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old");
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
        // a transport that enforces it fails by itself
        let failing = Arc::new(Fake::default().with(&rel.url, Err("body exceeds limit")));
        assert!(
            installer(failing, dir.path(), &target, limit, replaced.clone())
                .install(&rel, &|_| {})
                .is_err()
        );
        assert_eq!(replaced.load(Ordering::SeqCst), 0);
    }

    fn test_installer(fake: Fake) -> Installer {
        Installer {
            http: Arc::new(fake),
            limit: MAX_DOWNLOAD,
            staged: Some(std::env::temp_dir().join("deepdive-test.update")),
            replace: Arc::new(|_| Ok(())),
        }
    }

    #[test]
    fn sets_the_version_in_a_plist() {
        let plist = "<key>CFBundleShortVersionString</key>\n<string>0.9.3</string>\n<key>CFBundleVersion</key>\n<string>0.9.3</string>\n<key>LSMinimumSystemVersion</key>\n<string>11.0</string>";
        let updated = plist_with_version(plist, "0.10.5");
        assert_eq!(updated.matches("<string>0.10.5</string>").count(), 2);
        assert!(!updated.contains("0.9.3") && updated.contains("<string>11.0</string>"));
        assert_eq!(plist_with_version(&updated, "0.10.5"), updated);
    }

    fn updater(fake: Arc<Fake>) -> Updater {
        let installer = Installer {
            http: fake.clone(),
            limit: MAX_DOWNLOAD,
            staged: Some(std::env::temp_dir().join("deepdive-test.update")),
            replace: Arc::new(|_| Ok(())),
        };
        Updater::with(fake, installer, Arc::new(|| {}))
    }

    fn wait_for(u: &mut Updater, done: impl Fn(&Updater) -> bool) {
        let start = std::time::Instant::now();
        while !done(u) {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "timed out");
            std::thread::sleep(std::time::Duration::from_millis(10));
            u.poll();
        }
    }

    #[test]
    fn check_failure_is_silent() {
        let fake = Arc::new(Fake::default().with(LATEST, Err("offline")));
        let mut u = updater(fake.clone());
        assert!(u.start_check(true, false));
        wait_for(&mut u, |_| fake.count() == 1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        u.poll();
        assert_eq!(u.phase, Phase::None, "no button, no dialog");
        assert!(!u.open);
    }

    #[test]
    fn no_check_when_disabled_or_demo() {
        let fake = Arc::new(Fake::default().with(LATEST, Err("offline")));
        let mut u = updater(fake.clone());
        assert!(!u.start_check(false, false));
        assert!(!u.start_check(true, true));
        assert!(!u.start_check(false, true));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert_eq!(fake.count(), 0);
    }

    #[test]
    fn newer_version_becomes_available_and_install_needs_start_install() {
        let platform = PLATFORM.unwrap();
        let json = format!(
            r#"{{"tag_name":"v99.0.0","assets":[{{"name":"deepdive-v99.0.0-{platform}.{EXT}","browser_download_url":"https://example.org/x","digest":"sha256:00"}}]}}"#
        );
        let fake = Arc::new(Fake::default().with(LATEST, Ok(json.into_bytes())));
        let mut u = updater(fake.clone());
        assert!(u.start_check(true, false));
        wait_for(&mut u, |u| matches!(u.phase, Phase::Available(_)));
        assert_eq!(fake.count(), 1, "only the check, no download");
        // the checksum cannot match: the install fails and says so
        u.start_install();
        wait_for(&mut u, |u| matches!(u.phase, Phase::Failed(..)));
    }

    #[test]
    fn command_reports_up_to_date_and_errors() {
        let platform = PLATFORM.unwrap();
        let v = env!("CARGO_PKG_VERSION");
        let json = format!(
            r#"{{"tag_name":"v{v}","assets":[{{"name":"deepdive-v{v}-{platform}.{EXT}","browser_download_url":"https://example.org/x"}}]}}"#
        );
        let (text, code) = command(&test_installer(Fake::default().with(LATEST, Ok(json.into_bytes()))));
        assert_eq!(code, 0);
        assert!(text.contains(v), "{text}");
        let (text, code) = command(&test_installer(Fake::default().with(LATEST, Err("offline"))));
        assert_eq!(code, 1);
        assert!(text.contains("offline"), "{text}");
    }

    /// Downloads the latest real release and checks it: `cargo test real_release -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_release() {
        let http = UreqHttp::new();
        let release = latest(&http).unwrap().expect("no release for this platform");
        println!("latest release: {} ({})", release.version, release.archive);
        assert!(release.digest.is_some());
    }
}
