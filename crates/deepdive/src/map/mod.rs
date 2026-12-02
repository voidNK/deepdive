//! The map: tile source with a disk cache (`tiles`) and helpers to turn map positions into queries.

pub mod tiles;

#[cfg(test)]
mod state_tests;
#[cfg(test)]
mod tile_tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use deepdive_core::config::Config;
use deepdive_core::query::{GpsFilter, MapCluster, MapRequest, Query};
use eframe::egui;
use walkers::{MapMemory, MercatorProjection, Position, Projection, lat_lon};

pub use tiles::{DiskTiles, Fetch, MAX_TILE_ZOOM, TileConfig, UreqFetch};

/// The folder of the map tile cache below the data folder.
pub fn tile_cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tiles")
}

/// The user agent sent to tile servers.
pub fn user_agent() -> String {
    format!(
        "deepdive/{} (+https://github.com/voidNK/deepdive)",
        env!("CARGO_PKG_VERSION")
    )
}

/// The tile source for the configuration: `None` unless the map is enabled, so that nothing
/// touches the network (or even starts a thread) while the map is off.
pub fn tiles_for(cfg: &Config, data_dir: &Path, fetch: Arc<dyn Fetch>, ctx: &egui::Context) -> Option<DiskTiles> {
    if !cfg.map_enabled {
        return None;
    }
    let tile_cfg = TileConfig {
        url: cfg.tile_url.clone(),
        cache_dir: tile_cache_dir(data_dir),
        cache_limit_bytes: u64::from(cfg.tile_cache_mb) * 1024 * 1024,
        user_agent: user_agent(),
    };
    Some(DiskTiles::new(tile_cfg, fetch, ctx.clone()))
}

/// Edge length in degrees of a cluster cell at a (fractional) zoom level: a quarter of a 256 px tile,
/// so a cell is about 64 px on screen.
pub fn cell_deg_for_zoom(zoom: f64) -> f64 {
    360.0 / 2f64.powf(zoom) / 4.0
}

fn wrap_lon(lon: f64) -> f64 {
    (lon + 180.0).rem_euclid(360.0) - 180.0
}

/// The bounding box of the rectangle spanned by two corners given as `(lat, lon)`.
///
/// Latitudes are sorted and clamped to ±90. Longitudes: when a corner lies outside -180..180 (which is what
/// unprojecting a screen position beyond the date line yields), the raw values are taken as the true extent
/// (west = smaller, east = larger; 360 degrees or more is the whole world) and both are wrapped into -180..180;
/// the rectangle crosses the date line when the wrapped west is then east of the wrapped east, which gives
/// `min_lon > max_lon`. When both corners are inside -180..180 the box is plain (min, max): the map does not repeat
/// the world, so such a drag never crosses the date line, however wide it is.
pub fn bbox_from_corners(a: (f64, f64), b: (f64, f64)) -> GpsFilter {
    let (min_lat, max_lat) = {
        let (x, y) = (a.0.clamp(-90.0, 90.0), b.0.clamp(-90.0, 90.0));
        (x.min(y), x.max(y))
    };
    let in_range = |l: f64| (-180.0..=180.0).contains(&l);
    let (min_lon, max_lon) = if in_range(a.1) && in_range(b.1) {
        let (west, east) = (a.1.min(b.1), a.1.max(b.1));
        (west, east)
    } else {
        let (west, east) = (a.1.min(b.1), a.1.max(b.1));
        if east - west >= 360.0 {
            (-180.0, 180.0)
        } else {
            (wrap_lon(west), wrap_lon(east))
        }
    };
    GpsFilter::BBox {
        min_lat,
        min_lon,
        max_lat,
        max_lon,
    }
}

// ---- the state of the map view ---------------------------------------------------------------------------------------

/// Highest zoom level of the map (tile servers have nothing beyond it).
pub const MAX_ZOOM: f64 = MAX_TILE_ZOOM as f64;
/// Quiet time after the last change of the section before the clusters are asked for.
pub const SETTLE: Duration = Duration::from_millis(150);
/// Cell size of the first request for the whole world: coarse enough that every cell fits below the cluster limit.
pub const FIT_CELL_DEG: f64 = 5.0;
/// Zoom level of a map whose files are all at one position.
pub const SINGLE_ZOOM: f64 = 12.0;
/// Zoom level of the map when there is nothing to fit it around.
pub const WORLD_ZOOM: f64 = 2.0;
/// Closest zoom level of the fit.
const FIT_MAX_ZOOM: f64 = 16.0;
/// How much of the section the files may fill after fitting.
const FIT_FILL: f64 = 0.9;
/// The share of the section's size added on each side when the clusters are asked for (so that a small pan does not
/// show an empty edge).
const PAD: f64 = 0.25;

