//! Search benchmark on 100 000 synthetic files. Run with
//! `cargo test --release -p deepdive-core --test bench -- --ignored --nocapture`.

use deepdive_core::config::SslMode;
use deepdive_core::model::{Extracted, FileKind, RawTag, TagNs};
use deepdive_core::query::{Facet, GpsFilter, MapRequest, Match, Page, Query, TagCond, TagOp};
use deepdive_core::store::pg::PgStore;
use deepdive_core::store::{CopyOptions, FolderAdded, ScannedFile, SqliteStore, Store, copy_store};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

const N: usize = 100_000;
const CENTRES: [(f64, f64); 5] = [(48.0, 11.0), (40.7, -74.0), (35.7, 139.7), (-33.9, 151.2), (51.5, -0.1)];
const MAKES: [&str; 20] = [
    "Canon",
    "Nikon",
    "Sony",
    "Fujifilm",
    "Olympus",
    "Panasonic",
    "Leica",
    "Pentax",
    "Samsung",
    "Apple",
    "Google",
    "Huawei",
    "Xiaomi",
    "GoPro",
    "DJI",
    "Ricoh",
    "Sigma",
    "Hasselblad",
    "Kodak",
    "Casio",
];

fn median(mut f: impl FnMut() -> usize) -> (Duration, usize) {
    let mut times = Vec::new();
    let mut count = 0;
    for _ in 0..5 {
        let t = Instant::now();
        count = f();
        times.push(t.elapsed());
    }
    times.sort();
    (times[2], count)
}

/// Creates a space with one root and fills it with `N` synthetic files; returns the total setup time.
fn fill(s: &dyn Store, backend: &str) -> Duration {
    let root_dir = tempfile::tempdir().unwrap();
    let space = s.create_space("bench").unwrap();
    let FolderAdded::NewRoot(root) = s.add_folder(space, root_dir.path()).unwrap() else {
        panic!("expected a new root")
    };

    let setup = Instant::now();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut next_id = 0usize;
    while next_id < N {
        let end = (next_id + 500).min(N);
        let files: Vec<ScannedFile> = (next_id..end)
            .map(|i| ScannedFile {
                rel_path: format!("d{}/img_{i:06}.jpg", i / 1000),
                name: format!("img_{i:06}.jpg"),
                ext: "jpg".into(),
                kind: FileKind::Image,
                size: 1_000_000 + i as u64,
                mtime: 1,
            })
            .collect();
        s.upsert_scanned(root, &files).unwrap();
        next_id = end;
    }
    println!("[{backend}] upsert_scanned of {N} files: {:.1?}", setup.elapsed());
    let mut save_time = Duration::ZERO;
    let mut done = 0;
    loop {
        let pending = s.pending_meta(2000, None).unwrap();
        if pending.is_empty() {
            break;
        }
        let results: Vec<_> = pending
            .iter()
            .map(|p| {
                let mut e = Extracted::default();
                let m = &mut e.meta;
                m.make = Some(MAKES[rng.below(20) as usize].into());
                m.model = Some(format!("Model {}", rng.below(60)));
                m.taken_at = Some(format!(
                    "{}-{:02}-{:02}T{:02}:{:02}:00",
                    2000 + rng.below(26),
                    1 + rng.below(12),
                    1 + rng.below(28),
                    rng.below(24),
                    rng.below(60)
                ));
                m.iso = Some(100 << rng.below(6));
                if rng.below(100) < 30 {
                    let c = rng.below(100);
                    if c < 70 {
                        let (clat, clon) = CENTRES[(c % 5) as usize];
                        m.lat = Some(clat + rng.unit() - 0.5);
                        m.lon = Some(clon + rng.unit() - 0.5);
                    } else {
                        m.lat = Some(rng.unit() * 140.0 - 70.0);
                        m.lon = Some(rng.unit() * 360.0 - 180.0);
                    }
                }
                if rng.below(20) == 0 {
                    m.description = Some("Urlaub am Meer".into());
                }
                for _ in 0..rng.below(6) {
                    e.keywords.push(format!("kw{}", rng.below(200)));
                }
                e.keywords.sort();
                e.keywords.dedup();
                let serial = format!("SN{}", rng.below(5000));
                e.tags.push(RawTag {
                    ns: TagNs::Exif,
                    key: "LensSerialNumber".into(),
                    val_text: serial,
                    val_num: None,
                });
                for k in 0..14 {
                    let v = rng.below(1000);
                    e.tags.push(RawTag {
                        ns: TagNs::Exif,
                        key: format!("Tag{k}"),
                        val_text: v.to_string(),
                        val_num: Some(v as f64),
                    });
                }
                (p.id, Ok(e))
            })
            .collect();
        let t = Instant::now();
        s.save_extracted(&results).unwrap();
        save_time += t.elapsed();
        done += results.len();
    }
    assert_eq!(done, N);
    println!("[{backend}] save_extracted total: {save_time:.1?}");
    let total = setup.elapsed();
    println!("[{backend}] setup of {N} files: {total:.1?}");
    total
}

