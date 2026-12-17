//! Route A: Pluggable HTTP Basemap Provider Layer, pure-Rust `.env` auto-loader,
//! URL template substitution, official AMap StaticMap builder, and PNG → RGBA8888 decoder.

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::geo::{Crs, TileCoord};
use crate::tiles::{
    build_http_agent_with_timeout, fetch_openfreemap_tilejson, OPENFREEMAP_FALLBACK_TEMPLATE,
    OPENFREEMAP_MAX_ZOOM,
};

pub const AMAP_STATICMAP_ENDPOINT: &str = "https://restapi.amap.com/v3/staticmap";
pub const DEFAULT_AMAP_MVT_MAX_ZOOM: u8 = 16;
pub const DEFAULT_AMAP_PNG_MAX_ZOOM: u8 = 18;
pub const DEFAULT_AMAP_STATICMAP_MAX_ZOOM: u8 = 17;

static NEXT_RASTER_REVISION: AtomicU64 = AtomicU64::new(1);

/// Monotonic revision generator for cached raster `mirui::render::texture::Texture` uploads.
#[inline]
pub fn next_raster_revision() -> u64 {
    NEXT_RASTER_REVISION.fetch_add(1, Ordering::Relaxed)
}

/// Decoded RGBA8888 raster image ready for zero-copy GPU-cached `mirui` `Texture::from_ref`.
#[derive(Clone, Debug)]
pub struct DecodedRasterImage {
    pub width: u16,
    pub height: u16,
    pub rgba: Arc<Vec<u8>>,
    pub revision: u64,
}

impl DecodedRasterImage {
    pub fn from_rgba(width: u16, height: u16, rgba: Vec<u8>) -> Result<Self, String> {
        let expected = usize::from(width)
            .checked_mul(usize::from(height))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "raster dimensions overflow".to_string())?;
        if width == 0 || height == 0 || rgba.len() < expected {
            return Err(format!(
                "invalid RGBA buffer: {} bytes for {}x{}",
                rgba.len(),
                width,
                height
            ));
        }
        Ok(Self {
            width,
            height,
            rgba: Arc::new(rgba),
            revision: next_raster_revision(),
        })
    }

    /// Borrow as a GPU-cacheable `mirui::render::texture::Texture` (stable heap pointer + revision).
    pub fn as_mirui_texture(&self) -> Option<mirui::render::texture::Texture<'_>> {
        mirui::render::texture::Texture::from_ref(
            self.rgba.as_slice(),
            self.width,
            self.height,
            mirui::render::texture::ColorFormat::RGBA8888,
        )
        .ok()
        .map(|t| t.with_cache_revision(self.revision))
    }

    /// Crop a sub-rectangle `[x0..x1, y0..y1]` into an owned RGBA buffer for near-plane subdivided blits.
    pub fn crop_rgba(&self, x0: u16, y0: u16, x1: u16, y1: u16) -> Option<(u16, u16, Vec<u8>)> {
        let x0 = x0.min(self.width);
        let y0 = y0.min(self.height);
        let x1 = x1.min(self.width);
        let y1 = y1.min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let cw = x1 - x0;
        let ch = y1 - y0;
        let src_stride = usize::from(self.width) * 4;
        let dst_row_bytes = usize::from(cw) * 4;
        let mut out = Vec::with_capacity(usize::from(ch) * dst_row_bytes);
        for row in y0..y1 {
            let start = usize::from(row) * src_stride + usize::from(x0) * 4;
            out.extend_from_slice(&self.rgba[start..start + dst_row_bytes]);
        }
        Some((cw, ch, out))
    }
}

