//! Thumbnails for the visible tiles: an LRU cache bounded by bytes and a loader with two decoding threads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use deepdive_core::model::{FileId, Thumb};
use eframe::egui;

/// Budget of the texture cache in RGBA bytes.
pub const THUMB_CACHE_BYTES: usize = 192 * 1024 * 1024;
/// Most thumbnail requests waiting for a loader thread; older ones are dropped on overflow.
pub const MAX_PENDING_THUMBS: usize = 256;
/// Most textures the app creates in one frame.
pub const MAX_TEXTURES_PER_FRAME: usize = 32;
const LOADER_THREADS: usize = 2;

/// A cached value with a size in bytes.
pub trait CacheValue {
    fn bytes(&self) -> usize;
}

impl CacheValue for egui::TextureHandle {
    fn bytes(&self) -> usize {
        let [w, h] = self.size();
        w * h * 4
    }
}

/// Least-recently-used cache bounded by the total bytes of its values.
pub struct ThumbCache<V> {
    budget: usize,
    bytes: usize,
    tick: u64,
    /// id -> (value, tick of last use)
    items: HashMap<FileId, (V, u64)>,
    /// tick of last use -> id (oldest first)
    order: BTreeMap<u64, FileId>,
}

impl<V: CacheValue> ThumbCache<V> {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget: budget_bytes,
            bytes: 0,
            tick: 0,
            items: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    /// The value, marked as most recently used.
    pub fn get(&mut self, id: FileId) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.items.get_mut(&id)?;
        self.order.remove(&entry.1);
        entry.1 = tick;
        self.order.insert(tick, id);
        Some(&entry.0)
    }

    /// Stores the value and evicts the oldest ones until the budget fits. A value larger than the whole budget is
    /// not stored.
    pub fn insert(&mut self, id: FileId, value: V) {
        self.remove(id);
        let size = value.bytes();
        if size > self.budget {
            return;
        }
        while self.bytes + size > self.budget {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some((v, _)) = self.items.remove(&oldest) {
                self.bytes -= v.bytes();
            }
        }
        self.tick += 1;
        self.order.insert(self.tick, id);
        self.items.insert(id, (value, self.tick));
        self.bytes += size;
    }

    fn remove(&mut self, id: FileId) {
        if let Some((v, tick)) = self.items.remove(&id) {
            self.order.remove(&tick);
            self.bytes -= v.bytes();
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Fetches the stored thumbnail of a file (the app builds this from the store).
pub type FetchThumb = Arc<dyn Fn(FileId) -> anyhow::Result<Option<Thumb>> + Send + Sync>;

#[derive(Default)]
struct LoaderState {
    /// Waiting requests; the newest is last and is served first.
    stack: Vec<FileId>,
    /// Ids that are waiting, being loaded, or loaded but not yet polled.
    known: HashSet<FileId>,
    done: Vec<(FileId, Option<egui::ColorImage>)>,
    closed: bool,
}

struct Shared {
    state: Mutex<LoaderState>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, LoaderState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Loads and decodes thumbnails on two background threads; the newest requests are served first.
pub struct ThumbLoader {
    shared: Arc<Shared>,
}

impl ThumbLoader {
    /// `notify` is called after each finished thumbnail (the app repaints).
    pub fn new(fetch: FetchThumb, notify: Arc<dyn Fn() + Send + Sync>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(LoaderState::default()),
            wake: Condvar::new(),
        });
        for n in 0..LOADER_THREADS {
            let (shared, fetch, notify) = (shared.clone(), fetch.clone(), notify.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("thumb-loader-{n}"))
                .spawn(move || worker(&shared, &*fetch, &*notify));
            if let Err(e) = spawned {
                log::error!("cannot start a thumbnail thread: {e}");
            }
        }
        Self { shared }
    }

    /// Asks for a thumbnail; ids already waiting, loading or not yet polled are ignored. When more than
    /// `MAX_PENDING_THUMBS` wait, the oldest requests are dropped.
    pub fn request(&self, id: FileId) {
        let mut st = self.shared.lock();
        if !st.known.insert(id) {
            return;
        }
        st.stack.push(id);
        if st.stack.len() > MAX_PENDING_THUMBS {
            let excess = st.stack.len() - MAX_PENDING_THUMBS;
            let dropped: Vec<FileId> = st.stack.drain(..excess).collect();
            for d in dropped {
                st.known.remove(&d);
            }
        }
        drop(st);
        self.shared.wake.notify_one();
    }

    /// Finished thumbnails; `None` = the file has no thumbnail. Does not block.
    pub fn poll(&self) -> Vec<(FileId, Option<egui::ColorImage>)> {
        let mut st = self.shared.lock();
        let done = std::mem::take(&mut st.done);
        for (id, _) in &done {
            st.known.remove(id);
        }
        done
    }
}

impl Drop for ThumbLoader {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.wake.notify_all();
    }
}

