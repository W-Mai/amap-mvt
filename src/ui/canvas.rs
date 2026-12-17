//! Custom `#[component]` + `#[view]` map viewport layers (`MapCanvas` & `MapHighlightCanvas`).
//!
//! Draws strictly map graphics (sky, raster/vector basemap, extruded 3D buildings, collision-avoided
//! labels, tile grid, and zero-rebuild hover/selection highlight overlay). All UI chrome lives in
//! declarative `mirui` `ui!` components (`src/ui/interface.rs`).

use std::sync::Arc;

use mirui::prelude::*;
use mirui::ui::IgnoreHitTest;

use crate::geo::ProjectionMode;
use crate::map_view::{ActiveOverlay, MapStateResource};
use crate::scene::{
    compile_globe_3d_scene, compile_perspective_3d_scene, replay_base_scene,
    replay_highlight_overlay,
};
use crate::ui::model::{MapUiModel, MapUiModelHandle};

/// Custom component marking the retained base vector/3D map drawing surface.
#[component]
pub struct MapCanvas {
    pub ui: model!(MapUiModel),
}

/// Lightweight overlay component rendering ONLY hovered/selected feature highlights on top
/// of the cached base scene without invalidating or re-compiling base geometry.
#[component]
pub struct MapHighlightCanvas {
    pub ui: model!(MapUiModel),
}

/// Declarative binding helpers for instantiating custom map views inside `ui!`.
pub mod map_canvas {
    use super::*;

    pub fn bind(ui: &MapUiModelHandle) -> MapCanvas {
        MapCanvas { ui: ui.clone() }
    }

    pub fn bind_highlight(ui: &MapUiModelHandle) -> MapHighlightCanvas {
        MapHighlightCanvas { ui: ui.clone() }
    }
}

#[view(component = MapCanvas, name = "MapCanvas", priority = 50)]
fn map_canvas_view(
    _canvas: component!(),
    _ui: model!(component.ui, watch(scene_revision)),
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

    // Fast path: check compiled scene cache under a brief lock, then release BEFORE drawing.
    let cached_hit = {
        let mut guard = state_res.lock();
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
        let mut guard = state_res.lock();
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
        let mut guard = state_res.lock();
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
    _ui: model!(component.ui, watch(revision)),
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
        let mut guard = state_res.lock();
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

#[event]
fn on_map_resized(
    ui: model!(MapUiModel),
    change: event!(SizeChanged),
    runtime: res!(MapStateResource),
) {
    let w = f64::from(change.new.width.to_f32());
    let h = f64::from(change.new.height.to_f32());
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let snapshot = {
        let mut guard = runtime.lock();
        if (guard.viewport.width - w).abs() > 0.5 || (guard.viewport.height - h).abs() > 0.5 {
            guard.viewport.set_size(w, h);
            guard.refresh_visible();
            guard.dirty = true;
            Some(guard.take_ui_snapshot())
        } else {
            None
        }
    };
    if let Some(snapshot) = snapshot {
        ui.sync_snapshot(snapshot);
    }
}

/// Declarative map viewport composition pairing the cached base map canvas with its
/// zero-rebuild interactive highlight overlay.
#[compose]
pub fn map_viewport(ui: model!(MapUiModel)) -> Entity {
    ui! {
        Stack (style: StylePreset::FILL) {
            View (id: "map_canvas", style: StylePreset::FILL) [
                map_canvas::bind(&ui),
            ] on SizeChanged(on_map_resized::callback(ui))
            View (id: "map_highlight", style: StylePreset::OVERLAY) [
                map_canvas::bind_highlight(&ui),
                IgnoreHitTest,
            ]
        }
    }
}
