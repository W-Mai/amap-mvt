//! Multi-source MVT & Raster PNG tile HTTP client (OpenFreeMap Planet, AMap GeoHUB,
//! custom MVT/PNG basemaps, and official AMap v3 StaticMap), persistent local disk cache
//! (`~/.cache/amap-mvt` or `$AMAP_CACHE_DIR`), bounded in-memory LRU caches, non-blocking
//! background worker pools, cached per-tile CRS conversion (`GCJ-02 ↔ WGS-84`),
//! overzooming, and parent-tile fallback.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use crate::geo::{Crs, TileCoord, convert_world, lon_lat_to_world};
use crate::mvt::{Geometry, Layer, PolygonPart, Tile, TilePoint, decode_tile};
use crate::provider::{BasemapProvider, DecodedRasterImage, decode_png_rgba};
use crate::style::pick_feature_label;

pub const DEFAULT_AMAP_ID: &str = "0eaa4f40-b0be-11ec-a2c0-8dc57681093d";
pub const AMAP_WANGJING_3D_ID: &str = "eeec9e44-bcaf-4a75-84f3-0498c7d3669a";
pub const AMAP_HANGZHOU_ID: &str = DEFAULT_AMAP_ID;

pub const OPENFREEMAP_TILEJSON_URL: &str = "https://tiles.openfreemap.org/planet";
pub const OPENFREEMAP_FALLBACK_TEMPLATE: &str =
    "https://tiles.openfreemap.org/planet/20261214_190122_pt/{z}/{x}/{y}.pbf";
pub const OPENFREEMAP_MAX_ZOOM: u8 = 14;
pub const AMAP_WANGJING_MAX_ZOOM: u8 = 16;
pub const AMAP_HANGZHOU_MAX_ZOOM: u8 = 15;

pub const DEFAULT_VECTOR_LRU_CAPACITY: usize = 256;
pub const DEFAULT_RASTER_LRU_CAPACITY: usize = 128;

const DEFAULT_WORKERS: usize = 4;
const BASEMAP_WORKERS: usize = 6;
const STATICMAP_DEBOUNCE: Duration = Duration::from_millis(350);
const TILEJSON_TTL: Duration = Duration::from_secs(24 * 60 * 60);

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Deterministic 64-bit FNV-1a hash used to build compact, secret-safe disk cache paths.
#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Telemetry counters for [`DiskTileCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiskCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub writes: u64,
}

/// Persistent local disk cache storing raw downloaded tile payloads (`.pbf`, `.png`, TileJSON)
/// via atomic temp-file + rename writes so concurrent workers never leave corrupt files.
///
/// Location priority:
/// 1. Disabled when `AMAP_DISABLE_DISK_CACHE=1` (or `true`/`yes`)
/// 2. `$AMAP_CACHE_DIR` when non-empty
/// 3. `~/.cache/amap-mvt` (fallback: `$TMPDIR/amap-mvt-cache`)
pub struct DiskTileCache {
    root: Option<PathBuf>,
    hits: AtomicU64,
    misses: AtomicU64,
    writes: AtomicU64,
}

impl std::fmt::Debug for DiskTileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskTileCache")
            .field("root", &self.root)
            .field("stats", &self.stats())
            .finish()
    }
}

