//! Full-size images for the lightbox: one background thread decodes the wanted files (the current one first), the
//! app turns finished images into textures. At most [`MAX_WANTED`] images are kept: the current one and its
//! neighbours. The UI only calls [`Viewer::full`].

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use deepdive_core::model::FileId;
use eframe::egui::{self, TextureHandle, TextureOptions};

/// Loads one file at full size, scaled to at most `max_edge` pixels. `Ok(None)` means there is no usable source.
pub type FetchFull = Arc<dyn Fn(FileId, u32) -> Result<Option<egui::ColorImage>, String> + Send + Sync>;

/// The current file and its neighbours.
pub const MAX_WANTED: usize = 3;

/// What the lightbox shows for a file.
pub enum Full {
    Ready(TextureHandle),
    Loading,
    /// No image can be shown (no source, a read error, or no loader at all).
    Unavailable,
}

type Loaded = (FileId, Result<Option<egui::ColorImage>, String>);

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
        let max_edge = state.max_edge;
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
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fetch(id, max_edge)))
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
    textures: HashMap<FileId, TextureHandle>,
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

    /// Once per frame: tells the thread the texture limit, turns finished images into textures.
    pub fn pump(&mut self, ctx: &egui::Context) {
        let Some(loader) = &self.loader else { return };
        let max_edge = ctx.input(|i| i.max_texture_side).max(1) as u32;
        let mut state = loader.shared.lock();
        let changed = state.max_edge != max_edge;
        state.max_edge = max_edge;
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
                Ok(Some(image)) => {
                    let texture = ctx.load_texture(format!("full-{id}"), image, TextureOptions::LINEAR);
                    self.textures.insert(id, texture);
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
        if let Some(texture) = self.textures.get(&id) {
            Full::Ready(texture.clone())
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