/// A box in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub min_lat: f64,
    pub min_lon: f64,
    pub max_lat: f64,
    pub max_lon: f64,
}

/// How the section of the map is set when the view is opened.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Fit {
    /// The whole world has to be asked for.
    #[default]
    Pending,
    /// The world was asked for (a hit-less answer or an error also ends the wait).
    Requested,
    /// The answer is in: the next frame sets the section around the files (`None`: no files).
    Apply(Option<Bounds>),
    /// The section was set (by the fit or by the user).
    Done,
}

/// What the map view has to do about its clusters.
#[derive(Debug, PartialEq)]
pub enum Plan {
    Nothing,
    /// Ask again after this long (the section may still change).
    Wait(Duration),
    Send {
        r#gen: u64,
        area: MapRequest,
    },
}

/// The map view: the section (`memory`), the clusters of the last answer and the tile source (only while the map
/// is enabled). The section is not saved.
#[derive(Default)]
pub struct MapState {
    pub memory: MapMemory,
    pub clusters: Vec<MapCluster>,
    /// Generation of the newest request; older answers are dropped.
    pub r#gen: u64,
    /// The area (with margin) of the last request.
    pub last_area: Option<MapRequest>,
    pub fit: Fit,
    /// Why the last request failed.
    pub error: Option<String>,
    pub tiles: Option<DiskTiles>,
    /// The rectangle being drawn with shift + drag, as (start, current) screen positions.
    pub selecting: Option<(egui::Pos2, egui::Pos2)>,
    last_query: Option<Query>,
    /// The search the generation was last bumped for (an answer for another search is stale at once).
    seen_query: Option<Query>,
    /// The generation was already bumped for the request that is going to be sent.
    bumped: bool,
    /// What `tiles` was made for: enabled, URL (the cache size is changed in place).
    tiles_key: Option<(bool, String)>,
    /// The tile URL the user settled on (field left); the source follows it, not every valid intermediate text.
    committed_url: Option<String>,
    /// The area seen last while the clusters were out of date, and since when it has not changed.
    candidate: Option<MapRequest>,
    changed_at: Option<Instant>,
}

impl MapState {
    /// The section was set (the first answer was in and the fit done).
    pub fn fitted(&self) -> bool {
        self.fit == Fit::Done
    }

    /// The index was replaced: everything of the old one is forgotten, answers still on their way are dropped.
    pub fn reset(&mut self) {
        *self = MapState {
            r#gen: self.r#gen + 1,
            tiles: self.tiles.take(),
            tiles_key: self.tiles_key.take(),
            committed_url: self.committed_url.take(),
            ..MapState::default()
        };
    }

    /// The clusters may be out of date (the index changed, the engine restarted): ask again. A request that was on
    /// its way is lost with the engine, so a pending fit asks for the world again.
    pub fn invalidate(&mut self) {
        self.last_area = None;
        self.last_query = None;
        self.candidate = None;
        self.changed_at = None;
        if self.fit == Fit::Requested {
            self.fit = Fit::Pending;
        }
    }

    /// The map shows `view` for the search `query`: whether to ask for clusters now, later or not at all.
    pub fn plan(&mut self, view: MapRequest, query: &Query, now: Instant) -> Plan {
        match self.fit {
            Fit::Pending => {
                self.fit = Fit::Requested;
                self.last_area = None;
                self.last_query = None;
                self.candidate = None;
                self.changed_at = None;
                self.r#gen += 1;
                return Plan::Send {
                    r#gen: self.r#gen,
                    area: MapRequest {
                        min_lat: -90.0,
                        min_lon: -180.0,
                        max_lat: 90.0,
                        max_lon: 180.0,
                        cell_deg: FIT_CELL_DEG,
                    },
                };
            }
            Fit::Requested | Fit::Apply(_) => return Plan::Nothing,
            Fit::Done => {}
        }
        if self.seen_query.as_ref() != Some(query) {
            self.seen_query = Some(query.clone());
            self.r#gen += 1;
            self.bumped = true;
            // whatever was asked for before belongs to another search: the next request is due, even for an old one
            self.last_query = None;
            self.last_area = None;
        }
        let area = pad(view);
        if ![area.min_lat, area.min_lon, area.max_lat, area.max_lon, area.cell_deg]
            .iter()
            .all(|v| v.is_finite())
        {
            return Plan::Nothing;
        }
        let stale = self.last_query.as_ref() != Some(query)
            || self
                .last_area
                .is_none_or(|old| needs_refresh(&old, &area, area.cell_deg));
        if !stale {
            self.candidate = None;
            self.changed_at = None;
            return Plan::Nothing;
        }
        if self.candidate != Some(area) {
            self.candidate = Some(area);
            self.changed_at = Some(now);
        }
        let waited = now.saturating_duration_since(self.changed_at.unwrap_or(now));
        if waited < SETTLE {
            return Plan::Wait(SETTLE - waited);
        }
        if !self.bumped {
            self.r#gen += 1;
        }
        self.bumped = false;
        self.last_area = Some(area);
        self.last_query = Some(query.clone());
        self.candidate = None;
        self.changed_at = None;
        Plan::Send {
            r#gen: self.r#gen,
            area,
        }
    }