impl DiskTileCache {
    /// Resolve disk cache location from environment (`AMAP_DISABLE_DISK_CACHE`, `AMAP_CACHE_DIR`, `~/.cache/amap-mvt`).
    pub fn from_env() -> Self {
        if let Ok(disable) = std::env::var("AMAP_DISABLE_DISK_CACHE") {
            let v = disable.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "1" | "true" | "yes" | "on") {
                return Self::disabled();
            }
        }
        if let Ok(custom) = std::env::var("AMAP_CACHE_DIR") {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return Self::with_dir(PathBuf::from(trimmed));
            }
        }
        let default_dir = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".cache").join("amap-mvt"))
            .unwrap_or_else(|| std::env::temp_dir().join("amap-mvt-cache"));
        Self::with_dir(default_dir)
    }

    /// Create an enabled disk cache rooted at `root`.
    pub fn with_dir(root: PathBuf) -> Self {
        Self {
            root: Some(root),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }

    /// Create a disabled no-op disk cache.
    pub fn disabled() -> Self {
        Self {
            root: None,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.root.is_some()
    }

    pub fn root_dir(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn stats(&self) -> DiskCacheStats {
        DiskCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            writes: self.writes.load(Ordering::Relaxed),
        }
    }

    pub fn tilejson_rel_path() -> PathBuf {
        PathBuf::from("tilejson").join("openfreemap_planet.json")
    }

    pub fn mvt_rel_path(source_namespace: &str, coord: TileCoord) -> PathBuf {
        let hash = fnv1a_64(source_namespace.as_bytes());
        PathBuf::from("mvt")
            .join(format!("{hash:016x}"))
            .join(coord.z.to_string())
            .join(coord.x.to_string())
            .join(format!("{}.pbf", coord.y))
    }

    pub fn png_rel_path(source_namespace: &str, coord: TileCoord) -> PathBuf {
        let hash = fnv1a_64(source_namespace.as_bytes());
        PathBuf::from("png")
            .join(format!("{hash:016x}"))
            .join(coord.z.to_string())
            .join(coord.x.to_string())
            .join(format!("{}.png", coord.y))
    }

    pub fn staticmap_rel_path(cache_key: &str) -> PathBuf {
        let hash = fnv1a_64(cache_key.as_bytes());
        PathBuf::from("staticmap").join(format!("{hash:016x}.png"))
    }

    /// Read cached bytes if present on disk. Records hit/miss telemetry.
    pub fn read_bytes(&self, rel_path: &Path) -> Option<Vec<u8>> {
        let root = self.root.as_ref()?;
        let full = root.join(rel_path);
        match fs::read(&full) {
            Ok(bytes) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(bytes)
            }
            Err(_) => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Read cached UTF-8 text if present and (optionally) fresher than `max_age`.
    pub fn read_string_with_ttl(&self, rel_path: &Path, max_age: Option<Duration>) -> Option<String> {
        let root = self.root.as_ref()?;
        let full = root.join(rel_path);
        if let Some(ttl) = max_age {
            let meta = fs::metadata(&full).ok()?;
            let modified = meta.modified().ok()?;
            let age = SystemTime::now().duration_since(modified).unwrap_or(Duration::ZERO);
            if age > ttl {
                self.misses.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
        match fs::read_to_string(&full) {
            Ok(s) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(s)
            }
            Err(_) => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Atomically write `bytes` to `<root>/<rel_path>` using a sibling temp file + `rename`.
    pub fn write_bytes_atomic(&self, rel_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let Some(root) = self.root.as_ref() else {
            return Ok(());
        };
        let target = root.join(rel_path);
        let Some(parent) = target.parent() else {
            return Ok(());
        };
        fs::create_dir_all(parent)?;

        let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tile");
        let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

        let write_result = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(bytes)?;
            file.flush()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, &target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Normalized Web Mercator `[0.0, 1.0]` bounding box in `target_crs`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldBBox {
    pub min_wx: f64,
    pub min_wy: f64,
    pub max_wx: f64,
    pub max_wy: f64,
}

impl WorldBBox {
    pub fn from_points(pts: impl Iterator<Item = (f64, f64)>) -> Option<Self> {
        let mut min_wx = f64::INFINITY;
        let mut min_wy = f64::INFINITY;
        let mut max_wx = f64::NEG_INFINITY;
        let mut max_wy = f64::NEG_INFINITY;
        let mut any = false;
        for (wx, wy) in pts {
            min_wx = min_wx.min(wx);
            min_wy = min_wy.min(wy);
            max_wx = max_wx.max(wx);
            max_wy = max_wy.max(wy);
            any = true;
        }
        any.then_some(Self {
            min_wx,
            min_wy,
            max_wx,
            max_wy,
        })
    }

    #[inline]
    pub fn contains_padded(&self, wx: f64, wy: f64, pad: f64) -> bool {
        wx >= self.min_wx - pad
            && wx <= self.max_wx + pad
            && wy >= self.min_wy - pad
            && wy <= self.max_wy + pad
    }
}

/// A polygon part whose vertices have been converted once into `target_crs` Web Mercator `[0, 1]`.
#[derive(Clone, Debug)]
pub struct WorldPolygonPart {
    pub exterior: Vec<(f64, f64)>,
    pub holes: Vec<Vec<(f64, f64)>>,
    /// Precomputed normalized Web Mercator bounding box of `exterior` (computed on worker thread).
    pub bbox: Option<WorldBBox>,
    /// `boundary_edges[i]` is `true` if exterior edge `i -> (i+1)%n` lies along a tile clipping border.
    /// Suppressing vertical side-wall extrusion on these edges eliminates false cross-tile seam walls.
    pub boundary_edges: Vec<bool>,
    /// Absolute footprint area in tile-local units squared (used for deterministic cross-tile ownership).
    pub tile_area: f64,
    /// `true` if the polygon's tile-local centroid sits inside `[0..extent, 0..extent]`.
    pub centroid_inside_tile: bool,
}

/// Pre-converted feature geometry in `target_crs` Web Mercator `[0, 1]`.
#[derive(Clone, Debug)]
pub enum WorldGeometry {
    Points(Vec<(f64, f64)>),
    LineStrings(Vec<Vec<(f64, f64)>>),
    Polygons(Vec<WorldPolygonPart>),
    Unknown,
}

#[derive(Clone, Debug)]
pub struct WorldFeature {
    pub geometry: WorldGeometry,
    pub bbox: Option<WorldBBox>,
}

#[derive(Clone, Debug)]
pub struct WorldLayer {
    pub features: Vec<WorldFeature>,
}

/// Per-tile cached Web Mercator `[0.0, 1.0]` vertex cache in `target_crs`.
/// Built once on tile decode/receive (off the main render path) so per-frame rendering
/// and picking never re-run iterative Mars (`GCJ-02 ↔ WGS-84`) trigonometry.
#[derive(Clone, Debug)]
pub struct ConvertedTile {
    pub coord: TileCoord,
    pub source_crs: Crs,
    pub target_crs: Crs,
    pub layers: Vec<WorldLayer>,
    /// Precomputed union bounding box of all converted geometry in `target_crs`.
    pub world_bbox: Option<WorldBBox>,
    /// Unique label texts extracted on the worker thread so the UI thread never re-scans all layers.
    pub label_texts: Vec<String>,
}

#[inline]
fn is_tile_boundary_edge(a: TilePoint, b: TilePoint, extent: i32) -> bool {
    (a.x == b.x && (a.x <= 1 || a.x >= extent - 1))
        || (a.y == b.y && (a.y <= 1 || a.y >= extent - 1))
}

fn tile_ring_area_and_inside(ring: &[TilePoint], extent: i32) -> (f64, bool) {
    if ring.len() < 3 {
        return (0.0, false);
    }
    let mut area2 = 0.0f64;
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let n = ring.len();
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        let ax = f64::from(a.x);
        let ay = f64::from(a.y);
        let bx = f64::from(b.x);
        let by = f64::from(b.y);
        area2 += ax * by - bx * ay;
        sum_x += ax;
        sum_y += ay;
    }
    let cx = sum_x / n as f64;
    let cy = sum_y / n as f64;
    let ext_f = f64::from(extent.max(1));
    let inside = cx >= 0.0 && cx < ext_f && cy >= 0.0 && cy < ext_f;
    ((area2 * 0.5).abs(), inside)
}

fn extract_unique_label_texts(tile: &Tile) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for layer in &tile.layers {
        if matches!(
            layer.name.as_str(),
            "place"
                | "label"
                | "water_name"
                | "transportation_name"
                | "aerodrome_label"
                | "poi"
                | "default"
        ) {
            for feat in &layer.features {
                if let Some(name) = pick_feature_label(feat, true) {
                    if seen.insert(name.clone()) {
                        out.push(name);
                    }
                }
            }
        }
    }
    out
}

impl ConvertedTile {
    /// Convert all geometry vertices in `tile` from `source_crs` into `target_crs` once,
    /// precomputing per-feature and per-polygon-part Mercator bounding boxes and label texts.
    pub fn from_tile(coord: TileCoord, tile: &Tile, source_crs: Crs, target_crs: Crs) -> Self {
        let layers: Vec<WorldLayer> = tile
            .layers
            .iter()
            .map(|layer| Self::convert_layer(coord, layer, source_crs, target_crs))
            .collect();
        let mut min_wx = f64::INFINITY;
        let mut min_wy = f64::INFINITY;
        let mut max_wx = f64::NEG_INFINITY;
        let mut max_wy = f64::NEG_INFINITY;
        let mut any = false;
        for layer in &layers {
            for feat in &layer.features {
                if let Some(b) = feat.bbox {
                    min_wx = min_wx.min(b.min_wx);
                    min_wy = min_wy.min(b.min_wy);
                    max_wx = max_wx.max(b.max_wx);
                    max_wy = max_wy.max(b.max_wy);
                    any = true;
                }
            }
        }
        let world_bbox = any.then_some(WorldBBox {
            min_wx,
            min_wy,
            max_wx,
            max_wy,
        });
        let label_texts = extract_unique_label_texts(tile);
        Self {
            coord,
            source_crs,
            target_crs,
            layers,
            world_bbox,
            label_texts,
        }
    }

    fn convert_layer(
        coord: TileCoord,
        layer: &Layer,
        source_crs: Crs,
        target_crs: Crs,
    ) -> WorldLayer {
        let extent = layer.extent.max(1);
        let extent_i32 = extent as i32;
        let convert_pt = |pt: TilePoint| -> (f64, f64) {
            let (wx, wy) = coord.tile_point_to_world(extent, pt);
            convert_world(wx, wy, source_crs, target_crs)
        };

        let features = layer
            .features
            .iter()
            .map(|feat| match &feat.geometry {
                Geometry::Points(pts) => {
                    let wpts: Vec<(f64, f64)> = pts.iter().map(|&p| convert_pt(p)).collect();
                    let bbox = WorldBBox::from_points(wpts.iter().copied());
                    WorldFeature {
                        geometry: WorldGeometry::Points(wpts),
                        bbox,
                    }
                }
                Geometry::LineStrings(lines) => {
                    let wlines: Vec<Vec<(f64, f64)>> = lines
                        .iter()
                        .map(|line| line.iter().map(|&p| convert_pt(p)).collect())
                        .collect();
                    let bbox =
                        WorldBBox::from_points(wlines.iter().flat_map(|l| l.iter().copied()));
                    WorldFeature {
                        geometry: WorldGeometry::LineStrings(wlines),
                        bbox,
                    }
                }
                Geometry::Polygons(parts) => {
                    let wparts: Vec<WorldPolygonPart> = parts
                        .iter()
                        .map(|part: &PolygonPart| {
                            let exterior: Vec<(f64, f64)> =
                                part.exterior.iter().map(|&p| convert_pt(p)).collect();
                            let holes: Vec<Vec<(f64, f64)>> = part
                                .holes
                                .iter()
                                .map(|h| h.iter().map(|&p| convert_pt(p)).collect())
                                .collect();
                            let part_bbox = WorldBBox::from_points(exterior.iter().copied());
                            let n = part.exterior.len();
                            let mut boundary_edges = Vec::with_capacity(n);
                            for i in 0..n {
                                let a = part.exterior[i];
                                let b = part.exterior[(i + 1) % n];
                                boundary_edges.push(is_tile_boundary_edge(a, b, extent_i32));
                            }
                            let (tile_area, centroid_inside_tile) =
                                tile_ring_area_and_inside(&part.exterior, extent_i32);
                            WorldPolygonPart {
                                exterior,
                                holes,
                                bbox: part_bbox,
                                boundary_edges,
                                tile_area,
                                centroid_inside_tile,
                            }
                        })
                        .collect();
                    let bbox = WorldBBox::from_points(
                        wparts.iter().flat_map(|p| p.exterior.iter().copied()),
                    );
                    WorldFeature {
                        geometry: WorldGeometry::Polygons(wparts),
                        bbox,
                    }
                }
                Geometry::Unknown => WorldFeature {
                    geometry: WorldGeometry::Unknown,
                    bbox: None,
                },
            })
            .collect();

        WorldLayer { features }
    }
}

/// Configuration for the AMap GeoHUB MVT endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmapConfig {
    pub key: String,
    pub id: String,
}

impl AmapConfig {
    pub fn new(key: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            id: id.into(),
        }
    }

    /// Load `AMAP_MVT_KEY` (or `AMAP_KEY`) and optional `AMAP_MVT_ID` from environment variables.
    /// Returns `None` when no AMap key is configured so keyless mode runs gracefully.
    pub fn from_env() -> Option<Self> {
        let key = amap_key_from_env()?;
        let id = amap_custom_id_from_env().unwrap_or_else(|| DEFAULT_AMAP_ID.to_string());
        Some(Self { key, id })
    }

    pub fn wangjing_3d(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            id: AMAP_WANGJING_3D_ID.to_string(),
        }
    }

    pub fn hangzhou(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            id: AMAP_HANGZHOU_ID.to_string(),
        }
    }

    /// Build the AMap GeoHUB MVT request URL for `coord`.
    pub fn tile_url(&self, coord: TileCoord) -> String {
        format!(
            "https://restapi.amap.com/rest/lbs/geohub/tiles/mvt?key={}&z={}&x={}&y={}&size=512&id={}",
            self.key, coord.z, coord.x, coord.y, self.id
        )
    }

    /// Secret-free cache namespace identifying this GeoHUB dataset without embedding the API key.
    pub fn cache_namespace(&self) -> String {
        format!("amap-geohub:{}", self.id)
    }
}

/// Read `AMAP_MVT_KEY` (falling back to `AMAP_KEY`) from environment variables.
/// Returns `None` if neither is configured.
pub fn amap_key_from_env() -> Option<String> {
    std::env::var("AMAP_MVT_KEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("AMAP_KEY")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

/// Read optional `AMAP_MVT_ID` custom dataset override from environment.
pub fn amap_custom_id_from_env() -> Option<String> {
    std::env::var("AMAP_MVT_ID")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Read optional `MAP_BASEMAP_URL` override from environment.
pub fn basemap_url_override_from_env() -> Option<String> {
    std::env::var("MAP_BASEMAP_URL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Full multi-source tile configuration for the map application.
#[derive(Clone, Debug)]
pub struct MapSourcesConfig {
    pub basemap_provider: BasemapProvider,
    pub basemap_template: String,
    /// When `true`, OpenFreeMap TileJSON discovery is deferred to background tile workers
    /// (so UI startup never blocks on HTTP).
    pub defer_openfreemap_discovery: bool,
    pub amap_key: Option<String>,
    pub amap_wangjing_id: String,
    pub amap_hangzhou_id: String,
    pub amap_custom_id: Option<String>,
    pub disk_cache: Arc<DiskTileCache>,
}

impl Default for MapSourcesConfig {
    fn default() -> Self {
        Self {
            basemap_provider: BasemapProvider::default(),
            basemap_template: OPENFREEMAP_FALLBACK_TEMPLATE.to_string(),
            defer_openfreemap_discovery: false,
            amap_key: None,
            amap_wangjing_id: AMAP_WANGJING_3D_ID.to_string(),
            amap_hangzhou_id: AMAP_HANGZHOU_ID.to_string(),
            amap_custom_id: None,
            disk_cache: Arc::new(DiskTileCache::from_env()),
        }
    }
}

impl MapSourcesConfig {
    /// Non-blocking startup config loader: reads local disk-cached TileJSON if fresh (< 0.2 ms),
    /// otherwise defers OpenFreeMap TileJSON HTTP discovery to background worker threads so the
    /// UI window opens immediately with zero main-thread network stall.
    pub fn from_env_nonblocking() -> Self {
        let disk_cache = Arc::new(DiskTileCache::from_env());
        Self::from_env_with_cache(disk_cache, false)
    }

    /// Build configuration from environment variables, resolving OpenFreeMap TileJSON via disk
    /// cache first (or synchronously over HTTP on cold cache).
    pub fn from_env_with_discovery() -> Self {
        let disk_cache = Arc::new(DiskTileCache::from_env());
        Self::from_env_with_cache(disk_cache, true)
    }

    pub fn from_env_with_cache(disk_cache: Arc<DiskTileCache>, allow_sync_http: bool) -> Self {
        let cached_template = read_cached_openfreemap_template(&disk_cache, Some(TILEJSON_TTL));
        let has_explicit_url = basemap_url_override_from_env().is_some();

        let (basemap_provider, defer_discovery) = if allow_sync_http {
            let provider = BasemapProvider::from_env_map(
                |k| std::env::var(k).ok(),
                || {
                    if let Some(tpl) = cached_template.clone() {
                        return tpl;
                    }
                    let agent = build_http_agent_with_timeout(Duration::from_secs(4));
                    fetch_openfreemap_tilejson_cached(&agent, &disk_cache)
                        .unwrap_or_else(|_| {
                            read_cached_openfreemap_template(&disk_cache, None)
                                .unwrap_or_else(|| OPENFREEMAP_FALLBACK_TEMPLATE.to_string())
                        })
                },
            );
            (provider, false)
        } else {
            let stale_or_fresh = cached_template
                .clone()
                .or_else(|| read_cached_openfreemap_template(&disk_cache, None));
            let need_bg_discover = cached_template.is_none() && !has_explicit_url;
            let provider = BasemapProvider::from_env_map(
                |k| std::env::var(k).ok(),
                || {
                    stale_or_fresh
                        .clone()
                        .unwrap_or_else(|| OPENFREEMAP_FALLBACK_TEMPLATE.to_string())
                },
            );
            let defer = need_bg_discover && matches!(provider, BasemapProvider::OpenFreeMap { .. });
            (provider, defer)
        };

        let basemap_template = match &basemap_provider {
            BasemapProvider::OpenFreeMap { template, .. } => template.clone(),
            BasemapProvider::AMapVectorMvt { url_template, .. }
            | BasemapProvider::AMapRasterPng { url_template, .. } => url_template.clone(),
            BasemapProvider::AMapStaticMap { .. } => OPENFREEMAP_FALLBACK_TEMPLATE.to_string(),
        };
        let amap_key = amap_key_from_env();
        let amap_custom_id = amap_custom_id_from_env();
        Self {
            basemap_provider,
            basemap_template,
            defer_openfreemap_discovery: defer_discovery,
            amap_key,
            amap_wangjing_id: AMAP_WANGJING_3D_ID.to_string(),
            amap_hangzhou_id: amap_custom_id
                .clone()
                .unwrap_or_else(|| AMAP_HANGZHOU_ID.to_string()),
            amap_custom_id,
            disk_cache,
        }
    }

    pub fn from_amap_config(config: AmapConfig) -> Self {
        Self {
            amap_key: Some(config.key),
            amap_hangzhou_id: config.id,
            ..Self::default()
        }
    }

    pub fn has_amap_key(&self) -> bool {
        self.amap_key.is_some()
    }

    pub fn wangjing_config(&self) -> Option<AmapConfig> {
        self.amap_key.as_ref().map(|key| AmapConfig {
            key: key.clone(),
            id: self.amap_wangjing_id.clone(),
        })
    }

    pub fn hangzhou_config(&self) -> Option<AmapConfig> {
        self.amap_key.as_ref().map(|key| AmapConfig {
            key: key.clone(),
            id: self.amap_hangzhou_id.clone(),
        })
    }
}

/// Abstract tile URL generator supporting OpenFreeMap (static or async-discovered),
/// custom [`BasemapProvider`], and AMap GeoHUB.
#[derive(Clone, Debug)]
pub enum TileSource {
    UrlTemplate(String),
    OpenFreeMapAuto {
        resolved: Arc<RwLock<Option<String>>>,
        fallback: String,
    },
    Provider(BasemapProvider),
    Amap(AmapConfig),
}

impl TileSource {
    pub fn openfreemap_auto(fallback: String) -> Self {
        Self::OpenFreeMapAuto {
            resolved: Arc::new(RwLock::new(None)),
            fallback,
        }
    }

    pub fn tile_url(&self, coord: TileCoord) -> String {
        match self {
            Self::UrlTemplate(tpl) => {
                crate::provider::format_tile_url_template(tpl, coord, None, None, 1)
            }
            Self::OpenFreeMapAuto { resolved, fallback } => {
                let tpl = resolved
                    .read()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_else(|| fallback.clone());
                crate::provider::format_tile_url_template(&tpl, coord, None, None, 1)
            }
            Self::Provider(provider) => provider.tile_url(coord).unwrap_or_default(),
            Self::Amap(cfg) => cfg.tile_url(coord),
        }
    }

    /// Resolve URL on a background worker thread, lazily performing cached TileJSON discovery
    /// once for [`TileSource::OpenFreeMapAuto`].
    fn resolve_url_and_namespace(
        &self,
        agent: &ureq::Agent,
        disk_cache: &DiskTileCache,
        coord: TileCoord,
    ) -> (String, String) {
        match self {
            Self::UrlTemplate(tpl) => (
                crate::provider::format_tile_url_template(tpl, coord, None, None, 1),
                format!("tpl:{tpl}"),
            ),
            Self::OpenFreeMapAuto { resolved, fallback } => {
                let tpl = {
                    let cached = resolved.read().ok().and_then(|g| g.clone());
                    if let Some(t) = cached {
                        t
                    } else {
                        let discovered = fetch_openfreemap_tilejson_cached(agent, disk_cache)
                            .unwrap_or_else(|_| fallback.clone());
                        if let Ok(mut guard) = resolved.write() {
                            if guard.is_none() {
                                *guard = Some(discovered.clone());
                            }
                            guard.clone().unwrap_or(discovered)
                        } else {
                            discovered
                        }
                    }
                };
                (
                    crate::provider::format_tile_url_template(&tpl, coord, None, None, 1),
                    format!("tpl:{tpl}"),
                )
            }
            Self::Provider(provider) => (
                provider.tile_url(coord).unwrap_or_default(),
                provider.cache_namespace(),
            ),
            Self::Amap(cfg) => (cfg.tile_url(coord), cfg.cache_namespace()),
        }
    }
}

/// Build an HTTP client agent with non-blocking timeout and status pass-through.
pub fn build_http_agent() -> ureq::Agent {
    build_http_agent_with_timeout(Duration::from_secs(12))
}

pub fn build_http_agent_with_timeout(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Parse the first tile URL template from a TileJSON document (`"tiles":["https://.../{z}/{x}/{y}.pbf"]`).
pub fn parse_tilejson_first_url(json: &str) -> Option<String> {
    let key_idx = json.find("\"tiles\"")?;
    let after_key = &json[key_idx + "\"tiles\"".len()..];
    let bracket_idx = after_key.find('[')?;
    let in_array = &after_key[bracket_idx + 1..];
    let first_quote = in_array.find('"')?;
    let rest = &in_array[first_quote + 1..];
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(esc) = chars.next() {
                    match esc {
                        '/' => out.push('/'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => out.push(other),
                    }
                }
            }
            '"' => break,
            other => out.push(other),
        }
    }
    if out.contains("{z}") && out.contains("{x}") && out.contains("{y}") {
        Some(out)
    } else {
        None
    }
}

/// Read OpenFreeMap tile URL template from local disk cache if present (and within optional TTL).
pub fn read_cached_openfreemap_template(
    disk_cache: &DiskTileCache,
    max_age: Option<Duration>,
) -> Option<String> {
    let rel = DiskTileCache::tilejson_rel_path();
    let body = disk_cache.read_string_with_ttl(&rel, max_age)?;
    parse_tilejson_first_url(&body)
}

/// Fetch OpenFreeMap TileJSON from `https://tiles.openfreemap.org/planet` and return the current tile URL template.
pub fn fetch_openfreemap_tilejson(agent: &ureq::Agent) -> Result<String, String> {
    fetch_openfreemap_tilejson_cached(agent, &DiskTileCache::from_env())
}

/// Fetch OpenFreeMap TileJSON using `disk_cache` first (24h TTL) and atomically persisting on refresh.
pub fn fetch_openfreemap_tilejson_cached(
    agent: &ureq::Agent,
    disk_cache: &DiskTileCache,
) -> Result<String, String> {
    if let Some(url) = read_cached_openfreemap_template(disk_cache, Some(TILEJSON_TTL)) {
        return Ok(url);
    }

    let mut response = agent
        .get(OPENFREEMAP_TILEJSON_URL)
        .header("Accept", "application/json, */*")
        .call()
        .map_err(|e| format!("TileJSON HTTP request failed: {e}"))?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("TileJSON HTTP status {status}"));
    }
    let body = response
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| format!("Failed reading TileJSON body: {e}"))?;

    let template = parse_tilejson_first_url(&body)
        .ok_or_else(|| "TileJSON did not contain a valid {z}/{x}/{y} tiles URL".to_string())?;
    let _ = disk_cache.write_bytes_atomic(&DiskTileCache::tilejson_rel_path(), body.as_bytes());
    Ok(template)
}

/// Fetch and decode a single MVT tile synchronously from any [`TileSource`], using `disk_cache`.
pub fn fetch_tile_from_source_cached(
    agent: &ureq::Agent,
    source: &TileSource,
    disk_cache: &DiskTileCache,
    coord: TileCoord,
) -> Result<Option<Tile>, String> {
    let (url, namespace) = source.resolve_url_and_namespace(agent, disk_cache, coord);
    if url.is_empty() {
        return Ok(None);
    }
    let rel_path = DiskTileCache::mvt_rel_path(&namespace, coord);
    if let Some(cached_bytes) = disk_cache.read_bytes(&rel_path) {
        if cached_bytes.is_empty() {
            return Ok(None);
        }
        if let Ok(tile) = decode_tile(&cached_bytes) {
            if tile.layers.is_empty() || tile.total_features() == 0 {
                return Ok(None);
            }
            return Ok(Some(tile));
        }
        // Corrupt cache entry: fall through and re-fetch cleanly.
    }

    let mut response = agent
        .get(&url)
        .header("Accept", "application/x-protobuf, */*")
        .call()
        .map_err(|e| format!("HTTP request failed for {coord:?}: {e}"))?;

    let status = response.status().as_u16();
    if status == 204 || status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} for tile {coord:?}"));
    }

    let bytes = response
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Failed reading tile body {coord:?}: {e}"))?;

    if bytes.is_empty() {
        return Ok(None);
    }

    let tile = decode_tile(&bytes).map_err(|e| format!("MVT decode failed for {coord:?}: {e}"))?;
    let _ = disk_cache.write_bytes_atomic(&rel_path, &bytes);
    if tile.layers.is_empty() || tile.total_features() == 0 {
        return Ok(None);
    }
    Ok(Some(tile))
}

