//! Web Mercator (EPSG:3857), 3D Perspective MVP Camera, Near-Plane Clipping,
//! Ray–Ground-Plane Intersection, and 3D Spherical Globe Projection.

use core::f64::consts::PI;

use crate::mvt::TilePoint;

/// Default Beijing Wangjing 3D center longitude.
pub const WANGJING_LON: f64 = 116.468662;
/// Default Beijing Wangjing 3D center latitude.
pub const WANGJING_LAT: f64 = 39.986784;
/// Default Beijing Wangjing 3D zoom.
pub const WANGJING_ZOOM: f64 = 15.2;
/// Default Beijing Wangjing 3D pitch (degrees).
pub const WANGJING_PITCH: f64 = 58.0;
/// Default Beijing Wangjing 3D bearing (degrees).
pub const WANGJING_BEARING: f64 = -20.0;

/// Hangzhou center longitude.
pub const HANGZHOU_LON: f64 = 120.101743;
/// Hangzhou center latitude.
pub const HANGZHOU_LAT: f64 = 30.241665;
/// Hangzhou preset zoom level.
pub const HANGZHOU_ZOOM: f64 = 11.0;
/// Hangzhou preset pitch (degrees).
pub const HANGZHOU_PITCH: f64 = 45.0;

/// Shanghai Lujiazui 3D center longitude.
pub const LUJIAZUI_LON: f64 = 121.5005;
/// Shanghai Lujiazui 3D center latitude.
pub const LUJIAZUI_LAT: f64 = 31.2397;
/// Shanghai Lujiazui 3D zoom.
pub const LUJIAZUI_ZOOM: f64 = 15.5;
/// Shanghai Lujiazui 3D pitch (degrees).
pub const LUJIAZUI_PITCH: f64 = 60.0;
/// Shanghai Lujiazui 3D bearing (degrees).
pub const LUJIAZUI_BEARING: f64 = 25.0;

/// Globe 3D preset center longitude.
pub const GLOBE_LON: f64 = 110.0;
/// Globe 3D preset center latitude.
pub const GLOBE_LAT: f64 = 30.0;
/// Globe 3D preset zoom.
pub const GLOBE_ZOOM: f64 = 2.2;

/// Legacy initial zoom level for default 2D Hangzhou viewport.
pub const DEFAULT_ZOOM: f64 = 10.5;
/// Minimum allowed zoom level.
pub const MIN_ZOOM: f64 = 1.0;
/// Maximum allowed zoom level (supports overzooming z=14 basemap up to 18.5).
pub const MAX_ZOOM: f64 = 18.5;
/// Minimum camera pitch (top-down 2D).
pub const MIN_PITCH: f64 = 0.0;
/// Maximum camera pitch (tilted 3D perspective).
pub const MAX_PITCH: f64 = 65.0;
/// Perspective vertical field of view in degrees.
pub const FOV_Y_DEG: f64 = 45.0;
/// Earth equatorial circumference in meters (WGS84 / EPSG:3857).
pub const EARTH_CIRCUMFERENCE_M: f64 = 40_075_016.686;
/// Logical pixel size of one tile at its native integer zoom level (matches AMap `size=512`).
pub const TILE_SIZE_PX: f64 = 512.0;
/// Standard Web Mercator latitude clamp (~85.05112878°).
pub const MAX_MERCATOR_LAT: f64 = 85.051_128_779_806_6;
/// Default maximum number of visible tiles selected per source at high pitch.
pub const DEFAULT_MAX_VISIBLE_TILES: usize = 42;

/// Coordinate Reference System used for Web Mercator tile coordinates & camera center.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Crs {
    /// Standard GPS / OpenStreetMap / OpenFreeMap WGS-84 (`EPSG:4326` / `EPSG:3857`).
    #[default]
    Wgs84,
    /// China GCJ-02 ("Mars") datum used by AMap (Gaode) tiles & GeoHUB overlays.
    Gcj02,
}

impl Crs {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wgs84 => "WGS-84",
            Self::Gcj02 => "GCJ-02",
        }
    }

    pub fn parse_env(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "wgs84" | "wgs-84" | "epsg:4326" | "epsg:3857" => Some(Self::Wgs84),
            "gcj02" | "gcj-02" | "mars" | "amap" => Some(Self::Gcj02),
            _ => None,
        }
    }
}

/// Krasovsky 1940 ellipsoid semi-major axis (meters) used by the GCJ-02 Mars transform.
const GCJ02_A: f64 = 6_378_245.0;
/// Krasovsky 1940 first eccentricity squared used by the GCJ-02 Mars transform.
const GCJ02_EE: f64 = 0.006_693_421_622_965_943;

/// Standard China bounding box check for GCJ-02 passthrough outside China.
#[inline]
pub fn is_out_of_china(lon: f64, lat: f64) -> bool {
    !(72.004..=137.8347).contains(&lon) || !(0.8293..=55.8271).contains(&lat)
}

#[inline]
fn gcj02_transform_lat(x: f64, y: f64) -> f64 {
    let mut ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (y * PI).sin() + 40.0 * (y / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (160.0 * (y / 12.0 * PI).sin() + 320.0 * (y * PI / 30.0).sin()) * 2.0 / 3.0;
    ret
}

#[inline]
fn gcj02_transform_lon(x: f64, y: f64) -> f64 {
    let mut ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    ret += (20.0 * (x * PI).sin() + 40.0 * (x / 3.0 * PI).sin()) * 2.0 / 3.0;
    ret += (150.0 * (x / 12.0 * PI).sin() + 300.0 * (x / 30.0 * PI).sin()) * 2.0 / 3.0;
    ret
}

/// Convert WGS-84 `(lon, lat)` in degrees to China GCJ-02 ("Mars") `(lon, lat)`.
/// Coordinates outside mainland China pass through unchanged.
#[inline]
pub fn wgs84_to_gcj02(lon: f64, lat: f64) -> (f64, f64) {
    if is_out_of_china(lon, lat) {
        return (lon, lat);
    }
    let mut d_lat = gcj02_transform_lat(lon - 105.0, lat - 35.0);
    let mut d_lon = gcj02_transform_lon(lon - 105.0, lat - 35.0);
    let rad_lat = lat / 180.0 * PI;
    let mut magic = rad_lat.sin();
    magic = 1.0 - GCJ02_EE * magic * magic;
    let sqrt_magic = magic.sqrt();
    d_lat = (d_lat * 180.0) / ((GCJ02_A * (1.0 - GCJ02_EE)) / (magic * sqrt_magic) * PI);
    d_lon = (d_lon * 180.0) / (GCJ02_A / sqrt_magic * rad_lat.cos() * PI);
    (lon + d_lon, lat + d_lat)
}

/// Convert China GCJ-02 ("Mars") `(lon, lat)` in degrees back to WGS-84 using fixed-point iteration
/// (5 iterations achieving `< 1e-9°` / sub-centimeter round-trip precision).
/// Coordinates outside mainland China pass through unchanged.
#[inline]
pub fn gcj02_to_wgs84(lon: f64, lat: f64) -> (f64, f64) {
    if is_out_of_china(lon, lat) {
        return (lon, lat);
    }
    let mut wgs_lon = lon;
    let mut wgs_lat = lat;
    for _ in 0..5 {
        let (g_lon, g_lat) = wgs84_to_gcj02(wgs_lon, wgs_lat);
        let d_lon = g_lon - lon;
        let d_lat = g_lat - lat;
        wgs_lon -= d_lon;
        wgs_lat -= d_lat;
        if d_lon.abs() < 1e-10 && d_lat.abs() < 1e-10 {
            break;
        }
    }
    (wgs_lon, wgs_lat)
}

/// Convert `(lon, lat)` in degrees between two [`Crs`] datums.
#[inline]
pub fn convert_lon_lat(lon: f64, lat: f64, from: Crs, to: Crs) -> (f64, f64) {
    match (from, to) {
        (Crs::Wgs84, Crs::Wgs84) | (Crs::Gcj02, Crs::Gcj02) => (lon, lat),
        (Crs::Wgs84, Crs::Gcj02) => wgs84_to_gcj02(lon, lat),
        (Crs::Gcj02, Crs::Wgs84) => gcj02_to_wgs84(lon, lat),
    }
}

/// Convert normalized Web Mercator `[0.0, 1.0]` world coordinates between two [`Crs`] datums.
#[inline]
pub fn convert_world(wx: f64, wy: f64, from: Crs, to: Crs) -> (f64, f64) {
    if from == to {
        return (wx, wy);
    }
    let (lon, lat) = world_to_lon_lat(wx, wy);
    let (clon, clat) = convert_lon_lat(lon, lat, from, to);
    lon_lat_to_world(clon, clat)
}

/// Great-circle Haversine distance in meters between two `(lon, lat)` coordinates in degrees.
pub fn haversine_distance_m(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    const EARTH_RADIUS_M: f64 = 6_371_008.8;
    let d_lat = (lat2 - lat1).to_radians();
    let d_lon = (lon2 - lon1).to_radians();
    let lat1_r = lat1.to_radians();
    let lat2_r = lat2.to_radians();
    let a = (d_lat * 0.5).sin().powi(2) + lat1_r.cos() * lat2_r.cos() * (d_lon * 0.5).sin().powi(2);
    2.0 * EARTH_RADIUS_M * a.sqrt().min(1.0).asin()
}

/// Map projection mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProjectionMode {
    #[default]
    Perspective3D,
    Globe3D,
}

impl ProjectionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Perspective3D => "3D",
            Self::Globe3D => "Globe",
        }
    }
}

/// Built-in city / view presets (toolbar + keys `1`–`4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapPreset {
    Wangjing3D,
    HangzhouMvt,
    Lujiazui3D,
    Globe3D,
}

