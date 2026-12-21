//! `--screenshot <DIR>`: takes the screenshots of the manual (fixed scenes, light and dark) and ends the program.
//!
//! Each scene puts the app into a state (`setup`), waits until the search, the details and the thumbnails have
//! arrived and the `--delay` has passed, asks the window for a screenshot (`ViewportCommand::Screenshot`) and
//! writes it as `<scene>-<light|dark>.png`. After the last scene the window closes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deepdive_core::config::ThemeChoice;
use deepdive_core::model::FileId;
use eframe::egui;

use crate::app::{App, View};
use crate::theme;

/// Puts the app into the state of a scene.
pub type Setup = fn(&mut App);

/// One screenshot: the state of the app and the theme.
pub struct Scene {
    pub name: &'static str,
    pub dark: bool,
    /// Puts the app into the state of the scene (the other scenes' leftovers are cleared first by the driver).
    pub setup: Setup,
}

impl Scene {
    /// The file name: `<name>-light.png` or `<name>-dark.png`.
    pub fn file(&self) -> String {
        format!("{}-{}.png", self.name, if self.dark { "dark" } else { "light" })
    }
}

/// The scenes of the manual, each in light and dark.
pub fn scenes() -> Vec<Scene> {
    let setups: [(&str, Setup); 7] = [
        ("grid", |app| app.view = View::Grid),
        ("list", |app| app.view = View::List),
        ("map", |app| app.view = View::Map),
        ("details", select_rich_file),
        ("filters", open_filters),
        ("settings", |app| app.view = View::Settings),
        ("lightbox", open_lightbox),
    ];
    setups
        .into_iter()
        .flat_map(|(name, setup)| [false, true].map(|dark| Scene { name, dark, setup }))
        .collect()
}

/// How many of the loaded hits are looked at when a file with many fields is wanted.
const RICH_CANDIDATES: usize = 60;

/// Selects the loaded file with the most raw fields and unfolds them.
fn select_rich_file(app: &mut App) {
    app.view = View::Grid;
    let Some(store) = app.store().cloned() else { return };
    let best = app
        .lib
        .results
        .hits
        .iter()
        .take(RICH_CANDIDATES)
        .filter_map(|hit| store.file_detail(hit.id).ok())
        .max_by_key(|d| d.tags.len())
        .map(|d| d.id);
    app.lib.selected = best.or_else(|| app.lib.results.hits.first().map(|h| h.id));
    app.lib.scroll_to = app.lib.selected.and_then(|id| app.lib.results.index_of(id));
    app.raw_open = true;
}

/// Opens the large search form on the technical tab with a few fields filled in (the tabs show their counters).
fn open_filters(app: &mut App) {
    app.view = View::Grid;
    app.lib.show_more_filters = true;
    app.lib.form_tab = crate::form::FormTab::Technical;
    let form = &mut app.lib.form;
    form.iso_min = "400".into();
    form.focal_min = "24".into();
    form.f_max = "4".into();
    form.taken_from = chrono::NaiveDate::from_ymd_opt(2021, 1, 1);
    form.make = Some("Canon".into());
}

/// Shows the first photo in the lightbox (the demo has no full-size images: its thumbnail and the hint), marked with
/// four stars and a green colour so that the footer shows both (only the shown hit, not the index).
fn open_lightbox(app: &mut App) {
    app.view = View::Grid;
    let hits = &mut app.lib.results.hits;
    let photo = hits
        .iter()
        .position(|h| h.kind == deepdive_core::model::FileKind::Image);
    if let Some(hit) = photo.or(Some(0)).and_then(|i| hits.get_mut(i)) {
        hit.mark = deepdive_core::model::Mark {
            stars: Some(4),
            color: Some(deepdive_core::model::MarkColor::Green),
        };
        let id = hit.id;
        app.lib.open_lightbox(id);
    }
}

/// Back to the plain library view before the next scene sets itself up.
fn reset(app: &mut App) {
    app.view = View::Grid;
    app.lib.selected = None;
    app.lib.close_lightbox();
    app.lib.show_more_filters = false;
    app.lib.form_tab = crate::form::FormTab::General;
    app.lib.reset_form();
    app.raw_open = false;
}

/// Width of the pictures: the window is 1440 points wide, a high-DPI display captures more pixels than that.
const WIDTH: u32 = 1440;