/// Decode a PNG payload into an RGBA8888 [`DecodedRasterImage`].
pub fn decode_png_rgba(bytes: &[u8]) -> Result<DecodedRasterImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header decode failed: {e}"))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output buffer size overflow".to_string())?;
    if buf_size > 64 * 1024 * 1024 {
        return Err(format!("PNG image too large ({buf_size} bytes)"));
    }
    let mut raw = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("PNG frame decode failed: {e}"))?;
    let frame = &raw[..info.buffer_size()];

    let width =
        u16::try_from(info.width).map_err(|_| format!("PNG width {} exceeds u16", info.width))?;
    let height = u16::try_from(info.height)
        .map_err(|_| format!("PNG height {} exceeds u16", info.height))?;
    let pixel_count = usize::from(width) * usize::from(height);

    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            if frame.len() < pixel_count * 4 {
                return Err("truncated RGBA PNG frame".to_string());
            }
            frame[..pixel_count * 4].to_vec()
        }
        png::ColorType::Rgb => {
            if frame.len() < pixel_count * 3 {
                return Err("truncated RGB PNG frame".to_string());
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for rgb in frame[..pixel_count * 3].as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        png::ColorType::Grayscale => {
            if frame.len() < pixel_count {
                return Err("truncated Grayscale PNG frame".to_string());
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in &frame[..pixel_count] {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            if frame.len() < pixel_count * 2 {
                return Err("truncated GrayscaleAlpha PNG frame".to_string());
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for ga in frame[..pixel_count * 2].as_chunks::<2>().0 {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Indexed => {
            return Err("unexpected Indexed PNG after EXPAND transformation".to_string());
        }
    };

    DecodedRasterImage::from_rgba(width, height, rgba)
}

/// Parse a `.env` file body into `(KEY, VALUE)` pairs.
/// Supports comments (`#`), blank lines, optional `export ` prefix, and single/double quotes.
pub fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for raw_line in content.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }

        let val_trimmed = raw_val.trim();
        let value = if val_trimmed.starts_with('"') && val_trimmed.len() >= 2 {
            // Double-quoted value: decode escapes until closing quote.
            let mut out = String::new();
            let mut chars = val_trimmed[1..].chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        if let Some(esc) = chars.next() {
                            match esc {
                                'n' => out.push('\n'),
                                'r' => out.push('\r'),
                                't' => out.push('\t'),
                                '"' => out.push('"'),
                                '\\' => out.push('\\'),
                                other => {
                                    out.push('\\');
                                    out.push(other);
                                }
                            }
                        }
                    }
                    '"' => break,
                    other => out.push(other),
                }
            }
            out
        } else if val_trimmed.starts_with('\'') && val_trimmed.len() >= 2 {
            // Single-quoted literal value until closing single quote.
            match val_trimmed[1..].find('\'') {
                Some(end) => val_trimmed[1..1 + end].to_string(),
                None => val_trimmed[1..].to_string(),
            }
        } else {
            // Unquoted value: strip trailing inline `# comment` if preceded by whitespace.
            let mut end = val_trimmed.len();
            let bytes = val_trimmed.as_bytes();
            for i in 0..bytes.len() {
                if bytes[i] == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
                    end = i;
                    break;
                }
            }
            val_trimmed[..end].trim().to_string()
        };

        entries.push((key.to_string(), value));
    }
    entries
}

/// Load key-value pairs from a `.env` file into the process environment without ever
/// overwriting already-exported shell variables. Silently returns `0` if the file is absent.
pub fn load_dotenv_from_path(path: &Path) -> usize {
    let Ok(content) = std::fs::read_to_string(path) else {
        return 0;
    };
    let mut loaded = 0usize;
    for (k, v) in parse_dotenv(&content) {
        if std::env::var_os(&k).is_none() {
            std::env::set_var(&k, &v);
            loaded += 1;
        }
    }
    loaded
}

/// Load `.env` from the current working directory if present (never overrides shell env vars).
pub fn load_dotenv_default() -> usize {
    load_dotenv_from_path(Path::new(".env"))
}

/// Substitute tile & auth placeholders (`{z}/{x}/{y}`, `[z]/[x]/[y]`, `{key}`, `{jscode}`, `{scale}`).
pub fn format_tile_url_template(
    template: &str,
    coord: TileCoord,
    key: Option<&str>,
    security_code: Option<&str>,
    scale: u8,
) -> String {
    let z = coord.z.to_string();
    let x = coord.x.to_string();
    let y = coord.y.to_string();
    let scale_s = scale.max(1).to_string();
    template
        .replace("{z}", &z)
        .replace("{x}", &x)
        .replace("{y}", &y)
        .replace("[z]", &z)
        .replace("[x]", &x)
        .replace("[y]", &y)
        .replace("{key}", key.unwrap_or(""))
        .replace("{jscode}", security_code.unwrap_or(""))
        .replace("{scale}", &scale_s)
}