/// Fetch and decode a single MVT tile synchronously from any [`TileSource`] using the default disk cache.
pub fn fetch_tile_from_source_sync(
    agent: &ureq::Agent,
    source: &TileSource,
    coord: TileCoord,
) -> Result<Option<Tile>, String> {
    fetch_tile_from_source_cached(agent, source, &DiskTileCache::from_env(), coord)
}

/// Fetch and decode a single PNG image synchronously from an HTTP URL, with optional disk caching.
pub fn fetch_png_url_cached(
    agent: &ureq::Agent,
    url: &str,
    disk_cache: &DiskTileCache,
    rel_path: Option<&Path>,
) -> Result<Option<DecodedRasterImage>, String> {
    if url.is_empty() {
        return Ok(None);
    }
    if let Some(rel) = rel_path {
        if let Some(cached_bytes) = disk_cache.read_bytes(rel) {
            if cached_bytes.is_empty() {
                return Ok(None);
            }
            if let Ok(img) = decode_png_rgba(&cached_bytes) {
                return Ok(Some(img));
            }
        }
    }

    let mut response = agent
        .get(url)
        .header("Accept", "image/png, */*")
        .call()
        .map_err(|e| format!("PNG HTTP request failed: {e}"))?;

    let status = response.status().as_u16();
    if status == 204 || status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(format!("PNG HTTP status {status}"));
    }

    let bytes = response
        .body_mut()
        .with_config()
        .limit(16 * 1024 * 1024)
        .read_to_vec()
        .map_err(|e| format!("Failed reading PNG body: {e}"))?;

    if bytes.is_empty() {
        return Ok(None);
    }
    let decoded = decode_png_rgba(&bytes)?;
    if let Some(rel) = rel_path {
        let _ = disk_cache.write_bytes_atomic(rel, &bytes);
    }
    Ok(Some(decoded))
}

