//! Full-size images for the lightbox: one background thread decodes the wanted files (the current one first), the
//! app turns finished images into textures. At most [`MAX_WANTED`] images are kept: the current one and its
//! neighbours. The UI only calls [`Viewer::full`].
//!
//! egui draws textures without mipmaps, so a large photo shrunk to the window would alias. The thread therefore also
//! makes a copy no larger than the screen (a filtered downscale); the lightbox draws it until zooming would enlarge
//! it, and the full image beyond that.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use deepdive_core::model::FileId;
use eframe::egui::{self, TextureHandle, TextureOptions};

/// Loads one file at full size, scaled to at most `max_edge` pixels. `Ok(None)` means there is no usable source.
pub type FetchFull = Arc<dyn Fn(FileId, u32) -> Result<Option<egui::ColorImage>, String> + Send + Sync>;

/// The current file and its neighbours.
pub const MAX_WANTED: usize = 3;

/// A loaded image: the full texture and, for an image larger than the screen, a copy scaled down to it.
#[derive(Clone)]
pub struct Picture {
    pub full: TextureHandle,
    pub screen: Option<TextureHandle>,
}

impl Picture {
    /// The texture to draw the image `shown_px` physical pixels wide: the screen copy as long as it is not
    /// enlarged, the full image beyond that.
    pub fn texture_for(&self, shown_px: f32) -> &TextureHandle {
        match &self.screen {
            Some(copy) if shown_px <= copy.size()[0] as f32 + 0.5 => copy,
            _ => &self.full,
        }
    }
}

/// What the lightbox shows for a file.
pub enum Full {
    Ready(Picture),
    Loading,
    /// No image can be shown (no source, a read error, or no loader at all).
    Unavailable,
}

/// A decoded image and its screen copy (`None`: the image is not larger than the screen).
struct Decoded {
    full: egui::ColorImage,
    screen: Option<egui::ColorImage>,
}

type Loaded = (FileId, Result<Option<Decoded>, String>);

/// `image` scaled down (never up) to fit into `screen` pixels with a smoothing filter; `None` when it already fits
/// or the screen size is not known.
fn screen_copy(image: &egui::ColorImage, screen: [u32; 2]) -> Option<egui::ColorImage> {
    let [w, h] = image.size;
    let [sw, sh] = screen;
    if sw == 0 || sh == 0 || w == 0 || h == 0 {
        return None;
    }
    let scale = (f64::from(sw) / w as f64).min(f64::from(sh) / h as f64);
    if scale >= 1.0 {
        return None;
    }
    let nw = ((w as f64 * scale).round() as u32).clamp(1, sw);
    let nh = ((h as f64 * scale).round() as u32).clamp(1, sh);
    // egui keeps premultiplied alpha, which is also what a filter should average
    let bytes: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
    let src = image::RgbaImage::from_raw(w as u32, h as u32, bytes)?;
    let small = image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle);
    Some(egui::ColorImage::from_rgba_premultiplied(
        [nw as usize, nh as usize],
        small.as_raw(),
    ))
}

#[derive(Default)]
struct State {
    /// Wanted files, the current one first.
    wanted: Vec<FileId>,
    /// Wanted files that were started, finished or failed; they are not started again.
    taken: HashSet<FileId>,
    /// The file the thread works on right now.
    in_flight: Option<FileId>,
    done: Vec<Loaded>,
    closed: bool,
    /// `ctx.input(|i| i.max_texture_side)`, 0 until the first `pump`. Kept under the mutex so a change cannot slip
    /// between the thread's check and its wait.
    max_edge: u32,
    /// The window size in physical pixels, from the last `pump`: the size of the screen copies.
    screen: [u32; 2],
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn worker(
    shared: &Shared,
    fetch: &(dyn Fn(FileId, u32) -> Result<Option<egui::ColorImage>, String> + Send + Sync),
    notify: &(dyn Fn() + Send + Sync),
) {
    let mut state = shared.lock();
    loop {
        if state.closed {
            return;
        }
        let (max_edge, screen) = (state.max_edge, state.screen);
        let next = if max_edge == 0 {
            None
        } else {
            state.wanted.iter().copied().find(|id| !state.taken.contains(id))
        };
        let Some(id) = next else {
            state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        state.taken.insert(id);
        state.in_flight = Some(id);
        drop(state);
        // a decoder panic on a corrupt file must not end the thread (every later image would stay Loading)
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fetch(id, max_edge).map(|image| {
                image.map(|full| Decoded {
                    screen: screen_copy(&full, screen),
                    full,
                })
            })
        }))
        .unwrap_or_else(|_| Err("loading panicked".into()));
        state = shared.lock();
        state.in_flight = None;
        // A file nobody wants any more is dropped (and forgotten, so it can be asked for again later).
        if state.wanted.contains(&id) {
            state.done.push((id, result));
            notify();
        } else {
            state.taken.remove(&id);
        }
    }
}