impl MapPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wangjing3D => "望京3D",
            Self::HangzhouMvt => "杭州MVT",
            Self::Lujiazui3D => "陆家嘴3D",
            Self::Globe3D => "地球3D",
        }
    }

    pub fn ascii_label(self) -> &'static str {
        match self {
            Self::Wangjing3D => "Wangjing 3D",
            Self::HangzhouMvt => "Hangzhou MVT",
            Self::Lujiazui3D => "Lujiazui 3D",
            Self::Globe3D => "Globe 3D",
        }
    }

    /// Native `(lon, lat, crs)` center of this preset landmark.
    /// Wangjing and Hangzhou are expressed in native AMap GCJ-02; Lujiazui & Globe in WGS-84.
    pub fn native_center(self) -> (f64, f64, Crs) {
        match self {
            Self::Wangjing3D => (WANGJING_LON, WANGJING_LAT, Crs::Gcj02),
            Self::HangzhouMvt => (HANGZHOU_LON, HANGZHOU_LAT, Crs::Gcj02),
            Self::Lujiazui3D => (LUJIAZUI_LON, LUJIAZUI_LAT, Crs::Wgs84),
            Self::Globe3D => (GLOBE_LON, GLOBE_LAT, Crs::Wgs84),
        }
    }

    /// Preset landmark center converted into `target_crs` so the camera centers on the exact
    /// same real-world landmark in both WGS-84 and GCJ-02 scenes.
    pub fn center_in_crs(self, target_crs: Crs) -> (f64, f64) {
        let (lon, lat, native_crs) = self.native_center();
        convert_lon_lat(lon, lat, native_crs, target_crs)
    }
}

/// Slippy-map tile coordinate `(z, x, y)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileCoord {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

impl TileCoord {
    pub const fn new(z: u8, x: u32, y: u32) -> Self {
        Self { z, x, y }
    }

    /// Return the direct parent tile at `z - 1`, or `None` if `z == 0`.
    pub fn parent(self) -> Option<Self> {
        if self.z == 0 {
            return None;
        }
        Some(Self {
            z: self.z - 1,
            x: self.x >> 1,
            y: self.y >> 1,
        })
    }

    /// Clamp this tile coordinate up to an ancestor at `max_zoom` (for overzooming).
    pub fn clamp_zoom(self, max_zoom: u8) -> Self {
        if self.z <= max_zoom {
            return self;
        }
        let shift = self.z - max_zoom;
        Self {
            z: max_zoom,
            x: self.x >> shift,
            y: self.y >> shift,
        }
    }

    /// Convert a tile-local integer coordinate `(pt.x, pt.y)` with tile `extent`
    /// to normalized Web Mercator `[0.0, 1.0]` world coordinates.
    #[inline]
    pub fn tile_point_to_world(self, extent: u32, pt: TilePoint) -> (f64, f64) {
        let inv_n = 1.0 / f64::from(1u32 << self.z);
        let inv_ext = 1.0 / f64::from(extent.max(1));
        let wx = (f64::from(self.x) + f64::from(pt.x) * inv_ext) * inv_n;
        let wy = (f64::from(self.y) + f64::from(pt.y) * inv_ext) * inv_n;
        (wx, wy)
    }

    /// Normalized Web Mercator bounds `(min_wx, min_wy, max_wx, max_wy)` of this tile.
    #[inline]
    pub fn world_bounds(self) -> (f64, f64, f64, f64) {
        let inv_n = 1.0 / f64::from(1u32 << self.z);
        let x0 = f64::from(self.x) * inv_n;
        let y0 = f64::from(self.y) * inv_n;
        (x0, y0, x0 + inv_n, y0 + inv_n)
    }
}

/// 3D vector in double precision.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl core::ops::Add for Vec3 {
    type Output = Self;

    #[inline]
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl core::ops::Sub for Vec3 {
    type Output = Self;

    #[inline]
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Vec3 {
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn scale(self, s: f64) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    pub fn dot(self, other: Self) -> f64 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    #[inline]
    pub fn cross(self, other: Self) -> Self {
        Self::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    #[inline]
    pub fn length_sq(self) -> f64 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f64 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len <= 1e-12 {
            Self::new(0.0, 0.0, 0.0)
        } else {
            self.scale(1.0 / len)
        }
    }
}

/// Homogeneous 4D clip-space vector.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Vec4 {
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64, w: f64) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f64) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
            self.z + (other.z - self.z) * t,
            self.w + (other.w - self.w) * t,
        )
    }
}

/// Row-major 4×4 transformation matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4 {
    pub m: [[f64; 4]; 4],
}

impl Mat4 {
    pub const IDENTITY: Self = Self {
        m: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ],
    };

    #[inline]
    pub fn mul_mat4(&self, rhs: &Self) -> Self {
        let mut out = [[0.0; 4]; 4];
        for r in 0..4 {
            for c in 0..4 {
                out[r][c] = self.m[r][0] * rhs.m[0][c]
                    + self.m[r][1] * rhs.m[1][c]
                    + self.m[r][2] * rhs.m[2][c]
                    + self.m[r][3] * rhs.m[3][c];
            }
        }
        Self { m: out }
    }

    #[inline]
    pub fn mul_vec4(&self, v: Vec4) -> Vec4 {
        Vec4::new(
            self.m[0][0] * v.x + self.m[0][1] * v.y + self.m[0][2] * v.z + self.m[0][3] * v.w,
            self.m[1][0] * v.x + self.m[1][1] * v.y + self.m[1][2] * v.z + self.m[1][3] * v.w,
            self.m[2][0] * v.x + self.m[2][1] * v.y + self.m[2][2] * v.z + self.m[2][3] * v.w,
            self.m[3][0] * v.x + self.m[3][1] * v.y + self.m[3][2] * v.z + self.m[3][3] * v.w,
        )
    }

    #[inline]
    pub fn transform_point(&self, p: Vec3) -> Vec4 {
        self.mul_vec4(Vec4::new(p.x, p.y, p.z, 1.0))
    }
}

/// Convert geographic `(lon, lat)` in degrees to normalized Web Mercator `[0.0, 1.0]` world coordinates.
#[inline]
pub fn lon_lat_to_world(lon: f64, lat: f64) -> (f64, f64) {
    let clamped_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
    let x = (lon + 180.0) / 360.0;
    let lat_rad = clamped_lat.to_radians();
    let y = (1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / PI) * 0.5;
    (x, y)
}

/// Convert normalized Web Mercator `[0.0, 1.0]` world coordinates back to `(lon, lat)` in degrees.
#[inline]
pub fn world_to_lon_lat(wx: f64, wy: f64) -> (f64, f64) {
    let lon = wx * 360.0 - 180.0;
    let n = PI * (1.0 - 2.0 * wy.clamp(0.0, 1.0));
    let lat = n.sinh().atan().to_degrees();
    (lon, lat)
}

/// Convert geographic `(lon, lat)` to slippy-map tile coordinate at integer zoom `z`.
pub fn lon_lat_to_tile(lon: f64, lat: f64, z: u8) -> TileCoord {
    let (wx, wy) = lon_lat_to_world(lon, lat);
    let n = f64::from(1u32 << z);
    let max_idx = (1u32 << z) - 1;
    let x = (wx * n).floor().clamp(0.0, f64::from(max_idx)) as u32;
    let y = (wy * n).floor().clamp(0.0, f64::from(max_idx)) as u32;
    TileCoord::new(z, x, y)
}

/// Geographically accurate meter-to-Mercator vertical scaling factor:
/// `meters / (40_075_016.686 * cos(lat_rad))`.
#[inline]
pub fn meters_to_mercator(meters: f64, lat_deg: f64) -> f64 {
    let cos_lat = lat_deg
        .clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT)
        .to_radians()
        .cos()
        .max(0.05);
    meters / (EARTH_CIRCUMFERENCE_M * cos_lat)
}

/// Normalize bearing angle to `[-180.0, 180.0]`.
#[inline]
pub fn normalize_bearing(deg: f64) -> f64 {
    let mut b = (deg + 180.0).rem_euclid(360.0) - 180.0;
    if b <= -180.0 {
        b += 360.0;
    }
    b
}

/// Convert `(lon, lat)` in degrees to a 3D point on the unit Earth sphere.
/// `(0, 0)` lies at `(0, 0, +1)`, `+Y` is the North Pole, `+X` is East at `lon = 0°`.
#[inline]
pub fn lon_lat_to_unit_sphere(lon_deg: f64, lat_deg: f64) -> Vec3 {
    let lon = lon_deg.to_radians();
    let lat = lat_deg.clamp(-89.999, 89.999).to_radians();
    let cos_lat = lat.cos();
    Vec3::new(cos_lat * lon.sin(), lat.sin(), cos_lat * lon.cos())
}

/// Convert a 3D unit sphere point back to `(lon, lat)` in degrees.
#[inline]
pub fn unit_sphere_to_lon_lat(p: Vec3) -> (f64, f64) {
    let n = p.normalize();
    let lat = n.y.clamp(-1.0, 1.0).asin().to_degrees();
    let lon = n.x.atan2(n.z).to_degrees();
    (lon, lat)
}

/// Precomputed 3D perspective camera (4×4 MVP, camera basis, near/far planes).
#[derive(Clone, Copy, Debug)]
pub struct Camera3D {
    pub center_wx: f64,
    pub center_wy: f64,
    pub center_lat: f64,
    pub world_px: f64,
    pub width: f64,
    pub height: f64,
    pub cam_dist: f64,
    pub near: f64,
    pub far: f64,
    pub tan_half_fov: f64,
    pub aspect: f64,
    pub eye: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub fwd: Vec3,
    pub view: Mat4,
    pub proj: Mat4,
    pub mvp: Mat4,
    /// Screen Y of the mathematical horizon (`None` when pitch is nearly 0°).
    pub horizon_y: Option<f64>,
}

