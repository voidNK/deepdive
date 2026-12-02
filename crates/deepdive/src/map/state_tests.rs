use std::sync::Arc;
use std::time::{Duration, Instant};

use deepdive_core::config::Config;
use deepdive_core::query::{MapCluster, MapRequest, Query};
use walkers::{MercatorProjection, Projection, lat_lon};

use super::*;

fn area(min_lat: f64, min_lon: f64, max_lat: f64, max_lon: f64, cell_deg: f64) -> MapRequest {
    MapRequest {
        min_lat,
        min_lon,
        max_lat,
        max_lon,
        cell_deg,
    }
}

fn cluster(lat: f64, lon: f64, count: u64) -> MapCluster {
    MapCluster {
        lat,
        lon,
        count,
        file_id: (count == 1).then_some(1),
    }
}

/// `old` with edge `edge` (0 = min_lat, 1 = min_lon, 2 = max_lat, 3 = max_lon) moved by `delta`.
fn moved(old: MapRequest, edge: usize, delta: f64) -> MapRequest {
    let mut new = old;
    match edge {
        0 => new.min_lat += delta,
        1 => new.min_lon += delta,
        2 => new.max_lat += delta,
        _ => new.max_lon += delta,
    }
    new
}

#[test]
fn needs_refresh_cases() {
    let old = area(10.0, 20.0, 20.0, 40.0, 1.0);
    // nothing changed
    assert!(!needs_refresh(&old, &old, 1.0));
    // every edge: half a cell is still fine, more is not
    for edge in 0..4 {
        for delta in [0.4, -0.4] {
            assert!(
                !needs_refresh(&old, &moved(old, edge, delta), 1.0),
                "edge {edge} by {delta}"
            );
        }
        for delta in [0.6, -0.6] {
            assert!(
                needs_refresh(&old, &moved(old, edge, delta), 1.0),
                "edge {edge} by {delta}"
            );
        }
    }
    // a pan of the whole section
    assert!(needs_refresh(&old, &area(10.0, 30.0, 20.0, 50.0, 1.0), 1.0));
    // zoom: the cell size changes by more than half a cell, in both directions
    assert!(!needs_refresh(&old, &area(10.0, 20.0, 20.0, 40.0, 1.2), 1.2));
    assert!(needs_refresh(&old, &area(10.0, 20.0, 20.0, 40.0, 0.5), 0.5));
    assert!(needs_refresh(&old, &area(10.0, 20.0, 20.0, 40.0, 2.0), 2.0));
    assert!(needs_refresh(
        &area(0.0, 0.0, 1.0, 1.0, 4.0),
        &area(0.0, 0.0, 1.0, 1.0, 1.0),
        1.0
    ));
    // a section that is not a number cannot be kept
    let mut nan = old;
    nan.min_lat = f64::NAN;
    assert!(needs_refresh(&old, &nan, 1.0));
}

#[test]
fn pad_adds_a_margin_and_stays_in_the_world() {
    let p = pad(area(10.0, 20.0, 20.0, 60.0, 1.0));
    assert_eq!((p.min_lat, p.max_lat), (7.5, 22.5));
    assert_eq!((p.min_lon, p.max_lon), (10.0, 70.0));
    assert_eq!(p.cell_deg, 1.0);
    let w = pad(area(-90.0, -180.0, 90.0, 180.0, 5.0));
    assert_eq!(w, area(-90.0, -180.0, 90.0, 180.0, 5.0));
}

fn first_view() -> MapRequest {
    area(40.0, 5.0, 50.0, 15.0, 0.5)
}

