//! `mirui 0.61.2` true 3D multi-layer vector map view with compiled scene display-list caching,
//! interactive pan/orbit/zoom/pick/keyboard plugin, reactive HUD, and compact controls toolbar
//! (`WgpuSurface` + `WgpuRendererFactory`).

use std::sync::{Arc, Mutex};
use std::time::Instant;

use mirui::app::plugin::Plugin;
use mirui::ecs::World;
use mirui::input::event::input::PhysicalKey;
use mirui::prelude::*;
use mirui::render::font::FontManager;
use mirui::surface::InputEvent;
use mirui::ui::widgets::{Button, ButtonSize, ParagraphStyle, Text};
use mirui::ui::{ComputedRect, IgnoreHitTest};

use crate::extrude::ProjectedBuilding;
use crate::font::CjkFontAtlas;
use crate::geo::{Crs, MapPreset, MapViewport, ProjectionMode, TileCoord};
use crate::hit_test::{HitFeature, hit_test_3d_resolved, hit_test_resolved_tiles};
use crate::mvt::Tile;
use crate::provider::BasemapProvider;
use crate::scene::{
    CompiledScene, SceneCacheKey, compile_globe_3d_scene, compile_perspective_3d_scene,
    replay_base_scene, replay_highlight_overlay,
};
use crate::style::{MapTheme, pick_feature_label};
use crate::tiles::{
    AMAP_HANGZHOU_MAX_ZOOM, AMAP_WANGJING_MAX_ZOOM, ConvertedTile, DEFAULT_RASTER_LRU_CAPACITY,
    DEFAULT_VECTOR_LRU_CAPACITY, MapSourcesConfig, OPENFREEMAP_MAX_ZOOM, RasterTileManager,
    StaticMapManager, TileManager, TileSource,
};

/// Which AMap GeoHUB dataset overlay is currently paired with the active preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActiveOverlay {
    Wangjing3D,
    Hangzhou2D,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    None,
    Pan,
    Orbit,
}

/// Interactive map runtime state shared between the custom `mirui` view, input plugin, and toolbar.
pub struct MapRuntime {
    pub viewport: MapViewport,
    pub theme: MapTheme,
    pub active_preset: MapPreset,
    pub active_overlay: ActiveOverlay,
    /// Active basemap provider (`OpenFreeMap`, `AMapVectorMvt`, `AMapRasterPng`, or `AMapStaticMap`).
    pub basemap_provider: BasemapProvider,
    /// Vector basemap tile manager (`OpenFreeMap` or custom `AMapVectorMvt`).
    pub basemap_tiles: TileManager,
    /// PNG raster basemap tile manager (`AMapRasterPng`).
    pub raster_tiles: RasterTileManager,
    /// Debounced StaticMap PNG manager (`AMapStaticMap`).
    pub static_map: StaticMapManager,
    /// AMap Beijing Wangjing 3D Polyhedron tile manager (native `Crs::Gcj02` -> cached `scene_crs`).
    pub wangjing_tiles: TileManager,
    /// AMap Hangzhou (or custom `AMAP_MVT_ID`) tile manager (native `Crs::Gcj02` -> cached `scene_crs`).
    pub tiles: TileManager,
    /// Dynamically updated macOS CJK font atlas (or embedded fallback).
    pub font_atlas: CjkFontAtlas,
    /// `true` in live runtime when no `AMAP_MVT_KEY`/`AMAP_KEY` was configured (skips AMap GeoHUB requests).
    pub amap_key_missing: bool,
    pub show_basemap: bool,
    pub show_buildings: bool,
    pub show_amap_overlay: bool,
    /// When `false` (default), suppresses overlapping OpenFreeMap grey 3D buildings while AMap Wangjing 3D is active.
    pub show_dual_3d: bool,
    pub show_grid: bool,
    pub hovered: Option<HitFeature>,
    pub selected: Option<HitFeature>,
    pub pointer_pos: Option<(f64, f64)>,
    pub dragging: bool,
    drag_mode: DragMode,
    drag_moved: bool,
    pub last_drag_pos: Option<(f64, f64)>,
    pub shift_down: bool,
    pub visible_basemap_tiles: Vec<TileCoord>,
    pub visible_tiles: Vec<TileCoord>,
    pub rendered_features: usize,
    pub rendered_buildings: usize,
    /// Latest back-to-front projected 3D buildings (kept in sync with `compiled_scene`).
    pub projected_buildings: Vec<ProjectedBuilding>,
    /// Cached compiled scene display list + spatial building hit-test index + shaped labels.
    pub compiled_scene: Option<Arc<CompiledScene>>,
    /// Number of full scene compilations performed (camera/tile/theme/toggle changes).
    pub scene_build_count: u64,
    /// Number of frames served directly from `compiled_scene` (e.g. hover/selection changes).
    pub scene_cache_hits: u64,
    last_hover_query: Option<(i32, i32, u64)>,
    viewport_dirty: bool,
    pub fps: f64,
    last_frame_instant: Option<Instant>,
    pub font_revision_synced: u64,
    pub dirty: bool,
}

impl MapRuntime {
    /// Construct the live multi-source 3D map runtime starting at **望京3D**.
    pub fn new(width: f64, height: f64, config: MapSourcesConfig) -> Self {
        let basemap_provider = config.basemap_provider.clone();
        let scene_crs = basemap_provider.scene_crs();
        let disk_cache = Arc::clone(&config.disk_cache);
        let viewport =
            MapViewport::from_preset_in_crs(MapPreset::Wangjing3D, scene_crs, width, height);

        let basemap_tiles = if basemap_provider.is_vector() {
            TileManager::from_vector_provider_with_cache(
                &basemap_provider,
                config.defer_openfreemap_discovery,
                Arc::clone(&disk_cache),
            )
        } else {
            TileManager::offline_with_crs(basemap_provider.max_zoom(), scene_crs, scene_crs)
        };
        let raster_tiles = if basemap_provider.is_raster_tiles() {
            RasterTileManager::from_provider_with_cache(
                &basemap_provider,
                Arc::clone(&disk_cache),
                DEFAULT_RASTER_LRU_CAPACITY,
            )
        } else {
            RasterTileManager::offline(basemap_provider.max_zoom())
        };
        let static_map = if basemap_provider.is_staticmap() {
            StaticMapManager::from_provider_with_cache(&basemap_provider, Arc::clone(&disk_cache))
        } else {
            StaticMapManager::offline()
        };

        let amap_key_missing = !config.has_amap_key();
        let wangjing_tiles = if let Some(wj_cfg) = config.wangjing_config() {
            TileManager::with_source_crs_and_cache(
                TileSource::Amap(wj_cfg),
                AMAP_WANGJING_MAX_ZOOM,
                4,
                "amap-wangjing",
                Crs::Gcj02,
                scene_crs,
                Arc::clone(&disk_cache),
                DEFAULT_VECTOR_LRU_CAPACITY,
            )
        } else {
            TileManager::offline_with_crs(AMAP_WANGJING_MAX_ZOOM, Crs::Gcj02, scene_crs)
        };
        let tiles = if let Some(hz_cfg) = config.hangzhou_config() {
            TileManager::with_source_crs_and_cache(
                TileSource::Amap(hz_cfg),
                AMAP_HANGZHOU_MAX_ZOOM,
                4,
                "amap-hangzhou",
                Crs::Gcj02,
                scene_crs,
                disk_cache,
                DEFAULT_VECTOR_LRU_CAPACITY,
            )
        } else {
            TileManager::offline_with_crs(AMAP_HANGZHOU_MAX_ZOOM, Crs::Gcj02, scene_crs)
        };
        let font_atlas = CjkFontAtlas::try_load_system();

        let mut rt = Self {
            viewport,
            theme: MapTheme::Light,
            active_preset: MapPreset::Wangjing3D,
            active_overlay: ActiveOverlay::Wangjing3D,
            basemap_provider,
            basemap_tiles,
            raster_tiles,
            static_map,
            wangjing_tiles,
            tiles,
            font_atlas,
            amap_key_missing,
            show_basemap: true,
            show_buildings: true,
            show_amap_overlay: true,
            show_dual_3d: false,
            show_grid: false,
            hovered: None,
            selected: None,
            pointer_pos: None,
            dragging: false,
            drag_mode: DragMode::None,
            drag_moved: false,
            last_drag_pos: None,
            shift_down: false,
            visible_basemap_tiles: Vec::new(),
            visible_tiles: Vec::new(),
            rendered_features: 0,
            rendered_buildings: 0,
            projected_buildings: Vec::new(),
            compiled_scene: None,
            scene_build_count: 0,
            scene_cache_hits: 0,
            last_hover_query: None,
            viewport_dirty: false,
            fps: 60.0,
            last_frame_instant: None,
            font_revision_synced: 0,
            dirty: true,
        };
        rt.refresh_visible();
        rt
    }