/// Writes the screenshot as a PNG (best compression: the pictures are mostly flat colour), scaled down to
/// [`WIDTH`] when the capture is wider.
fn save_png(path: &Path, image: &egui::ColorImage) -> Result<(), String> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let [w, h] = image.size;
    let full = image::RgbaImage::from_raw(w as u32, h as u32, image.as_raw().to_vec())
        .ok_or("the screenshot has the wrong size")?;
    // opaque: no alpha channel to store
    let full = image::DynamicImage::ImageRgba8(full).to_rgb8();
    let picture = if full.width() > WIDTH {
        let height = (h as f32 * WIDTH as f32 / w as f32).round() as u32;
        image::imageops::resize(&full, WIDTH, height, image::imageops::FilterType::Lanczos3)
    } else {
        full
    };
    // 6 bits per channel: invisible on screen, but the PNG gets a third smaller (smooth gradients and text edges)
    let mut picture = picture;
    for v in picture.iter_mut() {
        *v = ((*v as u16 + 2) / 4 * 4).min(255) as u8;
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    PngEncoder::new_with_quality(
        std::io::BufWriter::new(file),
        CompressionType::Best,
        FilterType::Adaptive,
    )
    .write_image(
        picture.as_raw(),
        picture.width(),
        picture.height(),
        image::ExtendedColorType::Rgb8,
    )
    .map_err(|e| e.to_string())
}

/// Takes the scenes one after the other.
pub struct Driver {
    dir: PathBuf,
    scenes: Vec<Scene>,
    index: usize,
    /// The scene was set up (theme and state) and its delay runs.
    started: bool,
    frames: u32,
    since: Instant,
    delay: Duration,
    requested: bool,
    /// Set by the screenshot callback: `None` = pending, `Some(Err)` = could not be written.
    outcome: Arc<Mutex<Option<Result<(), String>>>>,
    done: Arc<AtomicBool>,
    /// When the screenshot of the current scene was asked for.
    requested_at: Instant,
    /// How long to wait for the screenshot before the scene is given up.
    timeout: Duration,
    /// Screenshots that could not be written or never arrived.
    failed: Vec<String>,
}

/// How long the window may take to hand over a screenshot.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Number of failed screenshots of this process (read after the window closed for the exit code).
static FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Number of screenshots that failed so far in this process.
pub fn failure_count() -> usize {
    FAILURES.load(Ordering::SeqCst)
}

/// The exit code of the program for that many failed screenshots.
pub fn exit_code(failures: usize) -> i32 {
    i32::from(failures > 0)
}

impl Driver {
    pub fn new(dir: PathBuf, delay: f32) -> Driver {
        Driver {
            dir,
            scenes: scenes(),
            index: 0,
            started: false,
            frames: 0,
            since: Instant::now(),
            delay: Duration::from_secs_f32(delay.max(0.2)),
            requested: false,
            outcome: Arc::new(Mutex::new(None)),
            done: Arc::new(AtomicBool::new(false)),
            requested_at: Instant::now(),
            timeout: REQUEST_TIMEOUT,
            failed: Vec::new(),
        }
    }

    /// Whether the app shows what the scene needs: the index is open, the search answered, the details loaded.
    fn app_is_ready(app: &App) -> bool {
        let lib = &app.lib;
        app.store().is_some()
            && lib.spaces_known
            && lib.results.answered
            && !lib.results.loading
            && lib.selected.is_none_or(|_: FileId| lib.detail.is_some())
    }

