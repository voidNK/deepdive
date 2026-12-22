use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::RAW_VIDEO_EXTS;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub image_exts: Vec<String>,
    pub video_exts: Vec<String>,
    /// Version of the default extension lists this file was last upgraded to ([`EXT_DEFAULTS_VERSION`]).
    /// Missing = 0 (not the struct default), so old files get upgraded.
    #[serde(default = "zero_version")]
    pub ext_defaults_version: u32,
    pub exclude_dirs: Vec<String>,
    pub meta_workers: usize,
    pub thumb_workers: usize,
    pub ffprobe_path: Option<PathBuf>,
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_timeout_secs: u64,
    pub scan_on_start: bool,
    pub scan_interval_hours: Option<u32>,
    pub sqlite_path: Option<PathBuf>,
    pub backend: Backend,
    pub postgres: Option<PgConfig>,
    /// UI language (`None` = system language).
    pub language: Option<String>,
    pub theme: ThemeChoice,
    /// Tile size of the result grid in pixels.
    pub grid_tile: u32,
    /// Load map tiles from the internet (off by default: it reveals the viewed area and the IP address).
    pub map_enabled: bool,
    /// Tile server URL template with `{z}`, `{x}` and `{y}`.
    pub tile_url: String,
    /// Size limit of the tile cache in MB ([`TILE_CACHE_MB`]).
    pub tile_cache_mb: u32,
    /// Look for a new version at startup.
    pub check_updates: bool,
    /// How many stars the space key gives in the lightbox (1 to 5).
    pub space_stars: u8,
    /// Edit mode: deepdive may write changed IPTC fields into JPEG files (off by default; only on "Save").
    pub edit_mode: bool,
    /// Width of the left column (search, folders) in points, dragged by the user ([`LEFT_WIDTH`]).
    pub left_width: f32,
    /// Width of the right column (details) in points ([`RIGHT_WIDTH`]).
    pub right_width: f32,
    /// The store the index lived in before the last move, kept until the user deletes it (or says to keep it).
    pub old_store: Option<OldStore>,
    /// Outgoing mail (the password lives in the keychain, never here).
    pub mail: MailConfig,
    /// Local Ollama server.
    pub ollama: OllamaConfig,
    /// Anthropic API (the key lives in the keychain, never here).
    pub anthropic: AnthropicConfig,
}

/// A store the index was moved away from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OldStore {
    Sqlite(PathBuf),
    Postgres(PgConfig),
}

pub const DEFAULT_TILE_URL: &str = "https://tile.openstreetmap.org/{z}/{x}/{y}.png";
pub const TILE_CACHE_MB: std::ops::RangeInclusive<u32> = 50..=5000;

pub const DEFAULT_LEFT_WIDTH: f32 = 280.0;
pub const DEFAULT_RIGHT_WIDTH: f32 = 340.0;
/// The widths the left column may be dragged to.
pub const LEFT_WIDTH: std::ops::RangeInclusive<f32> = 200.0..=600.0;
/// The widths the right column may be dragged to.
pub const RIGHT_WIDTH: std::ops::RangeInclusive<f32> = 260.0..=800.0;

/// `w` within `range`; a value that is no number becomes `default`.
pub fn clamp_width(w: f32, range: &std::ops::RangeInclusive<f32>, default: f32) -> f32 {
    if w.is_finite() {
        w.clamp(*range.start(), *range.end())
    } else {
        default
    }
}

/// A usable tile URL template: http(s) and all of `{z}`, `{x}`, `{y}`.
pub fn valid_tile_url(s: &str) -> bool {
    (s.starts_with("https://") || s.starts_with("http://")) && ["{z}", "{x}", "{y}"].iter().all(|p| s.contains(p))
}

/// Colour scheme of the app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

/// Where the index lives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Sqlite,
    Postgres,
}

/// TLS mode of the PostgreSQL connection (same meaning as libpq's `sslmode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    /// Plain TCP, no encryption.
    Disable,
    /// Encrypted, but the server certificate is not checked (no protection against man-in-the-middle).
    #[default]
    Require,
    /// Encrypted; certificate chain checked against the system roots and the host name verified.
    VerifyFull,
}

/// PostgreSQL connection settings (the password is kept outside the config file).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PgConfig {
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub user: String,
    pub sslmode: SslMode,
    /// Schema holding the deepdive tables (created if missing).
    pub schema: String,
}