    /// The answer to the request `gen` (older ones are dropped).
    pub fn apply(&mut self, r#gen: u64, result: Result<Vec<MapCluster>, String>) {
        if r#gen != self.r#gen {
            return;
        }
        match result {
            Ok(clusters) => {
                self.error = None;
                if self.fit == Fit::Requested {
                    self.fit = Fit::Apply(bounds_of(&clusters));
                }
                self.clusters = clusters;
            }
            Err(error) => {
                self.error = Some(error);
                if self.fit == Fit::Requested {
                    self.fit = Fit::Apply(None);
                }
            }
        }
    }

    /// The URL the tile source was made for (tests).
    #[cfg(test)]
    pub(crate) fn tiles_url(&self) -> Option<&str> {
        self.tiles.as_ref().and(self.tiles_key.as_ref()).map(|k| k.1.as_str())
    }

    /// The tile URL field was settled on (left): the source is made again for it.
    pub fn commit_tile_url(&mut self, url: String) {
        self.committed_url = Some(url);
    }

    /// Makes the tile source match the settings: dropped when the map is off, made again when the (committed) URL
    /// changed; the cache size is changed in place. Nothing is made (and nothing started) while the map is off.
    pub fn sync_tiles(&mut self, cfg: &Config, data_dir: &Path, fetch: &Arc<dyn Fetch>, ctx: &egui::Context) {
        let url = self.committed_url.get_or_insert_with(|| cfg.tile_url.clone()).clone();
        let key = (cfg.map_enabled, url.clone());
        if self.tiles_key.as_ref() != Some(&key) {
            self.tiles = None;
            let tile_cfg = Config {
                tile_url: url,
                ..cfg.clone()
            };
            self.tiles = tiles_for(&tile_cfg, data_dir, fetch.clone(), ctx);
            self.tiles_key = Some(key);
        }
        if let Some(tiles) = &self.tiles {
            tiles.set_cache_limit(u64::from(cfg.tile_cache_mb) * 1024 * 1024);
        }
    }
}

/// Whether clusters asked for `old` do not serve `new` any more: the section moved by more than half a cell at any
/// edge, or the cell size (the zoom) changed by more than half a cell. `cell` is the cell size of `new`.
pub fn needs_refresh(old: &MapRequest, new: &MapRequest, cell: f64) -> bool {
    let numbers = |r: &MapRequest| {
        [r.min_lat, r.min_lon, r.max_lat, r.max_lon, r.cell_deg]
            .iter()
            .all(|v| v.is_finite())
    };
    if !numbers(old) || !numbers(new) || !cell.is_finite() || cell <= 0.0 {
        return true;
    }
    let half = cell / 2.0;
    let ratio = old.cell_deg / new.cell_deg;
    !(1.0 / 1.5..=1.5).contains(&ratio)
        || (old.min_lat - new.min_lat).abs() > half
        || (old.min_lon - new.min_lon).abs() > half
        || (old.max_lat - new.max_lat).abs() > half
        || (old.max_lon - new.max_lon).abs() > half
}

/// The section with a margin on each side, kept inside the world.
pub fn pad(view: MapRequest) -> MapRequest {
    let dlat = (view.max_lat - view.min_lat) * PAD;
    let dlon = (view.max_lon - view.min_lon) * PAD;
    MapRequest {
        min_lat: (view.min_lat - dlat).clamp(-90.0, 90.0),
        min_lon: (view.min_lon - dlon).clamp(-180.0, 180.0),
        max_lat: (view.max_lat + dlat).clamp(-90.0, 90.0),
        max_lon: (view.max_lon + dlon).clamp(-180.0, 180.0),
        cell_deg: view.cell_deg,
    }
}

/// The smallest box around the clusters.
pub fn bounds_of(clusters: &[MapCluster]) -> Option<Bounds> {
    if clusters.is_empty() {
        return None;
    }
    let mut b = Bounds {
        min_lat: f64::INFINITY,
        min_lon: f64::INFINITY,
        max_lat: f64::NEG_INFINITY,
        max_lon: f64::NEG_INFINITY,
    };
    for c in clusters {
        // a cluster only says where the mean of its files is; they can be anywhere in its cell
        let m = if c.count > 1 { FIT_CELL_DEG } else { 0.0 };
        b.min_lat = b.min_lat.min((c.lat - m).max(-85.0));
        b.max_lat = b.max_lat.max((c.lat + m).min(85.0));
        b.min_lon = b.min_lon.min((c.lon - m).max(-180.0));
        b.max_lon = b.max_lon.max((c.lon + m).min(180.0));
    }
    Some(b)
}