/// Pluggable basemap provider supporting OpenFreeMap (default) and configuration-driven AMap modes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BasemapProvider {
    /// Default global OpenFreeMap Planet MVT vector basemap (`Crs::Wgs84`).
    OpenFreeMap { template: String, max_zoom: u8 },
    /// Custom authorized MVT `.pbf` URL template decoded via our hand-crafted MVT v2.1 decoder.
    AMapVectorMvt {
        url_template: String,
        key: Option<String>,
        security_code: Option<String>,
        scale: u8,
        max_zoom: u8,
        crs: Crs,
    },
    /// Custom authorized PNG raster tile URL template rendered on the tilted 3D ground plane.
    AMapRasterPng {
        url_template: String,
        key: Option<String>,
        security_code: Option<String>,
        scale: u8,
        max_zoom: u8,
        crs: Crs,
    },
    /// Official AMap Web Service StaticMap (`restapi.amap.com/v3/staticmap`) PNG ground plane.
    AMapStaticMap {
        key: String,
        style: Option<String>,
        scale: u8,
        max_zoom: u8,
        crs: Crs,
    },
}

impl Default for BasemapProvider {
    fn default() -> Self {
        Self::OpenFreeMap {
            template: OPENFREEMAP_FALLBACK_TEMPLATE.to_string(),
            max_zoom: OPENFREEMAP_MAX_ZOOM,
        }
    }
}

impl BasemapProvider {
    pub fn openfreemap(template: String) -> Self {
        Self::OpenFreeMap {
            template,
            max_zoom: OPENFREEMAP_MAX_ZOOM,
        }
    }