impl Default for PgConfig {
    fn default() -> Self {
        PgConfig {
            host: "localhost".into(),
            port: 5432,
            dbname: "deepdive".into(),
            user: "deepdive".into(),
            sslmode: SslMode::Require,
            schema: "public".into(),
        }
    }
}

/// How the SMTP connection is encrypted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailSecurity {
    /// Plain connection upgraded with STARTTLS; a server without STARTTLS is an error.
    #[default]
    StartTls,
    /// TLS from the first byte (implicit TLS, usually port 465).
    Tls,
    /// No encryption at all.
    None,
}

/// SMTP settings for outgoing mail (the password is kept in the keychain).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailConfig {
    pub host: String,
    pub port: u16,
    pub security: MailSecurity,
    pub user: String,
    pub from_address: String,
    /// Optional display name of the sender.
    pub from_name: String,
}

impl Default for MailConfig {
    fn default() -> Self {
        MailConfig {
            host: String::new(),
            port: 587,
            security: MailSecurity::StartTls,
            user: String::new(),
            from_address: String::new(),
            from_name: String::new(),
        }
    }
}

pub const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-5-5";

/// Local Ollama server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OllamaConfig {
    pub url: String,
    /// Chosen model (empty = none chosen yet).
    pub model: String,
}

impl Default for OllamaConfig {
    fn default() -> Self {
        OllamaConfig {
            url: DEFAULT_OLLAMA_URL.into(),
            model: String::new(),
        }
    }
}

/// Anthropic API settings (the API key is kept in the keychain).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnthropicConfig {
    pub model: String,
}

impl Default for AnthropicConfig {
    fn default() -> Self {
        AnthropicConfig {
            model: DEFAULT_ANTHROPIC_MODEL.into(),
        }
    }
}

/// Current version of the default extension lists (1: video RAW formats added).
pub const EXT_DEFAULTS_VERSION: u32 = 1;