struct Loader {
    shared: Arc<Shared>,
}

impl Loader {
    /// `None` when the thread cannot be started: the viewer then has no loader and shows every file as unavailable.
    fn new(fetch: FetchFull, notify: Arc<dyn Fn() + Send + Sync>) -> Option<Loader> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        let thread_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("full-loader".into())
            .spawn(move || worker(&thread_shared, &*fetch, &*notify));
        match spawned {
            Ok(_) => Some(Loader { shared }),
            Err(e) => {
                log::error!("cannot start the full-size image thread: {e}");
                None
            }
        }
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.wake.notify_all();
    }
}

#[derive(Default)]
pub struct Viewer {
    loader: Option<Loader>,
    wanted: Vec<FileId>,
    textures: HashMap<FileId, Picture>,
    /// Wanted files whose load failed or had no source; not retried while they stay wanted.
    unavailable: HashSet<FileId>,
}

impl Viewer {
    /// `notify` repaints when an image is decoded.
    pub fn attach_fetch(&mut self, fetch: FetchFull, notify: Arc<dyn Fn() + Send + Sync>) {
        self.loader = Loader::new(fetch, notify);
        self.textures.clear();
        self.unavailable.clear();
        if !self.wanted.is_empty() {
            let wanted = std::mem::take(&mut self.wanted);
            self.want(&wanted);
        }
    }

    pub fn detach(&mut self) {
        self.loader = None;
        self.textures.clear();
        self.unavailable.clear();
    }

    /// The files to show, the current one first (at most [`MAX_WANTED`]). Everything else leaves the cache and the
    /// queue; a result that is still on its way for such a file is dropped.
    pub fn want(&mut self, ids: &[FileId]) {
        let ids = &ids[..ids.len().min(MAX_WANTED)];
        if self.wanted == ids {
            return; // asked for every frame: nothing changed, the thread is not woken
        }
        self.wanted = ids.to_vec();
        let wanted = &self.wanted;
        self.textures.retain(|id, _| wanted.contains(id));
        self.unavailable.retain(|id| wanted.contains(id));
        if let Some(loader) = &self.loader {
            let mut state = loader.shared.lock();
            let in_flight = state.in_flight;
            state.taken.retain(|id| wanted.contains(id) || in_flight == Some(*id));
            state.done.retain(|(id, _)| wanted.contains(id));
            state.wanted = wanted.clone();
            drop(state);
            loader.shared.wake.notify_all();
        }
    }

    /// Once per frame: tells the thread the texture limit and the window size, turns finished images into textures.
    pub fn pump(&mut self, ctx: &egui::Context) {
        let Some(loader) = &self.loader else { return };
        let max_edge = ctx.input(|i| i.max_texture_side).max(1) as u32;
        let pixels = ctx.content_rect().size() * ctx.pixels_per_point();
        let screen = if pixels.is_finite() && pixels.min_elem() >= 1.0 {
            [pixels.x.round() as u32, pixels.y.round() as u32]
        } else {
            [0, 0]
        };
        let mut state = loader.shared.lock();
        let changed = state.max_edge != max_edge;
        state.max_edge = max_edge;
        state.screen = screen;
        let done = std::mem::take(&mut state.done);
        drop(state);
        if changed {
            loader.shared.wake.notify_all();
        }
        for (id, result) in done {
            if !self.wanted.contains(&id) {
                continue;
            }
            match result {
                Ok(Some(decoded)) => {
                    let full = ctx.load_texture(format!("full-{id}"), decoded.full, TextureOptions::LINEAR);
                    let screen = decoded
                        .screen
                        .map(|copy| ctx.load_texture(format!("screen-{id}"), copy, TextureOptions::LINEAR));
                    self.textures.insert(id, Picture { full, screen });
                }
                Ok(None) => {
                    self.unavailable.insert(id);
                }
                Err(e) => {
                    log::warn!("cannot load file {id} at full size: {e}");
                    self.unavailable.insert(id);
                }
            }
        }
    }

    pub fn full(&self, id: FileId) -> Full {
        if let Some(picture) = self.textures.get(&id) {
            Full::Ready(picture.clone())
        } else if self.loader.is_none() || self.unavailable.contains(&id) {
            Full::Unavailable
        } else {
            Full::Loading
        }
    }

