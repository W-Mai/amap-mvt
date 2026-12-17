//! Safe macOS CJK system font loader and dynamic glyph-atlas `FontProvider` for `mirui 0.62.0`.
//!
//! Uses `fontdue` to rasterize TTF/TTC glyphs into an 8-bit alpha coverage atlas compatible with
//! both `mirui`'s `wgpu` GPU renderer and headless `FramebufSurface`. Falls back gracefully to
//! `mirui`'s built-in ASCII MIRX font if no CJK system font can be loaded cleanly.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::Arc;

use mirui::render::font::{
    Font, FontFaceId, FontManager, FontMetrics, FontProvider, FontSurfaceId, FontToken, GlyphId,
    GlyphSurface, RasterGlyph,
};
use mirui::types::Fixed;
use mirx::font::FontRepresentation;
use mirx::image::{Region, SampleLayout};
use mirx::types::ByteAlignment;
use textflow::shaping::{FlowPoint, PositionedGlyph, TextRange};

/// Atlas rasterization size in pixels (scaled smoothly to any requested logical size by mirui).
const DESIGN_PPEM: u16 = 28;
const ATLAS_WIDTH: u32 = 1024;
const ATLAS_HEIGHT: u32 = 1024;
const ATLAS_PAD: u32 = 2;

const MACOS_CJK_FONT_CANDIDATES: &[(&str, &str)] = &[
    (
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "Arial Unicode",
    ),
    (
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "Hiragino Sans GB",
    ),
    ("/System/Library/Fonts/PingFang.ttc", "PingFang SC"),
    ("/System/Library/Fonts/STHeiti Medium.ttc", "STHeiti"),
    ("/System/Library/Fonts/STHeiti Light.ttc", "STHeiti Light"),
];

/// Pre-seeded UI & cartographic characters so toolbar buttons, HUD, and common labels render immediately.
const INITIAL_GLYPH_SEED: &str = " !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abcdefghijklmnopqrstuvwxyz{|}~°·±—–…→↔望京杭州陆家嘴地球北京上海中国朝阳区西湖黄浦江市省街道大桥公园水库机场铁路高速地铁河湖海山南西北东";

#[derive(Clone, Copy, Debug)]
struct CachedGlyph {
    advance_px: f32,
    xmin: i32,
    ymin: i32,
    width: u32,
    height: u32,
    atlas_x: u32,
    atlas_y: u32,
}

#[derive(Clone)]
struct AtlasSnapshot {
    pixels: Arc<Vec<u8>>,
    width: u32,
    height: u32,
    revision: u64,
    char_to_gid: Arc<HashMap<char, GlyphId>>,
    glyphs: Arc<HashMap<u16, CachedGlyph>>,
    ascender_px: f32,
    descender_px: f32,
    line_height_px: f32,
}

struct SystemFontProvider {
    face_id: FontFaceId,
    surface_id: FontSurfaceId,
    snapshot: AtlasSnapshot,
}

impl FontProvider for SystemFontProvider {
    fn face_id(&self) -> FontFaceId {
        self.face_id
    }

    fn revision(&self) -> u64 {
        self.snapshot.revision
    }

    fn map_char(&self, ch: char) -> Option<GlyphId> {
        self.snapshot.char_to_gid.get(&ch).copied()
    }

    fn glyph_advance(&self, glyph: GlyphId, ppem: u16) -> Option<Fixed> {
        let entry = self.snapshot.glyphs.get(&glyph.value())?;
        let scale = f32::from(ppem.max(1)) / f32::from(DESIGN_PPEM);
        Some(Fixed::from_f32(entry.advance_px * scale))
    }

