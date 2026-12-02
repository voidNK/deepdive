//! A `walkers::Tiles` source with its own download threads and a size-limited disk cache.
//!
//! Nothing here runs on the UI thread except looking at a few maps: `DiskTiles::at` only consults the memory
//! cache and the work queues. Disk reads and decoding happen on one loader thread, downloads on at most
//! `MAX_PARALLEL_DOWNLOADS` threads. Only tiles that were asked for are ever fetched.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, ColorImage, Rect, pos2};
use walkers::sources::Attribution;
use walkers::{Stats, Tile, TileId, TilePiece, Tiles};

/// At most this many tiles are downloaded at the same time.
pub const MAX_PARALLEL_DOWNLOADS: usize = 2;
/// A failed tile is asked for again only after this long.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Cached tiles older than this are shown, but fetched again in the background.
pub const TILE_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// Larger answers are rejected.
pub const MAX_TILE_BYTES: u64 = 2 * 1024 * 1024;
/// Tiles of a higher zoom level are never requested (tile servers have none).
pub const MAX_TILE_ZOOM: u8 = 19;
/// Textures kept in memory.
pub const MEMORY_TILES: usize = 256;
/// Tiles waiting for a download (or a disk read); the oldest requests are dropped beyond this.
pub const MAX_QUEUED: usize = 64;
/// The cache limit is checked after this many writes.
pub const PRUNE_EVERY_WRITES: usize = 50;
/// Pruning deletes down to this share of the limit.
const PRUNE_TARGET: f64 = 0.9;
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// Brightness of tiles in dark mode.
const DARK_FACTOR: f32 = 0.55;
/// Decoded tiles larger than this (per side) are not accepted.
const MAX_TILE_SIDE: usize = 2048;

#[derive(Clone, Debug)]
pub struct TileConfig {
    /// Template with `{z}`, `{x}` and `{y}`.
    pub url: String,
    pub cache_dir: PathBuf,
    pub cache_limit_bytes: u64,
    pub user_agent: String,
}

/// Fetches one URL (kept behind a trait so the source can be tested and the transport replaced).
pub trait Fetch: Send + Sync {
    fn get(&self, url: &str, user_agent: &str) -> Result<Vec<u8>, String>;
}

/// `ureq` based fetcher: 15 s limit, status 200 only, answers above `MAX_TILE_BYTES` are errors.
pub struct UreqFetch {
    agent: ureq::Agent,
}

impl UreqFetch {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(FETCH_TIMEOUT))
            .http_status_as_error(false)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl Default for UreqFetch {
    fn default() -> Self {
        Self::new()
    }
}

impl Fetch for UreqFetch {
    fn get(&self, url: &str, user_agent: &str) -> Result<Vec<u8>, String> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", user_agent)
            .call()
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(format!("HTTP status {status}"));
        }
        if let Some(len) = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            && len > MAX_TILE_BYTES
        {
            return Err(format!("answer of {len} bytes is too large"));
        }
        resp.body_mut()
            .with_config()
            .limit(MAX_TILE_BYTES)
            .read_to_vec()
            .map_err(|e| e.to_string())
    }
}

/// Timings that tests shorten; `Default` holds the spec values.
#[derive(Clone, Copy, Debug)]
pub struct Tuning {
    pub retry_after: Duration,
    pub max_age: Duration,
    pub prune_every: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            retry_after: RETRY_AFTER,
            max_age: TILE_MAX_AGE,
            prune_every: PRUNE_EVERY_WRITES,
        }
    }
}

/// Least recently used map with a fixed capacity.
pub(crate) struct Lru<K, V> {
    cap: usize,
    tick: u64,
    map: HashMap<K, (V, u64)>,
}

