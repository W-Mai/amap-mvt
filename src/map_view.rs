//! Core 3D multi-layer map runtime state (`MapRuntime`), tile/overlay coordination,
//! picking, camera actions, and shared ECS resource wrapper (`MapStateResource`).
//!
//! All `mirui 0.62.0` declarative UI code (`#[model]`, `Theme`, `StyleSheetPlugin`,
//! `#[component]`/`#[view]`, `#[compose]`, `ui!`, `#[event]`) lives in [`crate::ui`].

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use mirui::types::{Fixed, Rect};

use crate::extrude::ProjectedBuilding;
use crate::font::CjkFontAtlas;
use crate::geo::{Crs, MapPreset, MapViewport, ProjectionMode, TileCoord};
use crate::hit_test::{hit_test_3d_resolved, hit_test_resolved_tiles, HitFeature};
use crate::mvt::Tile;
use crate::provider::BasemapProvider;
use crate::scene::{CompiledScene, SceneCacheKey};
use crate::style::{pick_feature_label, MapTheme};
use crate::tiles::{
    ConvertedTile, MapSourcesConfig, RasterTileManager, StaticMapManager, TileManager, TileSource,
    AMAP_HANGZHOU_MAX_ZOOM, AMAP_WANGJING_MAX_ZOOM, DEFAULT_RASTER_LRU_CAPACITY,
    DEFAULT_VECTOR_LRU_CAPACITY, OPENFREEMAP_MAX_ZOOM,
};
use crate::ui::model::{MapUiSnapshot, PickedFeature};

pub use crate::ui::{mount_map_app, mount_map_ui, MapUiModel, MapUiModelHandle};

/// Which AMap GeoHUB dataset overlay is currently paired with the active preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActiveOverlay {
    Wangjing3D,
    Hangzhou2D,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DragMode {
    None,
    Pan,
    Orbit,
}

/// Interactive map runtime state shared between the custom `MapCanvas` view, tile workers, and UI.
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
    pub(crate) drag_mode: DragMode,
    pub(crate) drag_moved: bool,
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
    pub(crate) last_hover_query: Option<(i32, i32, u64)>,
    pub(crate) viewport_dirty: bool,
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
    /// theme, or layer toggles changed). Hover/selection-only updates return `false`.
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
        self.visible_tiles =
            self.viewport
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
                ActiveOverlay::Wangjing3D => {
                    self.wangjing_tiles.loaded_visible(&self.visible_tiles)
                }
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
        // Fast O(1) spatial-grid 3D building pick using the cached CompiledScene index.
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
                ActiveOverlay::Wangjing3D => self
                    .wangjing_tiles
                    .loaded_visible_resolved(&self.visible_tiles),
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

    /// Consume the dirty flag and produce a structured [`MapUiSnapshot`] for `MapUiModel`.
    pub fn take_ui_snapshot(&mut self) -> MapUiSnapshot {
        self.dirty = false;
        self.recompute_rendered_feature_count();
        let scene_changed = self.base_scene_needs_rebuild();
        let has_cjk = self.font_atlas.has_cjk();
        let bs = if self.basemap_provider.is_vector() {
            self.basemap_tiles.stats()
        } else if self.basemap_provider.is_raster_tiles() {
            self.raster_tiles.stats()
        } else {
            self.static_map.stats()
        };
        let ws = self.wangjing_tiles.stats();
        let hs = self.tiles.stats();
        let picked = self
            .active_highlight()
            .map(|hit| PickedFeature::from_hit(hit, self.hovered.is_some(), has_cjk));

        MapUiSnapshot {
            scene_changed,
            highlight_changed: !scene_changed,
            preset: self.active_preset,
            projection: self.viewport.projection,
            dark: self.theme.is_dark(),
            show_basemap: self.show_basemap,
            show_buildings: self.show_buildings,
            show_amap_overlay: self.show_amap_overlay,
            show_dual_3d: self.show_dual_3d,
            show_grid: self.show_grid,
            has_cjk,
            fps: self.fps.clamp(1.0, 240.0).round() as u16,
            zoom_centi: (self.viewport.zoom * 100.0).round() as i32,
            pitch_deg: self.viewport.pitch.round() as i16,
            bearing_deg: self.viewport.bearing.round() as i16,
            center_lon_e4: (self.viewport.center_lon * 10_000.0).round() as i32,
            center_lat_e4: (self.viewport.center_lat * 10_000.0).round() as i32,
            loaded_tiles: bs.loaded + ws.loaded + hs.loaded,
            pending_tiles: bs.in_flight + ws.in_flight + hs.in_flight,
            error_tiles: bs.errors + ws.errors + hs.errors,
            rendered_features: self.rendered_features,
            rendered_buildings: self.rendered_buildings,
            provider_badge: self.format_provider_line(),
            picked,
        }
    }
}

/// Shared World resource holding the synchronized map runtime.
#[derive(Clone)]
pub struct MapStateResource(pub Arc<Mutex<MapRuntime>>);

impl MapStateResource {
    pub fn lock(&self) -> MutexGuard<'_, MapRuntime> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