    fn raster(
        &self,
        glyph: GlyphId,
        layout_ppem: u16,
        _output_ppem: u16,
    ) -> Option<RasterGlyph<'_>> {
        let entry = self.snapshot.glyphs.get(&glyph.value())?;
        let surface = GlyphSurface::new(
            self.snapshot.pixels.as_slice(),
            self.snapshot.width,
            self.snapshot.height,
            self.snapshot.width,
            SampleLayout::A8,
            ByteAlignment::ONE,
            self.surface_id,
        )
        .ok()?;
        let region = if entry.width > 0 && entry.height > 0 {
            Region::new(entry.atlas_x, entry.atlas_y, entry.width, entry.height).ok()
        } else {
            None
        };
        let representation = FontRepresentation::coverage(
            8,
            DESIGN_PPEM,
            self.snapshot.width * self.snapshot.height,
        )
        .ok()?;
        let scale = f32::from(layout_ppem.max(1)) / f32::from(DESIGN_PPEM);
        let offset_x = Fixed::from_f32(entry.xmin as f32 * scale);
        // mirui places glyph top at baseline - offset_y; fontdue ymin is bottom relative to baseline (+up).
        let offset_y = Fixed::from_f32((entry.ymin + entry.height as i32) as f32 * scale);
        Some(RasterGlyph {
            surface,
            region,
            offset_x,
            offset_y,
            representation,
        })
    }

    fn metrics(&self, ppem: u16) -> FontMetrics {
        let scale = f32::from(ppem.max(1)) / f32::from(DESIGN_PPEM);
        FontMetrics {
            ascender: Fixed::from_f32(self.snapshot.ascender_px * scale),
            descender: Fixed::from_f32(self.snapshot.descender_px * scale),
            line_height: Fixed::from_f32(self.snapshot.line_height_px * scale),
        }
    }

    fn notdef_glyph(&self) -> Option<GlyphId> {
        self.snapshot.char_to_gid.get(&'?').copied()
    }
}

/// Manages optional macOS CJK font loading, safe dynamic glyph-atlas packing, and `mirui::render::font::Font` snapshots.
pub struct CjkFontAtlas {
    fontdue_font: Option<fontdue::Font>,
    family_name: String,
    face_id: FontFaceId,
    surface_id: FontSurfaceId,
    pixels: Vec<u8>,
    cursor_x: u32,
    cursor_y: u32,
    row_height: u32,
    revision: u64,
    next_gid: u16,
    char_to_gid: HashMap<char, GlyphId>,
    glyphs: HashMap<u16, CachedGlyph>,
    ascender_px: f32,
    descender_px: f32,
    line_height_px: f32,
    cached_snapshot: Option<AtlasSnapshot>,
}

impl CjkFontAtlas {
    /// Attempt to load a supported macOS CJK font safely with zero panics.
    /// Falls back cleanly to `None` (using `mirui`'s embedded ASCII font) if unavailable.
    pub fn try_load_system() -> Self {
        for &(path, family) in MACOS_CJK_FONT_CANDIDATES {
            if let Ok(bytes) = fs::read(path) {
                let parsed = catch_unwind(AssertUnwindSafe(|| {
                    let settings = fontdue::FontSettings {
                        collection_index: 0,
                        scale: f32::from(DESIGN_PPEM),
                        ..fontdue::FontSettings::default()
                    };
                    let font = fontdue::Font::from_bytes(bytes, settings).ok()?;
                    // Verify both ASCII and CJK glyphs actually exist and rasterize cleanly.
                    if font.lookup_glyph_index('A') == 0 || font.lookup_glyph_index('京') == 0 {
                        return None;
                    }
                    let (m, bmp) = font.rasterize('京', f32::from(DESIGN_PPEM));
                    if m.width == 0 || m.height == 0 || bmp.is_empty() {
                        return None;
                    }
                    Some(font)
                }));
                if let Ok(Some(font)) = parsed {
                    let mut atlas = Self::from_fontdue(font, family);
                    atlas.ensure_text(INITIAL_GLYPH_SEED);
                    return atlas;
                }
            }
        }
        Self::fallback_only()
    }

    /// Create a fallback-only instance (uses `mirui`'s embedded ASCII MIRX font).
    pub fn fallback_only() -> Self {
        Self {
            fontdue_font: None,
            family_name: "default".to_string(),
            face_id: FontFaceId::new(0x9a01_0001),
            surface_id: FontSurfaceId::new(0x9a01_0001),
            pixels: Vec::new(),
            cursor_x: ATLAS_PAD,
            cursor_y: ATLAS_PAD,
            row_height: 0,
            revision: 1,
            next_gid: 1,
            char_to_gid: HashMap::new(),
            glyphs: HashMap::new(),
            ascender_px: 22.0,
            descender_px: -6.0,
            line_height_px: 30.0,
            cached_snapshot: None,
        }
    }