/// Fetch and decode a single PNG image synchronously from an HTTP URL.
pub fn fetch_png_url_sync(
    agent: &ureq::Agent,
    url: &str,
) -> Result<Option<DecodedRasterImage>, String> {
    fetch_png_url_cached(agent, url, &DiskTileCache::disabled(), None)
}

/// Fetch and decode a single AMap GeoHUB MVT tile synchronously.
/// Returns `Ok(None)` for empty/204/404 tiles and `Ok(Some(tile))` for non-empty decoded tiles.
pub fn fetch_tile_sync(
    agent: &ureq::Agent,
    config: &AmapConfig,
    coord: TileCoord,
) -> Result<Option<Tile>, String> {
    fetch_tile_from_source_sync(agent, &TileSource::Amap(config.clone()), coord)
}

/// Cached state of a single vector tile coordinate.
#[derive(Clone, Debug)]
pub enum TileEntry {
    Loading,
    Loaded {
        tile: Arc<Tile>,
        converted: Arc<ConvertedTile>,
    },
    Empty,
    Error(String),
}

struct LruSlot<T> {
    entry: T,
    last_used: AtomicU64,
}

impl<T> LruSlot<T> {
    fn new(entry: T, tick: u64) -> Self {
        Self {
            entry,
            last_used: AtomicU64::new(tick),
        }
    }

    #[inline]
    fn touch(&self, tick: u64) {
        self.last_used.store(tick, Ordering::Relaxed);
    }