/// The centre and zoom level that show `bounds` in a section of `size` points: the files fill most of it, a single
/// position gets a close view.
pub fn fit_view(bounds: Bounds, size: (f32, f32)) -> (Position, f64) {
    let projection = MercatorProjection;
    let a = projection.project(lat_lon(bounds.min_lat, bounds.min_lon), 0.0);
    let b = projection.project(lat_lon(bounds.max_lat, bounds.max_lon), 0.0);
    let center = projection.unproject(Position::new((a.x() + b.x()) / 2.0, (a.y() + b.y()) / 2.0), 0.0);
    let (dx, dy) = ((b.x() - a.x()).abs(), (b.y() - a.y()).abs());
    let (w, h) = (f64::from(size.0), f64::from(size.1));
    if (dx < 1e-9 && dy < 1e-9) || w <= 0.0 || h <= 0.0 {
        return (center, SINGLE_ZOOM);
    }
    let scale = (w * FIT_FILL / dx.max(1e-9)).min(h * FIT_FILL / dy.max(1e-9));
    (center, scale.log2().clamp(1.0, FIT_MAX_ZOOM))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bbox(f: GpsFilter) -> (f64, f64, f64, f64) {
        match f {
            GpsFilter::BBox {
                min_lat,
                min_lon,
                max_lat,
                max_lon,
            } => (min_lat, min_lon, max_lat, max_lon),
            other => panic!("not a bbox: {other:?}"),
        }
    }

    #[test]
    fn cell_deg_for_zoom_values() {
        assert_eq!(cell_deg_for_zoom(0.0), 90.0);
        assert_eq!(cell_deg_for_zoom(1.0), 45.0);
        assert_eq!(cell_deg_for_zoom(10.0), 360.0 / 1024.0 / 4.0);
        assert!((cell_deg_for_zoom(2.5) - 360.0 / 2f64.powf(2.5) / 4.0).abs() < 1e-12);
        assert!(cell_deg_for_zoom(5.0) > cell_deg_for_zoom(5.5));
    }

    #[test]
    fn bbox_sorts_corners() {
        assert_eq!(
            bbox(bbox_from_corners((50.0, 10.0), (40.0, 5.0))),
            (40.0, 5.0, 50.0, 10.0)
        );
        assert_eq!(
            bbox(bbox_from_corners((40.0, 5.0), (50.0, 10.0))),
            (40.0, 5.0, 50.0, 10.0)
        );
        assert_eq!(
            bbox(bbox_from_corners((95.0, -20.0), (-95.0, 20.0))),
            (-90.0, -20.0, 90.0, 20.0)
        );
    }

    #[test]
    fn bbox_from_corners_across_dateline() {
        // unprojected beyond the date line
        assert_eq!(
            bbox(bbox_from_corners((10.0, 170.0), (-10.0, 190.0))),
            (-10.0, 170.0, 10.0, -170.0)
        );
        assert_eq!(
            bbox(bbox_from_corners((10.0, -190.0), (-10.0, -170.0))),
            (-10.0, 170.0, 10.0, -170.0)
        );
        // beyond on one side only, wider than 180 degrees
        assert_eq!(
            bbox(bbox_from_corners((0.0, 100.0), (1.0, 300.0))),
            (0.0, 100.0, 1.0, -60.0)
        );
        // both inside -180..180 (also a wrapped-looking pair): plain, never the complement
        assert_eq!(
            bbox(bbox_from_corners((10.0, 170.0), (-10.0, -170.0))),
            (-10.0, -170.0, 10.0, 170.0)
        );
        // both beyond the same side: no crossing after wrapping
        assert_eq!(
            bbox(bbox_from_corners((1.0, 190.0), (0.0, 200.0))),
            (0.0, -170.0, 1.0, -160.0)
        );
        // a full turn or more is the world
        assert_eq!(
            bbox(bbox_from_corners((1.0, -200.0), (0.0, 170.0))),
            (0.0, -180.0, 1.0, 180.0)
        );
    }

    #[test]
    fn bbox_inside_the_range_is_always_plain() {
        // a wide drag at low zoom stays what it is
        assert_eq!(
            bbox(bbox_from_corners((1.0, -170.0), (0.0, 170.0))),
            (0.0, -170.0, 1.0, 170.0)
        );
        assert_eq!(
            bbox(bbox_from_corners((1.0, -80.0), (0.0, 80.0))),
            (0.0, -80.0, 1.0, 80.0)
        );
        assert_eq!(
            bbox(bbox_from_corners((1.0, 180.0), (0.0, 170.0))),
            (0.0, 170.0, 1.0, 180.0)
        );
    }
}