    fn from_fontdue(font: fontdue::Font, family: &str) -> Self {
        let lm = font.horizontal_line_metrics(f32::from(DESIGN_PPEM));
        let ascender_px = lm
            .map(|m| m.ascent)
            .unwrap_or(f32::from(DESIGN_PPEM) * 0.82);
        let descender_px = lm
            .map(|m| m.descent)
            .unwrap_or(-f32::from(DESIGN_PPEM) * 0.18);
        let line_height_px = lm
            .map(|m| m.new_line_size.max(ascender_px - descender_px))
            .unwrap_or(f32::from(DESIGN_PPEM) * 1.15);

        Self {
            fontdue_font: Some(font),
            family_name: family.to_string(),
            face_id: FontFaceId::new(0xC0DE_2026_0001),
            surface_id: FontSurfaceId::new(0xC0DE_2026_0001),
            pixels: vec![0u8; (ATLAS_WIDTH * ATLAS_HEIGHT) as usize],
            cursor_x: ATLAS_PAD,
            cursor_y: ATLAS_PAD,
            row_height: 0,
            revision: 1,
            next_gid: 1,
            char_to_gid: HashMap::new(),
            glyphs: HashMap::new(),
            ascender_px,
            descender_px,
            line_height_px,
            cached_snapshot: None,
        }
    }

    /// Returns `true` if a valid macOS CJK font was loaded cleanly.
    pub fn has_cjk(&self) -> bool {
        self.fontdue_font.is_some()
    }