impl Camera3D {
    pub fn from_viewport(vp: &MapViewport) -> Self {
        let (center_wx, center_wy) = lon_lat_to_world(vp.center_lon, vp.center_lat);
        let world_px = vp.world_size_px();
        let width = vp.width.max(1.0);
        let height = vp.height.max(1.0);
        let aspect = width / height;

        let half_fov = (FOV_Y_DEG * 0.5).to_radians();
        let tan_half_fov = half_fov.tan();
        let cam_dist = (height * 0.5) / tan_half_fov;

        let pitch_rad = vp.pitch.clamp(MIN_PITCH, MAX_PITCH).to_radians();
        let bearing_rad = vp.bearing.to_radians();

        let sp = pitch_rad.sin();
        let cp = pitch_rad.cos();
        let sb = bearing_rad.sin();
        let cb = bearing_rad.cos();

        // Local tangent-plane coordinates centered at (center_wx, center_wy, 0):
        // +X = East, +Y = North, +Z = Up (scaled in logical-pixel world units).
        let eye = Vec3::new(-sp * sb * cam_dist, -sp * cb * cam_dist, cp * cam_dist);
        let right = Vec3::new(cb, -sb, 0.0);
        let fwd = Vec3::new(sp * sb, sp * cb, -cp);
        let up = Vec3::new(cp * sb, cp * cb, sp);

        let view = Mat4 {
            m: [
                [right.x, right.y, right.z, -right.dot(eye)],
                [up.x, up.y, up.z, -up.dot(eye)],
                [-fwd.x, -fwd.y, -fwd.z, fwd.dot(eye)],
                [0.0, 0.0, 0.0, 1.0],
            ],
        };

        let near = (cam_dist * 0.02).max(1.0);
        let far = cam_dist * 40.0;
        let f = 1.0 / tan_half_fov;
        let proj = Mat4 {
            m: [
                [f / aspect, 0.0, 0.0, 0.0],
                [0.0, f, 0.0, 0.0],
                [
                    0.0,
                    0.0,
                    (far + near) / (near - far),
                    (2.0 * far * near) / (near - far),
                ],
                [0.0, 0.0, -1.0, 0.0],
            ],
        };

        let mvp = proj.mul_mat4(&view);

        let horizon_y = if sp > 1e-4 {
            let ndc_y_horizon = (cp / sp) / tan_half_fov;
            Some(height * 0.5 * (1.0 - ndc_y_horizon))
        } else {
            None
        };

        Self {
            center_wx,
            center_wy,
            center_lat: vp.center_lat,
            world_px,
            width,
            height,
            cam_dist,
            near,
            far,
            tan_half_fov,
            aspect,
            eye,
            right,
            up,
            fwd,
            view,
            proj,
            mvp,
            horizon_y,
        }
    }

    /// Convert normalized Web Mercator `(wx, wy)` and altitude `meters` to local 3D world coords.
    #[inline]
    pub fn world_to_local(&self, wx: f64, wy: f64, meters: f64) -> Vec3 {
        let lx = (wx - self.center_wx) * self.world_px;
        let ly = -(wy - self.center_wy) * self.world_px;
        let lz = if meters.abs() < 1e-9 {
            0.0
        } else {
            meters_to_mercator(meters, self.center_lat) * self.world_px
        };
        Vec3::new(lx, ly, lz)
    }

    /// Convert a tile-local point + height in meters to local 3D world coordinates.
    #[inline]
    pub fn tile_point_to_local(
        &self,
        tile: TileCoord,
        extent: u32,
        pt: TilePoint,
        meters: f64,
    ) -> Vec3 {
        let (wx, wy) = tile.tile_point_to_world(extent, pt);
        self.world_to_local(wx, wy, meters)
    }

    /// Transform a local 3D world point to homogeneous 4D clip space via MVP.
    #[inline]
    pub fn local_to_clip(&self, local: Vec3) -> Vec4 {
        self.mvp.transform_point(local)
    }

    /// Convert a clip-space vertex (already clipped so `v.w > 0`) to screen `(sx, sy)`.
    #[inline]
    pub fn clip_to_screen(&self, clip: Vec4) -> (f64, f64) {
        let inv_w = 1.0 / clip.w.max(1e-6);
        let ndc_x = clip.x * inv_w;
        let ndc_y = clip.y * inv_w;
        let sx = (ndc_x + 1.0) * 0.5 * self.width;
        let sy = (1.0 - ndc_y) * 0.5 * self.height;
        (sx, sy)
    }

    /// Project a local 3D point directly to screen `(sx, sy)` if in front of the near plane.
    #[inline]
    pub fn project_local(&self, local: Vec3) -> Option<(f64, f64)> {
        let clip = self.local_to_clip(local);
        if clip.z + clip.w < 0.0 || clip.w < self.near * 0.5 {
            return None;
        }
        let (sx, sy) = self.clip_to_screen(clip);
        if sx.is_finite() && sy.is_finite() {
            Some((sx, sy))
        } else {
            None
        }
    }

    /// Project `(wx, wy, meters)` to screen `(sx, sy)` if in front of the near plane.
    #[inline]
    pub fn project_world(&self, wx: f64, wy: f64, meters: f64) -> Option<(f64, f64)> {
        self.project_local(self.world_to_local(wx, wy, meters))
    }

    /// Project a 3D line segment `(a, b)` with exact near-plane clipping.
    pub fn project_segment_local(&self, a: Vec3, b: Vec3) -> Option<((f64, f64), (f64, f64))> {
        let ca = self.local_to_clip(a);
        let cb = self.local_to_clip(b);
        let (qa, qb) = clip_segment_near(ca, cb)?;
        let sa = self.clip_to_screen(qa);
        let sb = self.clip_to_screen(qb);
        if sa.0.is_finite() && sa.1.is_finite() && sb.0.is_finite() && sb.1.is_finite() {
            Some((sa, sb))
        } else {
            None
        }
    }

    /// Project a 3D closed polygon ring with exact Sutherland-Hodgman near-plane clipping.
    pub fn project_polygon_local(&self, ring: &[Vec3]) -> Vec<(f64, f64)> {
        if ring.len() < 3 {
            return Vec::new();
        }
        let clip_ring: Vec<Vec4> = ring.iter().map(|&p| self.local_to_clip(p)).collect();
        let clipped = clip_polygon_near(&clip_ring);
        if clipped.len() < 3 {
            return Vec::new();
        }
        clipped
            .into_iter()
            .map(|c| self.clip_to_screen(c))
            .filter(|(x, y)| x.is_finite() && y.is_finite())
            .collect()
    }

    /// Exact ray–ground-plane (`Z = 0`) intersection for screen point `(sx, sy)`.
    /// Returns normalized Web Mercator `(wx, wy)` or `None` if ray points above horizon.
    pub fn screen_to_world(&self, sx: f64, sy: f64) -> Option<(f64, f64)> {
        let ndc_x = (sx / self.width) * 2.0 - 1.0;
        let ndc_y = 1.0 - (sy / self.height) * 2.0;

        let rx = ndc_x * self.tan_half_fov * self.aspect;
        let ry = ndc_y * self.tan_half_fov;

        let ray_dir = self.right.scale(rx) + self.up.scale(ry) + self.fwd;

        if ray_dir.z >= -1e-4 {
            return None;
        }
        let t = -self.eye.z / ray_dir.z;
        if !t.is_finite() || t <= 0.0 {
            return None;
        }

        let lx = self.eye.x + t * ray_dir.x;
        let ly = self.eye.y + t * ray_dir.y;
        let wx = self.center_wx + lx / self.world_px;
        let wy = self.center_wy - ly / self.world_px;
        if !wx.is_finite() || !wy.is_finite() {
            return None;
        }
        Some((wx, wy))
    }

    /// Distance from camera eye to local 3D point (for painter's algorithm depth sorting).
    #[inline]
    pub fn distance_to_eye(&self, local: Vec3) -> f64 {
        (local - self.eye).length()
    }

    /// Squared distance from camera eye to local 3D point.
    #[inline]
    pub fn distance_sq_to_eye(&self, local: Vec3) -> f64 {
        (local - self.eye).length_sq()
    }
}

/// Exact clip-space near-plane test (`z + w >= 0` in OpenGL clip space).
#[inline]
fn near_plane_dist(v: Vec4) -> f64 {
    v.z + v.w
}

/// Clip a single homogeneous 4D segment against the camera near plane (`z + w >= 0`).
pub fn clip_segment_near(a: Vec4, b: Vec4) -> Option<(Vec4, Vec4)> {
    let da = near_plane_dist(a);
    let db = near_plane_dist(b);
    if da < 0.0 && db < 0.0 {
        return None;
    }
    if da >= 0.0 && db >= 0.0 {
        return Some((a, b));
    }
    let denom = da - db;
    if denom.abs() < 1e-12 {
        return None;
    }
    let t = (da / denom).clamp(0.0, 1.0);
    let mid = a.lerp(b, t);
    if da < 0.0 {
        Some((mid, b))
    } else {
        Some((a, mid))
    }
}

/// Sutherland-Hodgman polygon clipping against a single linear clip-space plane `eval(v) >= 0`.
fn clip_polygon_against_plane(input: &[Vec4], eval: impl Fn(Vec4) -> f64) -> Vec<Vec4> {
    if input.len() < 3 {
        return Vec::new();
    }
    let mut output = Vec::with_capacity(input.len() + 2);
    let mut prev = *input.last().unwrap();
    let mut prev_d = eval(prev);

    for &curr in input {
        let curr_d = eval(curr);
        let curr_in = curr_d >= 0.0;
        let prev_in = prev_d >= 0.0;

        if curr_in != prev_in {
            let denom = prev_d - curr_d;
            if denom.abs() > 1e-12 {
                let t = (prev_d / denom).clamp(0.0, 1.0);
                output.push(prev.lerp(curr, t));
            }
        }
        if curr_in {
            output.push(curr);
        }
        prev = curr;
        prev_d = curr_d;
    }
    output
}

