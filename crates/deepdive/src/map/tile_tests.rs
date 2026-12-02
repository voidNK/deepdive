use std::io::{Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deepdive_core::config::Config;
use eframe::egui;
use walkers::{TileId, Tiles};

use super::tiles::*;
use super::*;

fn png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(256, 256, image::Rgba([10, 120, 200, 255]));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

#[derive(Clone)]
enum Route {
    Png,
    Status(u16),
    Html,
    Slow(Duration),
    Huge,
    Bytes(Vec<u8>),
}

struct TestServer {
    addr: String,
    hits: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    agents: Arc<Mutex<Vec<String>>>,
}

impl TestServer {
    fn start(route: impl Fn(&str) -> Route + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let hits = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let agents = Arc::new(Mutex::new(Vec::new()));
        let route = Arc::new(route);
        let (h, a, m, ag) = (hits.clone(), active.clone(), max_active.clone(), agents.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (h, a, m, ag, route) = (h.clone(), a.clone(), m.clone(), ag.clone(), route.clone());
                std::thread::spawn(move || {
                    let now = a.fetch_add(1, Ordering::SeqCst) + 1;
                    m.fetch_max(now, Ordering::SeqCst);
                    serve(stream, &*route, &h, &ag);
                    a.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            addr,
            hits,
            max_active,
            agents,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/{{z}}/{{x}}/{{y}}.png", self.addr)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn serve(mut s: TcpStream, route: &dyn Fn(&str) -> Route, hits: &AtomicUsize, agents: &Mutex<Vec<String>>) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    hits.fetch_add(1, Ordering::SeqCst);
    let text = String::from_utf8_lossy(&buf).to_string();
    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
    for line in text.lines() {
        if line.to_ascii_lowercase().starts_with("user-agent:") {
            agents
                .lock()
                .unwrap()
                .push(line["user-agent:".len()..].trim().to_string());
        }
    }
    let (status, ctype, body): (u16, &str, Vec<u8>) = match route(&path) {
        Route::Png => (200, "image/png", png_bytes()),
        Route::Status(c) => (c, "text/plain", b"nope".to_vec()),
        Route::Html => (200, "text/html", b"<html><body>Please log in</body></html>".to_vec()),
        Route::Slow(d) => {
            std::thread::sleep(d);
            (200, "image/png", png_bytes())
        }
        Route::Huge => (200, "image/png", vec![0u8; 3 * 1024 * 1024]),
        Route::Bytes(b) => (200, "image/png", b),
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).and_then(|_| s.write_all(&body));
    let _ = s.flush();
}

fn cfg(server: &TestServer, dir: &Path) -> TileConfig {
    TileConfig {
        url: server.url(),
        cache_dir: dir.to_path_buf(),
        cache_limit_bytes: 500 * 1024 * 1024,
        user_agent: "deepdive-test/1.0".into(),
    }
}

fn tiles(server: &TestServer, dir: &Path) -> DiskTiles {
    DiskTiles::new(cfg(server, dir), Arc::new(UreqFetch::new()), egui::Context::default())
}

fn tiles_with(server: &TestServer, dir: &Path, tuning: Tuning) -> DiskTiles {
    DiskTiles::with_tuning(
        cfg(server, dir),
        Arc::new(UreqFetch::new()),
        egui::Context::default(),
        tuning,
    )
}

fn id(x: u32, y: u32, zoom: u8) -> TileId {
    TileId { x, y, zoom }
}

fn wait_tile(t: &mut DiskTiles, tile: TileId) {
    let start = Instant::now();
    while t.at(tile).is_none() {
        assert!(start.elapsed() < Duration::from_secs(15), "tile {tile:?} never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_idle(t: &DiskTiles) {
    let start = Instant::now();
    while t.stats().in_progress > 0 {
        assert!(start.elapsed() < Duration::from_secs(15), "still busy");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_below(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn write_file(path: &Path, bytes: &[u8], age: Duration) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - age).unwrap();
}

#[test]
fn no_requests_when_disabled() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let ctx = egui::Context::default();
    let mut c = Config {
        tile_url: server.url(),
        ..Config::default()
    };
    assert!(!c.map_enabled);
    assert!(tiles_for(&c, dir.path(), Arc::new(UreqFetch::new()), &ctx).is_none());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(server.hits(), 0);
    assert!(!tile_cache_dir(dir.path()).exists());

    c.map_enabled = true;
    c.tile_cache_mb = 50;
    assert!(tiles_for(&c, dir.path(), Arc::new(UreqFetch::new()), &ctx).is_some());
    assert_eq!(server.hits(), 0, "creating the source alone requests nothing");
}

#[test]
fn tile_is_downloaded_once_and_cached() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    {
        let mut t = tiles(&server, dir.path());
        assert!(t.at(id(1, 2, 3)).is_none(), "first access never blocks");
        wait_tile(&mut t, id(1, 2, 3));
        wait_tile(&mut t, id(1, 2, 3));
    }
    assert_eq!(server.hits(), 1);
    assert!(ud(&server, dir.path()).join("3/1/2.png").is_file());
    assert!(
        files_below(dir.path())
            .iter()
            .all(|p| p.extension().is_some_and(|e| e == "png")),
        "no tmp files left"
    );
    // a fresh instance reads it from disk
    let mut t = tiles(&server, dir.path());
    wait_tile(&mut t, id(1, 2, 3));
    assert_eq!(server.hits(), 1);
}

#[test]
fn user_agent_is_sent() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    wait_tile(&mut t, id(0, 0, 0));
    assert_eq!(server.agents.lock().unwrap().as_slice(), ["deepdive-test/1.0"]);
    assert!(user_agent().starts_with("deepdive/"));
    assert!(user_agent().ends_with("(+https://github.com/voidNK/deepdive)"));
}

#[test]
fn html_or_404_is_not_cached_and_retried_later() {
    for route in [Route::Html, Route::Status(404), Route::Status(429)] {
        let r = route.clone();
        let server = TestServer::start(move |_| r.clone());
        let dir = tempfile::tempdir().unwrap();
        let mut t = tiles(&server, dir.path());
        assert!(t.at(id(1, 1, 2)).is_none());
        wait_idle(&t);
        assert_eq!(server.hits(), 1);
        // asked for in every frame, but not requested again within RETRY_AFTER
        for _ in 0..40 {
            assert!(t.at(id(1, 1, 2)).is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        wait_idle(&t);
        assert_eq!(server.hits(), 1);
        assert!(files_below(dir.path()).is_empty(), "nothing broken in the cache");
    }
}

#[test]
fn failed_tile_is_retried_after_the_wait() {
    let ok = Arc::new(AtomicBool::new(false));
    let o = ok.clone();
    let server = TestServer::start(move |_| {
        if o.load(Ordering::SeqCst) {
            Route::Png
        } else {
            Route::Status(429)
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let tuning = Tuning {
        retry_after: Duration::from_millis(150),
        ..Tuning::default()
    };
    let mut t = tiles_with(&server, dir.path(), tuning);
    assert!(t.at(id(0, 0, 0)).is_none());
    wait_idle(&t);
    assert_eq!(server.hits(), 1);
    ok.store(true, Ordering::SeqCst);
    wait_tile(&mut t, id(0, 0, 0));
    assert_eq!(server.hits(), 2);
}

#[test]
fn oversized_answer_is_rejected() {
    let server = TestServer::start(|_| Route::Huge);
    let fetch = UreqFetch::new();
    let url = format!("http://{}/1/1/1.png", server.addr);
    assert!(fetch.get(&url, "t").is_err());
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    assert!(t.at(id(1, 1, 1)).is_none());
    wait_idle(&t);
    assert!(files_below(dir.path()).is_empty());
}

#[test]
fn fetch_accepts_only_status_200() {
    let server = TestServer::start(|p| {
        if p.contains("ok") {
            Route::Png
        } else {
            Route::Status(404)
        }
    });
    let fetch = UreqFetch::new();
    assert!(fetch.get(&format!("http://{}/ok", server.addr), "t").unwrap().len() > 100);
    assert!(fetch.get(&format!("http://{}/missing", server.addr), "t").is_err());
    assert!(fetch.get("http://127.0.0.1:1/x", "t").is_err());
}

#[test]
fn cache_is_pruned_to_limit() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..30u64 {
        // file 0 is the oldest, file 29 the newest
        write_file(
            &dir.path().join(format!("5/{i}/0.png")),
            &[0u8; 10_000],
            Duration::from_secs((30 - i) * 100),
        );
    }
    prune_cache(dir.path(), 100_000);
    let left = files_below(dir.path());
    let total: u64 = left.iter().map(|p| std::fs::metadata(p).unwrap().len()).sum();
    assert!(total <= 90_000, "{total}");
    assert!(left.len() >= 8, "not pruned further than needed");
    assert!(dir.path().join("5/29/0.png").is_file(), "the newest stay");
    assert!(!dir.path().join("5/0/0.png").exists(), "the oldest go first");
}

#[test]
fn cache_is_pruned_at_start_and_every_nth_write() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    for i in 0..30u64 {
        write_file(
            &ud(&server, dir.path()).join(format!("5/{i}/0.png")),
            &[0u8; 10_000],
            Duration::from_secs((30 - i) * 100),
        );
    }
    let mut c = cfg(&server, dir.path());
    c.cache_limit_bytes = 100_000;
    let t = DiskTiles::new(c, Arc::new(UreqFetch::new()), egui::Context::default());
    let start = Instant::now();
    while files_below(dir.path()).len() > 9 {
        assert!(start.elapsed() < Duration::from_secs(10), "start-up pruning missing");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(t);

    // every 3rd write checks the limit, which only holds 3 tiles
    let dir2 = tempfile::tempdir().unwrap();
    let mut c = cfg(&server, dir2.path());
    c.cache_limit_bytes = 3 * png_bytes().len() as u64;
    let tuning = Tuning {
        prune_every: 3,
        ..Tuning::default()
    };
    let mut t = DiskTiles::with_tuning(c, Arc::new(UreqFetch::new()), egui::Context::default(), tuning);
    for x in 0..9 {
        wait_tile(&mut t, id(x, 0, 4));
    }
    let start = Instant::now();
    while files_below(dir2.path()).len() > 3 {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "write-triggered pruning missing"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn truncated_cache_file_is_refetched() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let full = png_bytes();
    write_file(
        &ud(&server, dir.path()).join("2/1/1.png"),
        &full[..full.len() / 2],
        Duration::ZERO,
    );
    let mut t = tiles(&server, dir.path());
    wait_tile(&mut t, id(1, 1, 2));
    assert_eq!(server.hits(), 1);
    assert_eq!(
        std::fs::read(ud(&server, dir.path()).join("2/1/1.png")).unwrap(),
        full,
        "the bad file was replaced"
    );
}

#[test]
fn at_most_two_parallel_downloads() {
    let server = TestServer::start(|_| Route::Slow(Duration::from_millis(250)));
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    for x in 0..8 {
        let _ = t.at(id(x, 0, 5));
    }
    for x in 0..8 {
        wait_tile(&mut t, id(x, 0, 5));
    }
    assert_eq!(server.hits(), 8);
    assert_eq!(server.max_active.load(Ordering::SeqCst), MAX_PARALLEL_DOWNLOADS);
}

#[test]
fn download_queue_is_lifo_and_capped() {
    let server = TestServer::start(|_| Route::Slow(Duration::from_millis(60)));
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    for x in 0..200 {
        let _ = t.at(id(x, 0, 8));
    }
    // the newest requests are served first; the oldest ones were dropped from the queue
    wait_tile(&mut t, id(199, 0, 8));
    wait_tile(&mut t, id(198, 0, 8));
    assert!(server.hits() < 120, "{}", server.hits());
    wait_idle(&t);
    assert!(server.hits() <= 200);
}

#[test]
fn old_tile_is_shown_and_refreshed_in_the_background() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let path = ud(&server, dir.path()).join("1/0/0.png");
    write_file(&path, &png_bytes(), Duration::from_secs(10 * 3600));
    let mut t = tiles_with(
        &server,
        dir.path(),
        Tuning {
            max_age: Duration::from_secs(3600),
            ..Tuning::default()
        },
    );
    wait_tile(&mut t, id(0, 0, 1));
    let start = Instant::now();
    while server.hits() < 1 || t.stats().in_progress > 0 {
        assert!(start.elapsed() < Duration::from_secs(10), "no refresh");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(server.hits(), 1);
    let age = std::fs::metadata(&path).unwrap().modified().unwrap().elapsed().unwrap();
    assert!(age < Duration::from_secs(3600), "file was rewritten");
    assert!(t.at(id(0, 0, 1)).is_some());
}

#[test]
fn garbage_is_not_a_tile() {
    assert!(decode_tile(&png_bytes()).is_ok());
    assert!(decode_tile(b"<html>hi</html>").is_err());
    assert!(decode_tile(&[]).is_err());
    assert!(decode_tile(&png_bytes()[..40]).is_err());
}

#[test]
fn memory_cache_evicts_least_recently_used() {
    let mut lru = Lru::new(3);
    lru.insert(1, "a");
    lru.insert(2, "b");
    lru.insert(3, "c");
    assert_eq!(lru.get(&1), Some(&"a")); // 2 is now the oldest
    lru.insert(4, "d");
    assert_eq!(lru.len(), 3);
    assert!(lru.get(&2).is_none());
    assert!(lru.get(&1).is_some() && lru.get(&3).is_some() && lru.get(&4).is_some());
    lru.clear();
    assert_eq!(lru.len(), 0);
    assert_eq!(MEMORY_TILES, 256);
}

#[test]
fn clear_cache_removes_everything_and_tolerates_missing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("tiles");
    write_file(&root.join("1/2/3.png"), b"x", Duration::ZERO);
    clear_cache(&root).unwrap();
    assert!(!root.exists());
    clear_cache(&root).unwrap();
}

#[test]
fn constants_and_attribution_follow_the_spec() {
    assert_eq!(MAX_PARALLEL_DOWNLOADS, 2);
    assert_eq!(RETRY_AFTER, Duration::from_secs(60));
    assert_eq!(TILE_MAX_AGE, Duration::from_secs(30 * 24 * 3600));
    assert_eq!(MAX_TILE_BYTES, 2 * 1024 * 1024);
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let t = tiles(&server, dir.path());
    assert_eq!(t.tile_size(), 256);
    let a = t.attribution();
    assert_eq!(a.text, "© OpenStreetMap contributors");
    assert_eq!(a.url, "https://www.openstreetmap.org/copyright");
}

#[test]
fn dark_mode_darkens_the_tiles() {
    let mut img = egui::ColorImage::filled([2, 2], egui::Color32::from_rgb(200, 100, 50));
    darken(&mut img);
    let p = img.pixels[0];
    assert!(p.r() < 200 && p.g() < 100 && p.b() < 50 && p.a() == 255);
}

fn ud(server: &TestServer, root: &Path) -> PathBuf {
    root.join(url_folder(&server.url()))
}

fn png_with_size(w: u32, h: u32) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut png = png_bytes();
    // IHDR data starts at byte 16: width, height; its CRC covers type + data (bytes 12..29)
    png[16..20].copy_from_slice(&w.to_be_bytes());
    png[20..24].copy_from_slice(&h.to_be_bytes());
    let crc = crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    png
}

#[test]
fn huge_declared_dimensions_are_rejected_and_not_cached() {
    assert!(
        decode_tile(&png_with_size(256, 256)).is_ok(),
        "the patch helper itself is sound"
    );
    assert!(decode_tile(&png_with_size(60_000, 60_000)).is_err());
    assert!(decode_tile(&png_with_size(4096, 4096)).is_err());
    let big = png_with_size(60_000, 60_000);
    let server = TestServer::start(move |_| Route::Bytes(big.clone()));
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    assert!(t.at(id(1, 1, 2)).is_none());
    wait_idle(&t);
    assert_eq!(server.hits(), 1);
    assert!(t.at(id(1, 1, 2)).is_none());
    assert!(files_below(dir.path()).is_empty());
}

#[test]
fn other_image_formats_are_rejected() {
    let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]));
    let mut gif = Vec::new();
    img.write_to(&mut Cursor::new(&mut gif), image::ImageFormat::Bmp)
        .unwrap();
    assert!(decode_tile(&gif).is_err());
}

#[test]
fn cache_is_kept_per_tile_url() {
    let a = TestServer::start(|_| Route::Png);
    let b = TestServer::start(|_| Route::Png);
    assert_ne!(url_folder(&a.url()), url_folder(&b.url()));
    assert_eq!(
        url_folder("https://x/{z}/{x}/{y}.png"),
        url_folder("https://x/{z}/{x}/{y}.png")
    );
    assert_eq!(url_folder("x").len(), 16);
    let dir = tempfile::tempdir().unwrap();
    {
        let mut t = tiles(&a, dir.path());
        wait_tile(&mut t, id(1, 1, 2));
    }
    assert!(ud(&a, dir.path()).join("2/1/1.png").is_file());
    // an unkeyed folder of an older version goes away as well
    write_file(&dir.path().join("7/1/1.png"), b"old", Duration::ZERO);
    {
        let mut t = tiles(&b, dir.path());
        wait_tile(&mut t, id(1, 1, 2));
        assert_eq!(b.hits(), 1, "tiles of the old server are not reused");
        let start = Instant::now();
        while ud(&a, dir.path()).exists() || dir.path().join("7").exists() {
            assert!(start.elapsed() < Duration::from_secs(10), "old folders not removed");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    assert!(ud(&b, dir.path()).join("2/1/1.png").is_file());
}

#[test]
fn tiles_beyond_the_highest_zoom_are_never_requested() {
    let server = TestServer::start(|_| Route::Png);
    let dir = tempfile::tempdir().unwrap();
    let mut t = tiles(&server, dir.path());
    assert!(t.at(id(0, 0, MAX_TILE_ZOOM + 1)).is_none());
    assert!(t.at(id(0, 0, 26)).is_none());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(server.hits(), 0);
    wait_tile(&mut t, id(1, 1, MAX_TILE_ZOOM));
    assert_eq!(server.hits(), 1);
}