#[test]
fn first_plan_asks_for_the_whole_world_and_waits_for_the_fit() {
    let mut s = MapState::default();
    let q = Query::default();
    let now = Instant::now();
    let Plan::Send { r#gen, area } = s.plan(first_view(), &q, now) else {
        panic!("the world is asked for first")
    };
    assert_eq!(r#gen, 1);
    assert_eq!(
        (area.min_lon, area.max_lon, area.min_lat, area.max_lat),
        (-180.0, 180.0, -90.0, 90.0)
    );
    assert_eq!(area.cell_deg, FIT_CELL_DEG);
    assert_eq!(s.fit, Fit::Requested);
    // until the answer is in, nothing more is sent
    assert_eq!(s.plan(first_view(), &q, now), Plan::Nothing);
    // the answer: the section is fitted around the files
    s.apply(1, Ok(vec![cluster(48.0, 11.0, 1), cluster(52.0, 13.0, 2)]));
    let Fit::Apply(Some(b)) = s.fit else {
        panic!("{:?}", s.fit)
    };
    assert_eq!((b.min_lat, b.min_lon, b.max_lat, b.max_lon), (47.0, 8.0, 57.0, 18.0));
    assert_eq!(s.clusters.len(), 2);
    // an empty answer (or an error) still ends the wait
    let mut e = MapState::default();
    e.plan(first_view(), &q, now);
    e.apply(1, Ok(Vec::new()));
    assert_eq!(e.fit, Fit::Apply(None));
    let mut f = MapState::default();
    f.plan(first_view(), &q, now);
    f.apply(1, Err("down".into()));
    assert_eq!(f.fit, Fit::Apply(None));
    assert_eq!(f.error.as_deref(), Some("down"));
}

#[test]
fn stale_answers_are_ignored() {
    let mut s = MapState::default();
    let q = Query::default();
    s.plan(first_view(), &q, Instant::now());
    s.apply(0, Ok(vec![cluster(1.0, 1.0, 1)]));
    assert!(s.clusters.is_empty());
    assert_eq!(s.fit, Fit::Requested);
    s.invalidate();
    // the old request was lost with its engine: the world is asked for again, with a newer generation
    assert_eq!(s.fit, Fit::Pending);
    let Plan::Send { r#gen, .. } = s.plan(first_view(), &q, Instant::now()) else {
        panic!("asks again")
    };
    assert_eq!(r#gen, 2);
    s.apply(1, Ok(vec![cluster(1.0, 1.0, 1)]));
    assert!(s.clusters.is_empty(), "the answer to the first request is stale");
}

fn done() -> MapState {
    MapState {
        fit: Fit::Done,
        ..MapState::default()
    }
}

#[test]
fn requests_wait_for_150_ms_of_quiet() {
    let mut s = done();
    let q = Query::default();
    let t0 = Instant::now();
    assert_eq!(s.plan(first_view(), &q, t0), Plan::Wait(SETTLE));
    // the section keeps changing: the quiet time starts again
    let panned = area(40.0, 6.0, 50.0, 16.0, 0.5);
    let t1 = t0 + Duration::from_millis(100);
    assert_eq!(s.plan(panned, &q, t1), Plan::Wait(SETTLE));
    let t2 = t1 + Duration::from_millis(100);
    assert_eq!(s.plan(panned, &q, t2), Plan::Wait(SETTLE - Duration::from_millis(100)));
    let t3 = t1 + SETTLE;
    let Plan::Send { r#gen, area: sent } = s.plan(panned, &q, t3) else {
        panic!("quiet for long enough")
    };
    assert_eq!(r#gen, 1);
    assert_eq!(sent, pad(panned));
    // asked: nothing more until something changes
    assert_eq!(s.plan(panned, &q, t3 + Duration::from_secs(1)), Plan::Nothing);
}

#[test]
fn small_moves_zoom_and_search_changes_decide_whether_to_ask_again() {
    let mut s = done();
    let q = Query::default();
    let view = first_view();
    let mut now = Instant::now();
    let _ = s.plan(view, &q, now);
    now += SETTLE;
    assert!(matches!(s.plan(view, &q, now), Plan::Send { .. }));
    // a tiny move stays inside the margin: no new request
    let nudged = area(40.0, 5.1, 50.0, 15.1, 0.5);
    assert_eq!(s.plan(nudged, &q, now), Plan::Nothing);
    // another search: new request after the quiet time
    let other = Query {
        make: Some("Canon".into()),
        ..Query::default()
    };
    assert_eq!(s.plan(view, &other, now), Plan::Wait(SETTLE));
    now += SETTLE;
    assert!(matches!(s.plan(view, &other, now), Plan::Send { r#gen: 2, .. }));
    // zoom changes the cell size
    let zoomed = area(44.0, 9.0, 46.0, 11.0, 0.1);
    assert!(matches!(s.plan(zoomed, &other, now), Plan::Wait(_)));
    // the index changed behind the view: invalidate asks again
    let mut t = done();
    let _ = t.plan(view, &q, now);
    now += SETTLE;
    assert!(matches!(t.plan(view, &q, now), Plan::Send { .. }));
    t.invalidate();
    assert!(matches!(t.plan(view, &q, now), Plan::Wait(_)));
    // not a number: never sent
    let mut nan = view;
    nan.max_lat = f64::NAN;
    assert_eq!(done().plan(nan, &q, now), Plan::Nothing);
}

#[test]
fn going_back_to_the_first_search_asks_again() {
    let mut s = done();
    let (a, b) = (
        Query::default(),
        Query {
            make: Some("Canon".into()),
            ..Query::default()
        },
    );
    let view = first_view();
    let mut now = Instant::now();
    let _ = s.plan(view, &a, now);
    now += SETTLE;
    let Plan::Send { r#gen: g1, .. } = s.plan(view, &a, now) else {
        panic!("A is sent")
    };
    // B, and back to A before B settled: A's reply of `g1` is stale now, so A has to be asked for again
    assert!(matches!(s.plan(view, &b, now), Plan::Wait(_)));
    assert!(matches!(s.plan(view, &a, now), Plan::Wait(_)));
    s.apply(g1, Ok(vec![cluster(1.0, 1.0, 1)]));
    assert!(s.clusters.is_empty(), "the stale reply is dropped");
    now += SETTLE;
    let Plan::Send { r#gen: g2, .. } = s.plan(view, &a, now) else {
        panic!("A is sent again")
    };
    assert!(g2 > g1);
    s.apply(g2, Ok(vec![cluster(1.0, 1.0, 1)]));
    assert_eq!(s.clusters.len(), 1);
}

#[test]
fn fit_view_puts_all_files_inside_the_section() {
    let b = Bounds {
        min_lat: 48.0,
        min_lon: 11.0,
        max_lat: 53.0,
        max_lon: 14.0,
    };
    let size = (800.0, 600.0);
    let (center, zoom) = fit_view(b, size);
    assert!((1.0..=16.0).contains(&zoom));
    let p = MercatorProjection;
    let c = p.project(center, zoom);
    for (lat, lon) in [(48.0, 11.0), (53.0, 14.0), (48.0, 14.0), (53.0, 11.0)] {
        let q = p.project(lat_lon(lat, lon), zoom);
        assert!((q.x() - c.x()).abs() <= f64::from(size.0) / 2.0, "x {lat} {lon}");
        assert!((q.y() - c.y()).abs() <= f64::from(size.1) / 2.0, "y {lat} {lon}");
    }
    // and not much room is wasted: one more zoom level would not fit
    let q1 = p.project(lat_lon(53.0, 11.0), zoom + 1.0);
    let q2 = p.project(lat_lon(48.0, 14.0), zoom + 1.0);
    assert!((q1.x() - q2.x()).abs() > f64::from(size.0) || (q1.y() - q2.y()).abs() > f64::from(size.1));
    // one position: a street-level view of it
    let one = Bounds {
        min_lat: 10.0,
        min_lon: 20.0,
        max_lat: 10.0,
        max_lon: 20.0,
    };
    let (center, zoom) = fit_view(one, size);
    assert_eq!(zoom, SINGLE_ZOOM);
    assert!((center.y() - 10.0).abs() < 1e-9 && (center.x() - 20.0).abs() < 1e-9);
    // the whole world in a small section is as far out as it goes
    let world = Bounds {
        min_lat: -80.0,
        min_lon: -170.0,
        max_lat: 80.0,
        max_lon: 170.0,
    };
    assert_eq!(fit_view(world, (256.0, 256.0)).1, 1.0);
}

#[test]
fn bounds_of_clusters() {
    assert_eq!(bounds_of(&[]), None);
    let b = bounds_of(&[cluster(1.0, 2.0, 1), cluster(-3.0, 9.0, 1)]).unwrap();
    assert_eq!((b.min_lat, b.min_lon, b.max_lat, b.max_lon), (-3.0, 2.0, 1.0, 9.0));
    // a cluster stands for files anywhere in its cell: the box grows by a cell, but stays in the world
    let b = bounds_of(&[cluster(84.0, 179.0, 3)]).unwrap();
    assert_eq!((b.min_lat, b.min_lon, b.max_lat, b.max_lon), (79.0, 174.0, 85.0, 180.0));
}

struct Offline;

impl Fetch for Offline {
    fn get(&self, _: &str, _: &str) -> Result<Vec<u8>, String> {
        Err("offline".into())
    }
}

#[test]
fn tiles_follow_the_settings() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = eframe::egui::Context::default();
    let fetch: Arc<dyn Fetch> = Arc::new(Offline);
    let mut s = MapState::default();
    let mut cfg = Config::default();
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    assert!(s.tiles.is_none(), "off by default: no tile source at all");
    cfg.map_enabled = true;
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    assert!(s.tiles.is_some());
    let first = s.tiles.as_ref().unwrap().source_id();
    // a typed URL (saved, not committed) leaves the source alone
    cfg.tile_url = "https://t.example.org/{z}/{x}/{y}.png".into();
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    assert_eq!(s.tiles.as_ref().unwrap().source_id(), first);
    // the committed one makes a new source
    s.commit_tile_url(cfg.tile_url.clone());
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    let second = s.tiles.as_ref().unwrap().source_id();
    assert_ne!(second, first);
    assert_eq!(
        s.tiles_key.as_ref().map(|k| k.1.as_str()),
        Some("https://t.example.org/{z}/{x}/{y}.png")
    );
    // the cache size changes in place: same source, new limit
    cfg.tile_cache_mb += 1;
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    assert_eq!(s.tiles.as_ref().unwrap().source_id(), second);
    assert_eq!(
        s.tiles.as_ref().unwrap().cache_limit(),
        u64::from(cfg.tile_cache_mb) * 1024 * 1024
    );
    cfg.map_enabled = false;
    s.sync_tiles(&cfg, dir.path(), &fetch, &ctx);
    assert!(s.tiles.is_none());
}

#[test]
fn fit_contains_files_spread_inside_one_cell() {
    // three files about 2 degrees apart fall into one 5 degree cell; the answer only has their mean
    let files = [(10.0, 20.0), (12.0, 22.0), (11.0, 21.0)];
    let mean = (11.0, 21.0);
    let b = bounds_of(&[cluster(mean.0, mean.1, 3)]).unwrap();
    let size = (800.0, 600.0);
    let (center, zoom) = fit_view(b, size);
    assert!(
        zoom < SINGLE_ZOOM,
        "a cluster is never fitted like a single position: {zoom}"
    );
    let p = MercatorProjection;
    let c = p.project(center, zoom);
    for (lat, lon) in files {
        let q = p.project(lat_lon(lat, lon), zoom);
        assert!((q.x() - c.x()).abs() <= f64::from(size.0) / 2.0, "x {lat} {lon}");
        assert!((q.y() - c.y()).abs() <= f64::from(size.1) / 2.0, "y {lat} {lon}");
    }
    // singles that coincide still get the close view
    let b = bounds_of(&[cluster(5.0, 5.0, 1), cluster(5.0, 5.0, 1)]).unwrap();
    assert_eq!(fit_view(b, size).1, SINGLE_ZOOM);
}

#[test]
fn an_answer_for_the_old_search_is_dropped_once_the_new_one_is_noticed() {
    let mut s = done();
    let q = Query::default();
    let mut now = Instant::now();
    let _ = s.plan(first_view(), &q, now);
    now += SETTLE;
    assert!(matches!(s.plan(first_view(), &q, now), Plan::Send { r#gen: 1, .. }));
    // the search changes while the request is in flight: not even sent yet, but the old answer is already stale
    let other = Query {
        make: Some("Canon".into()),
        ..Query::default()
    };
    assert!(matches!(s.plan(first_view(), &other, now), Plan::Wait(_)));
    s.apply(1, Ok(vec![cluster(1.0, 1.0, 1)]));
    assert!(s.clusters.is_empty());
    now += SETTLE;
    assert!(matches!(s.plan(first_view(), &other, now), Plan::Send { r#gen: 2, .. }));
}