    /// Resolve a [`BasemapProvider`] from an arbitrary env lookup closure (pure, test-friendly).
    pub fn from_env_map<F, D>(get: F, discover_openfreemap: D) -> Self
    where
        F: Fn(&str) -> Option<String>,
        D: FnOnce() -> String,
    {
        let non_empty = |name: &str| -> Option<String> {
            get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        let mode = non_empty("AMAP_BASEMAP_MODE")
            .unwrap_or_else(|| "openfreemap".to_string())
            .to_ascii_lowercase();

        let key = non_empty("AMAP_KEY");
        let security_code = non_empty("AMAP_SECURITY_CODE");
        let scale = non_empty("AMAP_BASEMAP_SCALE")
            .and_then(|v| v.parse::<u8>().ok())
            .map(|s| s.clamp(1, 2))
            .unwrap_or(2);
        let custom_max_zoom = non_empty("AMAP_BASEMAP_MAX_ZOOM")
            .and_then(|v| v.parse::<u8>().ok())
            .map(|z| z.clamp(1, 20));
        let custom_crs = non_empty("AMAP_BASEMAP_CRS").and_then(|v| Crs::parse_env(&v));

        match mode.as_str() {
            "mvt" | "amap_mvt" | "vector" => {
                if let Some(url_template) = non_empty("AMAP_BASEMAP_URL") {
                    return Self::AMapVectorMvt {
                        url_template,
                        key,
                        security_code,
                        scale,
                        max_zoom: custom_max_zoom.unwrap_or(DEFAULT_AMAP_MVT_MAX_ZOOM),
                        crs: custom_crs.unwrap_or(Crs::Gcj02),
                    };
                }
                eprintln!(
                    "[amap-mvt] AMAP_BASEMAP_MODE=mvt requires AMAP_BASEMAP_URL; falling back to OpenFreeMap"
                );
            }
            "png" | "raster" | "amap_png" => {
                if let Some(url_template) = non_empty("AMAP_BASEMAP_URL") {
                    return Self::AMapRasterPng {
                        url_template,
                        key,
                        security_code,
                        scale,
                        max_zoom: custom_max_zoom.unwrap_or(DEFAULT_AMAP_PNG_MAX_ZOOM),
                        crs: custom_crs.unwrap_or(Crs::Gcj02),
                    };
                }
                eprintln!(
                    "[amap-mvt] AMAP_BASEMAP_MODE=png requires AMAP_BASEMAP_URL; falling back to OpenFreeMap"
                );
            }
            "staticmap" | "static" | "amap_staticmap" => {
                if let Some(key) = key {
                    return Self::AMapStaticMap {
                        key,
                        style: non_empty("AMAP_STATIC_STYLE"),
                        scale,
                        max_zoom: custom_max_zoom.unwrap_or(DEFAULT_AMAP_STATICMAP_MAX_ZOOM),
                        crs: custom_crs.unwrap_or(Crs::Gcj02),
                    };
                }
                eprintln!(
                    "[amap-mvt] AMAP_BASEMAP_MODE=staticmap requires AMAP_KEY; falling back to OpenFreeMap"
                );
            }
            "openfreemap" | "" => {}
            other => {
                eprintln!(
                    "[amap-mvt] Unknown AMAP_BASEMAP_MODE='{other}'; falling back to OpenFreeMap"
                );
            }
        }

        let template = non_empty("MAP_BASEMAP_URL").unwrap_or_else(discover_openfreemap);
        Self::OpenFreeMap {
            template,
            max_zoom: custom_max_zoom.unwrap_or(OPENFREEMAP_MAX_ZOOM),
        }
    }

    /// Resolve a [`BasemapProvider`] from process environment variables, dynamically discovering
    /// OpenFreeMap's TileJSON URL when in `openfreemap` mode without `MAP_BASEMAP_URL`.
    pub fn from_env_with_discovery() -> Self {
        Self::from_env_map(
            |k| std::env::var(k).ok(),
            || {
                let agent = build_http_agent_with_timeout(std::time::Duration::from_secs(4));
                fetch_openfreemap_tilejson(&agent)
                    .unwrap_or_else(|_| OPENFREEMAP_FALLBACK_TEMPLATE.to_string())
            },
        )
    }

    /// Active scene coordinate reference system derived from this basemap provider.
    pub fn scene_crs(&self) -> Crs {
        match self {
            Self::OpenFreeMap { .. } => Crs::Wgs84,
            Self::AMapVectorMvt { crs, .. }
            | Self::AMapRasterPng { crs, .. }
            | Self::AMapStaticMap { crs, .. } => *crs,
        }
    }

    /// Maximum native tile zoom supported by this provider.
    pub fn max_zoom(&self) -> u8 {
        match self {
            Self::OpenFreeMap { max_zoom, .. }
            | Self::AMapVectorMvt { max_zoom, .. }
            | Self::AMapRasterPng { max_zoom, .. }
            | Self::AMapStaticMap { max_zoom, .. } => *max_zoom,
        }
    }

    pub fn is_vector(&self) -> bool {
        matches!(self, Self::OpenFreeMap { .. } | Self::AMapVectorMvt { .. })
    }

    pub fn is_raster_tiles(&self) -> bool {
        matches!(self, Self::AMapRasterPng { .. })
    }

    pub fn is_staticmap(&self) -> bool {
        matches!(self, Self::AMapStaticMap { .. })
    }

    pub fn short_label(&self) -> &'static str {
        match self {
            Self::OpenFreeMap { .. } => "OpenFreeMap",
            Self::AMapVectorMvt { .. } => "AMap MVT",
            Self::AMapRasterPng { .. } => "AMap PNG",
            Self::AMapStaticMap { .. } => "AMap StaticMap",
        }
    }

    /// Secret-free cache namespace identifying this basemap provider without embedding API keys.
    pub fn cache_namespace(&self) -> String {
        match self {
            Self::OpenFreeMap { template, .. } => format!("ofm:{template}"),
            Self::AMapVectorMvt {
                url_template,
                scale,
                crs,
                ..
            } => format!("amap-mvt:{url_template}:s{scale}:{}", crs.label()),
            Self::AMapRasterPng {
                url_template,
                scale,
                crs,
                ..
            } => format!("amap-png:{url_template}:s{scale}:{}", crs.label()),
            Self::AMapStaticMap {
                style, scale, crs, ..
            } => format!(
                "amap-static:{}:s{scale}:{}",
                style.as_deref().unwrap_or("default"),
                crs.label()
            ),
        }
    }