impl<K: Hash + Eq + Copy, V> Lru<K, V> {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap,
            tick: 0,
            map: HashMap::new(),
        }
    }

    pub(crate) fn get(&mut self, k: &K) -> Option<&V> {
        self.tick += 1;
        let tick = self.tick;
        self.map.get_mut(k).map(|e| {
            e.1 = tick;
            &e.0
        })
    }

    pub(crate) fn insert(&mut self, k: K, v: V) {
        self.tick += 1;
        self.map.insert(k, (v, self.tick));
        if self.map.len() > self.cap
            && let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.1).map(|(k, _)| *k)
        {
            self.map.remove(&oldest);
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear();
    }
}

#[derive(Default)]
struct State {
    /// Tiles somewhere in the pipeline (queued, loading, downloading): never requested twice.
    pending: HashSet<TileId>,
    load_queue: VecDeque<TileId>,
    download_queue: VecDeque<TileId>,
    /// Decoded tiles waiting to become textures on the UI thread.
    ready: Vec<(TileId, ColorImage)>,
    failed: HashMap<TileId, Instant>,
    writes: usize,
    stop: bool,
}

struct Shared {
    cfg: TileConfig,
    /// The cache limit in force (starts as `cfg.cache_limit_bytes`; changed in place by the settings).
    cache_limit: AtomicU64,
    /// `cfg.cache_dir/<hash of the url>`: tiles of another server never mix in.
    dir: PathBuf,
    fetch: Arc<dyn Fetch>,
    ctx: egui::Context,
    tuning: Tuning,
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queues `id` (LIFO, capped); the displaced oldest request is forgotten so that it can be asked for again.
    fn enqueue(&self, id: TileId, download: bool) {
        let mut st = self.lock();
        let queue = if download {
            &mut st.download_queue
        } else {
            &mut st.load_queue
        };
        queue.push_back(id);
        let dropped = (queue.len() > MAX_QUEUED).then(|| queue.pop_front()).flatten();
        if let Some(old) = dropped {
            st.pending.remove(&old);
        }
        drop(st);
        self.wake.notify_all();
    }

    fn finish_ok(&self, id: TileId, image: ColorImage, keep_pending: bool) {
        let mut st = self.lock();
        st.ready.push((id, image));
        if !keep_pending {
            st.pending.remove(&id);
        }
        drop(st);
        self.ctx.request_repaint();
    }

    fn finish_failed(&self, id: TileId) {
        let mut st = self.lock();
        st.failed.insert(id, Instant::now());
        st.pending.remove(&id);
    }