type FetchFn = dyn Fn(FileId) -> anyhow::Result<Option<Thumb>> + Send + Sync;

fn worker(shared: &Shared, fetch: &FetchFn, notify: &(dyn Fn() + Send + Sync)) {
    loop {
        let id = {
            let mut st = shared.lock();
            loop {
                if st.closed {
                    return;
                }
                if let Some(id) = st.stack.pop() {
                    break id;
                }
                st = shared.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
        };
        let image = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match fetch(id) {
            Ok(Some(thumb)) => decode(&thumb),
            Ok(None) => None,
            Err(e) => {
                log::warn!("thumbnail {id} not loaded: {e:#}");
                None
            }
        }))
        .unwrap_or_else(|_| {
            log::error!("thumbnail {id}: loading panicked");
            None
        });
        shared.lock().done.push((id, image));
        notify();
    }
}

/// Largest allocation a decode may make: a 320 x 320 RGBA image is 0.4 MiB.
const MAX_DECODE_ALLOC: u64 = 8 * 1024 * 1024;

/// Decodes a stored thumbnail; `None` if it is broken, larger than `THUMB_MAX_EDGE`, or not the size it claims.
fn decode(thumb: &Thumb) -> Option<egui::ColorImage> {
    let edge = deepdive_core::thumb::THUMB_MAX_EDGE;
    let mut limits = image::Limits::no_limits();
    limits.max_image_width = Some(edge);
    limits.max_image_height = Some(edge);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(&thumb.jpeg), image::ImageFormat::Jpeg);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    if (rgba.width(), rgba.height()) != (thumb.width, thumb.height) {
        return None;
    }
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deepdive_core::model::ThumbSource;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct Blob(usize);
    impl CacheValue for Blob {
        fn bytes(&self) -> usize {
            self.0
        }
    }

    #[test]
    fn lru_evicts_oldest_by_bytes() {
        let mut c = ThumbCache::new(100);
        c.insert(1, Blob(40));
        c.insert(2, Blob(40));
        c.insert(3, Blob(40));
        assert!(c.get(1).is_none());
        assert!(c.get(2).is_some() && c.get(3).is_some());
        assert_eq!((c.len(), c.bytes()), (2, 80));
    }

    #[test]
    fn lru_get_refreshes_recency() {
        let mut c = ThumbCache::new(100);
        c.insert(1, Blob(40));
        c.insert(2, Blob(40));
        assert!(c.get(1).is_some());
        c.insert(3, Blob(40));
        assert!(c.get(2).is_none());
        assert!(c.get(1).is_some() && c.get(3).is_some());
    }

    #[test]
    fn lru_skips_oversized() {
        let mut c = ThumbCache::new(100);
        c.insert(1, Blob(40));
        c.insert(2, Blob(101));
        assert!(c.get(2).is_none());
        assert_eq!((c.len(), c.bytes()), (1, 40));
    }

    fn jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(4, 2, image::Rgb([200, 10, 10]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    fn wait_for(loader: &ThumbLoader, n: usize) -> Vec<(FileId, Option<egui::ColorImage>)> {
        let start = Instant::now();
        let mut got = Vec::new();
        while got.len() < n {
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            got.extend(loader.poll());
            std::thread::sleep(Duration::from_millis(10));
        }
        got
    }

    #[test]
    fn loader_dedupes_and_caps_queue() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let fetch: FetchThumb = Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(5));
            Ok(None)
        });
        let loader = ThumbLoader::new(fetch, Arc::new(|| {}));
        for id in 0..300 {
            loader.request(id);
            loader.request(id);
        }
        // Worked off when every fetch was delivered and no new one started for a while (a slow CI machine only
        // takes longer; it does not fail).
        let mut total = 0;
        let start = Instant::now();
        let (mut last, mut quiet_since) = (usize::MAX, Instant::now());
        loop {
            total += loader.poll().len();
            let n = calls.load(Ordering::SeqCst);
            if n != last {
                (last, quiet_since) = (n, Instant::now());
            } else if n > 0 && total == n && quiet_since.elapsed() >= Duration::from_millis(300) {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out: {n} fetches, {total} delivered"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let n = calls.load(Ordering::SeqCst);
        assert!(n <= MAX_PENDING_THUMBS + 2, "{n} fetches");
        assert_eq!(total, n, "every fetch is delivered once");
        assert!(n > 100, "the queue was worked off");
    }

    #[test]
    fn loader_returns_none_without_thumb() {
        let fetch: FetchThumb = Arc::new(|_| Ok(None));
        let loader = ThumbLoader::new(fetch, Arc::new(|| {}));
        loader.request(7);
        let got = wait_for(&loader, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, 7);
        assert!(got[0].1.is_none());
    }

    #[test]
    fn loader_decodes_jpeg() {
        let data = jpeg();
        let fetch: FetchThumb = Arc::new(move |_| {
            Ok(Some(Thumb {
                jpeg: data.clone(),
                width: 4,
                height: 2,
                source: ThumbSource::Decoded,
            }))
        });
        let loader = ThumbLoader::new(fetch, Arc::new(|| {}));
        loader.request(1);
        let got = wait_for(&loader, 1);
        assert_eq!(got[0].1.as_ref().unwrap().size, [4, 2]);
    }

    fn thumb_of(jpeg: Vec<u8>, width: u32, height: u32) -> Thumb {
        Thumb {
            jpeg,
            width,
            height,
            source: ThumbSource::Decoded,
        }
    }

    #[test]
    fn oversized_or_mismatched_jpeg_gives_none_and_loader_keeps_working() {
        let big = {
            let img = image::RgbImage::from_pixel(400, 10, image::Rgb([1, 2, 3]));
            let mut out = std::io::Cursor::new(Vec::new());
            img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
            out.into_inner()
        };
        let small = jpeg();
        let fetch: FetchThumb = Arc::new(move |id| {
            Ok(Some(match id {
                1 => thumb_of(big.clone(), 400, 10),
                2 => thumb_of(small.clone(), 9, 9),
                _ => thumb_of(small.clone(), 4, 2),
            }))
        });
        let loader = ThumbLoader::new(fetch, Arc::new(|| {}));
        for id in 1..=3 {
            loader.request(id);
        }
        let mut got = wait_for(&loader, 3);
        got.sort_by_key(|(id, _)| *id);
        assert!(got[0].1.is_none(), "too wide");
        assert!(got[1].1.is_none(), "size differs from the claimed one");
        assert!(got[2].1.is_some());
    }

    #[test]
    fn panicking_fetch_gives_none_and_releases_the_id() {
        let first = Arc::new(AtomicUsize::new(0));
        let f = first.clone();
        let fetch: FetchThumb = Arc::new(move |id| {
            if id == 1 && f.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("boom");
            }
            Ok(None)
        });
        let loader = ThumbLoader::new(fetch, Arc::new(|| {}));
        loader.request(1);
        let got = wait_for(&loader, 1);
        assert!(got[0].1.is_none());
        loader.request(2);
        assert_eq!(wait_for(&loader, 1)[0].0, 2);
        loader.request(1); // released: asking again works
        assert_eq!(wait_for(&loader, 1)[0].0, 1);
    }
}