/// Runs the six benchmark queries; with `enforce` the speed targets are asserts, otherwise they are only printed.
fn queries(s: &dyn Store, backend: &str, enforce: bool) {
    let page = Page { offset: 0, limit: 200 };
    let d = |y, m, dd| chrono::NaiveDate::from_ymd_opt(y, m, dd).unwrap();
    let mut failures = Vec::new();
    let mut check = |name: &str, limit_ms: u128, min_n: usize, (t, n): (Duration, usize)| {
        println!("[{backend}] {name}: median {t:.1?} ({n} rows) [limit {limit_ms} ms]");
        assert!(n >= min_n, "{name}: only {n} rows, expected >= {min_n}");
        if t.as_millis() >= limit_ms {
            failures.push(format!("{name}: {t:.1?} >= {limit_ms} ms"));
        }
    };

    let q = Query {
        make: Some("Canon".into()),
        taken_from: Some(d(2015, 1, 1)),
        taken_to: Some(d(2016, 12, 31)),
        ..Query::default()
    };
    check(
        "make+2 years",
        300,
        200,
        median(|| s.search(&q, page).unwrap().hits.len()),
    );

    let q = Query {
        text: Some("urlaub".into()),
        ..Query::default()
    };
    check("text", 300, 1, median(|| s.search(&q, page).unwrap().hits.len()));

    let q = Query {
        gps: GpsFilter::Radius {
            lat: 48.0,
            lon: 11.0,
            km: 50.0,
        },
        ..Query::default()
    };
    check(
        "gps radius (total)",
        300,
        1001,
        median(|| s.search(&q, page).unwrap().total as usize),
    );

    let q = Query {
        keywords: vec!["kw7".into(), "kw42".into()],
        keywords_match: Match::All,
        ..Query::default()
    };
    check(
        "keywords all",
        300,
        1,
        median(|| s.search(&q, page).unwrap().hits.len()),
    );

    let q = Query {
        tags: vec![TagCond {
            ns: TagNs::Exif,
            key: "LensSerialNumber".into(),
            op: TagOp::Eq,
            value: "SN1234".into(),
        }],
        ..Query::default()
    };
    check("tag eq", 2000, 1, median(|| s.search(&q, page).unwrap().hits.len()));

    check(
        "facet make",
        300,
        20,
        median(|| s.facet(&Query::default(), Facet::Make, 100).unwrap().len()),
    );

    // Map: whole world at zoom 3 (8 tiles across, 8 cells per tile), then a city section at zoom 12.
    let world = MapRequest {
        min_lat: -90.0,
        min_lon: -180.0,
        max_lat: 90.0,
        max_lon: 180.0,
        cell_deg: 360.0 / 64.0,
    };
    check(
        "map 100k world",
        300,
        1,
        median(|| s.map_clusters(&Query::default(), &world).unwrap().len()),
    );
    let city = MapRequest {
        min_lat: 47.9,
        min_lon: 10.9,
        max_lat: 48.1,
        max_lon: 11.1,
        cell_deg: 360.0 / 4096.0 / 8.0,
    };
    check(
        "map 100k city",
        300,
        1,
        median(|| s.map_clusters(&Query::default(), &city).unwrap().len()),
    );

    if enforce {
        assert!(failures.is_empty(), "targets missed: {failures:?}");
    }
}

/// Drops the test schema again, also when the test fails.
struct PgGuard {
    url: String,
    schemas: Vec<String>,
}

impl Drop for PgGuard {
    fn drop(&mut self) {
        // Schema names are generated in the test (`dd_bench_` + hex), not user input.
        let res = postgres::Client::connect(&self.url, postgres::NoTls).and_then(|mut c| {
            for s in &self.schemas {
                c.batch_execute(&format!("DROP SCHEMA IF EXISTS {s} CASCADE"))?;
            }
            Ok(())
        });
        if let Err(e) = res {
            eprintln!("cleanup of benchmark schemas failed: {e}");
        }
    }
}

#[test]
#[ignore]
fn search_100k_under_300ms() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("bench.db")).unwrap();
    fill(&sqlite, "sqlite");
    queries(&sqlite, "sqlite", true);

    let Some(url) = std::env::var("DEEPDIVE_TEST_PG").ok().filter(|s| !s.is_empty()) else {
        println!("DEEPDIVE_TEST_PG not set: PostgreSQL part skipped");
        return;
    };
    let id = uuid::Uuid::new_v4().simple();
    let (direct, copied) = (format!("dd_bench_{id}"), format!("dd_bench_copy_{id}"));
    let _guard = PgGuard {
        url: url.clone(),
        schemas: vec![direct.clone(), copied.clone()],
    };
    let pg = PgStore::connect_url(&url, &direct, SslMode::Disable).unwrap();
    let write = fill(&pg, "postgres");
    assert!(write < Duration::from_secs(600), "PostgreSQL write took {write:.1?}");
    queries(&pg, "postgres", false);

    let target = PgStore::connect_url(&url, &copied, SslMode::Disable).unwrap();
    let t = Instant::now();
    let counts = copy_store(
        &sqlite,
        &target,
        &CopyOptions::default(),
        &|_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    println!("copy_store SQLite -> PostgreSQL ({N} files): {:.1?}", t.elapsed());
    println!("copied rows per table: {counts:?}");
    queries(&target, "postgres (copied)", false);
}