    /// Construct a deterministic offline runtime at Hangzhou 2D (preserves existing render tests).
    pub fn offline(width: f64, height: f64) -> Self {
        let basemap_provider = BasemapProvider::default();
        let scene_crs = basemap_provider.scene_crs();
        let mut viewport = MapViewport::new(width, height);
        viewport.reset_in_crs(scene_crs);
        let mut rt = Self {
            viewport,
            theme: MapTheme::Dark,
            active_preset: MapPreset::HangzhouMvt,
            active_overlay: ActiveOverlay::Hangzhou2D,
            basemap_provider,
            basemap_tiles: TileManager::offline_with_crs(
                OPENFREEMAP_MAX_ZOOM,
                scene_crs,
                scene_crs,
            ),
            raster_tiles: RasterTileManager::offline(OPENFREEMAP_MAX_ZOOM),
            static_map: StaticMapManager::offline(),
            wangjing_tiles: TileManager::offline_with_crs(
                AMAP_WANGJING_MAX_ZOOM,
                Crs::Gcj02,
                scene_crs,
            ),
            tiles: TileManager::offline_with_crs(AMAP_HANGZHOU_MAX_ZOOM, Crs::Gcj02, scene_crs),
            font_atlas: CjkFontAtlas::try_load_system(),
            amap_key_missing: false,
            show_basemap: true,
            show_buildings: true,
            show_amap_overlay: true,
            show_dual_3d: false,
            show_grid: false,
            hovered: None,
            selected: None,
            pointer_pos: None,
            dragging: false,
            drag_mode: DragMode::None,
            drag_moved: false,
            last_drag_pos: None,
            shift_down: false,
            visible_basemap_tiles: Vec::new(),
            visible_tiles: Vec::new(),
            rendered_features: 0,
            rendered_buildings: 0,
            projected_buildings: Vec::new(),
            compiled_scene: None,
            scene_build_count: 0,
            scene_cache_hits: 0,
            last_hover_query: None,
            viewport_dirty: false,
            fps: 60.0,
            last_frame_instant: None,
            font_revision_synced: 0,
            dirty: true,
        };
        rt.refresh_visible();
        rt
    }

    /// Construct an offline runtime initialized to a specific preset (ideal for headless 3D/Globe smoke tests).
    pub fn offline_preset(preset: MapPreset, width: f64, height: f64) -> Self {
        Self::offline_with_provider(BasemapProvider::default(), preset, width, height)
    }

    /// Construct an offline runtime for a specific [`BasemapProvider`] and [`MapPreset`] (e.g. PNG/StaticMap tests).
    pub fn offline_with_provider(
        basemap_provider: BasemapProvider,
        preset: MapPreset,
        width: f64,
        height: f64,
    ) -> Self {
        let scene_crs = basemap_provider.scene_crs();
        let max_z = basemap_provider.max_zoom();
        let viewport = MapViewport::from_preset_in_crs(preset, scene_crs, width, height);
        let active_overlay = match preset {
            MapPreset::Wangjing3D => ActiveOverlay::Wangjing3D,
            MapPreset::HangzhouMvt => ActiveOverlay::Hangzhou2D,
            MapPreset::Lujiazui3D | MapPreset::Globe3D => ActiveOverlay::None,
        };
        let mut rt = Self {
            viewport,
            theme: MapTheme::Light,
            active_preset: preset,
            active_overlay,
            basemap_provider,
            basemap_tiles: TileManager::offline_with_crs(max_z, scene_crs, scene_crs),
            raster_tiles: RasterTileManager::offline(max_z),
            static_map: StaticMapManager::offline(),
            wangjing_tiles: TileManager::offline_with_crs(
                AMAP_WANGJING_MAX_ZOOM,
                Crs::Gcj02,
                scene_crs,
            ),
            tiles: TileManager::offline_with_crs(AMAP_HANGZHOU_MAX_ZOOM, Crs::Gcj02, scene_crs),
            font_atlas: CjkFontAtlas::try_load_system(),
            amap_key_missing: false,
            show_basemap: true,
            show_buildings: true,
            show_amap_overlay: true,
            show_dual_3d: false,
            show_grid: false,
            hovered: None,
            selected: None,
            pointer_pos: None,
            dragging: false,
            drag_mode: DragMode::None,
            drag_moved: false,
            last_drag_pos: None,
            shift_down: false,
            visible_basemap_tiles: Vec::new(),
            visible_tiles: Vec::new(),
            rendered_features: 0,
            rendered_buildings: 0,
            projected_buildings: Vec::new(),
            compiled_scene: None,
            scene_build_count: 0,
            scene_cache_hits: 0,
            last_hover_query: None,
            viewport_dirty: false,
            fps: 60.0,
            last_frame_instant: None,
            font_revision_synced: 0,
            dirty: true,
        };
        rt.refresh_visible();
        rt
    }

    pub fn scene_crs(&self) -> Crs {
        self.basemap_provider.scene_crs()
    }

    pub fn active_overlay_crs(&self) -> Option<Crs> {
        if self.show_amap_overlay
            && !self.amap_key_missing
            && self.viewport.projection == ProjectionMode::Perspective3D
            && matches!(
                self.active_overlay,
                ActiveOverlay::Wangjing3D | ActiveOverlay::Hangzhou2D
            )
        {
            Some(Crs::Gcj02)
        } else {
            None
        }
    }

    /// Build the [`SceneCacheKey`] representing the current renderable geometry state.
    pub fn scene_cache_key(&self, rect: Rect) -> SceneCacheKey {
        SceneCacheKey::new(
            &self.viewport,
            self.basemap_tiles.revision(),
            self.raster_tiles.revision(),
            self.static_map.revision(),
            self.wangjing_tiles.revision(),
            self.tiles.revision(),
            self.font_atlas.revision(),
            self.theme,
            self.active_overlay,
            self.show_basemap,
            self.show_buildings,
            self.show_amap_overlay,
            self.show_dual_3d,
            self.show_grid,
            self.dragging,
            rect,
        )
    }

    /// Returns `true` if the compiled base map geometry needs a rebuild (camera, tiles, font,
    /// theme, or layer toggles changed). Hover/selection-only updates return `false` so the
    /// offscreen-cached GPU base map texture is reused directly!
    pub fn base_scene_needs_rebuild(&self) -> bool {
        let Some(scene) = &self.compiled_scene else {
            return true;
        };
        let probe_rect = Rect::new(
            Fixed::from_f32(f32::from_bits(scene.key.rect_x_bits)),
            Fixed::from_f32(f32::from_bits(scene.key.rect_y_bits)),
            Fixed::ZERO,
            Fixed::ZERO,
        );
        scene.key != self.scene_cache_key(probe_rect)
    }