    #[inline]
    fn stamp(&self) -> u64 {
        self.last_used.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TileStats {
    pub loaded: usize,
    pub in_flight: usize,
    pub empty: usize,
    pub errors: usize,
}

/// A resolved vector tile ready for rendering (with cached `scene_crs` coordinates).
#[derive(Clone)]
pub struct ResolvedTile {
    pub coord: TileCoord,
    pub tile: Arc<Tile>,
    pub converted: Arc<ConvertedTile>,
    pub is_fallback: bool,
}

impl ResolvedTile {
    /// Look up a named MVT layer alongside its pre-converted `WorldLayer`.
    pub fn layer_pair(&self, name: &str) -> Option<(&Layer, &WorldLayer)> {
        let idx = self.tile.layers.iter().position(|l| l.name == name)?;
        Some((&self.tile.layers[idx], &self.converted.layers[idx]))
    }

    /// Look up the first matching layer from a list of candidate names (supporting custom MVT schemas).
    pub fn first_layer_pair(&self, names: &[&str]) -> Option<(&Layer, &WorldLayer)> {
        for &name in names {
            if let Some(pair) = self.layer_pair(name) {
                return Some(pair);
            }
        }
        None
    }
}

type LoadedTilePair = (Arc<Tile>, Arc<ConvertedTile>);

struct CompletedTile {
    coord: TileCoord,
    result: Result<Option<LoadedTilePair>, String>,
}

struct WorkerQueue {
    pending: Mutex<VecDeque<TileCoord>>,
    cv: Condvar,
    shutdown: AtomicBool,
}

/// Asynchronous background vector tile loader with persistent disk cache, bounded in-memory LRU,
/// deduplication, off-thread CRS conversion + bbox/label precomputation, overzooming, and
/// parent-tile fallback.
pub struct TileManager {
    cache: HashMap<TileCoord, LruSlot<TileEntry>>,
    access_clock: AtomicU64,
    max_cached_tiles: usize,
    revision: u64,
    queue: Arc<WorkerQueue>,
    rx: Receiver<CompletedTile>,
    workers: Vec<JoinHandle<()>>,
    offline: bool,
    max_zoom: u8,
    source_crs: Crs,
    target_crs: Crs,
    disk_cache: Arc<DiskTileCache>,
}

impl TileManager {
    /// Create a live tile manager for an AMap GeoHUB source.
    pub fn new(config: AmapConfig) -> Self {
        Self::with_source_and_crs(
            TileSource::Amap(config),
            AMAP_HANGZHOU_MAX_ZOOM,
            DEFAULT_WORKERS,
            "amap-mvt",
            Crs::Gcj02,
            Crs::Wgs84,
        )
    }

    /// Create a live tile manager for any [`TileSource`] assuming matching `Crs::Wgs84`.
    pub fn with_source(
        source: TileSource,
        max_zoom: u8,
        worker_count: usize,
        name_prefix: &str,
    ) -> Self {
        Self::with_source_and_crs(
            source,
            max_zoom,
            worker_count,
            name_prefix,
            Crs::Wgs84,
            Crs::Wgs84,
        )
    }

    /// Create a live tile manager with explicit `source_crs` -> `target_crs` conversion cached on worker threads.
    pub fn with_source_and_crs(
        source: TileSource,
        max_zoom: u8,
        worker_count: usize,
        name_prefix: &str,
        source_crs: Crs,
        target_crs: Crs,
    ) -> Self {
        Self::with_source_crs_and_cache(
            source,
            max_zoom,
            worker_count,
            name_prefix,
            source_crs,
            target_crs,
            Arc::new(DiskTileCache::from_env()),
            DEFAULT_VECTOR_LRU_CAPACITY,
        )
    }

    /// Create a live tile manager with an explicit shared [`DiskTileCache`] and in-memory LRU capacity.
    #[allow(clippy::too_many_arguments)]
    pub fn with_source_crs_and_cache(
        source: TileSource,
        max_zoom: u8,
        worker_count: usize,
        name_prefix: &str,
        source_crs: Crs,
        target_crs: Crs,
        disk_cache: Arc<DiskTileCache>,
        max_cached_tiles: usize,
    ) -> Self {
        let queue = Arc::new(WorkerQueue {
            pending: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let agent = build_http_agent();
        let mut workers = Vec::with_capacity(worker_count);

        for idx in 0..worker_count.max(1) {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            let source = source.clone();
            let agent = agent.clone();
            let disk_cache = Arc::clone(&disk_cache);
            let handle = thread::Builder::new()
                .name(format!("{name_prefix}-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let coord = {
                            let mut guard = queue.pending.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.is_empty() && !queue.shutdown.load(Ordering::Acquire) {
                                guard = queue.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            if queue.shutdown.load(Ordering::Acquire) {
                                return;
                            }
                            guard.pop_front()
                        };
                        let Some(coord) = coord else {
                            continue;
                        };
                        let result =
                            match fetch_tile_from_source_cached(&agent, &source, &disk_cache, coord)
                            {
                                Ok(Some(tile)) => {
                                    let converted = ConvertedTile::from_tile(
                                        coord,
                                        &tile,
                                        source_crs,
                                        target_crs,
                                    );
                                    Ok(Some((Arc::new(tile), Arc::new(converted))))
                                }
                                Ok(None) => Ok(None),
                                Err(err) => Err(err),
                            };
                        if tx.send(CompletedTile { coord, result }).is_err() {
                            return;
                        }
                    }
                })
                .expect("spawn MVT background tile worker");
            workers.push(handle);
        }

        Self {
            cache: HashMap::new(),
            access_clock: AtomicU64::new(1),
            max_cached_tiles: max_cached_tiles.max(16),
            revision: 1,
            queue,
            rx,
            workers,
            offline: false,
            max_zoom,
            source_crs,
            target_crs,
            disk_cache,
        }
    }

    /// Create a live tile manager for the OpenFreeMap Planet basemap (`max_zoom = 14`, `WGS-84`).
    pub fn openfreemap(template: String) -> Self {
        Self::with_source_and_crs(
            TileSource::UrlTemplate(template),
            OPENFREEMAP_MAX_ZOOM,
            BASEMAP_WORKERS,
            "ofm-basemap",
            Crs::Wgs84,
            Crs::Wgs84,
        )
    }

    /// Create a live vector basemap tile manager from a [`BasemapProvider`].
    pub fn from_vector_provider(provider: &BasemapProvider) -> Self {
        Self::from_vector_provider_with_cache(
            provider,
            false,
            Arc::new(DiskTileCache::from_env()),
        )
    }

    /// Create a live vector basemap tile manager with shared disk cache and optional async TileJSON discovery.
    pub fn from_vector_provider_with_cache(
        provider: &BasemapProvider,
        defer_openfreemap_discovery: bool,
        disk_cache: Arc<DiskTileCache>,
    ) -> Self {
        let crs = provider.scene_crs();
        let source = match provider {
            BasemapProvider::OpenFreeMap { template, .. } if defer_openfreemap_discovery => {
                TileSource::openfreemap_auto(template.clone())
            }
            _ => TileSource::Provider(provider.clone()),
        };
        Self::with_source_crs_and_cache(
            source,
            provider.max_zoom(),
            BASEMAP_WORKERS,
            "basemap-mvt",
            crs,
            crs,
            disk_cache,
            DEFAULT_VECTOR_LRU_CAPACITY,
        )
    }

    /// Create an offline tile manager for deterministic tests (no network threads spawned).
    pub fn offline() -> Self {
        Self::offline_with_crs(18, Crs::Wgs84, Crs::Wgs84)
    }

    pub fn offline_with_max_zoom(max_zoom: u8) -> Self {
        Self::offline_with_crs(max_zoom, Crs::Wgs84, Crs::Wgs84)
    }

    pub fn offline_with_crs(max_zoom: u8, source_crs: Crs, target_crs: Crs) -> Self {
        Self::offline_with_capacity(max_zoom, source_crs, target_crs, DEFAULT_VECTOR_LRU_CAPACITY)
    }

    pub fn offline_with_capacity(
        max_zoom: u8,
        source_crs: Crs,
        target_crs: Crs,
        max_cached_tiles: usize,
    ) -> Self {
        let queue = Arc::new(WorkerQueue {
            pending: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(true),
        });
        let (_tx, rx) = mpsc::channel();
        Self {
            cache: HashMap::new(),
            access_clock: AtomicU64::new(1),
            max_cached_tiles: max_cached_tiles.max(1),
            revision: 1,
            queue,
            rx,
            workers: Vec::new(),
            offline: true,
            max_zoom,
            source_crs,
            target_crs,
            disk_cache: Arc::new(DiskTileCache::disabled()),
        }
    }

    pub fn max_zoom(&self) -> u8 {
        self.max_zoom
    }

    pub fn source_crs(&self) -> Crs {
        self.source_crs
    }

    pub fn target_crs(&self) -> Crs {
        self.target_crs
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn disk_cache_stats(&self) -> DiskCacheStats {
        self.disk_cache.stats()
    }

    #[inline]
    fn next_tick(&self) -> u64 {
        self.access_clock.fetch_add(1, Ordering::Relaxed)
    }

    fn evict_lru_if_needed(&mut self) {
        let loaded_count = self
            .cache
            .values()
            .filter(|s| matches!(s.entry, TileEntry::Loaded { .. }))
            .count();
        if loaded_count > self.max_cached_tiles {
            let excess = loaded_count - self.max_cached_tiles;
            let mut victims: Vec<(u64, TileCoord)> = self
                .cache
                .iter()
                .filter_map(|(&coord, slot)| {
                    matches!(slot.entry, TileEntry::Loaded { .. }).then_some((slot.stamp(), coord))
                })
                .collect();
            victims.sort_unstable_by_key(|&(stamp, _)| stamp);
            for &(_, coord) in victims.iter().take(excess) {
                self.cache.remove(&coord);
            }
        }

        // Also cap non-loaded tombstone entries (Empty/Error) so memory stays strictly bounded.
        let non_loading_cap = self.max_cached_tiles.saturating_mul(3);
        if self.cache.len() > non_loading_cap {
            let excess = self.cache.len() - non_loading_cap;
            let mut victims: Vec<(u64, TileCoord)> = self
                .cache
                .iter()
                .filter_map(|(&coord, slot)| {
                    matches!(slot.entry, TileEntry::Empty | TileEntry::Error(_))
                        .then_some((slot.stamp(), coord))
                })
                .collect();
            victims.sort_unstable_by_key(|&(stamp, _)| stamp);
            for &(_, coord) in victims.iter().take(excess) {
                self.cache.remove(&coord);
            }
        }
    }

    /// Directly insert a pre-decoded tile into the cache, precomputing its `ConvertedTile` once.
    pub fn insert_loaded(&mut self, coord: TileCoord, tile: Arc<Tile>) {
        let converted = Arc::new(ConvertedTile::from_tile(
            coord,
            &tile,
            self.source_crs,
            self.target_crs,
        ));
        let tick = self.next_tick();
        self.cache.insert(
            coord,
            LruSlot::new(TileEntry::Loaded { tile, converted }, tick),
        );
        self.evict_lru_if_needed();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Request any visible tiles not yet present in the cache (deduplicated & clamped to `max_zoom`).
    /// Returns the number of newly queued tile fetches.
    pub fn ensure_visible(&mut self, visible: &[TileCoord]) -> usize {
        if self.offline {
            return 0;
        }
        let mut to_enqueue = Vec::new();
        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if let Some(slot) = self.cache.get(&coord) {
                slot.touch(self.next_tick());
            } else {
                let tick = self.next_tick();
                self.cache.insert(coord, LruSlot::new(TileEntry::Loading, tick));
                to_enqueue.push(coord);
            }
        }
        let added = to_enqueue.len();
        if added > 0 {
            let mut guard = self.queue.pending.lock().unwrap_or_else(|e| e.into_inner());
            for coord in to_enqueue.into_iter().rev() {
                guard.push_front(coord);
            }
            self.queue.cv.notify_all();
        }
        added
    }

    /// Non-blocking drain of completed background fetches.
    /// Returns the newly loaded `(Arc<Tile>, Arc<ConvertedTile>)` pairs (with pre-extracted label texts)
    /// so the UI thread never blocks or re-scans tile layers.
    pub fn poll_completed_converted(&mut self) -> Vec<(Arc<Tile>, Arc<ConvertedTile>)> {
        let mut newly_loaded = Vec::new();
        let mut changed = false;
        while let Ok(done) = self.rx.try_recv() {
            let entry = match done.result {
                Ok(Some((tile, converted))) => {
                    newly_loaded.push((Arc::clone(&tile), Arc::clone(&converted)));
                    TileEntry::Loaded { tile, converted }
                }
                Ok(None) => TileEntry::Empty,
                Err(err) => TileEntry::Error(err),
            };
            let tick = self.next_tick();
            self.cache.insert(done.coord, LruSlot::new(entry, tick));
            changed = true;
        }
        if changed {
            self.evict_lru_if_needed();
            self.revision = self.revision.wrapping_add(1);
        }
        newly_loaded
    }

    /// Non-blocking drain of completed background fetches.
    /// Returns the newly loaded tiles (if any).
    pub fn poll_completed_tiles(&mut self) -> Vec<Arc<Tile>> {
        self.poll_completed_converted()
            .into_iter()
            .map(|(tile, _)| tile)
            .collect()
    }

    /// Non-blocking drain of completed background fetches.
    /// Returns `true` if at least one tile transitioned state.
    pub fn poll_completed(&mut self) -> bool {
        let rev_before = self.revision;
        let _ = self.poll_completed_converted();
        self.revision != rev_before
    }

    /// Retrieve a cached entry for `coord` (updating LRU recency).
    pub fn get(&self, coord: TileCoord) -> Option<&TileEntry> {
        let slot = self.cache.get(&coord)?;
        slot.touch(self.next_tick());
        Some(&slot.entry)
    }

    /// Collect all currently loaded tiles matching `visible` (clamped to `max_zoom`, deduplicated).
    pub fn loaded_visible(&self, visible: &[TileCoord]) -> Vec<(TileCoord, Arc<Tile>)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if !seen.insert(coord) {
                continue;
            }
            if let Some(slot) = self.cache.get(&coord) {
                slot.touch(self.next_tick());
                if let TileEntry::Loaded { tile, .. } = &slot.entry {
                    out.push((coord, Arc::clone(tile)));
                }
            }
        }
        out
    }

    /// Collect all currently loaded tiles matching `visible` with their cached [`ConvertedTile`].
    pub fn loaded_visible_resolved(&self, visible: &[TileCoord]) -> Vec<ResolvedTile> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if !seen.insert(coord) {
                continue;
            }
            if let Some(slot) = self.cache.get(&coord) {
                slot.touch(self.next_tick());
                if let TileEntry::Loaded { tile, converted } = &slot.entry {
                    out.push(ResolvedTile {
                        coord,
                        tile: Arc::clone(tile),
                        converted: Arc::clone(converted),
                        is_fallback: false,
                    });
                }
            }
        }
        out
    }