    /// Blocks until `pick` yields a tile or the source is dropped.
    fn next(&self, download: bool) -> Option<TileId> {
        let mut st = self.lock();
        loop {
            if st.stop {
                return None;
            }
            let queue = if download {
                &mut st.download_queue
            } else {
                &mut st.load_queue
            };
            if let Some(id) = queue.pop_back() {
                return Some(id);
            }
            st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

pub struct DiskTiles {
    shared: Arc<Shared>,
    memory: Lru<TileId, Tile>,
    dark: bool,
}

impl DiskTiles {
    /// Changes the cache limit without making a new source (the next write checks it).
    pub fn set_cache_limit(&self, bytes: u64) {
        self.shared.cache_limit.store(bytes, Ordering::Relaxed);
    }

    /// The cache limit in force.
    pub fn cache_limit(&self) -> u64 {
        self.shared.cache_limit.load(Ordering::Relaxed)
    }

    /// Tells sources apart (tests).
    #[cfg(test)]
    pub(crate) fn source_id(&self) -> usize {
        Arc::as_ptr(&self.shared) as usize
    }

    pub fn new(cfg: TileConfig, fetch: Arc<dyn Fetch>, ctx: egui::Context) -> Self {
        Self::with_tuning(cfg, fetch, ctx, Tuning::default())
    }

    pub fn with_tuning(cfg: TileConfig, fetch: Arc<dyn Fetch>, ctx: egui::Context, tuning: Tuning) -> Self {
        let dir = cfg.cache_dir.join(url_folder(&cfg.url));
        let shared = Arc::new(Shared {
            cache_limit: AtomicU64::new(cfg.cache_limit_bytes),
            cfg,
            dir,
            fetch,
            ctx,
            tuning,
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        spawn("tiles-load", &shared, loader_loop);
        for i in 0..MAX_PARALLEL_DOWNLOADS {
            spawn(&format!("tiles-download-{i}"), &shared, download_loop);
        }
        Self {
            shared,
            memory: Lru::new(MEMORY_TILES),
            dark: false,
        }
    }

    /// Dark mode shows darkened tiles. Switching drops the textures in memory; they come back from the disk cache.
    pub fn set_dark(&mut self, dark: bool) {
        if self.dark != dark {
            self.dark = dark;
            self.memory.clear();
            // a decoded tile still waiting is turned into a texture with the new setting
        }
    }

    fn texture(&self, id: TileId, mut image: ColorImage) -> Tile {
        if self.dark {
            darken(&mut image);
        }
        let name = format!("tile-{}-{}-{}", id.zoom, id.x, id.y);
        Tile::Raster(self.shared.ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
    }
}

impl Drop for DiskTiles {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
    }
}

impl Tiles for DiskTiles {
    fn at(&mut self, tile_id: TileId) -> Option<TilePiece> {
        if tile_id.zoom > MAX_TILE_ZOOM {
            return None;
        }
        let shared = self.shared.clone();
        let mut st = shared.lock();
        for (id, image) in std::mem::take(&mut st.ready) {
            let tile = self.texture(id, image);
            self.memory.insert(id, tile);
        }
        if let Some(tile) = self.memory.get(&tile_id) {
            return Some(TilePiece::new(
                tile.clone(),
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            ));
        }
        if st.pending.contains(&tile_id) {
            return None;
        }
        match st.failed.get(&tile_id) {
            Some(at) if at.elapsed() < shared.tuning.retry_after => return None,
            Some(_) => {
                st.failed.remove(&tile_id);
            }
            None => {}
        }
        st.pending.insert(tile_id);
        drop(st);
        shared.enqueue(tile_id, false);
        None
    }

    fn attribution(&self) -> Attribution {
        Attribution {
            text: "© OpenStreetMap contributors",
            url: "https://www.openstreetmap.org/copyright",
            logo_light: None,
            logo_dark: None,
        }
    }

    fn tile_size(&self) -> u32 {
        256
    }

    fn stats(&self) -> Stats {
        Stats {
            in_progress: self.shared.lock().pending.len(),
        }
    }
}

fn spawn(name: &str, shared: &Arc<Shared>, f: fn(&Shared)) {
    let shared = shared.clone();
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(move || f(&shared)) {
        log::error!("cannot start thread {name}: {e}");
    }
}

pub(crate) fn tile_path(dir: &Path, id: TileId) -> PathBuf {
    dir.join(id.zoom.to_string())
        .join(id.x.to_string())
        .join(format!("{}.png", id.y))
}

fn expand_url(template: &str, id: TileId) -> String {
    template
        .replace("{z}", &id.zoom.to_string())
        .replace("{x}", &id.x.to_string())
        .replace("{y}", &id.y.to_string())
}

/// Decodes a PNG or JPEG answer; anything else (an HTML error page, a truncated file) is an error.
pub(crate) fn decode_tile(bytes: &[u8]) -> Result<ColorImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err("not a PNG or JPEG image".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_TILE_SIDE as u32);
    limits.max_image_height = Some(MAX_TILE_SIDE as u32);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?.to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return Err("empty tile".into());
    }
    Ok(ColorImage::from_rgba_unmultiplied([w, h], img.as_raw()))
}

pub(crate) fn darken(image: &mut ColorImage) {
    for p in &mut image.pixels {
        let [r, g, b, a] = p.to_array();
        let f = |c: u8| (f32::from(c) * DARK_FACTOR).round() as u8;
        *p = egui::Color32::from_rgba_premultiplied(f(r), f(g), f(b), a);
    }
}

fn loader_loop(shared: &Shared) {
    remove_other_urls(&shared.cfg.cache_dir, &shared.dir);
    prune_cache(&shared.cfg.cache_dir, shared.cache_limit.load(Ordering::Relaxed));
    while let Some(id) = shared.next(false) {
        let path = tile_path(&shared.dir, id);
        match read_cached(&path) {
            Some((image, modified)) => {
                let stale = modified
                    .elapsed()
                    .map(|age| age > shared.tuning.max_age)
                    .unwrap_or(false);
                shared.finish_ok(id, image, stale);
                if stale {
                    shared.enqueue(id, true);
                }
            }
            None => shared.enqueue(id, true),
        }
    }
}

/// The decoded cache file and its age; a missing file is `None`, a broken one is deleted first.
fn read_cached(path: &Path) -> Option<(ColorImage, SystemTime)> {
    let mut file = std::fs::File::open(path).ok()?;
    let modified = file
        .metadata()
        .and_then(|m| m.modified())
        .unwrap_or_else(|_| SystemTime::now());
    let mut bytes = Vec::new();
    let decoded = file
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())
        .and_then(|_| decode_tile(&bytes));
    drop(file);
    match decoded {
        Ok(image) => Some((image, modified)),
        Err(e) => {
            log::warn!("discarding broken tile {}: {e}", path.display());
            let _ = std::fs::remove_file(path);
            None
        }
    }
}

fn download_loop(shared: &Shared) {
    while let Some(id) = shared.next(true) {
        let url = expand_url(&shared.cfg.url, id);
        let fetched = shared.fetch.get(&url, &shared.cfg.user_agent).and_then(|bytes| {
            if bytes.len() as u64 > MAX_TILE_BYTES {
                return Err(format!("answer of {} bytes is too large", bytes.len()));
            }
            let image = decode_tile(&bytes)?;
            Ok((bytes, image))
        });
        match fetched {
            Ok((bytes, image)) => {
                if let Err(e) = write_atomic(&tile_path(&shared.dir, id), &bytes) {
                    log::warn!("cannot cache tile {id:?}: {e}");
                }
                shared.finish_ok(id, image, false);
                note_write(shared);
            }
            Err(e) => {
                log::warn!("tile {id:?} not available: {e}");
                shared.finish_failed(id);
            }
        }
    }
}

fn note_write(shared: &Shared) {
    let due = {
        let mut st = shared.lock();
        st.writes += 1;
        st.writes.is_multiple_of(shared.tuning.prune_every.max(1))
    };
    if due {
        prune_cache(&shared.cfg.cache_dir, shared.cache_limit.load(Ordering::Relaxed));
    }
}

/// Writes through `<name>.tmp` and a rename, so a reader never sees half a file.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("png.{}.{n}.tmp", std::process::id()));
    let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn collect_files(dir: &Path, out: &mut Vec<(SystemTime, u64, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect_files(&path, out);
        } else {
            out.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), path));
        }
    }
}

/// When the files below `dir` exceed `limit` bytes, deletes the oldest (by modification time) until at most
/// 90 % of the limit is left.
pub fn prune_cache(dir: &Path, limit: u64) {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= limit {
        return;
    }
    let target = (limit as f64 * PRUNE_TARGET) as u64;
    files.sort_by_key(|f| f.0);
    for (_, size, path) in files {
        if total <= target {
            break;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => total = total.saturating_sub(size),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => total = total.saturating_sub(size),
            Err(e) => log::warn!("cannot prune {}: {e}", path.display()),
        }
    }
}

/// Deletes the whole tile cache; a folder that is not there is fine.
pub fn clear_cache(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// A short folder name for a tile URL: FNV-1a (64 bit) in hex. Stable across runs and versions.
pub fn url_folder(url: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in url.trim().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Removes the cache folders of other tile URLs (and the unkeyed folders of older versions) below `root`.
fn remove_other_urls(root: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path != keep
            && path.is_dir()
            && let Err(e) = std::fs::remove_dir_all(&path)
        {
            log::warn!("cannot remove old tile cache {}: {e}", path.display());
        }
    }
}