    /// Build the formatted HTTP tile URL for `coord` (for `OpenFreeMap`, `AMapVectorMvt`, and `AMapRasterPng`).
    pub fn tile_url(&self, coord: TileCoord) -> Option<String> {
        match self {
            Self::OpenFreeMap { template, .. } => {
                Some(format_tile_url_template(template, coord, None, None, 1))
            }
            Self::AMapVectorMvt {
                url_template,
                key,
                security_code,
                scale,
                ..
            }
            | Self::AMapRasterPng {
                url_template,
                key,
                security_code,
                scale,
                ..
            } => Some(format_tile_url_template(
                url_template,
                coord,
                key.as_deref(),
                security_code.as_deref(),
                *scale,
            )),
            Self::AMapStaticMap { .. } => None,
        }
    }

    /// Build the official AMap Web Service v3 StaticMap request URL.
    pub fn staticmap_url(
        &self,
        lon: f64,
        lat: f64,
        zoom: u8,
        width: u32,
        height: u32,
    ) -> Option<String> {
        let Self::AMapStaticMap {
            key, style, scale, ..
        } = self
        else {
            return None;
        };
        let z = zoom.clamp(1, 17);
        let w = width.clamp(64, 1024);
        let h = height.clamp(64, 1024);
        let mut url = format!(
            "{AMAP_STATICMAP_ENDPOINT}?location={lon:.6},{lat:.6}&zoom={z}&size={w}*{h}&scale={scale}&key={key}"
        );
        if let Some(st) = style {
            url.push_str("&style=");
            url.push_str(st);
        }
        Some(url)
    }