/// Exact Sutherland-Hodgman polygon clipping against the camera near plane (`z + w >= 0`),
/// plus wide guard frustum planes (`|x| <= 4*w`, `|y| <= 4*w`) to keep screen coordinates bounded.
pub fn clip_polygon_near(ring: &[Vec4]) -> Vec<Vec4> {
    let after_near = clip_polygon_against_plane(ring, near_plane_dist);
    if after_near.len() < 3 {
        return Vec::new();
    }
    // Wide guard planes keep near-clipped horizon polygons finite and within mirui Fixed bounds.
    let guard = 4.0;
    let c1 = clip_polygon_against_plane(&after_near, |v| guard * v.w + v.x);
    if c1.len() < 3 {
        return Vec::new();
    }
    let c2 = clip_polygon_against_plane(&c1, |v| guard * v.w - v.x);
    if c2.len() < 3 {
        return Vec::new();
    }
    let c3 = clip_polygon_against_plane(&c2, |v| guard * v.w + v.y);
    if c3.len() < 3 {
        return Vec::new();
    }
    clip_polygon_against_plane(&c3, |v| guard * v.w - v.y)
}

/// Precomputed 3D Earth sphere camera for `ProjectionMode::Globe3D`.
#[derive(Clone, Copy, Debug)]
pub struct GlobeCamera {
    pub center_lon: f64,
    pub center_lat: f64,
    pub width: f64,
    pub height: f64,
    pub center_sx: f64,
    pub center_sy: f64,
    pub radius_px: f64,
    /// Camera distance from sphere center in unit-sphere radii (`> 1.0`).
    pub cam_dist: f64,
    /// Exact front-hemisphere visibility cutoff `z_rot >= 1.0 / cam_dist`.
    pub horizon_z: f64,
    /// Perspective focal length in logical pixels so silhouette radius == `radius_px`.
    pub focal_px: f64,
    sin_lon: f64,
    cos_lon: f64,
    sin_lat: f64,
    cos_lat: f64,
}

impl GlobeCamera {
    pub fn from_viewport(vp: &MapViewport) -> Self {
        let width = vp.width.max(1.0);
        let height = vp.height.max(1.0);
        let base_r = width.min(height) * 0.37;
        let scale = 2.0_f64.powf((vp.zoom - GLOBE_ZOOM).clamp(-1.5, 5.0));
        let radius_px = (base_r * scale).clamp(60.0, width.max(height) * 14.0);
        let cam_dist =
            (3.4 / 2.0_f64.powf((vp.zoom - GLOBE_ZOOM).max(0.0) * 0.22)).clamp(1.35, 4.5);
        let horizon_z = 1.0 / cam_dist;
        let focal_px = radius_px * (cam_dist * cam_dist - 1.0).sqrt();

        let lon_rad = vp.center_lon.to_radians();
        let lat_rad = vp.center_lat.clamp(-85.0, 85.0).to_radians();

        Self {
            center_lon: vp.center_lon,
            center_lat: vp.center_lat,
            width,
            height,
            center_sx: width * 0.5,
            center_sy: height * 0.5,
            radius_px,
            cam_dist,
            horizon_z,
            focal_px,
            sin_lon: lon_rad.sin(),
            cos_lon: lon_rad.cos(),
            sin_lat: lat_rad.sin(),
            cos_lat: lat_rad.cos(),
        }
    }

    /// Rotate a unit-sphere point into camera-aligned globe coordinates where `(center_lon, center_lat)`
    /// sits at `(0, 0, +1)` facing the viewer.
    #[inline]
    pub fn world_sphere_to_view(&self, p: Vec3) -> Vec3 {
        // Yaw around Y by -center_lon
        let x1 = p.x * self.cos_lon - p.z * self.sin_lon;
        let y1 = p.y;
        let z1 = p.x * self.sin_lon + p.z * self.cos_lon;
        // Pitch around X by +center_lat so center_lat moves to equator (0, 0, +1)
        let x2 = x1;
        let y2 = y1 * self.cos_lat - z1 * self.sin_lat;
        let z2 = y1 * self.sin_lat + z1 * self.cos_lat;
        Vec3::new(x2, y2, z2)
    }

    /// Inverse rotation from camera-aligned sphere coordinates back to Earth unit-sphere coords.
    #[inline]
    pub fn view_to_world_sphere(&self, v: Vec3) -> Vec3 {
        // Inverse pitch (-center_lat around X)
        let x1 = v.x;
        let y1 = v.y * self.cos_lat + v.z * self.sin_lat;
        let z1 = -v.y * self.sin_lat + v.z * self.cos_lat;
        // Inverse yaw (+center_lon around Y)
        let x = x1 * self.cos_lon + z1 * self.sin_lon;
        let y = y1;
        let z = -x1 * self.sin_lon + z1 * self.cos_lon;
        Vec3::new(x, y, z)
    }

    /// Project a camera-aligned sphere point onto screen pixels if on the visible front hemisphere.
    #[inline]
    pub fn project_view_point(&self, v: Vec3) -> Option<(f64, f64)> {
        if v.z < self.horizon_z - 1e-4 {
            return None;
        }
        let denom = (self.cam_dist - v.z).max(1e-4);
        let sx = self.center_sx + (v.x * self.focal_px) / denom;
        let sy = self.center_sy - (v.y * self.focal_px) / denom;
        if sx.is_finite() && sy.is_finite() {
            Some((sx, sy))
        } else {
            None
        }
    }

    /// Project `(lon, lat)` onto the 3D globe; returns `None` when occluded behind the horizon.
    #[inline]
    pub fn project_lon_lat(&self, lon: f64, lat: f64) -> Option<(f64, f64)> {
        let p = lon_lat_to_unit_sphere(lon, lat);
        let v = self.world_sphere_to_view(p);
        self.project_view_point(v)
    }

    /// Project a world Mercator point `(wx, wy)` onto the 3D globe.
    #[inline]
    pub fn project_world(&self, wx: f64, wy: f64) -> Option<(f64, f64)> {
        let (lon, lat) = world_to_lon_lat(wx, wy);
        self.project_lon_lat(lon, lat)
    }

    /// Clip a 3D view-space segment against the front-hemisphere horizon `v.z >= horizon_z`,
    /// re-normalizing the clipped intersection onto the unit sphere.
    pub fn clip_view_segment(&self, a: Vec3, b: Vec3) -> Option<(Vec3, Vec3)> {
        let da = a.z - self.horizon_z;
        let db = b.z - self.horizon_z;
        if da < 0.0 && db < 0.0 {
            return None;
        }
        if da >= 0.0 && db >= 0.0 {
            return Some((a, b));
        }
        let denom = da - db;
        if denom.abs() < 1e-12 {
            return None;
        }
        let t = (da / denom).clamp(0.0, 1.0);
        let mid = Vec3::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, self.horizon_z);
        // Project onto the horizon circle (x^2 + y^2 = 1 - horizon_z^2)
        let r_horiz = (1.0 - self.horizon_z * self.horizon_z).max(0.0).sqrt();
        let xy_len = (mid.x * mid.x + mid.y * mid.y).sqrt();
        let clamped = if xy_len > 1e-9 {
            Vec3::new(
                mid.x * (r_horiz / xy_len),
                mid.y * (r_horiz / xy_len),
                self.horizon_z,
            )
        } else {
            mid
        };
        if da < 0.0 {
            Some((clamped, b))
        } else {
            Some((a, clamped))
        }
    }

    /// Clip a closed view-space polygon ring on the sphere against `v.z >= horizon_z`,
    /// returning projected 2D screen coordinates.
    pub fn project_clipped_view_polygon(&self, ring: &[Vec3]) -> Vec<(f64, f64)> {
        if ring.len() < 3 {
            return Vec::new();
        }
        let mut clipped = Vec::with_capacity(ring.len() + 2);
        let mut prev = *ring.last().unwrap();
        let mut prev_d = prev.z - self.horizon_z;
        let r_horiz = (1.0 - self.horizon_z * self.horizon_z).max(0.0).sqrt();

        for &curr in ring {
            let curr_d = curr.z - self.horizon_z;
            let curr_in = curr_d >= 0.0;
            let prev_in = prev_d >= 0.0;

            if curr_in != prev_in {
                let denom = prev_d - curr_d;
                if denom.abs() > 1e-12 {
                    let t = (prev_d / denom).clamp(0.0, 1.0);
                    let mx = prev.x + (curr.x - prev.x) * t;
                    let my = prev.y + (curr.y - prev.y) * t;
                    let xy_len = (mx * mx + my * my).sqrt();
                    let clamped = if xy_len > 1e-9 {
                        Vec3::new(
                            mx * (r_horiz / xy_len),
                            my * (r_horiz / xy_len),
                            self.horizon_z,
                        )
                    } else {
                        Vec3::new(mx, my, self.horizon_z)
                    };
                    clipped.push(clamped);
                }
            }
            if curr_in {
                clipped.push(curr);
            }
            prev = curr;
            prev_d = curr_d;
        }

        if clipped.len() < 3 {
            return Vec::new();
        }
        clipped
            .into_iter()
            .filter_map(|v| self.project_view_point(v))
            .collect()
    }

    /// Exact perspective ray–unit-sphere intersection for screen point `(sx, sy)`.
    /// Returns `Some((lon, lat))` if the cursor is over the Earth sphere, else `None`.
    pub fn screen_to_lon_lat(&self, sx: f64, sy: f64) -> Option<(f64, f64)> {
        let dx = (sx - self.center_sx) / self.focal_px;
        let dy = (self.center_sy - sy) / self.focal_px;
        // Ray origin O = (0, 0, cam_dist), direction D = (dx, dy, -1)
        let a = dx * dx + dy * dy + 1.0;
        let b = -2.0 * self.cam_dist;
        let c = self.cam_dist * self.cam_dist - 1.0;
        let disc = b * b - 4.0 * a * c;
        if disc < 0.0 {
            return None;
        }
        let t = (-b - disc.sqrt()) / (2.0 * a);
        if t <= 0.0 {
            return None;
        }
        let hit_view = Vec3::new(dx * t, dy * t, self.cam_dist - t);
        let hit_world = self.view_to_world_sphere(hit_view);
        Some(unit_sphere_to_lon_lat(hit_world))
    }

    /// Check whether a tile has any portion on the visible front hemisphere.
    pub fn is_tile_visible(&self, tile: TileCoord) -> bool {
        let (x0, y0, x1, y1) = tile.world_bounds();
        let samples = [
            (x0, y0),
            (x1, y0),
            (x1, y1),
            (x0, y1),
            ((x0 + x1) * 0.5, (y0 + y1) * 0.5),
            ((x0 + x1) * 0.5, y0),
            ((x0 + x1) * 0.5, y1),
            (x0, (y0 + y1) * 0.5),
            (x1, (y0 + y1) * 0.5),
        ];
        for (wx, wy) in samples {
            let (lon, lat) = world_to_lon_lat(wx, wy);
            let v = self.world_sphere_to_view(lon_lat_to_unit_sphere(lon, lat));
            if v.z >= self.horizon_z - 0.15 {
                return true;
            }
        }
        false
    }
}