    /// Resolve visible tiles with overzooming and parent-tile fallback:
    /// - Desired tiles are clamped to `max_zoom` (overzooming).
    /// - If a tile is not yet loaded, searches up to 4 ancestor parent zoom levels for a cached tile
    ///   so panning/zooming never flashes blank.
    /// - Parent fallback tiles are returned BEFORE exact-zoom tiles so exact tiles paint cleanly over fallbacks.
    pub fn resolve_visible_with_fallback(&self, visible: &[TileCoord]) -> Vec<ResolvedTile> {
        let mut seen_exact = HashSet::new();
        let mut seen_fallback = HashSet::new();
        let mut fallbacks = Vec::new();
        let mut exacts = Vec::new();

        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if !seen_exact.insert(coord) {
                continue;
            }
            match self.cache.get(&coord) {
                Some(slot) => {
                    slot.touch(self.next_tick());
                    match &slot.entry {
                        TileEntry::Loaded { tile, converted } => {
                            exacts.push(ResolvedTile {
                                coord,
                                tile: Arc::clone(tile),
                                converted: Arc::clone(converted),
                                is_fallback: false,
                            });
                        }
                        TileEntry::Empty => {}
                        TileEntry::Loading | TileEntry::Error(_) => {
                            self.find_parent_fallback(coord, &mut seen_fallback, &mut fallbacks);
                        }
                    }
                }
                None => {
                    self.find_parent_fallback(coord, &mut seen_fallback, &mut fallbacks);
                }
            }
        }

        fallbacks.extend(exacts);
        fallbacks
    }

    fn find_parent_fallback(
        &self,
        coord: TileCoord,
        seen_fallback: &mut HashSet<TileCoord>,
        fallbacks: &mut Vec<ResolvedTile>,
    ) {
        let mut parent = coord.parent();
        for _ in 0..4 {
            let Some(p) = parent else {
                break;
            };
            if let Some(slot) = self.cache.get(&p) {
                if let TileEntry::Loaded { tile, converted } = &slot.entry {
                    slot.touch(self.next_tick());
                    if seen_fallback.insert(p) {
                        fallbacks.push(ResolvedTile {
                            coord: p,
                            tile: Arc::clone(tile),
                            converted: Arc::clone(converted),
                            is_fallback: true,
                        });
                    }
                    break;
                }
            }
            parent = p.parent();
        }
    }

    /// Aggregate cache statistics (total across cache + active in-flight).
    pub fn stats(&self) -> TileStats {
        let mut stats = TileStats::default();
        for slot in self.cache.values() {
            match &slot.entry {
                TileEntry::Loading => stats.in_flight += 1,
                TileEntry::Loaded { .. } => stats.loaded += 1,
                TileEntry::Empty => stats.empty += 1,
                TileEntry::Error(_) => stats.errors += 1,
            }
        }
        stats
    }
}