    /// Format the HUD status string describing the active basemap provider and CRS alignment state.
    pub fn hud_status_line(&self, overlay_crs: Option<Crs>, use_unicode_arrow: bool) -> String {
        let scene = self.scene_crs();
        let arrow = if use_unicode_arrow { "→" } else { "->" };
        let align_part = match overlay_crs {
            Some(ov) if ov != scene => format!("Overlay: {}{arrow}{}", ov.label(), scene.label()),
            Some(_) | None => format!("Native {}", scene.label()),
        };
        format!(
            "Basemap: {} ({}) | {align_part}",
            self.short_label(),
            scene.label()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        move |k: &str| map.get(k).cloned()
    }

    #[test]
    fn dotenv_parser_handles_comments_exports_and_quotes() {
        let sample = r#"
# Comment line
AMAP_BASEMAP_MODE=png
export AMAP_KEY="my-secret-key"
AMAP_BASEMAP_URL='https://tiles.example.com/{z}/{x}/{y}.png?key={key}&scale={scale}'
AMAP_BASEMAP_CRS=gcj02 # inline comment
EMPTY_LINE_FOLLOWS=
INVALID KEY=skip
"#;
        let parsed = parse_dotenv(sample);
        let map: HashMap<String, String> = parsed.into_iter().collect();
        assert_eq!(
            map.get("AMAP_BASEMAP_MODE").map(String::as_str),
            Some("png")
        );
        assert_eq!(
            map.get("AMAP_KEY").map(String::as_str),
            Some("my-secret-key")
        );
        assert_eq!(
            map.get("AMAP_BASEMAP_URL").map(String::as_str),
            Some("https://tiles.example.com/{z}/{x}/{y}.png?key={key}&scale={scale}")
        );
        assert_eq!(
            map.get("AMAP_BASEMAP_CRS").map(String::as_str),
            Some("gcj02")
        );
        assert_eq!(map.get("EMPTY_LINE_FOLLOWS").map(String::as_str), Some(""));
        assert!(!map.contains_key("INVALID KEY"));
    }

    #[test]
    fn basemap_provider_modes_crs_and_placeholder_substitution() {
        // 1. Default -> OpenFreeMap (WGS-84)
        let p_default = BasemapProvider::from_env_map(env_from(&[]), || {
            "https://tiles.openfreemap.org/planet/test/{z}/{x}/{y}.pbf".to_string()
        });
        assert_eq!(p_default.scene_crs(), Crs::Wgs84);
        assert_eq!(p_default.short_label(), "OpenFreeMap");
        assert_eq!(
            p_default
                .tile_url(TileCoord::new(14, 13492, 6203))
                .as_deref(),
            Some("https://tiles.openfreemap.org/planet/test/14/13492/6203.pbf")
        );
        assert_eq!(
            p_default.hud_status_line(Some(Crs::Gcj02), true),
            "Basemap: OpenFreeMap (WGS-84) | Overlay: GCJ-02→WGS-84"
        );

        // 2. MVT mode with [z]/[x]/[y], {key}, {jscode}, {scale}
        let p_mvt = BasemapProvider::from_env_map(
            env_from(&[
                ("AMAP_BASEMAP_MODE", "mvt"),
                (
                    "AMAP_BASEMAP_URL",
                    "https://tiles.example.com/v1/[z]/[x]/[y].pbf?key={key}&jscode={jscode}&s={scale}",
                ),
                ("AMAP_KEY", "k123"),
                ("AMAP_SECURITY_CODE", "sec456"),
                ("AMAP_BASEMAP_SCALE", "2"),
            ]),
            || unreachable!(),
        );
        assert_eq!(p_mvt.scene_crs(), Crs::Gcj02);
        assert!(p_mvt.is_vector());
        assert_eq!(
            p_mvt.tile_url(TileCoord::new(15, 26985, 12406)).as_deref(),
            Some("https://tiles.example.com/v1/15/26985/12406.pbf?key=k123&jscode=sec456&s=2")
        );
        assert_eq!(
            p_mvt.hud_status_line(Some(Crs::Gcj02), true),
            "Basemap: AMap MVT (GCJ-02) | Native GCJ-02"
        );

        // 3. PNG mode with explicit wgs84 CRS override
        let p_png = BasemapProvider::from_env_map(
            env_from(&[
                ("AMAP_BASEMAP_MODE", "png"),
                (
                    "AMAP_BASEMAP_URL",
                    "https://tiles.example.com/r/{z}/{x}/{y}.png?key={key}&scale={scale}",
                ),
                ("AMAP_KEY", "k999"),
                ("AMAP_BASEMAP_CRS", "wgs84"),
            ]),
            || unreachable!(),
        );
        assert_eq!(p_png.scene_crs(), Crs::Wgs84);
        assert!(p_png.is_raster_tiles());
        assert_eq!(
            p_png.tile_url(TileCoord::new(16, 100, 200)).as_deref(),
            Some("https://tiles.example.com/r/16/100/200.png?key=k999&scale=2")
        );

        // 4. StaticMap mode
        let p_static = BasemapProvider::from_env_map(
            env_from(&[
                ("AMAP_BASEMAP_MODE", "staticmap"),
                ("AMAP_KEY", "company_key"),
                ("AMAP_STATIC_STYLE", "dark"),
            ]),
            || unreachable!(),
        );
        assert_eq!(p_static.scene_crs(), Crs::Gcj02);
        assert!(p_static.is_staticmap());
        assert_eq!(
            p_static
                .staticmap_url(116.468662, 39.986784, 16, 800, 600)
                .as_deref(),
            Some(
                "https://restapi.amap.com/v3/staticmap?location=116.468662,39.986784&zoom=16&size=800*600&scale=2&key=company_key&style=dark"
            )
        );
    }

    #[test]
    fn synthetic_png_decodes_cleanly_to_rgba_and_mirui_texture() {
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 4, 4);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let mut rgb = Vec::with_capacity(4 * 4 * 3);
            for y in 0..4u8 {
                for x in 0..4u8 {
                    rgb.extend_from_slice(&[x * 60, y * 60, 200]);
                }
            }
            writer.write_image_data(&rgb).unwrap();
        }
        let decoded = decode_png_rgba(&png_bytes).expect("synthetic RGB PNG should decode");
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 4);
        assert_eq!(decoded.rgba.len(), 4 * 4 * 4);
        assert_eq!(&decoded.rgba[0..4], &[0, 0, 200, 255]);
        let tex = decoded
            .as_mirui_texture()
            .expect("mirui Texture should build");
        assert!(
            !tex.transient,
            "cached raster texture should opt into GPU upload caching"
        );
    }
}