/// Interactive map camera / viewport state supporting both `Perspective3D` and `Globe3D`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapViewport {
    pub center_lon: f64,
    pub center_lat: f64,
    pub zoom: f64,
    pub pitch: f64,
    pub bearing: f64,
    pub projection: ProjectionMode,
    pub width: f64,
    pub height: f64,
}

impl Default for MapViewport {
    fn default() -> Self {
        Self::new(1280.0, 800.0)
    }
}

impl MapViewport {
    /// Default 2D-compatible Hangzhou viewport (preserves existing unit test expectations).
    pub fn new(width: f64, height: f64) -> Self {
        Self {
            center_lon: HANGZHOU_LON,
            center_lat: HANGZHOU_LAT,
            zoom: DEFAULT_ZOOM,
            pitch: 0.0,
            bearing: 0.0,
            projection: ProjectionMode::Perspective3D,
            width: width.max(1.0),
            height: height.max(1.0),
        }
    }

    /// Construct a viewport initialized to one of the four built-in presets in `Crs::Wgs84`.
    pub fn from_preset(preset: MapPreset, width: f64, height: f64) -> Self {
        Self::from_preset_in_crs(preset, Crs::Wgs84, width, height)
    }

    /// Construct a viewport initialized to one of the four built-in presets converted to `scene_crs`.
    pub fn from_preset_in_crs(preset: MapPreset, scene_crs: Crs, width: f64, height: f64) -> Self {
        let mut vp = Self::new(width, height);
        vp.apply_preset_in_crs(preset, scene_crs);
        vp
    }

    /// Apply a city / view preset to this viewport (converting landmark center to `Crs::Wgs84`).
    pub fn apply_preset(&mut self, preset: MapPreset) {
        self.apply_preset_in_crs(preset, Crs::Wgs84);
    }

    /// Apply a city / view preset to this viewport, converting its native landmark center into `scene_crs`.
    pub fn apply_preset_in_crs(&mut self, preset: MapPreset, scene_crs: Crs) {
        let (lon, lat) = preset.center_in_crs(scene_crs);
        self.center_lon = lon;
        self.center_lat = lat;
        match preset {
            MapPreset::Wangjing3D => {
                self.zoom = WANGJING_ZOOM;
                self.pitch = WANGJING_PITCH;
                self.bearing = WANGJING_BEARING;
                self.projection = ProjectionMode::Perspective3D;
            }
            MapPreset::HangzhouMvt => {
                self.zoom = HANGZHOU_ZOOM;
                self.pitch = HANGZHOU_PITCH;
                self.bearing = 0.0;
                self.projection = ProjectionMode::Perspective3D;
            }
            MapPreset::Lujiazui3D => {
                self.zoom = LUJIAZUI_ZOOM;
                self.pitch = LUJIAZUI_PITCH;
                self.bearing = LUJIAZUI_BEARING;
                self.projection = ProjectionMode::Perspective3D;
            }
            MapPreset::Globe3D => {
                self.zoom = GLOBE_ZOOM;
                self.pitch = 0.0;
                self.bearing = 0.0;
                self.projection = ProjectionMode::Globe3D;
            }
        }
    }

    pub fn reset(&mut self) {
        self.reset_in_crs(Crs::Wgs84);
    }

    pub fn reset_in_crs(&mut self, scene_crs: Crs) {
        let (lon, lat) = MapPreset::HangzhouMvt.center_in_crs(scene_crs);
        self.center_lon = lon;
        self.center_lat = lat;
        self.zoom = DEFAULT_ZOOM;
        self.pitch = 0.0;
        self.bearing = 0.0;
        self.projection = ProjectionMode::Perspective3D;
    }

    pub fn reset_north_and_pitch(&mut self) {
        self.bearing = 0.0;
        self.pitch = 0.0;
    }

    pub fn reset_north(&mut self) {
        self.bearing = 0.0;
    }

    pub fn set_pitch(&mut self, pitch: f64) {
        self.pitch = pitch.clamp(MIN_PITCH, MAX_PITCH);
    }

    pub fn adjust_pitch(&mut self, delta_deg: f64) {
        self.pitch = (self.pitch + delta_deg).clamp(MIN_PITCH, MAX_PITCH);
    }

    pub fn adjust_bearing(&mut self, delta_deg: f64) {
        self.bearing = normalize_bearing(self.bearing + delta_deg);
    }

    pub fn toggle_projection(&mut self) {
        self.projection = match self.projection {
            ProjectionMode::Perspective3D => {
                self.zoom = self.zoom.clamp(1.2, 5.5);
                ProjectionMode::Globe3D
            }
            ProjectionMode::Globe3D => {
                self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
                ProjectionMode::Perspective3D
            }
        };
    }

    pub fn set_size(&mut self, width: f64, height: f64) {
        self.width = width.max(1.0);
        self.height = height.max(1.0);
    }

    #[inline]
    pub fn world_size_px(&self) -> f64 {
        TILE_SIZE_PX * 2.0_f64.powf(self.zoom)
    }

    /// Build the current 3D perspective camera snapshot.
    #[inline]
    pub fn camera_3d(&self) -> Camera3D {
        Camera3D::from_viewport(self)
    }

    /// Build the current 3D globe camera snapshot.
    #[inline]
    pub fn globe_camera(&self) -> GlobeCamera {
        GlobeCamera::from_viewport(self)
    }

    /// Integer tile zoom level (`floor(zoom)` clamped to `[1, 18]`).
    #[inline]
    pub fn tile_zoom(&self) -> u8 {
        self.zoom.floor().clamp(MIN_ZOOM, 18.0) as u8
    }

    /// Screen pixel `(sx, sy)` corresponding to `(lon, lat)` at ground elevation (`0 m`).
    pub fn lon_lat_to_screen(&self, lon: f64, lat: f64) -> (f64, f64) {
        match self.projection {
            ProjectionMode::Perspective3D => {
                if self.pitch.abs() < 1e-6 && self.bearing.abs() < 1e-6 {
                    let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
                    let (wx, wy) = lon_lat_to_world(lon, lat);
                    let world_px = self.world_size_px();
                    let sx = (wx - cx) * world_px + self.width * 0.5;
                    let sy = (wy - cy) * world_px + self.height * 0.5;
                    return (sx, sy);
                }
                let cam = self.camera_3d();
                let (wx, wy) = lon_lat_to_world(lon, lat);
                cam.project_world(wx, wy, 0.0).unwrap_or((-1e6, -1e6))
            }
            ProjectionMode::Globe3D => self
                .globe_camera()
                .project_lon_lat(lon, lat)
                .unwrap_or((-1e6, -1e6)),
        }
    }

    /// Ray–ground-plane intersection returning normalized Web Mercator `(wx, wy)` underneath `(sx, sy)`.
    pub fn screen_to_world(&self, sx: f64, sy: f64) -> Option<(f64, f64)> {
        match self.projection {
            ProjectionMode::Perspective3D => self.camera_3d().screen_to_world(sx, sy),
            ProjectionMode::Globe3D => self
                .globe_camera()
                .screen_to_lon_lat(sx, sy)
                .map(|(lon, lat)| lon_lat_to_world(lon, lat)),
        }
    }

    /// Try to map screen pixel `(sx, sy)` to geographic `(lon, lat)`.
    pub fn try_screen_to_lon_lat(&self, sx: f64, sy: f64) -> Option<(f64, f64)> {
        match self.projection {
            ProjectionMode::Perspective3D => self
                .camera_3d()
                .screen_to_world(sx, sy)
                .map(|(wx, wy)| world_to_lon_lat(wx, wy)),
            ProjectionMode::Globe3D => self.globe_camera().screen_to_lon_lat(sx, sy),
        }
    }

    /// Geographic `(lon, lat)` underneath viewport logical pixel `(sx, sy)` (falls back to center if above horizon).
    pub fn screen_to_lon_lat(&self, sx: f64, sy: f64) -> (f64, f64) {
        if self.projection == ProjectionMode::Perspective3D
            && self.pitch.abs() < 1e-6
            && self.bearing.abs() < 1e-6
        {
            let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
            let world_px = self.world_size_px();
            let wx = cx + (sx - self.width * 0.5) / world_px;
            let wy = cy + (sy - self.height * 0.5) / world_px;
            return world_to_lon_lat(wx, wy);
        }
        self.try_screen_to_lon_lat(sx, sy)
            .unwrap_or((self.center_lon, self.center_lat))
    }