fn zero_version() -> u32 {
    0
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

impl Default for Config {
    fn default() -> Self {
        Config {
            image_exts: strings(&[
                "jpg", "jpeg", "heic", "heif", "avif", "png", "tif", "tiff", "webp", "gif", "dng", "cr2", "cr3", "nef",
                "arw", "sr2", "srf", "orf", "rw2", "raf", "srw", "pef",
            ]),
            video_exts: strings(&[
                "mp4", "mov", "m4v", "mkv", "avi", "mts", "m2ts", "3gp", "webm", "wmv", "braw", "r3d", "crm", "ari",
            ]),
            ext_defaults_version: EXT_DEFAULTS_VERSION,
            exclude_dirs: strings(&[
                "@eaDir",
                "#recycle",
                "#snapshot",
                ".@__thumb",
                "$RECYCLE.BIN",
                "System Volume Information",
                ".Trash*",
            ]),
            meta_workers: 4,
            thumb_workers: 2,
            ffprobe_path: None,
            ffmpeg_path: None,
            ffprobe_timeout_secs: 30,
            scan_on_start: true,
            scan_interval_hours: None,
            sqlite_path: None,
            backend: Backend::Sqlite,
            postgres: None,
            language: None,
            theme: ThemeChoice::System,
            grid_tile: 160,
            map_enabled: false,
            tile_url: DEFAULT_TILE_URL.into(),
            tile_cache_mb: 500,
            check_updates: true,
            space_stars: 5,
            edit_mode: false,
            left_width: DEFAULT_LEFT_WIDTH,
            right_width: DEFAULT_RIGHT_WIDTH,
            old_store: None,
            mail: MailConfig::default(),
            ollama: OllamaConfig::default(),
            anthropic: AnthropicConfig::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Config> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg: Config = serde_json::from_str(&text)?;
        cfg.tile_cache_mb = cfg.tile_cache_mb.clamp(*TILE_CACHE_MB.start(), *TILE_CACHE_MB.end());
        cfg.space_stars = cfg.space_stars.clamp(1, 5);
        cfg.left_width = clamp_width(cfg.left_width, &LEFT_WIDTH, DEFAULT_LEFT_WIDTH);
        cfg.right_width = clamp_width(cfg.right_width, &RIGHT_WIDTH, DEFAULT_RIGHT_WIDTH);
        cfg.upgrade_ext_defaults();
        if !valid_tile_url(&cfg.tile_url) {
            cfg.tile_url = DEFAULT_TILE_URL.into();
        }
        Ok(cfg)
    }

    /// One-time upgrade of old files: adds the default extensions introduced since `ext_defaults_version` (the video
    /// RAW formats for version 0). Extensions the user removes afterwards stay removed.
    fn upgrade_ext_defaults(&mut self) {
        if self.ext_defaults_version < 1 {
            for e in RAW_VIDEO_EXTS {
                if !self.video_exts.iter().any(|v| v.eq_ignore_ascii_case(e)) {
                    self.video_exts.push(e.to_string());
                }
            }
        }
        self.ext_defaults_version = self.ext_defaults_version.max(EXT_DEFAULTS_VERSION);
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(".tmp");
        self.save_via(path, &name.to_string_lossy())
    }

    /// Like [`Config::save`], through the temporary file `tmp_name` next to `path`. A writer that may still be busy
    /// with the normal one (the settings thread at exit) must not share its file.
    pub fn save_via(&self, path: &Path, tmp_name: &str) -> anyhow::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_file_name(tmp_name);
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_defaults_for_missing_fields() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, "{}").unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.meta_workers, 4);
        assert!(c.image_exts.contains(&"cr3".to_string()));
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
    }

    #[test]
    fn video_raw_exts_are_added_once_to_old_configs() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"video_exts": ["mp4"]}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.video_exts, ["mp4", "braw", "r3d", "crm", "ari"]);
        assert_eq!(c.ext_defaults_version, 1);
        // already upgraded: the user's list is kept
        std::fs::write(&p, r#"{"ext_defaults_version": 1, "video_exts": ["mp4"]}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.video_exts, ["mp4"]);
        assert_eq!(c.ext_defaults_version, 1);
        // no duplicates when some are already there
        std::fs::write(&p, r#"{"video_exts": ["mp4", "BRAW"]}"#).unwrap();
        assert_eq!(
            Config::load(&p).unwrap().video_exts,
            ["mp4", "BRAW", "r3d", "crm", "ari"]
        );
        let def = Config::default();
        assert_eq!(def.ext_defaults_version, 1);
        for e in RAW_VIDEO_EXTS {
            assert!(def.video_exts.iter().any(|v| v == e));
        }
    }

    #[test]
    fn config_save_is_atomic_and_creates_parent() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("tmp/a/b/config.json");
        let c = Config {
            language: Some("de".into()),
            theme: ThemeChoice::Dark,
            grid_tile: 200,
            ..Config::default()
        };
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
        assert!(!p.with_file_name("config.json.tmp").exists());
        c.save(&p).unwrap(); // overwrite
        assert_eq!(Config::load(&p).unwrap(), c);
    }

    #[test]
    fn config_old_file_without_language_and_theme_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"meta_workers": 3}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!((c.language, c.theme, c.grid_tile), (None, ThemeChoice::System, 160));
    }

    #[test]
    fn space_stars_default_to_five_and_are_clamped() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, "{}").unwrap();
        assert_eq!(Config::load(&p).unwrap().space_stars, 5);
        std::fs::write(&p, r#"{"space_stars": 0}"#).unwrap();
        assert_eq!(Config::load(&p).unwrap().space_stars, 1);
        std::fs::write(&p, r#"{"space_stars": 9}"#).unwrap();
        assert_eq!(Config::load(&p).unwrap().space_stars, 5);
        std::fs::write(&p, r#"{"space_stars": 3}"#).unwrap();
        assert_eq!(Config::load(&p).unwrap().space_stars, 3);
    }

    #[test]
    fn config_without_map_fields_loads_defaults() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"meta_workers": 3}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert!(!c.map_enabled);
        assert_eq!(c.tile_url, DEFAULT_TILE_URL);
        assert_eq!(c.tile_cache_mb, 500);
        assert!(c.check_updates);
        assert!(!c.edit_mode, "edit mode is off unless switched on");
        assert_eq!((c.left_width, c.right_width), (DEFAULT_LEFT_WIDTH, DEFAULT_RIGHT_WIDTH));
        std::fs::write(&p, r#"{"left_width": 5, "right_width": 99999}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(
            (c.left_width, c.right_width),
            (200.0, 800.0),
            "column widths clamped on load"
        );
        std::fs::write(&p, r#"{"tile_cache_mb": 1}"#).unwrap();
        assert_eq!(Config::load(&p).unwrap().tile_cache_mb, 50, "clamped on load");
        std::fs::write(&p, r#"{"tile_cache_mb": 999999}"#).unwrap();
        assert_eq!(Config::load(&p).unwrap().tile_cache_mb, 5000);
        std::fs::write(&p, r#"{"tile_url": "ftp://x/{z}"}"#).unwrap();
        assert_eq!(
            Config::load(&p).unwrap().tile_url,
            DEFAULT_TILE_URL,
            "invalid url falls back"
        );
    }

    #[test]
    fn tile_url_validation() {
        assert!(valid_tile_url(DEFAULT_TILE_URL));
        assert!(valid_tile_url("http://localhost:8080/{z}/{x}/{y}.png"));
        assert!(!valid_tile_url("https://tile.example.org/{x}/{y}.png"));
        assert!(!valid_tile_url("ftp://tile.example.org/{z}/{x}/{y}.png"));
        assert!(!valid_tile_url(""));
    }

    #[test]
    fn save_via_uses_its_own_tmp_file_and_old_store_roundtrips() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        // a stuck writer of the normal tmp file does not matter to a save through another tmp name
        std::fs::write(d.path().join("config.json.tmp"), "half written").unwrap();
        let c = Config {
            old_store: Some(OldStore::Sqlite(PathBuf::from("/old/a.sqlite"))),
            ..Config::default()
        };
        c.save_via(&p, "config.json.exit.tmp").unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
        assert_eq!(
            std::fs::read_to_string(d.path().join("config.json.tmp")).unwrap(),
            "half written"
        );
        assert!(!d.path().join("config.json.exit.tmp").exists(), "renamed away");
        std::fs::write(&p, "{}").unwrap();
        assert_eq!(Config::load(&p).unwrap().old_store, None, "old configs load");
    }

    #[test]
    fn config_without_postgres_section_still_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"meta_workers": 2, "sqlite_path": "/data/i.sqlite"}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(
            (c.meta_workers, c.backend, c.postgres.clone()),
            (2, Backend::Sqlite, None)
        );

        std::fs::write(
            &p,
            r#"{"backend": "postgres", "postgres": {"host": "nas", "sslmode": "verify-full", "user": "me"}}"#,
        )
        .unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.backend, Backend::Postgres);
        let pg = c.postgres.clone().unwrap();
        assert_eq!(
            (pg.host.as_str(), pg.port, pg.sslmode),
            ("nas", 5432, SslMode::VerifyFull)
        );
        assert_eq!((pg.user.as_str(), pg.schema.as_str()), ("me", "public"));
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
    }

    #[test]
    fn config_without_connection_fields_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        std::fs::write(&p, r#"{"meta_workers": 3, "theme": "dark"}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!(c.mail, MailConfig::default());
        assert_eq!((c.mail.port, c.mail.security), (587, MailSecurity::StartTls));
        assert_eq!(c.ollama.url, "http://localhost:11434");
        assert_eq!(c.ollama.model, "");
        assert_eq!(c.anthropic.model, "claude-opus-5-5");
        // a partly filled section keeps the defaults of its missing fields
        std::fs::write(&p, r#"{"mail": {"host": "mail.example.org"}, "ollama": {}}"#).unwrap();
        let c = Config::load(&p).unwrap();
        assert_eq!((c.mail.host.as_str(), c.mail.port), ("mail.example.org", 587));
        assert_eq!(c.ollama.url, DEFAULT_OLLAMA_URL);
    }

    #[test]
    fn connection_config_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("config.json");
        for security in [MailSecurity::StartTls, MailSecurity::Tls, MailSecurity::None] {
            let c = Config {
                mail: MailConfig {
                    host: "smtp.example.org".into(),
                    port: 465,
                    security,
                    user: "me@example.org".into(),
                    from_address: "me@example.org".into(),
                    from_name: "Me".into(),
                },
                ollama: OllamaConfig {
                    url: "http://nas:11434".into(),
                    model: "llava:13b".into(),
                },
                anthropic: AnthropicConfig {
                    model: "claude-sonnet-x".into(),
                },
                ..Config::default()
            };
            c.save(&p).unwrap();
            assert_eq!(Config::load(&p).unwrap(), c);
        }
    }

    #[test]
    fn config_json_never_contains_secret_fields() {
        fn keys(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(m) => {
                    for (k, v) in m {
                        out.push(k.to_lowercase());
                        keys(v, out);
                    }
                }
                serde_json::Value::Array(a) => a.iter().for_each(|v| keys(v, out)),
                _ => {}
            }
        }
        let value = serde_json::to_value(Config::default()).unwrap();
        let mut all = Vec::new();
        keys(&value, &mut all);
        assert!(all.iter().any(|k| k == "mail") && all.iter().any(|k| k == "anthropic"));
        for k in &all {
            assert!(
                !k.contains("password") && !k.contains("secret") && !k.contains("key") && !k.contains("token"),
                "secret-like field {k} in config.json"
            );
        }
    }
}