    pub fn family_name(&self) -> &str {
        &self.family_name
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Ensure all characters in `text` are rasterized in the coverage atlas.
    /// Returns `true` if at least one new glyph was added.
    pub fn ensure_text(&mut self, text: &str) -> bool {
        let Some(font) = self.fontdue_font.as_ref() else {
            return false;
        };
        let mut added = false;
        for ch in text.chars() {
            if ch.is_control() || self.char_to_gid.contains_key(&ch) {
                continue;
            }
            if self.next_gid == u16::MAX {
                break;
            }
            let glyph_idx = font.lookup_glyph_index(ch);
            if glyph_idx == 0 && !ch.is_whitespace() {
                continue;
            }
            let (metrics, bitmap) = font.rasterize(ch, f32::from(DESIGN_PPEM));
            let gw = metrics.width as u32;
            let gh = metrics.height as u32;

            let (atlas_x, atlas_y) = if gw > 0 && gh > 0 {
                if self.cursor_x + gw + ATLAS_PAD > ATLAS_WIDTH {
                    self.cursor_x = ATLAS_PAD;
                    self.cursor_y += self.row_height + ATLAS_PAD;
                    self.row_height = 0;
                }
                if self.cursor_y + gh + ATLAS_PAD > ATLAS_HEIGHT {
                    // Atlas full; keep previously rasterized glyphs valid without panicking.
                    break;
                }
                let ax = self.cursor_x;
                let ay = self.cursor_y;
                for row in 0..gh {
                    let src_start = (row * gw) as usize;
                    let dst_start = ((ay + row) * ATLAS_WIDTH + ax) as usize;
                    self.pixels[dst_start..dst_start + gw as usize]
                        .copy_from_slice(&bitmap[src_start..src_start + gw as usize]);
                }
                self.cursor_x += gw + ATLAS_PAD;
                self.row_height = self.row_height.max(gh);
                (ax, ay)
            } else {
                (0, 0)
            };

            let gid = GlyphId::new(self.next_gid);
            self.next_gid = self.next_gid.saturating_add(1);
            self.char_to_gid.insert(ch, gid);
            self.glyphs.insert(
                gid.value(),
                CachedGlyph {
                    advance_px: metrics.advance_width,
                    xmin: metrics.xmin,
                    ymin: metrics.ymin,
                    width: gw,
                    height: gh,
                    atlas_x,
                    atlas_y,
                },
            );
            added = true;
        }
        if added {
            self.revision = self.revision.wrapping_add(1);
            self.cached_snapshot = None;
        }
        added
    }

    fn snapshot(&mut self) -> Option<AtlasSnapshot> {
        self.fontdue_font.as_ref()?;
        if let Some(snap) = &self.cached_snapshot {
            return Some(snap.clone());
        }
        let snap = AtlasSnapshot {
            pixels: Arc::new(self.pixels.clone()),
            width: ATLAS_WIDTH,
            height: ATLAS_HEIGHT,
            revision: self.revision,
            char_to_gid: Arc::new(self.char_to_gid.clone()),
            glyphs: Arc::new(self.glyphs.clone()),
            ascender_px: self.ascender_px,
            descender_px: self.descender_px,
            line_height_px: self.line_height_px,
        };
        self.cached_snapshot = Some(snap.clone());
        Some(snap)
    }

    /// Build a `mirui::render::font::Font` at logical size `size_px` backed by the cached
    /// `Arc`-shared glyph atlas snapshot (zero pixel buffer copies on cache hit).
    pub fn build_mirui_font(&mut self, size_px: u16) -> Font {
        let size = size_px.max(8);
        let Some(snapshot) = self.snapshot() else {
            return Font {
                size,
                ..Font::default()
            };
        };
        let provider = SystemFontProvider {
            face_id: self.face_id,
            surface_id: self.surface_id,
            snapshot,
        };
        Font {
            family: Cow::Owned(self.family_name.clone()),
            size,
            provider: Rc::new(provider),
        }
    }

    /// Install or refresh this atlas in `mirui`'s `FontManager` so all UI widgets (`Text`, `Button`)
    /// render CJK labels cleanly.
    pub fn install_into_manager(&mut self, manager: &FontManager) {
        if !self.has_cjk() {
            return;
        }
        let default_font = self.build_mirui_font(14);
        let heading_font = self.build_mirui_font(16);
        let mono_font = self.build_mirui_font(12);
        manager.set_fallback(default_font.clone());
        manager.add_static(FontToken::Default, default_font);
        manager.add_static(FontToken::Heading, heading_font);
        manager.add_static(FontToken::Mono, mono_font);
    }

    /// Build a fresh `FontManager` pre-configured with the loaded CJK font (or default fallback).
    pub fn create_font_manager(&mut self) -> FontManager {
        let fallback = self.build_mirui_font(14);
        let manager = FontManager::new(mirui::core::cache::MaxSize::Unbound, fallback.clone());
        if self.has_cjk() {
            self.install_into_manager(&manager);
        }
        manager
    }
}

/// Shape a single-line map label into `PositionedGlyph`s compatible with `DrawCommand::GlyphRun`.
/// Returns `(glyphs, width_px, height_px)`.
pub fn shape_map_label(font: &Font, text: &str) -> (Vec<PositionedGlyph>, f64, f64) {
    let size = font.size.max(8);
    let metrics = font.metrics(size);
    let mut glyphs = Vec::with_capacity(text.chars().count());
    let mut pen_x: i32 = 0; // 24.8 textflow subpixels (1px = 256)

    for (byte_idx, ch) in text.char_indices() {
        let Some(gid) = font.map_char(ch) else {
            continue;
        };
        let adv = font
            .glyph_advance(gid, size)
            .unwrap_or_else(|| Fixed::from_f32(f32::from(size) * 0.6));
        // Convert mirui Fixed (16.16) to textflow 24.8 (shift right by 8, or multiply float by 256).
        let adv_tf = (adv.to_f32() * 256.0).round() as i32;
        let mut pg = PositionedGlyph::new(gid, FlowPoint { x: pen_x, y: 0 });
        pg.cluster = TextRange::new(byte_idx as u32, (byte_idx + ch.len_utf8()) as u32);
        pg.advance = FlowPoint { x: adv_tf, y: 0 };
        glyphs.push(pg);
        pen_x = pen_x.saturating_add(adv_tf);
    }

    let width_px = f64::from(pen_x) / 256.0;
    let height_px = f64::from(metrics.line_height.to_f32().max(f32::from(size)));
    (glyphs, width_px, height_px)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_cjk_font_loads_safely_without_panic() {
        let mut atlas = CjkFontAtlas::try_load_system();
        // On macOS CI/dev machines, at least one system CJK font is available; even if not,
        // fallback must still produce a valid mirui Font cleanly.
        atlas.ensure_text("望京3D 杭州MVT 陆家嘴3D 地球3D");
        let font = atlas.build_mirui_font(14);
        let (glyphs, w, h) = shape_map_label(&font, "Beijing 123");
        assert!(!glyphs.is_empty());
        assert!(w > 10.0 && h >= 8.0);
        if atlas.has_cjk() {
            let (cjk_glyphs, cw, _) = shape_map_label(&font, "望京3D");
            assert_eq!(cjk_glyphs.len(), 4);
            assert!(cw > 20.0);
        }
    }
}