    /// Top-left screen position `(ox, oy)` and rendered square size `tile_px` for `tile` (2D top-down helper).
    pub fn tile_rect_screen(&self, tile: TileCoord) -> (f64, f64, f64) {
        let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
        let world_px = self.world_size_px();
        let n = f64::from(1u32 << tile.z);
        let tile_px = world_px / n;
        let ox = (f64::from(tile.x) / n - cx) * world_px + self.width * 0.5;
        let oy = (f64::from(tile.y) / n - cy) * world_px + self.height * 0.5;
        (ox, oy, tile_px)
    }

    /// Project a tile-local point `(pt.x, pt.y)` in `[0..extent]` to viewport screen pixels.
    #[inline]
    pub fn tile_point_to_screen(&self, tile: TileCoord, extent: u32, pt: TilePoint) -> (f64, f64) {
        if self.projection == ProjectionMode::Perspective3D
            && self.pitch.abs() < 1e-6
            && self.bearing.abs() < 1e-6
        {
            let (ox, oy, tile_px) = self.tile_rect_screen(tile);
            let scale = tile_px / f64::from(extent.max(1));
            return (ox + f64::from(pt.x) * scale, oy + f64::from(pt.y) * scale);
        }
        let (wx, wy) = tile.tile_point_to_world(extent, pt);
        match self.projection {
            ProjectionMode::Perspective3D => self
                .camera_3d()
                .project_world(wx, wy, 0.0)
                .unwrap_or((-1e6, -1e6)),
            ProjectionMode::Globe3D => self
                .globe_camera()
                .project_world(wx, wy)
                .unwrap_or((-1e6, -1e6)),
        }
    }

    /// Compute all visible tiles covering the current viewport, clamped to `max_zoom`
    /// and capped at `max_tiles` sorted center/camera-outward.
    pub fn visible_tiles_capped(&self, max_zoom: u8, max_tiles: usize) -> Vec<TileCoord> {
        match self.projection {
            ProjectionMode::Globe3D => self.visible_tiles_globe(max_zoom.min(6), max_tiles),
            ProjectionMode::Perspective3D => self.visible_tiles_perspective(max_zoom, max_tiles),
        }
    }

    /// Compute visible tiles for a tile layer whose native coordinate system is `target_crs`
    /// while the camera viewport operates in `scene_crs`.
    /// When `scene_crs != target_crs`, transforms the camera ground center into `target_crs`
    /// and pads the frustum edges so the ~543 m Mars datum shift never clips border tiles.
    pub fn visible_tiles_for_crs(
        &self,
        scene_crs: Crs,
        target_crs: Crs,
        max_zoom: u8,
        max_tiles: usize,
    ) -> Vec<TileCoord> {
        if scene_crs == target_crs {
            return self.visible_tiles_capped(max_zoom, max_tiles);
        }
        let (target_lon, target_lat) =
            convert_lon_lat(self.center_lon, self.center_lat, scene_crs, target_crs);
        let mut shifted = *self;
        shifted.center_lon = target_lon;
        shifted.center_lat = target_lat;
        // Pad viewport edges so spatially varying datum shift never drops west/south border tiles.
        let pad_w = (self.width * 0.14).max(128.0);
        let pad_h = (self.height * 0.14).max(128.0);
        shifted.width = self.width + pad_w;
        shifted.height = self.height + pad_h;
        shifted.visible_tiles_capped(max_zoom, max_tiles)
    }

    /// Compute visible tiles at the current native tile zoom (compatible with 2D & 3D).
    pub fn visible_tiles(&self) -> Vec<TileCoord> {
        self.visible_tiles_capped(18, DEFAULT_MAX_VISIBLE_TILES)
    }

    fn visible_tiles_globe(&self, max_zoom: u8, max_tiles: usize) -> Vec<TileCoord> {
        let z = (self.zoom.round() as i32).clamp(1, i32::from(max_zoom.max(1))) as u8;
        let n = 1u32 << z;
        let globe = self.globe_camera();
        let center_sphere = lon_lat_to_unit_sphere(self.center_lon, self.center_lat);

        let mut scored: Vec<(f64, TileCoord)> = Vec::new();
        for y in 0..n {
            for x in 0..n {
                let coord = TileCoord::new(z, x, y);
                if globe.is_tile_visible(coord) {
                    let (x0, y0, x1, y1) = coord.world_bounds();
                    let (lon, lat) = world_to_lon_lat((x0 + x1) * 0.5, (y0 + y1) * 0.5);
                    let tile_sphere = lon_lat_to_unit_sphere(lon, lat);
                    let dot = tile_sphere.dot(center_sphere);
                    scored.push((-dot, coord));
                }
            }
        }
        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
        scored.truncate(max_tiles);
        scored.into_iter().map(|(_, c)| c).collect()
    }

    fn visible_tiles_perspective(&self, max_zoom: u8, max_tiles: usize) -> Vec<TileCoord> {
        let z = self.tile_zoom().min(max_zoom);
        let n = 1u32 << z;
        let n_f = f64::from(n);
        let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);