    /// One frame: sets the scene up, waits, asks for the screenshot, goes on. Returns `true` when all scenes are done
    /// (the window was asked to close).
    pub fn drive(&mut self, app: &mut App, ctx: &egui::Context) -> bool {
        ctx.request_repaint();
        let scene = &self.scenes[self.index];
        if !self.started {
            if !(app.store().is_some() && app.lib.results.answered && !app.lib.results.loading) {
                return false;
            }
            reset(app);
            app.cfg.theme = if scene.dark {
                ThemeChoice::Dark
            } else {
                ThemeChoice::Light
            };
            theme::apply(ctx, app.cfg.theme);
            (scene.setup)(app);
            self.started = true;
            self.frames = 0;
            self.since = Instant::now();
            return false;
        }
        self.frames += 1;
        if !self.requested {
            if self.frames > 20 && self.since.elapsed() >= self.delay && Self::app_is_ready(app) {
                let path = self.dir.join(scene.file());
                if let Err(e) = std::fs::create_dir_all(&self.dir) {
                    eprintln!("deepdive: cannot create {}: {e}", self.dir.display());
                }
                // fresh state per request: a late answer of a given-up scene cannot count for the next one
                self.outcome = Arc::new(Mutex::new(None));
                self.done = Arc::new(AtomicBool::new(false));
                let (outcome, done) = (self.outcome.clone(), self.done.clone());
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
                    move |image: Arc<egui::ColorImage>| {
                        let result = save_png(&path, &image).map_err(|e| format!("{}: {e}", path.display()));
                        *outcome.lock().unwrap() = Some(result);
                        done.store(true, Ordering::SeqCst);
                    },
                )));
                self.requested = true;
                self.requested_at = Instant::now();
            }
            return false;
        }
        if !self.finish_scene(Instant::now()) {
            return false;
        }
        if self.index == self.scenes.len() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return true;
        }
        false
    }

    /// Collects the answer of the requested screenshot: written, failed or (after the timeout) never arrived. Returns
    /// `true` when the scene is over and the next one may start.
    fn finish_scene(&mut self, now: Instant) -> bool {
        if self.done.swap(false, Ordering::SeqCst) {
            let outcome = self.outcome.lock().unwrap().take();
            if let Some(Err(e)) = outcome {
                self.fail(e);
            }
        } else if now.saturating_duration_since(self.requested_at) >= self.timeout {
            let file = self.scenes[self.index].file();
            self.fail(format!(
                "{file}: the window gave no screenshot within {} s",
                self.timeout.as_secs()
            ));
        } else {
            return false;
        }
        self.index += 1;
        self.started = false;
        self.requested = false;
        true
    }

    fn fail(&mut self, message: String) {
        eprintln!("deepdive: cannot save screenshot {message}");
        FAILURES.fetch_add(1, Ordering::SeqCst);
        self.failed.push(message);
    }

    /// Screenshots that could not be written (empty when all went well).
    pub fn failures(&self) -> &[String] {
        &self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn scenes_are_unique_and_cover_both_themes() {
        let scenes = scenes();
        let files: HashSet<String> = scenes.iter().map(|s| s.file()).collect();
        assert_eq!(files.len(), scenes.len(), "every scene and theme has its own file");
        let names: HashSet<&str> = scenes.iter().map(|s| s.name).collect();
        for expected in ["grid", "list", "map", "details", "filters", "settings", "lightbox"] {
            assert!(names.contains(expected), "scene {expected}");
        }
        for name in names {
            for dark in [false, true] {
                assert_eq!(
                    scenes.iter().filter(|s| s.name == name && s.dark == dark).count(),
                    1,
                    "{name} dark={dark}"
                );
            }
        }
        assert!(files.contains("grid-dark.png") && files.contains("map-light.png"));
        assert!(files.contains("details-dark.png") && files.contains("filters-light.png"));
        assert!(files.contains("lightbox-light.png") && files.contains("lightbox-dark.png"));
    }

    #[test]
    fn wide_captures_are_scaled_to_1440() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("wide.png");
        save_png(&path, &egui::ColorImage::filled([2160, 1350], egui::Color32::WHITE)).unwrap();
        let back = image::open(&path).unwrap();
        assert_eq!((back.width(), back.height()), (1440, 900));
    }

    fn requested(dir: &Path) -> Driver {
        let mut d = Driver::new(dir.to_path_buf(), 0.2);
        d.started = true;
        d.requested = true;
        d.timeout = Duration::from_secs(30);
        d
    }

    #[test]
    fn unwritable_target_is_a_recorded_failure() {
        let tmp = tempfile::tempdir().unwrap();
        // a file where the screenshot folder should be
        let blocker = tmp.path().join("blocked");
        std::fs::write(&blocker, "x").unwrap();
        let image = egui::ColorImage::filled([4, 4], egui::Color32::WHITE);
        assert!(save_png(&blocker.join("grid-dark.png"), &image).is_err());
        let mut d = requested(tmp.path());
        *d.outcome.lock().unwrap() = Some(Err("grid-dark.png: denied".into()));
        d.done.store(true, Ordering::SeqCst);
        assert!(d.finish_scene(Instant::now()), "the scene is over");
        assert_eq!(d.failures(), ["grid-dark.png: denied"]);
        assert_eq!(d.index, 1);
        assert_eq!(exit_code(d.failures().len()), 1);
        assert_eq!(exit_code(0), 0);
    }

    #[test]
    fn missing_screenshot_times_out_and_moves_on() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = requested(tmp.path());
        let t0 = d.requested_at;
        assert!(!d.finish_scene(t0 + Duration::from_secs(29)), "still waiting");
        assert_eq!(d.index, 0);
        assert!(d.finish_scene(t0 + Duration::from_secs(30)), "given up");
        assert_eq!(d.index, 1);
        assert!(!d.started && !d.requested, "the next scene starts afresh");
        assert_eq!(d.failures().len(), 1);
        assert!(d.failures()[0].contains("no screenshot"), "{:?}", d.failures());
    }

    #[test]
    fn png_is_written_and_readable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("x.png");
        let image = egui::ColorImage::filled([30, 20], egui::Color32::from_rgb(10, 20, 30));
        save_png(&path, &image).unwrap();
        let back = image::open(&path).unwrap().to_rgba8();
        assert_eq!((back.width(), back.height()), (30, 20));
        // 6 bits per channel are kept
        let [r, g, b, a] = back.get_pixel(3, 3).0;
        assert!(r.abs_diff(10) <= 2 && g.abs_diff(20) <= 2 && b.abs_diff(30) <= 2 && a == 255);
    }
}
