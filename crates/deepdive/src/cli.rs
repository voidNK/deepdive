//! The command line: demo mode, screenshots, update, version and help.

use std::path::PathBuf;

/// Default number of files of the demo index.
pub const DEFAULT_DEMO_FILES: usize = 5_000;
/// Most files of the demo index (it lives in memory).
pub const MAX_DEMO_FILES: usize = 1_000_000;
/// Default pause (seconds) before a screenshot is taken.
pub const DEFAULT_DELAY: f32 = 1.0;

pub const HELP: &str = "deepdive - search photos and videos on your NAS

USAGE: deepdive [OPTIONS]

  --demo                 run on a made-up index in memory; nothing is written, nothing goes over the network
  --demo-files <N>       number of files of the demo index (default 5000)
  --screenshot <DIR>     take the screenshots of the manual into DIR and exit (implies --demo)
  --delay <SECONDS>      pause before each screenshot (default 1)
  --lang <CODE>          language of the demo or the screenshots (de, en, es, fr, pt, it, nl, pl, ru, tr, ja, zh)
  --update               look for a newer version and install it
  -V, --version          print the version
  -h, --help             print this help";

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Args {
    pub demo: bool,
    pub demo_files: usize,
    pub screenshot_dir: Option<PathBuf>,
    pub delay: f32,
    /// Language code; only applied in demo and screenshot mode.
    pub lang: Option<String>,
}

impl Default for Args {
    fn default() -> Args {
        Args {
            demo: false,
            demo_files: DEFAULT_DEMO_FILES,
            screenshot_dir: None,
            delay: DEFAULT_DELAY,
            lang: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Args),
    /// Text for stdout (`--version`, `--help`); the program ends afterwards.
    Print(String),
    Update,
}

/// A wrong command line: the message says what is wrong.
#[derive(Debug, PartialEq, Eq)]
pub struct CliError(pub String);

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

/// The value of `--name`: from `--name=value`, else the next argument.
fn value(name: &str, inline: Option<String>, rest: &mut impl Iterator<Item = String>) -> Result<String, CliError> {
    inline
        .or_else(|| rest.next())
        .ok_or_else(|| CliError(format!("{name} needs a value")))
}

pub fn parse(args: impl Iterator<Item = String>) -> Result<Parsed, CliError> {
    let mut args = args;
    let mut out = Args::default();
    let mut update = false;
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (arg, None),
        };
        match name.as_str() {
            "-V" | "--version" => return Ok(Parsed::Print(format!("deepdive {}", deepdive_core::VERSION))),
            "-h" | "--help" => return Ok(Parsed::Print(HELP.to_string())),
            "--demo" => out.demo = true,
            "--update" => update = true,
            "--demo-files" => {
                let text = value(&name, inline, &mut args)?;
                out.demo_files = text
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=MAX_DEMO_FILES).contains(n))
                    .ok_or_else(|| {
                        CliError(format!(
                            "--demo-files needs a number from 1 to {MAX_DEMO_FILES}, not {text:?}"
                        ))
                    })?;
            }
            "--delay" => {
                let text = value(&name, inline, &mut args)?;
                out.delay = text
                    .parse::<f32>()
                    .ok()
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .ok_or_else(|| CliError(format!("--delay needs seconds (0 or more), not {text:?}")))?;
            }
            "--screenshot" => {
                out.screenshot_dir = Some(PathBuf::from(value(&name, inline, &mut args)?));
                out.demo = true;
            }
            "--lang" => {
                let text = value(&name, inline, &mut args)?;
                if deepdive_core::i18n::Lang::from_code(&text).is_none() {
                    return Err(CliError(format!("--lang: unknown language {text:?}")));
                }
                out.lang = Some(text);
            }
            _ => return Err(CliError(format!("unknown option {name}"))),
        }
    }
    Ok(if update { Parsed::Update } else { Parsed::Run(out) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, CliError> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn cli_parses_all_options() {
        assert_eq!(p(&[]), Ok(Parsed::Run(Args::default())));
        assert_eq!(
            p(&["--demo", "--demo-files", "100000", "--delay", "2.5", "--lang", "de"]),
            Ok(Parsed::Run(Args {
                demo: true,
                demo_files: 100_000,
                delay: 2.5,
                lang: Some("de".into()),
                ..Args::default()
            }))
        );
        // the screenshot mode implies the demo; `--name=value` works too
        assert_eq!(
            p(&["--screenshot=shots"]),
            Ok(Parsed::Run(Args {
                demo: true,
                screenshot_dir: Some("shots".into()),
                ..Args::default()
            }))
        );
        assert_eq!(p(&["--update"]), Ok(Parsed::Update));
        assert_eq!(p(&["-h"]), Ok(Parsed::Print(HELP.to_string())));
        assert_eq!(
            p(&["--version"]),
            Ok(Parsed::Print(format!("deepdive {}", deepdive_core::VERSION)))
        );
        assert_eq!(
            p(&["--demo-files", "1000000"]).map(|r| matches!(r, Parsed::Run(a) if a.demo_files == 1_000_000)),
            Ok(true)
        );
        assert!(p(&["--demo-files", "1000001"]).is_err());
        assert_eq!(Args::default().demo_files, 5000);
    }

    #[test]
    fn screenshot_mode_implies_demo() {
        let Ok(Parsed::Run(args)) = p(&["--screenshot", "out"]) else {
            panic!("parses");
        };
        assert!(args.demo, "screenshots run on the demo index");
        assert_eq!(args.screenshot_dir, Some("out".into()));
        assert_eq!(args.delay, DEFAULT_DELAY);
        // an explicit demo flag changes nothing
        assert_eq!(p(&["--demo", "--screenshot", "out"]), p(&["--screenshot", "out"]));
    }
}