        // Fast exact path for flat north-up view.
        if self.pitch.abs() < 1e-4 && self.bearing.abs() < 1e-4 {
            let world_px = self.world_size_px();
            let half_w = (self.width * 0.5) / world_px;
            let half_h = (self.height * 0.5) / world_px;

            let min_wx = (cx - half_w).clamp(0.0, 1.0 - f64::EPSILON);
            let max_wx = (cx + half_w).clamp(0.0, 1.0 - f64::EPSILON);
            let min_wy = (cy - half_h).clamp(0.0, 1.0 - f64::EPSILON);
            let max_wy = (cy + half_h).clamp(0.0, 1.0 - f64::EPSILON);

            let max_idx = f64::from(n - 1);
            let x0 = (min_wx * n_f).floor().clamp(0.0, max_idx) as u32;
            let x1 = (max_wx * n_f).floor().clamp(0.0, max_idx) as u32;
            let y0 = (min_wy * n_f).floor().clamp(0.0, max_idx) as u32;
            let y1 = (max_wy * n_f).floor().clamp(0.0, max_idx) as u32;

            let center_tx = cx * n_f;
            let center_ty = cy * n_f;
            let mut tiles = Vec::with_capacity(((x1 - x0 + 1) * (y1 - y0 + 1)) as usize);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    tiles.push(TileCoord::new(z, x, y));
                }
            }
            tiles.sort_by(|a, b| {
                let da = (f64::from(a.x) + 0.5 - center_tx).powi(2)
                    + (f64::from(a.y) + 0.5 - center_ty).powi(2);
                let db = (f64::from(b.x) + 0.5 - center_tx).powi(2)
                    + (f64::from(b.y) + 0.5 - center_ty).powi(2);
                da.total_cmp(&db)
            });
            tiles.truncate(max_tiles);
            return tiles;
        }

        // Frustum-bounded ground ray sampling for tilted/rotated 3D camera.
        let cam = self.camera_3d();
        let top_y = cam
            .horizon_y
            .map(|hy| (hy + self.height * 0.08).clamp(0.0, self.height * 0.85))
            .unwrap_or(0.0);

        let mut min_wx = cx;
        let mut max_wx = cx;
        let mut min_wy = cy;
        let mut max_wy = cy;

        // Limit horizon fetch distance so high pitch doesn't pull hundreds of distant tiles.
        let max_world_radius = (cam.cam_dist * 4.5) / cam.world_px;
        let cols = 7usize;
        let rows = 7usize;
        for r in 0..=rows {
            let fy = r as f64 / rows as f64;
            let sy = top_y + (self.height - top_y) * fy;
            for c in 0..=cols {
                let fx = c as f64 / cols as f64;
                let sx = self.width * fx;
                if let Some((wx, wy)) = cam.screen_to_world(sx, sy) {
                    let dx = (wx - cx).clamp(-max_world_radius, max_world_radius);
                    let dy = (wy - cy).clamp(-max_world_radius, max_world_radius);
                    let cwx = (cx + dx).clamp(0.0, 1.0 - f64::EPSILON);
                    let cwy = (cy + dy).clamp(0.0, 1.0 - f64::EPSILON);
                    min_wx = min_wx.min(cwx);
                    max_wx = max_wx.max(cwx);
                    min_wy = min_wy.min(cwy);
                    max_wy = max_wy.max(cwy);
                }
            }
        }

        let max_idx = f64::from(n - 1);
        let x0 = (min_wx * n_f).floor().clamp(0.0, max_idx) as u32;
        let x1 = (max_wx * n_f).floor().clamp(0.0, max_idx) as u32;
        let y0 = (min_wy * n_f).floor().clamp(0.0, max_idx) as u32;
        let y1 = (max_wy * n_f).floor().clamp(0.0, max_idx) as u32;

        // Bound candidate box around center tile to avoid excessive scanning.
        let center_tx = (cx * n_f).floor().clamp(0.0, max_idx) as i64;
        let center_ty = (cy * n_f).floor().clamp(0.0, max_idx) as i64;
        let span_limit = 6i64;
        let bx0 = (x0 as i64).max(center_tx - span_limit).max(0) as u32;
        let bx1 = (x1 as i64).min(center_tx + span_limit).min(max_idx as i64) as u32;
        let by0 = (y0 as i64).max(center_ty - span_limit).max(0) as u32;
        let by1 = (y1 as i64).min(center_ty + span_limit).min(max_idx as i64) as u32;

        let mut scored: Vec<(f64, TileCoord)> = Vec::new();
        for y in by0..=by1 {
            for x in bx0..=bx1 {
                let coord = TileCoord::new(z, x, y);
                if self.tile_intersects_perspective_frustum(&cam, coord) {
                    let (tx0, ty0, tx1, ty1) = coord.world_bounds();
                    let mid = cam.world_to_local((tx0 + tx1) * 0.5, (ty0 + ty1) * 0.5, 0.0);
                    // Blend center-proximity and camera-proximity so foreground & center load first.
                    let center_d2 = mid.x * mid.x + mid.y * mid.y;
                    let eye_d2 = cam.distance_sq_to_eye(mid);
                    scored.push((center_d2 * 0.65 + eye_d2 * 0.35, coord));
                }
            }
        }

        if scored.is_empty() {
            scored.push((0.0, lon_lat_to_tile(self.center_lon, self.center_lat, z)));
        }

        scored.sort_by(|a, b| a.0.total_cmp(&b.0));
        scored.truncate(max_tiles);
        scored.into_iter().map(|(_, c)| c).collect()
    }

    fn tile_intersects_perspective_frustum(&self, cam: &Camera3D, tile: TileCoord) -> bool {
        let (x0, y0, x1, y1) = tile.world_bounds();
        let corners = [
            cam.world_to_local(x0, y0, 0.0),
            cam.world_to_local(x1, y0, 0.0),
            cam.world_to_local(x1, y1, 0.0),
            cam.world_to_local(x0, y1, 0.0),
        ];
        let projected = cam.project_polygon_local(&corners);
        if projected.len() < 3 {
            return false;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (sx, sy) in projected {
            min_x = min_x.min(sx);
            max_x = max_x.max(sx);
            min_y = min_y.min(sy);
            max_y = max_y.max(sy);
        }
        let pad = 64.0;
        max_x >= -pad && min_x <= self.width + pad && max_y >= -pad && min_y <= self.height + pad
    }

    /// Pan the map using screen drag endpoints `(from_x, from_y) -> (to_x, to_y)`.
    /// Uses exact ray–ground-plane intersection in `Perspective3D` and spherical rotation in `Globe3D`.
    pub fn pan_from_screen_drag(&mut self, from_x: f64, from_y: f64, to_x: f64, to_y: f64) {
        match self.projection {
            ProjectionMode::Globe3D => {
                let globe = self.globe_camera();
                let deg_per_px = (90.0 / globe.radius_px.max(60.0)).clamp(0.01, 0.65);
                let dx = to_x - from_x;
                let dy = to_y - from_y;
                self.center_lon = normalize_bearing(self.center_lon - dx * deg_per_px);
                self.center_lat = (self.center_lat + dy * deg_per_px).clamp(-82.0, 82.0);
            }
            ProjectionMode::Perspective3D => {
                if self.pitch.abs() < 1e-4 && self.bearing.abs() < 1e-4 {
                    self.pan_by_pixels(to_x - from_x, to_y - from_y);
                    return;
                }
                let cam = self.camera_3d();
                if let (Some((w0x, w0y)), Some((w1x, w1y))) = (
                    cam.screen_to_world(from_x, from_y),
                    cam.screen_to_world(to_x, to_y),
                ) {
                    let dwx = (w0x - w1x).clamp(-0.25, 0.25);
                    let dwy = (w0y - w1y).clamp(-0.25, 0.25);
                    let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
                    let next_wx = (cx + dwx).clamp(0.0, 1.0);
                    let next_wy = (cy + dwy).clamp(0.0, 1.0);
                    let (lon, lat) = world_to_lon_lat(next_wx, next_wy);
                    self.center_lon = lon.clamp(-180.0, 180.0);
                    self.center_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
                } else {
                    // Fallback when dragging near/above horizon: rotate pixel delta by bearing.
                    self.pan_by_pixels(to_x - from_x, to_y - from_y);
                }
            }
        }
    }

    /// Pan the map by screen drag delta `(dx, dy)` in logical pixels (bearing-aware).
    pub fn pan_by_pixels(&mut self, dx: f64, dy: f64) {
        if self.projection == ProjectionMode::Globe3D {
            self.pan_from_screen_drag(0.0, 0.0, dx, dy);
            return;
        }
        let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
        let world_px = self.world_size_px();
        let b = self.bearing.to_radians();
        let cb = b.cos();
        let sb = b.sin();
        let pitch_scale = 1.0 / self.pitch.clamp(0.0, 60.0).to_radians().cos().max(0.4);
        let rdx = dx * cb - dy * sb * pitch_scale;
        let rdy = dx * sb + dy * cb * pitch_scale;
        let next_wx = (cx - rdx / world_px).clamp(0.0, 1.0);
        let next_wy = (cy - rdy / world_px).clamp(0.0, 1.0);
        let (lon, lat) = world_to_lon_lat(next_wx, next_wy);
        self.center_lon = lon.clamp(-180.0, 180.0);
        self.center_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
    }

    /// Orbit camera `bearing` and `pitch` from screen drag delta `(dx, dy)`.
    pub fn orbit_by_pixels(&mut self, dx: f64, dy: f64) {
        if self.projection == ProjectionMode::Globe3D {
            self.pan_from_screen_drag(0.0, 0.0, dx, dy);
            return;
        }
        self.adjust_bearing(dx * 0.35);
        self.adjust_pitch(-dy * 0.28);
    }

    /// Zoom by `delta_zoom` while keeping the geographic point at `(anchor_x, anchor_y)` fixed.
    pub fn zoom_at_screen_point(&mut self, delta_zoom: f64, anchor_x: f64, anchor_y: f64) {
        let max_z = match self.projection {
            ProjectionMode::Perspective3D => MAX_ZOOM,
            ProjectionMode::Globe3D => 6.0,
        };
        let next_zoom = (self.zoom + delta_zoom).clamp(MIN_ZOOM, max_z);
        if (next_zoom - self.zoom).abs() < 1e-9 {
            return;
        }

        if self.projection == ProjectionMode::Globe3D {
            self.zoom = next_zoom;
            return;
        }

        if self.pitch.abs() < 1e-4 && self.bearing.abs() < 1e-4 {
            let (anchor_lon, anchor_lat) = self.screen_to_lon_lat(anchor_x, anchor_y);
            let (anchor_wx, anchor_wy) = lon_lat_to_world(anchor_lon, anchor_lat);

            self.zoom = next_zoom;
            let new_world_px = self.world_size_px();
            let new_cx = (anchor_wx - (anchor_x - self.width * 0.5) / new_world_px).clamp(0.0, 1.0);
            let new_cy =
                (anchor_wy - (anchor_y - self.height * 0.5) / new_world_px).clamp(0.0, 1.0);
            let (lon, lat) = world_to_lon_lat(new_cx, new_cy);
            self.center_lon = lon.clamp(-180.0, 180.0);
            self.center_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
            return;
        }

        // Exact 3D ray–ground-plane anchor preservation across zoom changes.
        let before = self.camera_3d().screen_to_world(anchor_x, anchor_y);
        self.zoom = next_zoom;
        if let Some((bwx, bwy)) = before {
            if let Some((awx, awy)) = self.camera_3d().screen_to_world(anchor_x, anchor_y) {
                let (cx, cy) = lon_lat_to_world(self.center_lon, self.center_lat);
                let next_wx = (cx + (bwx - awx)).clamp(0.0, 1.0);
                let next_wy = (cy + (bwy - awy)).clamp(0.0, 1.0);
                let (lon, lat) = world_to_lon_lat(next_wx, next_wy);
                self.center_lon = lon.clamp(-180.0, 180.0);
                self.center_lat = lat.clamp(-MAX_MERCATOR_LAT, MAX_MERCATOR_LAT);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hangzhou_maps_to_expected_slippy_tile_at_z10() {
        let tile = lon_lat_to_tile(HANGZHOU_LON, HANGZHOU_LAT, 10);
        assert_eq!(tile, TileCoord::new(10, 853, 421));
    }

    #[test]
    fn wangjing_maps_to_expected_slippy_tiles() {
        assert_eq!(
            lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 14),
            TileCoord::new(14, 13492, 6203)
        );
        assert_eq!(
            lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15),
            TileCoord::new(15, 26985, 12406)
        );
    }

    #[test]
    fn world_roundtrip_and_screen_roundtrip() {
        let (wx, wy) = lon_lat_to_world(HANGZHOU_LON, HANGZHOU_LAT);
        let (lon, lat) = world_to_lon_lat(wx, wy);
        assert!((lon - HANGZHOU_LON).abs() < 1e-9);
        assert!((lat - HANGZHOU_LAT).abs() < 1e-9);

        let vp = MapViewport::new(1280.0, 800.0);
        let (sx, sy) = vp.lon_lat_to_screen(HANGZHOU_LON, HANGZHOU_LAT);
        assert!((sx - 640.0).abs() < 1e-6);
        assert!((sy - 400.0).abs() < 1e-6);

        let (rlon, rlat) = vp.screen_to_lon_lat(312.5, 589.25);
        let (rx, ry) = vp.lon_lat_to_screen(rlon, rlat);
        assert!((rx - 312.5).abs() < 1e-6);
        assert!((ry - 589.25).abs() < 1e-6);
    }

    #[test]
    fn visible_tiles_includes_hangzhou_center_tile() {
        let vp = MapViewport::new(1280.0, 800.0);
        assert_eq!(vp.tile_zoom(), 10);
        let visible = vp.visible_tiles();
        assert!(!visible.is_empty());
        assert_eq!(visible[0], TileCoord::new(10, 853, 421));
    }

    #[test]
    fn zoom_at_cursor_keeps_anchor_geographic_point_fixed() {
        let mut vp = MapViewport::new(1000.0, 700.0);
        let anchor_x = 275.0;
        let anchor_y = 510.0;
        let (before_lon, before_lat) = vp.screen_to_lon_lat(anchor_x, anchor_y);

        vp.zoom_at_screen_point(1.35, anchor_x, anchor_y);
        let (after_lon, after_lat) = vp.screen_to_lon_lat(anchor_x, anchor_y);

        assert!((before_lon - after_lon).abs() < 1e-7);
        assert!((before_lat - after_lat).abs() < 1e-7);
    }

    #[test]
    fn pan_moves_geographic_center_in_opposite_direction() {
        let mut vp = MapViewport::new(800.0, 600.0);
        let initial_lon = vp.center_lon;
        let initial_lat = vp.center_lat;
        vp.pan_by_pixels(100.0, 100.0);
        assert!(vp.center_lon < initial_lon);
        assert!(vp.center_lat > initial_lat);
    }

    #[test]
    fn perspective_3d_screen_to_world_roundtrip_across_pitch_and_bearing() {
        for &pitch in &[0.0, 30.0, 60.0] {
            for &bearing in &[-135.0, -20.0, 0.0, 45.0, 120.0] {
                let mut vp = MapViewport::from_preset(MapPreset::Wangjing3D, 1280.0, 800.0);
                vp.pitch = pitch;
                vp.bearing = bearing;
                let cam = vp.camera_3d();

                // Test points safely below horizon across the screen.
                for &(sx, sy) in &[
                    (640.0, 400.0),
                    (320.0, 520.0),
                    (960.0, 600.0),
                    (500.0, 700.0),
                ] {
                    let (wx, wy) = cam
                        .screen_to_world(sx, sy)
                        .expect("below-horizon ray must intersect ground");
                    let (rx, ry) = cam
                        .project_world(wx, wy, 0.0)
                        .expect("ground point must project cleanly");
                    assert!(
                        (rx - sx).abs() < 1e-4 && (ry - sy).abs() < 1e-4,
                        "roundtrip failed for pitch={pitch} bearing={bearing} ({sx},{sy}) -> ({rx},{ry})"
                    );
                }
            }
        }
    }

    #[test]
    fn near_plane_clipping_eliminates_behind_camera_inversion_and_nans() {
        let vp = MapViewport::from_preset(MapPreset::Wangjing3D, 1280.0, 800.0);
        let cam = vp.camera_3d();

        // Construct a huge ground quad extending far behind the camera eye.
        let behind = cam.eye - cam.fwd.scale(500.0);
        let in_front = Vec3::new(0.0, 0.0, 0.0);

        // Behind point must not project directly.
        assert!(cam.project_local(behind).is_none());

        // Segment crossing the near plane must clip cleanly with finite screen coordinates.
        let seg = cam
            .project_segment_local(behind, in_front)
            .expect("segment straddling near plane should survive clipping");
        assert!(seg.0 .0.is_finite() && seg.0 .1.is_finite());
        assert!(seg.1 .0.is_finite() && seg.1 .1.is_finite());
        // The clipped near endpoint should lie toward the bottom half of the screen (not inverted above horizon).
        assert!(seg.0 .1 > cam.horizon_y.unwrap_or(0.0));

        // Polygon straddling behind the camera must clip to a valid finite polygon without NaN/Inf.
        let huge_quad = [
            Vec3::new(-4000.0, -4000.0, 0.0),
            Vec3::new(4000.0, -4000.0, 0.0),
            Vec3::new(4000.0, 4000.0, 0.0),
            Vec3::new(-4000.0, 4000.0, 0.0),
        ];
        let poly = cam.project_polygon_local(&huge_quad);
        assert!(poly.len() >= 3);
        for &(x, y) in &poly {
            assert!(x.is_finite() && y.is_finite());
        }
    }

    #[test]
    fn perspective_3d_zoom_at_cursor_preserves_ground_anchor_when_tilted() {
        let mut vp = MapViewport::from_preset(MapPreset::Wangjing3D, 1280.0, 800.0);
        let (ax, ay) = (480.0, 560.0);
        let before = vp.screen_to_world(ax, ay).expect("ground hit");
        vp.zoom_at_screen_point(0.75, ax, ay);
        let after = vp.screen_to_world(ax, ay).expect("ground hit after zoom");
        assert!((before.0 - after.0).abs() < 1e-6);
        assert!((before.1 - after.1).abs() < 1e-6);
    }

    #[test]
    fn tilted_visible_tiles_are_frustum_bounded_and_capped() {
        let vp = MapViewport::from_preset(MapPreset::Lujiazui3D, 1280.0, 800.0);
        let tiles = vp.visible_tiles_capped(14, 36);
        assert!(!tiles.is_empty());
        assert!(tiles.len() <= 36);
        let center_z14 = lon_lat_to_tile(LUJIAZUI_LON, LUJIAZUI_LAT, 14);
        assert!(
            tiles.contains(&center_z14),
            "center z14 tile must be included"
        );
    }

    #[test]
    fn globe_3d_sphere_projection_and_horizon_culling() {
        let vp = MapViewport::from_preset(MapPreset::Globe3D, 1280.0, 800.0);
        let globe = vp.globe_camera();

        // Center point projects to exact viewport center.
        let (cx, cy) = globe
            .project_lon_lat(GLOBE_LON, GLOBE_LAT)
            .expect("center must be visible");
        assert!((cx - 640.0).abs() < 1e-6);
        assert!((cy - 400.0).abs() < 1e-6);

        // Antipodal point on back hemisphere must be culled.
        let antipode_lon = normalize_bearing(GLOBE_LON + 180.0);
        let antipode_lat = -GLOBE_LAT;
        assert!(
            globe.project_lon_lat(antipode_lon, antipode_lat).is_none(),
            "antipode must be occluded behind horizon"
        );

        // Ray-sphere roundtrip near globe center.
        let (rlon, rlat) = globe
            .screen_to_lon_lat(700.0, 360.0)
            .expect("point inside globe disk must hit sphere");
        let (px, py) = globe
            .project_lon_lat(rlon, rlat)
            .expect("reprojected sphere hit must be visible");
        assert!((px - 700.0).abs() < 1e-4);
        assert!((py - 360.0).abs() < 1e-4);

        // Point far outside globe silhouette misses sphere.
        assert!(globe.screen_to_lon_lat(10.0, 10.0).is_none());

        // Visible globe tiles are finite and exclude back-hemisphere tiles.
        let globe_tiles = vp.visible_tiles_capped(6, 48);
        assert!(!globe_tiles.is_empty());
        assert!(globe_tiles.len() <= 48);
    }

    #[test]
    fn gcj02_wgs84_roundtrip_across_chinese_cities_and_wangjing_shift() {
        let cities = [
            ("Beijing Wangjing", WANGJING_LON, WANGJING_LAT),
            ("Hangzhou", HANGZHOU_LON, HANGZHOU_LAT),
            ("Shanghai Lujiazui", LUJIAZUI_LON, LUJIAZUI_LAT),
            ("Shenzhen", 114.0579, 22.5431),
        ];
        for (name, lon, lat) in cities {
            let (glon, glat) = wgs84_to_gcj02(lon, lat);
            let (rlon, rlat) = gcj02_to_wgs84(glon, glat);
            assert!(
                (rlon - lon).abs() < 1e-7 && (rlat - lat).abs() < 1e-7,
                "{name} wgs->gcj->wgs roundtrip drifted: ({lon},{lat}) -> ({rlon},{rlat})"
            );

            let (wlon, wlat) = gcj02_to_wgs84(lon, lat);
            let (glon2, glat2) = wgs84_to_gcj02(wlon, wlat);
            assert!(
                (glon2 - lon).abs() < 1e-7 && (glat2 - lat).abs() < 1e-7,
                "{name} gcj->wgs->gcj roundtrip drifted: ({lon},{lat}) -> ({glon2},{glat2})"
            );
        }

        // Verify Wangjing GCJ-02 vs WGS-84 shift is ~543 m ENE (GCJ-02 is east & north of WGS-84).
        let (wj_wgs_lon, wj_wgs_lat) = gcj02_to_wgs84(WANGJING_LON, WANGJING_LAT);
        assert!(
            WANGJING_LON > wj_wgs_lon,
            "GCJ-02 lon should be east of WGS-84 in Beijing"
        );
        assert!(
            WANGJING_LAT > wj_wgs_lat,
            "GCJ-02 lat should be north of WGS-84 in Beijing"
        );
        let dist_m = haversine_distance_m(wj_wgs_lon, wj_wgs_lat, WANGJING_LON, WANGJING_LAT);
        assert!(
            (500.0..=590.0).contains(&dist_m),
            "expected Wangjing GCJ-02 shift ~543 m, got {dist_m:.2} m"
        );
    }

    #[test]
    fn gcj02_out_of_china_passthrough() {
        let abroad = [
            ("Tokyo", 139.6917, 35.6895),
            ("New York", -74.0060, 40.7128),
            ("London", -0.1276, 51.5072),
        ];
        for (name, lon, lat) in abroad {
            assert!(is_out_of_china(lon, lat), "{name} must be outside China");
            assert_eq!(wgs84_to_gcj02(lon, lat), (lon, lat));
            assert_eq!(gcj02_to_wgs84(lon, lat), (lon, lat));
        }
    }

    #[test]
    fn visible_tiles_for_crs_includes_gcj02_wangjing_tile_from_wgs84_viewport() {
        let vp = MapViewport::from_preset_in_crs(MapPreset::Wangjing3D, Crs::Wgs84, 1280.0, 800.0);
        // Viewport is in WGS-84, shifted west/south from native GCJ-02 Wangjing coordinates.
        assert!(vp.center_lon < WANGJING_LON - 0.004);
        let gcj_tiles = vp.visible_tiles_for_crs(Crs::Wgs84, Crs::Gcj02, 16, 36);
        let expected_wj = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);
        assert!(
            gcj_tiles.contains(&expected_wj),
            "CRS-shifted frustum must contain native GCJ-02 Wangjing tile {expected_wj:?}, got {gcj_tiles:?}"
        );
    }
}