    #[cfg(test)]
    fn textures(&self) -> usize {
        self.textures.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(20);

    fn img() -> egui::ColorImage {
        egui::ColorImage::filled([4, 4], egui::Color32::RED)
    }

    /// A fake fetch: logs the ids, reports each start on `entered`, and blocks ids in `blocked` until `release`.
    struct Fake {
        log: Arc<Mutex<Vec<FileId>>>,
        entered: mpsc::Receiver<FileId>,
        release: mpsc::Sender<()>,
        fetch: FetchFull,
    }

    fn fake(blocked: &'static [FileId], result: fn(FileId) -> Result<Option<egui::ColorImage>, String>) -> Fake {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let l = log.clone();
        let fetch: FetchFull = Arc::new(move |id, _edge| {
            l.lock().unwrap().push(id);
            entered_tx.send(id).unwrap();
            if blocked.contains(&id) {
                release_rx.lock().unwrap().recv_timeout(WAIT).unwrap();
            }
            result(id)
        });
        Fake {
            log,
            entered,
            release,
            fetch,
        }
    }

    fn viewer(f: &Fake) -> Viewer {
        let mut v = Viewer::default();
        v.attach_fetch(f.fetch.clone(), Arc::new(|| {}));
        v.pump(&egui::Context::default()); // tells the thread the texture limit
        v
    }

    fn pump_until(v: &mut Viewer, ctx: &egui::Context, mut done: impl FnMut(&Viewer) -> bool) {
        let start = Instant::now();
        while !done(v) {
            v.pump(ctx);
            assert!(start.elapsed() < WAIT, "timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn ready(v: &Viewer, id: FileId) -> bool {
        matches!(v.full(id), Full::Ready(_))
    }

    #[test]
    fn wanted_image_becomes_ready() {
        let ctx = egui::Context::default();
        let f = fake(&[], |_| Ok(Some(img())));
        let mut v = viewer(&f);
        v.want(&[1]);
        assert!(matches!(v.full(1), Full::Loading));
        pump_until(&mut v, &ctx, |v| ready(v, 1));
    }

    #[test]
    fn keeps_at_most_the_wanted_three() {
        let ctx = egui::Context::default();
        let f = fake(&[], |_| Ok(Some(img())));
        let mut v = viewer(&f);
        v.want(&[1, 2, 3]);
        pump_until(&mut v, &ctx, |v| (1..=3).all(|i| ready(v, i)));
        v.want(&[4, 5, 6]);
        assert!(matches!(v.full(1), Full::Loading));
        pump_until(&mut v, &ctx, |v| (4..=6).all(|i| ready(v, i)));
        assert!(v.textures() <= 3);
        assert!(matches!(v.full(2), Full::Loading));
    }

    #[test]
    fn results_for_unwanted_files_are_dropped() {
        let ctx = egui::Context::default();
        let f = fake(&[1], |_| Ok(Some(img())));
        let mut v = viewer(&f);
        v.want(&[1]);
        assert_eq!(f.entered.recv_timeout(WAIT).unwrap(), 1);
        v.want(&[2]);
        f.release.send(()).unwrap();
        pump_until(&mut v, &ctx, |v| ready(v, 2));
        assert!(!ready(&v, 1));
        assert_eq!(v.textures(), 1);
    }

    #[test]
    fn stale_requests_are_not_fetched() {
        let ctx = egui::Context::default();
        let f = fake(&[1], |_| Ok(Some(img())));
        let mut v = viewer(&f);
        v.want(&[1]);
        assert_eq!(f.entered.recv_timeout(WAIT).unwrap(), 1);
        v.want(&[2]);
        v.want(&[3]);
        f.release.send(()).unwrap();
        pump_until(&mut v, &ctx, |v| ready(v, 3));
        assert_eq!(*f.log.lock().unwrap(), vec![1, 3]);
    }

    #[test]
    fn fetch_error_is_unavailable_and_not_retried() {
        let ctx = egui::Context::default();
        let f = fake(&[], |_| Err("boom".into()));
        let mut v = viewer(&f);
        v.want(&[1]);
        pump_until(&mut v, &ctx, |v| matches!(v.full(1), Full::Unavailable));
        for _ in 0..20 {
            v.pump(&ctx);
            v.want(&[1]);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(v.full(1), Full::Unavailable));
        let calls = AtomicUsize::new(f.log.lock().unwrap().len());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_panicking_fetch_is_unavailable_and_the_thread_goes_on() {
        let ctx = egui::Context::default();
        let f = fake(&[], |id| {
            if id == 1 {
                panic!("corrupt file")
            } else {
                Ok(Some(img()))
            }
        });
        let mut v = viewer(&f);
        v.want(&[1]);
        pump_until(&mut v, &ctx, |v| matches!(v.full(1), Full::Unavailable));
        v.want(&[2]);
        pump_until(&mut v, &ctx, |v| ready(v, 2));
    }

    #[test]
    fn the_screen_copy_is_drawn_until_it_would_be_enlarged() {
        let ctx = egui::Context::default();
        let tex = |name: &str, w| {
            ctx.load_texture(
                name,
                egui::ColorImage::filled([w, w / 2], egui::Color32::RED),
                TextureOptions::LINEAR,
            )
        };
        let picture = Picture {
            full: tex("full", 2000),
            screen: Some(tex("screen", 500)),
        };
        assert_eq!(picture.texture_for(300.0).id(), picture.screen.as_ref().unwrap().id());
        assert_eq!(picture.texture_for(500.0).id(), picture.screen.as_ref().unwrap().id());
        assert_eq!(picture.texture_for(501.0).id(), picture.full.id());
        let single = Picture {
            full: tex("small", 800),
            screen: None,
        };
        assert_eq!(single.texture_for(100.0).id(), single.full.id());
    }

    #[test]
    fn a_large_image_gets_a_screen_copy_within_the_screen() {
        let big = egui::ColorImage::filled([800, 400], egui::Color32::RED);
        let copy = screen_copy(&big, [200, 150]).expect("a screen copy");
        assert_eq!(copy.size, [200, 100]);
        let tall = egui::ColorImage::filled([300, 900], egui::Color32::RED);
        let copy = screen_copy(&tall, [200, 150]).expect("a screen copy");
        assert!(copy.size[0] <= 200 && copy.size[1] <= 150, "{:?}", copy.size);
        assert_eq!(copy.size[1], 150);
    }

    #[test]
    fn an_image_no_larger_than_the_screen_gets_no_copy() {
        for size in [[200, 100], [200, 150], [10, 10]] {
            let small = egui::ColorImage::filled(size, egui::Color32::RED);
            assert!(screen_copy(&small, [200, 150]).is_none(), "{size:?}");
        }
        // no screen size yet (or a broken one): never a copy
        let big = egui::ColorImage::filled([800, 400], egui::Color32::RED);
        assert!(screen_copy(&big, [0, 0]).is_none());
    }

    /// A context whose screen is `w` x `h` points at 1 pixel per point.
    fn ctx_with_screen(w: f32, h: f32) -> egui::Context {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h))),
            ..Default::default()
        };
        ctx.begin_pass(raw);
        ctx.end_pass().textures_delta.clear();
        ctx
    }