impl Drop for TileManager {
    fn drop(&mut self) {
        self.queue.shutdown.store(true, Ordering::Release);
        self.queue.cv.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Cached state of a single PNG raster tile coordinate.
#[derive(Clone, Debug)]
pub enum RasterTileEntry {
    Loading,
    Loaded(Arc<DecodedRasterImage>),
    Empty,
    Error(String),
}

/// A resolved PNG raster tile ready for perspective ground-plane blitting.
#[derive(Clone)]
pub struct ResolvedRasterTile {
    pub coord: TileCoord,
    pub image: Arc<DecodedRasterImage>,
    pub is_fallback: bool,
}

struct CompletedRasterTile {
    coord: TileCoord,
    result: Result<Option<Arc<DecodedRasterImage>>, String>,
}

/// Asynchronous PNG raster tile loader with disk caching, bounded LRU, deduplication, overzooming,
/// parent fallback, and GPU-cacheable RGBA8888 texture storage (for `AMapRasterPng` mode).
pub struct RasterTileManager {
    cache: HashMap<TileCoord, LruSlot<RasterTileEntry>>,
    access_clock: AtomicU64,
    max_cached_tiles: usize,
    revision: u64,
    queue: Arc<WorkerQueue>,
    rx: Receiver<CompletedRasterTile>,
    workers: Vec<JoinHandle<()>>,
    offline: bool,
    max_zoom: u8,
}

impl RasterTileManager {
    pub fn from_provider(provider: &BasemapProvider) -> Self {
        Self::from_provider_with_cache(
            provider,
            Arc::new(DiskTileCache::from_env()),
            DEFAULT_RASTER_LRU_CAPACITY,
        )
    }

    pub fn from_provider_with_cache(
        provider: &BasemapProvider,
        disk_cache: Arc<DiskTileCache>,
        max_cached_tiles: usize,
    ) -> Self {
        let queue = Arc::new(WorkerQueue {
            pending: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let agent = build_http_agent();
        let mut workers = Vec::with_capacity(BASEMAP_WORKERS);
        let namespace = provider.cache_namespace();

        for idx in 0..BASEMAP_WORKERS {
            let queue = Arc::clone(&queue);
            let tx = tx.clone();
            let provider = provider.clone();
            let agent = agent.clone();
            let disk_cache = Arc::clone(&disk_cache);
            let namespace = namespace.clone();
            let handle = thread::Builder::new()
                .name(format!("raster-png-worker-{idx}"))
                .spawn(move || {
                    loop {
                        let coord = {
                            let mut guard = queue.pending.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.is_empty() && !queue.shutdown.load(Ordering::Acquire) {
                                guard = queue.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            if queue.shutdown.load(Ordering::Acquire) {
                                return;
                            }
                            guard.pop_front()
                        };
                        let Some(coord) = coord else {
                            continue;
                        };
                        let url = provider.tile_url(coord).unwrap_or_default();
                        let rel = DiskTileCache::png_rel_path(&namespace, coord);
                        let result =
                            fetch_png_url_cached(&agent, &url, &disk_cache, Some(&rel))
                                .map(|opt| opt.map(Arc::new));
                        if tx.send(CompletedRasterTile { coord, result }).is_err() {
                            return;
                        }
                    }
                })
                .expect("spawn PNG raster background worker");
            workers.push(handle);
        }

        Self {
            cache: HashMap::new(),
            access_clock: AtomicU64::new(1),
            max_cached_tiles: max_cached_tiles.max(16),
            revision: 1,
            queue,
            rx,
            workers,
            offline: false,
            max_zoom: provider.max_zoom(),
        }
    }

    pub fn offline(max_zoom: u8) -> Self {
        let queue = Arc::new(WorkerQueue {
            pending: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(true),
        });
        let (_tx, rx) = mpsc::channel();
        Self {
            cache: HashMap::new(),
            access_clock: AtomicU64::new(1),
            max_cached_tiles: DEFAULT_RASTER_LRU_CAPACITY,
            revision: 1,
            queue,
            rx,
            workers: Vec::new(),
            offline: true,
            max_zoom,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[inline]
    fn next_tick(&self) -> u64 {
        self.access_clock.fetch_add(1, Ordering::Relaxed)
    }

    fn evict_lru_if_needed(&mut self) {
        let loaded_count = self
            .cache
            .values()
            .filter(|s| matches!(s.entry, RasterTileEntry::Loaded(_)))
            .count();
        if loaded_count > self.max_cached_tiles {
            let excess = loaded_count - self.max_cached_tiles;
            let mut victims: Vec<(u64, TileCoord)> = self
                .cache
                .iter()
                .filter_map(|(&coord, slot)| {
                    matches!(slot.entry, RasterTileEntry::Loaded(_)).then_some((slot.stamp(), coord))
                })
                .collect();
            victims.sort_unstable_by_key(|&(stamp, _)| stamp);
            for &(_, coord) in victims.iter().take(excess) {
                self.cache.remove(&coord);
            }
        }
    }

    pub fn insert_loaded(&mut self, coord: TileCoord, image: Arc<DecodedRasterImage>) {
        let tick = self.next_tick();
        self.cache
            .insert(coord, LruSlot::new(RasterTileEntry::Loaded(image), tick));
        self.evict_lru_if_needed();
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn ensure_visible(&mut self, visible: &[TileCoord]) -> usize {
        if self.offline {
            return 0;
        }
        let mut to_enqueue = Vec::new();
        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if let Some(slot) = self.cache.get(&coord) {
                slot.touch(self.next_tick());
            } else {
                let tick = self.next_tick();
                self.cache
                    .insert(coord, LruSlot::new(RasterTileEntry::Loading, tick));
                to_enqueue.push(coord);
            }
        }
        let added = to_enqueue.len();
        if added > 0 {
            let mut guard = self.queue.pending.lock().unwrap_or_else(|e| e.into_inner());
            for coord in to_enqueue.into_iter().rev() {
                guard.push_front(coord);
            }
            self.queue.cv.notify_all();
        }
        added
    }

    pub fn poll_completed(&mut self) -> bool {
        let mut changed = false;
        while let Ok(done) = self.rx.try_recv() {
            let entry = match done.result {
                Ok(Some(img)) => RasterTileEntry::Loaded(img),
                Ok(None) => RasterTileEntry::Empty,
                Err(err) => RasterTileEntry::Error(err),
            };
            let tick = self.next_tick();
            self.cache.insert(done.coord, LruSlot::new(entry, tick));
            changed = true;
        }
        if changed {
            self.evict_lru_if_needed();
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub fn resolve_visible_with_fallback(&self, visible: &[TileCoord]) -> Vec<ResolvedRasterTile> {
        let mut seen_exact = HashSet::new();
        let mut seen_fallback = HashSet::new();
        let mut fallbacks = Vec::new();
        let mut exacts = Vec::new();

        for &raw in visible {
            let coord = raw.clamp_zoom(self.max_zoom);
            if !seen_exact.insert(coord) {
                continue;
            }
            match self.cache.get(&coord) {
                Some(slot) => {
                    slot.touch(self.next_tick());
                    match &slot.entry {
                        RasterTileEntry::Loaded(image) => {
                            exacts.push(ResolvedRasterTile {
                                coord,
                                image: Arc::clone(image),
                                is_fallback: false,
                            });
                        }
                        RasterTileEntry::Empty => {}
                        RasterTileEntry::Loading | RasterTileEntry::Error(_) => {
                            self.find_parent_fallback(coord, &mut seen_fallback, &mut fallbacks);
                        }
                    }
                }
                None => {
                    self.find_parent_fallback(coord, &mut seen_fallback, &mut fallbacks);
                }
            }
        }

        fallbacks.extend(exacts);
        fallbacks
    }

    fn find_parent_fallback(
        &self,
        coord: TileCoord,
        seen_fallback: &mut HashSet<TileCoord>,
        fallbacks: &mut Vec<ResolvedRasterTile>,
    ) {
        let mut parent = coord.parent();
        for _ in 0..4 {
            let Some(p) = parent else {
                break;
            };
            if let Some(slot) = self.cache.get(&p) {
                if let RasterTileEntry::Loaded(image) = &slot.entry {
                    slot.touch(self.next_tick());
                    if seen_fallback.insert(p) {
                        fallbacks.push(ResolvedRasterTile {
                            coord: p,
                            image: Arc::clone(image),
                            is_fallback: true,
                        });
                    }
                    break;
                }
            }
            parent = p.parent();
        }
    }

    pub fn stats(&self) -> TileStats {
        let mut stats = TileStats::default();
        for slot in self.cache.values() {
            match &slot.entry {
                RasterTileEntry::Loading => stats.in_flight += 1,
                RasterTileEntry::Loaded(_) => stats.loaded += 1,
                RasterTileEntry::Empty => stats.empty += 1,
                RasterTileEntry::Error(_) => stats.errors += 1,
            }
        }
        stats
    }
}

impl Drop for RasterTileManager {
    fn drop(&mut self) {
        self.queue.shutdown.store(true, Ordering::Release);
        self.queue.cv.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// Georeferenced StaticMap PNG frame covering normalized Web Mercator `world_bounds`.
#[derive(Clone)]
pub struct StaticMapFrame {
    pub world_bounds: (f64, f64, f64, f64),
    pub image: Arc<DecodedRasterImage>,
}

#[derive(Clone, Debug, PartialEq)]
struct StaticMapRequest {
    center_lon: f64,
    center_lat: f64,
    zoom_static: u8,
    req_w: u32,
    req_h: u32,
    world_bounds: (f64, f64, f64, f64),
}

struct CompletedStaticMap {
    world_bounds: (f64, f64, f64, f64),
    result: Result<Option<Arc<DecodedRasterImage>>, String>,
}

struct StaticQueue {
    latest: Mutex<Option<StaticMapRequest>>,
    cv: Condvar,
    shutdown: AtomicBool,
}

/// Debounced background loader for official AMap Web Service v3 StaticMap PNG ground imagery.
pub struct StaticMapManager {
    current: Option<StaticMapFrame>,
    pending_target: Option<(StaticMapRequest, Instant)>,
    last_dispatched: Option<StaticMapRequest>,
    in_flight: bool,
    errors: usize,
    revision: u64,
    queue: Arc<StaticQueue>,
    rx: Receiver<CompletedStaticMap>,
    worker: Option<JoinHandle<()>>,
    offline: bool,
}

impl StaticMapManager {
    pub fn from_provider(provider: &BasemapProvider) -> Self {
        Self::from_provider_with_cache(provider, Arc::new(DiskTileCache::from_env()))
    }

    pub fn from_provider_with_cache(
        provider: &BasemapProvider,
        disk_cache: Arc<DiskTileCache>,
    ) -> Self {
        let queue = Arc::new(StaticQueue {
            latest: Mutex::new(None),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let q_worker = Arc::clone(&queue);
        let provider = provider.clone();
        let agent = build_http_agent();
        let worker = thread::Builder::new()
            .name("amap-staticmap-worker".to_string())
            .spawn(move || {
                loop {
                    let req = {
                        let mut guard = q_worker.latest.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.is_none() && !q_worker.shutdown.load(Ordering::Acquire) {
                            guard = q_worker.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if q_worker.shutdown.load(Ordering::Acquire) {
                            return;
                        }
                        guard.take()
                    };
                    let Some(req) = req else {
                        continue;
                    };
                    let url = provider
                        .staticmap_url(
                            req.center_lon,
                            req.center_lat,
                            req.zoom_static,
                            req.req_w,
                            req.req_h,
                        )
                        .unwrap_or_default();
                    let cache_key = format!(
                        "{}:{:.5},{:.5}:z{}:{}x{}",
                        provider.cache_namespace(),
                        req.center_lon,
                        req.center_lat,
                        req.zoom_static,
                        req.req_w,
                        req.req_h
                    );
                    let rel = DiskTileCache::staticmap_rel_path(&cache_key);
                    let result = fetch_png_url_cached(&agent, &url, &disk_cache, Some(&rel))
                        .map(|opt| opt.map(Arc::new));
                    if tx
                        .send(CompletedStaticMap {
                            world_bounds: req.world_bounds,
                            result,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .expect("spawn AMap StaticMap background worker");

        Self {
            current: None,
            pending_target: None,
            last_dispatched: None,
            in_flight: false,
            errors: 0,
            revision: 1,
            queue,
            rx,
            worker: Some(worker),
            offline: false,
        }
    }

    pub fn offline() -> Self {
        let queue = Arc::new(StaticQueue {
            latest: Mutex::new(None),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(true),
        });
        let (_tx, rx) = mpsc::channel();
        Self {
            current: None,
            pending_target: None,
            last_dispatched: None,
            in_flight: false,
            errors: 0,
            revision: 1,
            queue,
            rx,
            worker: None,
            offline: true,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Directly set the current StaticMap frame (for offline tests).
    pub fn set_frame(&mut self, frame: StaticMapFrame) {
        self.current = Some(frame);
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn current_frame(&self) -> Option<&StaticMapFrame> {
        self.current.as_ref()
    }

    /// Record the latest camera viewport so a debounced StaticMap fetch triggers once motion settles.
    pub fn schedule_camera(
        &mut self,
        center_lon: f64,
        center_lat: f64,
        viewport_zoom: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) {
        if self.offline {
            return;
        }
        let zoom_static = (viewport_zoom + 1.0).round().clamp(1.0, 17.0) as u8;
        let req_w = (viewport_w.round() as u32).clamp(256, 1024);
        let req_h = (viewport_h.round() as u32).clamp(256, 1024);
        let static_world_px = 256.0 * 2.0_f64.powi(i32::from(zoom_static));
        let (cx, cy) = lon_lat_to_world(center_lon, center_lat);
        let half_wx = (f64::from(req_w) * 0.5) / static_world_px;
        let half_wy = (f64::from(req_h) * 0.5) / static_world_px;
        let world_bounds = (
            (cx - half_wx).clamp(0.0, 1.0),
            (cy - half_wy).clamp(0.0, 1.0),
            (cx + half_wx).clamp(0.0, 1.0),
            (cy + half_wy).clamp(0.0, 1.0),
        );

        let req = StaticMapRequest {
            center_lon,
            center_lat,
            zoom_static,
            req_w,
            req_h,
            world_bounds,
        };

        if let Some(prev) = &self.last_dispatched {
            if prev.zoom_static == req.zoom_static
                && prev.req_w == req.req_w
                && prev.req_h == req.req_h
                && (prev.center_lon - req.center_lon).abs() < 1e-5
                && (prev.center_lat - req.center_lat).abs() < 1e-5
            {
                return;
            }
        }

        let fire_at = if self.current.is_none() && !self.in_flight {
            Instant::now()
        } else {
            Instant::now() + STATICMAP_DEBOUNCE
        };
        self.pending_target = Some((req, fire_at));
    }

    /// Dispatch due debounced request and drain any completed StaticMap PNG response.
    pub fn poll(&mut self) -> bool {
        if !self.offline {
            if let Some((req, fire_at)) = &self.pending_target {
                if Instant::now() >= *fire_at {
                    let req = req.clone();
                    self.pending_target = None;
                    self.last_dispatched = Some(req.clone());
                    self.in_flight = true;
                    let mut guard = self.queue.latest.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = Some(req);
                    self.queue.cv.notify_one();
                }
            }
        }

        let mut changed = false;
        while let Ok(done) = self.rx.try_recv() {
            self.in_flight = false;
            match done.result {
                Ok(Some(img)) => {
                    self.current = Some(StaticMapFrame {
                        world_bounds: done.world_bounds,
                        image: img,
                    });
                    changed = true;
                }
                Ok(None) => {}
                Err(_) => {
                    self.errors += 1;
                    changed = true;
                }
            }
        }
        if changed {
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    pub fn stats(&self) -> TileStats {
        TileStats {
            loaded: usize::from(self.current.is_some()),
            in_flight: usize::from(self.in_flight || self.pending_target.is_some()),
            empty: 0,
            errors: self.errors,
        }
    }
}

impl Drop for StaticMapManager {
    fn drop(&mut self) {
        self.queue.shutdown.store(true, Ordering::Release);
        self.queue.cv.notify_all();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amap_url_template_matches_spec() {
        let cfg = AmapConfig::hangzhou("example-test-key");
        let url = cfg.tile_url(TileCoord::new(10, 853, 421));
        assert_eq!(
            url,
            "https://restapi.amap.com/rest/lbs/geohub/tiles/mvt?key=example-test-key&z=10&x=853&y=421&size=512&id=0eaa4f40-b0be-11ec-a2c0-8dc57681093d"
        );
    }

    #[test]
    fn tilejson_parser_extracts_openfreemap_url() {
        let sample = r#"{"tilejson":"3.0.0","tiles":["https://tiles.openfreemap.org/planet/20261214_190122_pt/{z}/{x}/{y}.pbf"]}"#;
        assert_eq!(
            parse_tilejson_first_url(sample).as_deref(),
            Some("https://tiles.openfreemap.org/planet/20261214_190122_pt/{z}/{x}/{y}.pbf")
        );
    }

    #[test]
    fn offline_cache_tracks_loaded_tiles_and_parent_fallback() {
        let mut mgr = TileManager::offline_with_max_zoom(14);
        let parent = TileCoord::new(13, 6746, 3101);
        let child = TileCoord::new(14, 13492, 6203);
        let overzoomed = TileCoord::new(16, 53968, 24812);

        let rev0 = mgr.revision();
        mgr.insert_loaded(parent, Arc::new(Tile::default()));
        assert!(mgr.revision() > rev0);
        let resolved = mgr.resolve_visible_with_fallback(&[overzoomed]);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].coord, parent);
        assert!(resolved[0].is_fallback);

        mgr.insert_loaded(child, Arc::new(Tile::default()));
        let resolved2 = mgr.resolve_visible_with_fallback(&[overzoomed]);
        assert_eq!(resolved2.len(), 1);
        assert_eq!(resolved2[0].coord, child);
        assert!(!resolved2[0].is_fallback);
    }

    #[test]
    fn raster_tile_manager_parent_fallback_and_dedup() {
        let mut mgr = RasterTileManager::offline(16);
        let parent = TileCoord::new(15, 26985, 12406);
        let child = TileCoord::new(16, 53970, 24812);
        let img = Arc::new(DecodedRasterImage::from_rgba(2, 2, vec![255; 16]).unwrap());

        mgr.insert_loaded(parent, Arc::clone(&img));
        let res = mgr.resolve_visible_with_fallback(&[child, child]);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].coord, parent);
        assert!(res[0].is_fallback);

        mgr.insert_loaded(child, img);
        let res2 = mgr.resolve_visible_with_fallback(&[child]);
        assert_eq!(res2.len(), 1);
        assert_eq!(res2[0].coord, child);
        assert!(!res2[0].is_fallback);
    }

    #[test]
    fn disk_tile_cache_atomic_write_read_hit_miss_and_disabled() {
        let unique = format!(
            "amap-mvt-disk-cache-test-{}-{}",
            std::process::id(),
            TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let tmp_dir = std::env::temp_dir().join(unique);
        let _ = fs::remove_dir_all(&tmp_dir);

        let cache = DiskTileCache::with_dir(tmp_dir.clone());
        let rel = DiskTileCache::mvt_rel_path("test-source", TileCoord::new(14, 13492, 6203));

        // 1. Initial miss
        assert!(cache.read_bytes(&rel).is_none());
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(cache.stats().hits, 0);

        // 2. Atomic write + read hit
        let payload = b"fake-mvt-protobuf-payload-12345";
        cache
            .write_bytes_atomic(&rel, payload)
            .expect("atomic write should succeed");
        assert_eq!(cache.stats().writes, 1);

        let got = cache.read_bytes(&rel).expect("disk cache hit expected");
        assert_eq!(got.as_slice(), payload);
        assert_eq!(cache.stats().hits, 1);

        // 3. TileJSON TTL read hit
        let tj_rel = DiskTileCache::tilejson_rel_path();
        let tj_body = r#"{"tiles":["https://example.com/{z}/{x}/{y}.pbf"]}"#;
        cache
            .write_bytes_atomic(&tj_rel, tj_body.as_bytes())
            .expect("TileJSON write");
        assert_eq!(
            read_cached_openfreemap_template(&cache, Some(Duration::from_secs(60))).as_deref(),
            Some("https://example.com/{z}/{x}/{y}.pbf")
        );

        // 4. Disabled cache is a clean no-op
        let disabled = DiskTileCache::disabled();
        assert!(!disabled.is_enabled());
        disabled.write_bytes_atomic(&rel, payload).unwrap();
        assert!(disabled.read_bytes(&rel).is_none());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn tile_manager_lru_evicts_least_recently_used_tiles() {
        let mut mgr = TileManager::offline_with_capacity(14, Crs::Wgs84, Crs::Wgs84, 3);
        let c1 = TileCoord::new(14, 1, 1);
        let c2 = TileCoord::new(14, 2, 1);
        let c3 = TileCoord::new(14, 3, 1);
        let c4 = TileCoord::new(14, 4, 1);

        mgr.insert_loaded(c1, Arc::new(Tile::default()));
        mgr.insert_loaded(c2, Arc::new(Tile::default()));
        mgr.insert_loaded(c3, Arc::new(Tile::default()));
        // Touch c1 so c2 becomes the least recently used entry.
        assert!(mgr.get(c1).is_some());

        // Inserting c4 must evict c2 while keeping c1, c3, c4.
        mgr.insert_loaded(c4, Arc::new(Tile::default()));
        assert_eq!(mgr.stats().loaded, 3);
        assert!(mgr.get(c2).is_none(), "LRU entry c2 must be evicted");
        assert!(mgr.get(c1).is_some(), "recently touched c1 must remain");
        assert!(mgr.get(c3).is_some(), "c3 must remain");
        assert!(mgr.get(c4).is_some(), "newly inserted c4 must remain");
    }
}