    /// Switch to one of the four built-in city / view presets (automatically converting landmark center to `scene_crs`).
    pub fn apply_preset(&mut self, preset: MapPreset) {
        self.active_preset = preset;
        let scene_crs = self.scene_crs();
        self.viewport.apply_preset_in_crs(preset, scene_crs);
        self.active_overlay = match preset {
            MapPreset::Wangjing3D => ActiveOverlay::Wangjing3D,
            MapPreset::HangzhouMvt => ActiveOverlay::Hangzhou2D,
            MapPreset::Lujiazui3D | MapPreset::Globe3D => ActiveOverlay::None,
        };
        self.hovered = None;
        self.selected = None;
        self.projected_buildings.clear();
        self.compiled_scene = None;
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    /// Collect label glyphs from a newly decoded tile so Chinese place names rasterize cleanly.
    pub fn ingest_tile_glyphs(&mut self, tile: &Tile) {
        if !self.font_atlas.has_cjk() {
            return;
        }
        let has_cjk = true;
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
                    if let Some(name) = pick_feature_label(feat, has_cjk) {
                        self.font_atlas.ensure_text(&name);
                    }
                }
            }
        }
    }

    /// Fast-path glyph ingestion using label texts pre-extracted on the background tile worker thread.
    pub fn ingest_converted_glyphs(&mut self, converted: &ConvertedTile) {
        if !self.font_atlas.has_cjk() {
            return;
        }
        for name in &converted.label_texts {
            self.font_atlas.ensure_text(name);
        }
    }

    pub fn refresh_visible(&mut self) {
        self.viewport_dirty = false;
        let scene_crs = self.scene_crs();
        self.visible_basemap_tiles = self
            .viewport
            .visible_tiles_capped(self.basemap_provider.max_zoom(), 42);

        let overlay_max_z = match self.active_overlay {
            ActiveOverlay::Wangjing3D => AMAP_WANGJING_MAX_ZOOM,
            ActiveOverlay::Hangzhou2D => AMAP_HANGZHOU_MAX_ZOOM,
            ActiveOverlay::None => AMAP_HANGZHOU_MAX_ZOOM,
        };
        // Transform camera frustum into native AMap GCJ-02 (with edge padding) so the ~543 m
        // datum shift never drops western/southern border tiles.
        self.visible_tiles = self
            .viewport
            .visible_tiles_for_crs(scene_crs, Crs::Gcj02, overlay_max_z, 36);

        if self.show_basemap {
            if self.basemap_provider.is_vector() {
                self.basemap_tiles
                    .ensure_visible(&self.visible_basemap_tiles);
            } else if self.basemap_provider.is_raster_tiles() {
                self.raster_tiles
                    .ensure_visible(&self.visible_basemap_tiles);
            } else if self.basemap_provider.is_staticmap()
                && self.viewport.projection == ProjectionMode::Perspective3D
            {
                self.static_map.schedule_camera(
                    self.viewport.center_lon,
                    self.viewport.center_lat,
                    self.viewport.zoom,
                    self.viewport.width,
                    self.viewport.height,
                );
            }
        }
        if self.show_amap_overlay
            && !self.amap_key_missing
            && self.viewport.projection == ProjectionMode::Perspective3D
        {
            match self.active_overlay {
                ActiveOverlay::Wangjing3D => {
                    self.wangjing_tiles.ensure_visible(&self.visible_tiles);
                }
                ActiveOverlay::Hangzhou2D => {
                    self.tiles.ensure_visible(&self.visible_tiles);
                }
                ActiveOverlay::None => {}
            }
        }
        self.recompute_rendered_feature_count();
    }

    pub fn recompute_rendered_feature_count(&mut self) {
        let mut total = 0usize;
        if self.show_basemap && self.basemap_provider.is_vector() {
            let base = self
                .basemap_tiles
                .resolve_visible_with_fallback(&self.visible_basemap_tiles);
            total += base.iter().map(|t| t.tile.total_features()).sum::<usize>();
        }
        if self.show_amap_overlay && self.viewport.projection == ProjectionMode::Perspective3D {
            let ov = match self.active_overlay {
                ActiveOverlay::Wangjing3D => self.wangjing_tiles.loaded_visible(&self.visible_tiles),
                ActiveOverlay::Hangzhou2D => self.tiles.loaded_visible(&self.visible_tiles),
                ActiveOverlay::None => Vec::new(),
            };
            total += ov.iter().map(|(_, t)| t.total_features()).sum::<usize>();
        }
        self.rendered_features = total;
    }

    /// Active highlight target: hovered feature takes priority, otherwise click-selected feature.
    pub fn active_highlight(&self) -> Option<&HitFeature> {
        self.hovered.as_ref().or(self.selected.as_ref())
    }

    pub fn pick_at(&self, x: f64, y: f64) -> Option<HitFeature> {
        // Fast O(1) spatial-grid 3D building pick using the cached CompiledScene index!
        if self.viewport.projection == ProjectionMode::Perspective3D {
            if let Some(scene) = &self.compiled_scene {
                if !scene.projected_buildings.is_empty() {
                    if let Some(hit) =
                        scene
                            .building_hit_index
                            .hit_test(&scene.projected_buildings, x, y)
                    {
                        return Some(hit);
                    }
                }
            }
        }

        let overlay_loaded = if self.show_amap_overlay
            && self.viewport.projection == ProjectionMode::Perspective3D
        {
            match self.active_overlay {
                ActiveOverlay::Wangjing3D => {
                    self.wangjing_tiles.loaded_visible_resolved(&self.visible_tiles)
                }
                ActiveOverlay::Hangzhou2D => {
                    self.tiles.loaded_visible_resolved(&self.visible_tiles)
                }
                ActiveOverlay::None => Vec::new(),
            }
        } else {
            Vec::new()
        };

        let basemap_loaded = if self.show_basemap && self.basemap_provider.is_vector() {
            self.basemap_tiles
                .loaded_visible_resolved(&self.visible_basemap_tiles)
        } else {
            Vec::new()
        };

        if self.viewport.projection == ProjectionMode::Perspective3D
            && self.compiled_scene.is_none()
            && !self.projected_buildings.is_empty()
        {
            hit_test_3d_resolved(
                &self.viewport,
                &self.projected_buildings,
                &overlay_loaded,
                &basemap_loaded,
                x,
                y,
            )
        } else if !overlay_loaded.is_empty() {
            hit_test_resolved_tiles(&self.viewport, &overlay_loaded, x, y)
                .or_else(|| hit_test_resolved_tiles(&self.viewport, &basemap_loaded, x, y))
        } else {
            hit_test_resolved_tiles(&self.viewport, &basemap_loaded, x, y)
        }
    }

    pub fn update_hover(&mut self, x: f64, y: f64) -> bool {
        let query_key = (x.round() as i32, y.round() as i32, self.scene_build_count);
        if self.last_hover_query == Some(query_key) {
            return false;
        }
        self.last_hover_query = Some(query_key);
        let next = self.pick_at(x, y);
        if next != self.hovered {
            self.hovered = next;
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn select_at(&mut self, x: f64, y: f64) {
        let hit = self.pick_at(x, y);
        self.selected = hit.clone();
        self.hovered = hit;
        self.last_hover_query = Some((x.round() as i32, y.round() as i32, self.scene_build_count));
        self.dirty = true;
    }

    pub fn zoom_step(&mut self, delta: f64) {
        let cx = self.viewport.width * 0.5;
        let cy = self.viewport.height * 0.5;
        self.viewport.zoom_at_screen_point(delta, cx, cy);
        self.last_hover_query = None;
        self.refresh_visible();
        if let Some((px, py)) = self.pointer_pos {
            self.update_hover(px, py);
        }
        self.dirty = true;
    }

    pub fn reset_view(&mut self) {
        let scene_crs = self.scene_crs();
        self.viewport.reset_in_crs(scene_crs);
        self.active_preset = MapPreset::HangzhouMvt;
        self.active_overlay = ActiveOverlay::Hangzhou2D;
        self.last_hover_query = None;
        self.refresh_visible();
        if let Some((px, py)) = self.pointer_pos {
            self.update_hover(px, py);
        }
        self.dirty = true;
    }

    pub fn reset_north_and_pitch(&mut self) {
        self.viewport.reset_north_and_pitch();
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    pub fn reset_north(&mut self) {
        self.viewport.reset_north();
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    pub fn toggle_projection(&mut self) {
        self.viewport.toggle_projection();
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    pub fn toggle_theme(&mut self) {
        self.theme = self.theme.toggle();
        self.dirty = true;
    }

    pub fn toggle_basemap(&mut self) {
        self.show_basemap = !self.show_basemap;
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    pub fn toggle_buildings(&mut self) {
        self.show_buildings = !self.show_buildings;
        self.last_hover_query = None;
        self.dirty = true;
    }

    pub fn toggle_amap_overlay(&mut self) {
        self.show_amap_overlay = !self.show_amap_overlay;
        self.last_hover_query = None;
        self.refresh_visible();
        self.dirty = true;
    }

    pub fn toggle_dual_3d(&mut self) {
        self.show_dual_3d = !self.show_dual_3d;
        self.last_hover_query = None;
        self.dirty = true;
    }

    pub fn toggle_grid(&mut self) {
        self.show_grid = !self.show_grid;
        self.dirty = true;
    }

    pub fn record_frame_tick(&mut self) {
        let now = Instant::now();
        if let Some(prev) = self.last_frame_instant {
            let dt = now.duration_since(prev).as_secs_f64();
            if dt > 0.0005 && dt < 1.0 {
                let inst = 1.0 / dt;
                self.fps = self.fps * 0.88 + inst * 0.12;
            }
        }
        self.last_frame_instant = Some(now);
    }

    pub fn format_title_line(&self) -> String {
        let preset_name = if self.font_atlas.has_cjk() {
            self.active_preset.label()
        } else {
            self.active_preset.ascii_label()
        };
        format!(
            "{}  |  mirui 0.61.2 · wgpu  |  {:.0} FPS",
            preset_name,
            self.fps.clamp(1.0, 240.0)
        )
    }

    pub fn format_camera_line(&self) -> String {
        format!(
            "{}  z{:.2}  pitch {:.0}°  brg {:.0}°  |  {:.4}, {:.4}",
            self.viewport.projection.label(),
            self.viewport.zoom,
            self.viewport.pitch,
            self.viewport.bearing,
            self.viewport.center_lon,
            self.viewport.center_lat
        )
    }

    pub fn format_provider_line(&self) -> String {
        if self.amap_key_missing
            && self.show_amap_overlay
            && self.active_overlay != ActiveOverlay::None
        {
            return format!(
                "Basemap: {} ({}) | AMap overlay: set AMAP_MVT_KEY in .env",
                self.basemap_provider.short_label(),
                self.scene_crs().label(),
            );
        }
        self.basemap_provider
            .hud_status_line(self.active_overlay_crs(), self.font_atlas.has_cjk())
    }

    pub fn format_stats_line(&self) -> String {
        let bs = if self.basemap_provider.is_vector() {
            self.basemap_tiles.stats()
        } else if self.basemap_provider.is_raster_tiles() {
            self.raster_tiles.stats()
        } else {
            self.static_map.stats()
        };
        let ws = self.wangjing_tiles.stats();
        let hs = self.tiles.stats();
        let loaded = bs.loaded + ws.loaded + hs.loaded;
        let pending = bs.in_flight + ws.in_flight + hs.in_flight;
        let errors = bs.errors + ws.errors + hs.errors;
        format!(
            "Tiles: {} ok / {} pending{}  |  Feats: {}  Bldgs: {}",
            loaded,
            pending,
            if errors > 0 {
                format!(" ({errors} err)")
            } else {
                String::new()
            },
            self.rendered_features,
            self.rendered_buildings,
        )
    }

    pub fn format_hover_line(&self) -> String {
        let Some(hit) = self.active_highlight() else {
            return "Pick: hover/click feature | Drag: pan | Shift+Drag: orbit | G/T/B/1-4"
                .to_string();
        };
        let prefix = if self.hovered.is_some() {
            "Hover"
        } else {
            "Selected"
        };
        let mut parts = Vec::new();
        if let Some(gid) = &hit.gid {
            parts.push(format!("gid={gid}"));
        } else if let Some(id) = hit.feature_id {
            parts.push(format!("id={id}"));
        }
        parts.push(format!("layer={}", hit.layer_name));

        let preferred_keys = [
            "name:zh",
            "name",
            "name:en",
            "class",
            "h",
            "render_height",
            "height",
        ];
        let mut shown = 0usize;
        let has_cjk = self.font_atlas.has_cjk();
        for key in preferred_keys {
            if let Some((_, val)) = hit.tags.iter().find(|(k, _)| k == key) {
                let s = val.to_string();
                if !has_cjk && !s.is_ascii() {
                    continue;
                }
                parts.push(format!("{key}={s}"));
                shown += 1;
                if shown >= 3 {
                    break;
                }
            }
        }
        if shown == 0 {
            for (k, v) in &hit.tags {
                if k == "gid" {
                    continue;
                }
                let s = v.to_string();
                if !has_cjk && !s.is_ascii() {
                    continue;
                }
                parts.push(format!("{k}={s}"));
                shown += 1;
                if shown >= 3 {
                    break;
                }
            }
        }
        format!("{prefix}: {}", parts.join(" | "))
    }

    pub fn projection_button_label(&self) -> String {
        match self.viewport.projection {
            ProjectionMode::Perspective3D => "Mode: 3D".to_string(),
            ProjectionMode::Globe3D => "Mode: Globe".to_string(),
        }
    }

    pub fn theme_button_label(&self) -> String {
        format!("Theme: {}", self.theme.label())
    }

    pub fn basemap_button_label(&self) -> String {
        if self.show_basemap {
            "Base: ON".to_string()
        } else {
            "Base: OFF".to_string()
        }
    }

    pub fn buildings_button_label(&self) -> String {
        if self.show_buildings {
            "3D: ON".to_string()
        } else {
            "3D: OFF".to_string()
        }
    }

    pub fn amap_button_label(&self) -> String {
        if self.show_amap_overlay {
            "AMap: ON".to_string()
        } else {
            "AMap: OFF".to_string()
        }
    }

    pub fn dual_3d_button_label(&self) -> String {
        if self.show_dual_3d {
            "Dual3D: ON".to_string()
        } else {
            "Dual3D: OFF".to_string()
        }
    }

    pub fn grid_button_label(&self) -> String {
        if self.show_grid {
            "Grid: ON".to_string()
        } else {
            "Grid: OFF".to_string()
        }
    }

    pub fn compass_button_label(&self) -> String {
        format!("N {:.0}°", self.viewport.bearing)
    }
}

/// Shared World resource holding the synchronized map runtime.
#[derive(Clone)]
pub struct MapStateResource(pub Arc<Mutex<MapRuntime>>);

/// Reactive model driving map repaints and HUD/toolbar text bindings.
#[model]
pub struct MapHudModel {
    /// Increments on ANY visual change (including hover/selection) — watched by `MapHighlightCanvas`.
    #[observe]
    pub revision: u64,
    /// Increments ONLY when base map geometry changes (camera, tiles, theme, toggles) — watched by
    /// the GPU `OffscreenRender`-cached `MapCanvas` so hover/selection never re-rasterizes the map!
    #[observe]
    pub scene_revision: u64,
    #[observe]
    pub title_line: String,
    #[observe]
    pub provider_line: String,
    #[observe]
    pub camera_line: String,
    #[observe]
    pub stats_line: String,
    #[observe]
    pub hover_line: String,
    #[observe]
    pub proj_label: String,
    #[observe]
    pub theme_label: String,
    #[observe]
    pub basemap_label: String,
    #[observe]
    pub bldg_label: String,
    #[observe]
    pub amap_label: String,
    #[observe]
    pub dual_3d_label: String,
    #[observe]
    pub grid_label: String,
    #[observe]
    pub compass_label: String,
}

#[model]
impl MapHudModel {
    #[allow(clippy::too_many_arguments)]
    pub fn sync_from(
        &mut self,
        scene_changed: bool,
        title_line: String,
        provider_line: String,
        camera_line: String,
        stats_line: String,
        hover_line: String,
        proj_label: String,
        theme_label: String,
        basemap_label: String,
        bldg_label: String,
        amap_label: String,
        dual_3d_label: String,
        grid_label: String,
        compass_label: String,
    ) {
        self.title_line = title_line;
        self.provider_line = provider_line;
        self.camera_line = camera_line;
        self.stats_line = stats_line;
        self.hover_line = hover_line;
        self.proj_label = proj_label;
        self.theme_label = theme_label;
        self.basemap_label = basemap_label;
        self.bldg_label = bldg_label;
        self.amap_label = amap_label;
        self.dual_3d_label = dual_3d_label;
        self.grid_label = grid_label;
        self.compass_label = compass_label;
        self.revision = self.revision.wrapping_add(1);
        if scene_changed {
            self.scene_revision = self.scene_revision.wrapping_add(1);
        }
    }
}

/// Custom component marking the retained base vector map drawing surface.
#[component]
pub struct MapCanvas {
    pub hud: model!(MapHudModel),
}

/// Lightweight overlay component rendering ONLY hovered/selected feature highlights on top
/// of the GPU-cached `MapCanvas` texture without invalidating or re-tessellating the base map.
#[component]
pub struct MapHighlightCanvas {
    pub hud: model!(MapHudModel),
}

#[view(component = MapCanvas, name = "MapCanvas", priority = 50)]
fn map_canvas_view(
    _canvas: component!(),
    _hud: model!(component.hud, watch(scene_revision)),
    state_res: res!(MapStateResource),
    paint: paint!(),
) {
    let rect = paint.rect();
    let transform = paint.transform();
    let canvas_clip = transform.apply_rect_bbox(rect);
    let Some(clip) = paint.clip().intersect(&canvas_clip) else {
        return;
    };

    paint.set_background_handled(true);

    // Fast path: check compiled scene cache under a brief lock, then release the lock BEFORE drawing!
    let cached_hit = {
        let mut guard = state_res.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.record_frame_tick();
        let key = guard.scene_cache_key(rect);
        if let Some(scene) = guard.compiled_scene.as_ref().filter(|s| s.key == key) {
            let scene = Arc::clone(scene);
            guard.scene_cache_hits = guard.scene_cache_hits.saturating_add(1);
            let font_14 = guard.font_atlas.build_mirui_font(14);
            let font_12 = guard.font_atlas.build_mirui_font(12);
            Some((scene, font_14, font_12))
        } else {
            None
        }
    };

    if let Some((scene, font_14, font_12)) = cached_hit {
        replay_base_scene(paint, &scene, &font_14, &font_12, transform, clip);
        return;
    }

    // Cache miss: snapshot tile Arcs and camera state briefly, release lock, compile off-lock.
    let (
        key,
        viewport,
        theme,
        basemap_provider,
        active_overlay,
        show_basemap,
        show_buildings,
        show_amap_overlay,
        show_dual_3d,
        show_grid,
        fast_lod,
        basemap_resolved,
        raster_resolved,
        static_frame,
        overlay_loaded,
        visible_grid_tiles,
        font_14,
        font_12,
        has_cjk,
    ) = {
        let mut guard = state_res.0.lock().unwrap_or_else(|e| e.into_inner());
        let key = guard.scene_cache_key(rect);
        let basemap = if guard.show_basemap && guard.basemap_provider.is_vector() {
            guard
                .basemap_tiles
                .resolve_visible_with_fallback(&guard.visible_basemap_tiles)
        } else {
            Vec::new()
        };
        let rasters = if guard.show_basemap && guard.basemap_provider.is_raster_tiles() {
            guard
                .raster_tiles
                .resolve_visible_with_fallback(&guard.visible_basemap_tiles)
        } else {
            Vec::new()
        };
        let static_frame = if guard.show_basemap && guard.basemap_provider.is_staticmap() {
            guard.static_map.current_frame().cloned()
        } else {
            None
        };
        let overlay = if guard.show_amap_overlay
            && guard.viewport.projection == ProjectionMode::Perspective3D
        {
            match guard.active_overlay {
                ActiveOverlay::Wangjing3D => guard
                    .wangjing_tiles
                    .loaded_visible_resolved(&guard.visible_tiles),
                ActiveOverlay::Hangzhou2D => {
                    guard.tiles.loaded_visible_resolved(&guard.visible_tiles)
                }
                ActiveOverlay::None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let grid_tiles = if guard.show_basemap {
            guard.visible_basemap_tiles.clone()
        } else {
            guard.visible_tiles.clone()
        };
        let font_14 = guard.font_atlas.build_mirui_font(14);
        let font_12 = guard.font_atlas.build_mirui_font(12);
        let has_cjk = guard.font_atlas.has_cjk();
        (
            key,
            guard.viewport,
            guard.theme,
            guard.basemap_provider.clone(),
            guard.active_overlay,
            guard.show_basemap,
            guard.show_buildings,
            guard.show_amap_overlay,
            guard.show_dual_3d,
            guard.show_grid,
            guard.dragging,
            basemap,
            rasters,
            static_frame,
            overlay,
            grid_tiles,
            font_14,
            font_12,
            has_cjk,
        )
    };

    let compiled = Arc::new(match viewport.projection {
        ProjectionMode::Perspective3D => compile_perspective_3d_scene(
            key,
            rect,
            &viewport,
            theme,
            &basemap_provider,
            active_overlay,
            show_basemap,
            show_buildings,
            show_amap_overlay,
            show_dual_3d,
            show_grid,
            fast_lod,
            &basemap_resolved,
            &raster_resolved,
            static_frame.as_ref(),
            &overlay_loaded,
            &visible_grid_tiles,
            &font_14,
            &font_12,
            has_cjk,
        ),
        ProjectionMode::Globe3D => compile_globe_3d_scene(
            key,
            rect,
            &viewport,
            theme,
            &basemap_provider,
            show_basemap,
            show_grid,
            &basemap_resolved,
            &raster_resolved,
            &font_14,
            &font_12,
            has_cjk,
        ),
    });

    {
        let mut guard = state_res.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.rendered_buildings = compiled.projected_buildings.len();
        guard.projected_buildings = compiled.projected_buildings.clone();
        guard.compiled_scene = Some(Arc::clone(&compiled));
        guard.scene_build_count = guard.scene_build_count.saturating_add(1);
    }

    replay_base_scene(paint, &compiled, &font_14, &font_12, transform, clip);
}

#[view(component = MapHighlightCanvas, name = "MapHighlightCanvas", priority = 50)]
fn map_highlight_view(
    _canvas: component!(),
    _hud: model!(component.hud, watch(revision)),
    state_res: res!(MapStateResource),
    paint: paint!(),
) {
    let rect = paint.rect();
    let transform = paint.transform();
    let canvas_clip = transform.apply_rect_bbox(rect);
    let Some(clip) = paint.clip().intersect(&canvas_clip) else {
        return;
    };

    paint.set_background_handled(true);

    let payload = {
        let mut guard = state_res.0.lock().unwrap_or_else(|e| e.into_inner());
        let scene = guard.compiled_scene.as_ref().map(Arc::clone);
        let highlight = guard.active_highlight().cloned();
        if scene.is_some() && !guard.base_scene_needs_rebuild() {
            guard.scene_cache_hits = guard.scene_cache_hits.saturating_add(1);
        }
        (scene, highlight)
    };

    if let (Some(scene), highlight) = payload {
        replay_highlight_overlay(paint, &scene, rect, highlight.as_ref(), transform, clip);
    }
}

pub use map_canvas_view::view as map_canvas_view_descriptor;
pub use map_highlight_view::view as map_highlight_view_descriptor;

/// Plugin handling 3D pan, Shift/Right-drag orbit, cursor-centered wheel zoom, click/hover 3D
/// picking, full keyboard controls, non-blocking background tile polling, and CJK font sync.
pub struct MapInteractionPlugin {
    state: Arc<Mutex<MapRuntime>>,
    hud: MapHudModelHandle,
}

impl MapInteractionPlugin {
    pub fn new(state: Arc<Mutex<MapRuntime>>, hud: MapHudModelHandle) -> Self {
        Self { state, hud }
    }

    fn point_in_controls(world: &World, x: Fixed, y: Fixed) -> bool {
        let Some(entity) = world.find_by_id("controls_bar") else {
            return false;
        };
        let Some(rect) = world.get::<ComputedRect>(entity) else {
            return false;
        };
        let r = rect.0;
        x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h
    }

    fn sync_hud(&self) {
        let payload = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.dirty {
                return;
            }
            guard.dirty = false;
            guard.recompute_rendered_feature_count();
            let scene_changed = guard.base_scene_needs_rebuild();
            (
                scene_changed,
                guard.format_title_line(),
                guard.format_provider_line(),
                guard.format_camera_line(),
                guard.format_stats_line(),
                guard.format_hover_line(),
                guard.projection_button_label(),
                guard.theme_button_label(),
                guard.basemap_button_label(),
                guard.buildings_button_label(),
                guard.amap_button_label(),
                guard.dual_3d_button_label(),
                guard.grid_button_label(),
                guard.compass_button_label(),
            )
        };
        self.hud.sync_from(
            payload.0,
            payload.1,
            payload.2,
            payload.3,
            payload.4,
            payload.5,
            payload.6,
            payload.7,
            payload.8,
            payload.9,
            payload.10,
            payload.11,
            payload.12,
            payload.13,
        );
    }
}

impl<B, F> Plugin<B, F> for MapInteractionPlugin
where
    B: Surface,
    F: RendererFactory<B>,
{
    fn build(&mut self, _app: &mut App<B, F>) {}

    fn on_tick(&mut self, world: &mut World) {
        let canvas_size = world
            .find_by_id("map_canvas")
            .and_then(|e| world.get::<ComputedRect>(e))
            .map(|r| (f64::from(r.0.w.to_f32()), f64::from(r.0.h.to_f32())));

        let need_font_sync = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((w, h)) = canvas_size {
                if w > 1.0
                    && h > 1.0
                    && ((guard.viewport.width - w).abs() > 0.5
                        || (guard.viewport.height - h).abs() > 0.5)
                {
                    guard.viewport.set_size(w, h);
                    guard.viewport_dirty = true;
                    guard.dirty = true;
                }
            }

            if guard.viewport_dirty {
                guard.refresh_visible();
            }

            // Non-blocking drain of worker-decoded Arc<Tile> + Arc<ConvertedTile> structs.
            let mut loaded_any = false;
            let new_base = guard.basemap_tiles.poll_completed_converted();
            if !new_base.is_empty() {
                for (_, converted) in &new_base {
                    guard.ingest_converted_glyphs(converted);
                }
                loaded_any = true;
            }
            if guard.raster_tiles.poll_completed() {
                loaded_any = true;
            }
            if guard.static_map.poll() {
                loaded_any = true;
            }
            let new_wj = guard.wangjing_tiles.poll_completed_converted();
            if !new_wj.is_empty() {
                for (_, converted) in &new_wj {
                    guard.ingest_converted_glyphs(converted);
                }
                loaded_any = true;
            }
            let new_hz = guard.tiles.poll_completed_converted();
            if !new_hz.is_empty() {
                for (_, converted) in &new_hz {
                    guard.ingest_converted_glyphs(converted);
                }
                loaded_any = true;
            }

            if loaded_any {
                guard.last_hover_query = None;
                guard.recompute_rendered_feature_count();
                if let Some((px, py)) = guard.pointer_pos {
                    if !guard.dragging {
                        guard.update_hover(px, py);
                    }
                }
                guard.dirty = true;
            }

            let rev = guard.font_atlas.revision();
            guard.font_atlas.has_cjk() && rev != guard.font_revision_synced
        };

        if need_font_sync {
            if let Some(manager) = world.resource::<FontManager>() {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.font_atlas.install_into_manager(manager);
                guard.font_revision_synced = guard.font_atlas.revision();
            }
        }

        self.sync_hud();
    }

    fn on_event(&mut self, world: &mut World, event: &InputEvent) -> bool {
        match event {
            InputEvent::PointerDown { id, x, y, .. } => {
                if Self::point_in_controls(world, *x, *y) {
                    return false;
                }
                let fx = f64::from(x.to_f32());
                let fy = f64::from(y.to_f32());
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.dragging = true;
                guard.drag_moved = false;
                guard.drag_mode = if *id == 2 || guard.shift_down {
                    DragMode::Orbit
                } else {
                    DragMode::Pan
                };
                guard.pointer_pos = Some((fx, fy));
                guard.last_drag_pos = Some((fx, fy));
                true
            }
            InputEvent::PointerMove { x, y, .. } => {
                let fx = f64::from(x.to_f32());
                let fy = f64::from(y.to_f32());
                let over_controls = Self::point_in_controls(world, *x, *y);
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.pointer_pos = Some((fx, fy));
                if guard.dragging {
                    if let Some((lx, ly)) = guard.last_drag_pos {
                        let dx = fx - lx;
                        let dy = fy - ly;
                        if dx.abs() + dy.abs() > 0.2 {
                            guard.drag_moved = true;
                            match guard.drag_mode {
                                DragMode::Orbit => {
                                    guard.viewport.orbit_by_pixels(dx, dy);
                                }
                                DragMode::Pan | DragMode::None => {
                                    guard.viewport.pan_from_screen_drag(lx, ly, fx, fy);
                                }
                            }
                            // Coalesce visible-tile refresh & HUD sync once per frame in on_tick.
                            guard.viewport_dirty = true;
                            guard.last_hover_query = None;
                            guard.dirty = true;
                        }
                    }
                    guard.last_drag_pos = Some((fx, fy));
                    return true;
                }
                if over_controls {
                    let changed = guard.hovered.is_some();
                    if changed {
                        guard.hovered = None;
                        guard.dirty = true;
                    }
                    drop(guard);
                    if changed {
                        self.sync_hud();
                    }
                    return false;
                }
                let changed = guard.update_hover(fx, fy);
                drop(guard);
                if changed {
                    self.sync_hud();
                }
                false
            }
            InputEvent::PointerUp { x, y, .. } => {
                let fx = f64::from(x.to_f32());
                let fy = f64::from(y.to_f32());
                let was_dragging = {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    let was = guard.dragging;
                    let moved = guard.drag_moved;
                    guard.dragging = false;
                    guard.drag_mode = DragMode::None;
                    guard.drag_moved = false;
                    guard.last_drag_pos = None;
                    guard.pointer_pos = Some((fx, fy));
                    if was {
                        if guard.viewport_dirty {
                            guard.refresh_visible();
                        }
                        if !moved {
                            guard.select_at(fx, fy);
                        } else {
                            // Restore full crisp detail on pointer release after fast-LOD drag.
                            guard.last_hover_query = None;
                            guard.update_hover(fx, fy);
                            guard.dirty = true;
                        }
                    }
                    was
                };
                if was_dragging {
                    self.sync_hud();
                    return true;
                }
                false
            }
            InputEvent::PointerCancel { .. } | InputEvent::PointerLeave { .. } => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.dragging = false;
                guard.drag_mode = DragMode::None;
                guard.last_drag_pos = None;
                guard.pointer_pos = None;
                let changed = guard.hovered.is_some();
                if changed {
                    guard.hovered = None;
                    guard.dirty = true;
                }
                drop(guard);
                if changed {
                    self.sync_hud();
                }
                false
            }
            InputEvent::Wheel { dy, x, y, .. } => {
                if Self::point_in_controls(world, *x, *y) {
                    return false;
                }
                let fx = f64::from(x.to_f32());
                let fy = f64::from(y.to_f32());
                let delta_zoom = (f64::from(dy.to_f32()) * 0.008).clamp(-0.85, 0.85);
                if delta_zoom.abs() > 1e-6 {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.pointer_pos = Some((fx, fy));
                    guard.viewport.zoom_at_screen_point(delta_zoom, fx, fy);
                    guard.viewport_dirty = true;
                    guard.last_hover_query = None;
                    guard.dirty = true;
                    drop(guard);
                    self.sync_hud();
                }
                true
            }
            InputEvent::Key {
                physical,
                pressed,
                modifiers,
                ..
            } => {
                let mut handled = false;
                {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(mods) = modifiers {
                        guard.shift_down = mods.shift;
                    }
                    if matches!(
                        physical,
                        Some(PhysicalKey::ShiftLeft | PhysicalKey::ShiftRight)
                    ) {
                        guard.shift_down = *pressed;
                    }
                    if *pressed {
                        if let Some(key) = physical {
                            match key {
                                PhysicalKey::KeyQ => {
                                    guard.viewport.adjust_bearing(-10.0);
                                    guard.refresh_visible();
                                    guard.dirty = true;
                                    handled = true;
                                }
                                PhysicalKey::KeyE => {
                                    guard.viewport.adjust_bearing(10.0);
                                    guard.refresh_visible();
                                    guard.dirty = true;
                                    handled = true;
                                }
                                PhysicalKey::KeyR => {
                                    guard.viewport.adjust_pitch(5.0);
                                    guard.refresh_visible();
                                    guard.dirty = true;
                                    handled = true;
                                }
                                PhysicalKey::KeyF => {
                                    guard.viewport.adjust_pitch(-5.0);
                                    guard.refresh_visible();
                                    guard.dirty = true;
                                    handled = true;
                                }
                                PhysicalKey::Equal | PhysicalKey::NumpadAdd => {
                                    guard.zoom_step(0.5);
                                    handled = true;
                                }
                                PhysicalKey::Minus | PhysicalKey::NumpadSubtract => {
                                    guard.zoom_step(-0.5);
                                    handled = true;
                                }
                                PhysicalKey::KeyG => {
                                    guard.toggle_projection();
                                    handled = true;
                                }
                                PhysicalKey::KeyT => {
                                    guard.toggle_theme();
                                    handled = true;
                                }
                                PhysicalKey::KeyB => {
                                    guard.toggle_buildings();
                                    handled = true;
                                }
                                PhysicalKey::KeyD => {
                                    guard.toggle_dual_3d();
                                    handled = true;
                                }
                                PhysicalKey::Digit1 => {
                                    guard.apply_preset(MapPreset::Wangjing3D);
                                    handled = true;
                                }
                                PhysicalKey::Digit2 => {
                                    guard.apply_preset(MapPreset::HangzhouMvt);
                                    handled = true;
                                }
                                PhysicalKey::Digit3 => {
                                    guard.apply_preset(MapPreset::Lujiazui3D);
                                    handled = true;
                                }
                                PhysicalKey::Digit4 => {
                                    guard.apply_preset(MapPreset::Globe3D);
                                    handled = true;
                                }
                                PhysicalKey::Digit0 => {
                                    guard.reset_north_and_pitch();
                                    handled = true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                if handled {
                    self.sync_hud();
                }
                handled
            }
            _ => false,
        }
    }
}

/// Helper to read all HUD strings out of `MapRuntime` and push them to `MapHudModelHandle`.
fn push_hud(state: &Arc<Mutex<MapRuntime>>, hud: &MapHudModelHandle) {
    let payload = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.dirty = false;
        guard.recompute_rendered_feature_count();
        let scene_changed = guard.base_scene_needs_rebuild();
        (
            scene_changed,
            guard.format_title_line(),
            guard.format_provider_line(),
            guard.format_camera_line(),
            guard.format_stats_line(),
            guard.format_hover_line(),
            guard.projection_button_label(),
            guard.theme_button_label(),
            guard.basemap_button_label(),
            guard.buildings_button_label(),
            guard.amap_button_label(),
            guard.dual_3d_button_label(),
            guard.grid_button_label(),
            guard.compass_button_label(),
        )
    };
    hud.sync_from(
        payload.0,
        payload.1,
        payload.2,
        payload.3,
        payload.4,
        payload.5,
        payload.6,
        payload.7,
        payload.8,
        payload.9,
        payload.10,
        payload.11,
        payload.12,
        payload.13,
    );
}

/// Mount the full 3D vector map viewport, compact controls toolbar, CJK font manager, and HUD into `app`.
pub fn mount_map_app<B, F>(
    app: &mut App<B, F>,
    state: Arc<Mutex<MapRuntime>>,
) -> MapHudModelHandle
where
    B: Surface,
    F: RendererFactory<B>,
{
    let (font_manager, has_cjk, init) = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let fm = guard.font_atlas.create_font_manager();
        guard.font_revision_synced = guard.font_atlas.revision();
        let has_cjk = guard.font_atlas.has_cjk();
        guard.recompute_rendered_feature_count();
        let init = (
            guard.format_title_line(),
            guard.format_provider_line(),
            guard.format_camera_line(),
            guard.format_stats_line(),
            guard.format_hover_line(),
            guard.projection_button_label(),
            guard.theme_button_label(),
            guard.basemap_button_label(),
            guard.buildings_button_label(),
            guard.amap_button_label(),
            guard.dual_3d_button_label(),
            guard.grid_button_label(),
            guard.compass_button_label(),
        );
        (fm, has_cjk, init)
    };

    app.with_fonts(font_manager);
    app.with_default_widgets().with_default_systems();
    app.with_widget(map_canvas_view_descriptor());
    app.with_widget(map_highlight_view_descriptor());
    app.add_resource(MapStateResource(Arc::clone(&state)));

    let hud = app
        .add_model(MapHudModel {
            revision: 1,
            scene_revision: 1,
            title_line: init.0,
            provider_line: init.1,
            camera_line: init.2,
            stats_line: init.3,
            hover_line: init.4,
            proj_label: init.5,
            theme_label: init.6,
            basemap_label: init.7,
            bldg_label: init.8,
            amap_label: init.9,
            dual_3d_label: init.10,
            grid_label: init.11,
            compass_label: init.12,
        })
        .finish();

    app.add_plugin(MapInteractionPlugin::new(Arc::clone(&state), hud.clone()));

    let root = app
        .spawn_root()
        .bg_color(Color::rgb(15, 23, 42))
        .layout(LayoutStyle {
            direction: FlexDirection::Stack,
            width: Dimension::FULL,
            height: Dimension::FULL,
            ..LayoutStyle::default()
        })
        .id();

    let p1_label = if has_cjk {
        MapPreset::Wangjing3D.label()
    } else {
        "Wangjing"
    };
    let p2_label = if has_cjk {
        MapPreset::HangzhouMvt.label()
    } else {
        "Hangzhou"
    };
    let p3_label = if has_cjk {
        MapPreset::Lujiazui3D.label()
    } else {
        "Lujiazui"
    };
    let p4_label = if has_cjk {
        MapPreset::Globe3D.label()
    } else {
        "Globe3D"
    };

    let hud_canvas = hud.clone();
    let hud_highlight = hud.clone();
    let hud_title = hud.clone();
    let hud_provider = hud.clone();
    let hud_cam = hud.clone();
    let hud_stats = hud.clone();
    let hud_hover = hud.clone();
    let hud_proj = hud.clone();
    let hud_theme = hud.clone();
    let hud_base = hud.clone();
    let hud_bldg = hud.clone();
    let hud_amap = hud.clone();
    let hud_dual = hud.clone();
    let hud_grid = hud.clone();
    let hud_compass = hud.clone();

    let s_p1 = Arc::clone(&state);
    let h_p1 = hud.clone();
    let s_p2 = Arc::clone(&state);
    let h_p2 = hud.clone();
    let s_p3 = Arc::clone(&state);
    let h_p3 = hud.clone();
    let s_p4 = Arc::clone(&state);
    let h_p4 = hud.clone();

    let s_proj = Arc::clone(&state);
    let h_proj = hud.clone();
    let s_theme = Arc::clone(&state);
    let h_theme = hud.clone();
    let s_base = Arc::clone(&state);
    let h_base = hud.clone();
    let s_bldg = Arc::clone(&state);
    let h_bldg = hud.clone();
    let s_amap = Arc::clone(&state);
    let h_amap = hud.clone();
    let s_dual = Arc::clone(&state);
    let h_dual = hud.clone();
    let s_grid = Arc::clone(&state);
    let h_grid = hud.clone();

    let s_compass = Arc::clone(&state);
    let h_compass = hud.clone();
    let s_pitch_dn = Arc::clone(&state);
    let h_pitch_dn = hud.clone();
    let s_pitch_up = Arc::clone(&state);
    let h_pitch_up = hud.clone();
    let s_zoom_in = Arc::clone(&state);
    let h_zoom_in = hud.clone();
    let s_zoom_out = Arc::clone(&state);
    let h_zoom_out = hud.clone();
    let s_reset = Arc::clone(&state);
    let h_reset = hud.clone();

    app.compose(root, |cx| {
        ui! {
            Stack (width: Dimension::FULL, height: Dimension::FULL) {
                View (
                    id: "map_canvas",
                    width: Dimension::FULL,
                    height: Dimension::FULL,
                ) [
                    MapCanvas { hud: hud_canvas },
                ]

                View (
                    id: "map_highlight",
                    position: Position::Absolute,
                    left: 0,
                    top: 0,
                    width: Dimension::FULL,
                    height: Dimension::FULL,
                ) [
                    MapHighlightCanvas { hud: hud_highlight },
                    IgnoreHitTest,
                ]

                // Compact top-left HUD overlay (passes pointer events through to map).
                Column (
                    id: "hud_panel",
                    position: Position::Absolute,
                    left: 12,
                    top: 10,
                    width: 504,
                    height: 112,
                    padding: Padding::hv_px(12, 7),
                    row_gap: 2,
                    bg_color: Color::rgba(15, 23, 42, 222),
                    border_color: Color::rgba(62, 110, 255, 165),
                    border_width: 1,
                    border_radius: 10,
                ) [IgnoreHitTest] {
                    Text (
                        text: ${ hud_title.title_line() },
                        height: 19,
                        font_size: 13,
                        text_color: Color::rgb(241, 245, 249),
                        paragraph: ParagraphStyle::label_start(),
                    )
                    Text (
                        text: ${ hud_provider.provider_line() },
                        height: 17,
                        font_size: 11,
                        text_color: Color::rgb(134, 239, 172),
                        paragraph: ParagraphStyle::label_start(),
                    )
                    Text (
                        text: ${ hud_cam.camera_line() },
                        height: 17,
                        font_size: 12,
                        text_color: Color::rgb(147, 197, 253),
                        paragraph: ParagraphStyle::label_start(),
                    )
                    Text (
                        text: ${ hud_stats.stats_line() },
                        height: 17,
                        font_size: 12,
                        text_color: Color::rgb(203, 213, 225),
                        paragraph: ParagraphStyle::label_start(),
                    )
                    Text (
                        text: ${ hud_hover.hover_line() },
                        height: 17,
                        font_size: 11,
                        text_color: Color::rgb(252, 165, 165),
                        paragraph: ParagraphStyle::label_start(),
                    )
                }

                // Compact interactive controls toolbar directly below the HUD.
                Column (
                    id: "controls_bar",
                    position: Position::Absolute,
                    left: 12,
                    top: 126,
                    width: 504,
                    height: 104,
                    padding: Padding::hv_px(8, 6),
                    row_gap: 4,
                    bg_color: Color::rgba(15, 23, 42, 226),
                    border_color: Color::rgba(100, 116, 139, 150),
                    border_width: 1,
                    border_radius: 10,
                ) {
                    // Row 1: City / View presets (keys 1-4)
                    Row (column_gap: 6, height: 28, align: AlignItems::Center) {
                        Button (
                            id: "btn_preset_wangjing",
                            size: ButtonSize::Compact,
                            width: 116,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                p1_label,
                                font_size: 12,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_p1.lock().unwrap_or_else(|e| e.into_inner()).apply_preset(MapPreset::Wangjing3D);
                            push_hud(&s_p1, &h_p1);
                        }

                        Button (
                            id: "btn_preset_hangzhou",
                            size: ButtonSize::Compact,
                            width: 116,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                p2_label,
                                font_size: 12,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_p2.lock().unwrap_or_else(|e| e.into_inner()).apply_preset(MapPreset::HangzhouMvt);
                            push_hud(&s_p2, &h_p2);
                        }

                        Button (
                            id: "btn_preset_lujiazui",
                            size: ButtonSize::Compact,
                            width: 116,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                p3_label,
                                font_size: 12,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_p3.lock().unwrap_or_else(|e| e.into_inner()).apply_preset(MapPreset::Lujiazui3D);
                            push_hud(&s_p3, &h_p3);
                        }

                        Button (
                            id: "btn_preset_globe",
                            size: ButtonSize::Compact,
                            width: 116,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                p4_label,
                                font_size: 12,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_p4.lock().unwrap_or_else(|e| e.into_inner()).apply_preset(MapPreset::Globe3D);
                            push_hud(&s_p4, &h_p4);
                        }
                    }

                    // Row 2: Projection, Theme, and Layer Toggles (including Dual3D)
                    Row (column_gap: 4, height: 28, align: AlignItems::Center) {
                        Button (
                            id: "btn_projection",
                            size: ButtonSize::Compact,
                            width: 72,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_proj.proj_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_proj.lock().unwrap_or_else(|e| e.into_inner()).toggle_projection();
                            push_hud(&s_proj, &h_proj);
                        }

                        Button (
                            id: "btn_theme",
                            size: ButtonSize::Compact,
                            width: 74,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_theme.theme_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_theme.lock().unwrap_or_else(|e| e.into_inner()).toggle_theme();
                            push_hud(&s_theme, &h_theme);
                        }

                        Button (
                            id: "btn_basemap",
                            size: ButtonSize::Compact,
                            width: 64,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_base.basemap_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_base.lock().unwrap_or_else(|e| e.into_inner()).toggle_basemap();
                            push_hud(&s_base, &h_base);
                        }

                        Button (
                            id: "btn_buildings",
                            size: ButtonSize::Compact,
                            width: 54,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_bldg.bldg_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_bldg.lock().unwrap_or_else(|e| e.into_inner()).toggle_buildings();
                            push_hud(&s_bldg, &h_bldg);
                        }

                        Button (
                            id: "btn_amap",
                            size: ButtonSize::Compact,
                            width: 66,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_amap.amap_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_amap.lock().unwrap_or_else(|e| e.into_inner()).toggle_amap_overlay();
                            push_hud(&s_amap, &h_amap);
                        }

                        Button (
                            id: "btn_dual_3d",
                            size: ButtonSize::Compact,
                            width: 74,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_dual.dual_3d_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_dual.lock().unwrap_or_else(|e| e.into_inner()).toggle_dual_3d();
                            push_hud(&s_dual, &h_dual);
                        }

                        Button (
                            id: "btn_grid",
                            size: ButtonSize::Compact,
                            width: 60,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_grid.grid_label() },
                                font_size: 10,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_grid.lock().unwrap_or_else(|e| e.into_inner()).toggle_grid();
                            push_hud(&s_grid, &h_grid);
                        }
                    }

                    // Row 3: Compass (resets North), Pitch -, Pitch +, Zoom -, Zoom +, Reset
                    Row (column_gap: 6, height: 28, align: AlignItems::Center) {
                        Button (
                            id: "btn_compass",
                            size: ButtonSize::Compact,
                            width: 82,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                text: ${ hud_compass.compass_label() },
                                font_size: 11,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_compass.lock().unwrap_or_else(|e| e.into_inner()).reset_north();
                            push_hud(&s_compass, &h_compass);
                        }

                        Button (
                            id: "btn_pitch_down",
                            size: ButtonSize::Compact,
                            width: 70,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                "Pitch -",
                                font_size: 11,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            let mut g = s_pitch_dn.lock().unwrap_or_else(|e| e.into_inner());
                            g.viewport.adjust_pitch(-10.0);
                            g.refresh_visible();
                            g.dirty = true;
                            drop(g);
                            push_hud(&s_pitch_dn, &h_pitch_dn);
                        }

                        Button (
                            id: "btn_pitch_up",
                            size: ButtonSize::Compact,
                            width: 70,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                "Pitch +",
                                font_size: 11,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            let mut g = s_pitch_up.lock().unwrap_or_else(|e| e.into_inner());
                            g.viewport.adjust_pitch(10.0);
                            g.refresh_visible();
                            g.dirty = true;
                            drop(g);
                            push_hud(&s_pitch_up, &h_pitch_up);
                        }

                        Button (
                            id: "btn_zoom_out",
                            size: ButtonSize::Compact,
                            width: 44,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                "-",
                                font_size: 15,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_zoom_out.lock().unwrap_or_else(|e| e.into_inner()).zoom_step(-0.5);
                            push_hud(&s_zoom_out, &h_zoom_out);
                        }

                        Button (
                            id: "btn_zoom_in",
                            size: ButtonSize::Compact,
                            width: 44,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                "+",
                                font_size: 15,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_zoom_in.lock().unwrap_or_else(|e| e.into_inner()).zoom_step(0.5);
                            push_hud(&s_zoom_in, &h_zoom_in);
                        }

                        Button (
                            id: "btn_reset",
                            size: ButtonSize::Compact,
                            width: 72,
                            height: 26,
                            border_radius: 6,
                            normal_color: Color::rgb(30, 41, 59),
                            pressed_color: Color::rgb(62, 110, 255),
                        ) {
                            Text (
                                "Reset",
                                font_size: 11,
                                text_color: Color::rgb(248, 250, 252),
                            )
                        } on Tap {
                            s_reset.lock().unwrap_or_else(|e| e.into_inner()).reset_view();
                            push_hud(&s_reset, &h_reset);
                        }
                    }
                }
            }
        };
    });

    hud
}