    #[test]
    fn a_ready_image_larger_than_the_screen_carries_a_screen_copy() {
        let ctx = ctx_with_screen(16.0, 16.0);
        let f = fake(&[], |id| {
            Ok(Some(if id == 1 {
                egui::ColorImage::filled([64, 32], egui::Color32::RED)
            } else {
                egui::ColorImage::filled([8, 8], egui::Color32::RED)
            }))
        });
        let mut v = Viewer::default();
        v.attach_fetch(f.fetch.clone(), Arc::new(|| {}));
        v.want(&[1, 2]);
        pump_until(&mut v, &ctx, |v| ready(v, 1) && ready(v, 2));
        let Full::Ready(big) = v.full(1) else { unreachable!() };
        assert_eq!(big.full.size(), [64, 32]);
        assert_eq!(big.screen.map(|t| t.size()), Some([16, 8]));
        let Full::Ready(small) = v.full(2) else { unreachable!() };
        assert!(small.screen.is_none());
    }

    #[test]
    fn no_source_is_unavailable() {
        let ctx = egui::Context::default();
        let f = fake(&[], |_| Ok(None));
        let mut v = viewer(&f);
        v.want(&[1]);
        pump_until(&mut v, &ctx, |v| matches!(v.full(1), Full::Unavailable));
    }

    #[test]
    fn without_a_fetch_everything_is_unavailable() {
        let mut v = Viewer::default();
        v.want(&[1]);
        assert!(matches!(v.full(1), Full::Unavailable));
    }

    #[test]
    fn wanted_files_load_after_reattach_with_only_a_pump() {
        let ctx = egui::Context::default();
        let f = fake(&[], |_| Ok(Some(img())));
        let mut v = Viewer::default();
        v.want(&[1]);
        v.detach();
        // attach re-applies the wanted files; no further want(), the first pump alone must start the load
        v.attach_fetch(f.fetch.clone(), Arc::new(|| {}));
        pump_until(&mut v, &ctx, |v| ready(v, 1));
    }
}
