//! Reactive `#[model]` state for the 3D vector map HUD, controls, and picked-feature inspector.

use mirui::prelude::*;

use crate::geo::{MapPreset, ProjectionMode};
use crate::hit_test::HitFeature;

/// Structured metadata for the currently hovered or click-selected map feature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFeature {
    pub is_hover: bool,
    pub gid: Option<String>,
    pub feature_id: Option<u64>,
    pub layer: String,
    pub kind: Option<String>,
    pub height: Option<String>,
    pub summary: String,
}

impl PickedFeature {
    /// Extract concise display fields from a hit-tested MVT feature.
    pub fn from_hit(hit: &HitFeature, is_hover: bool, has_cjk: bool) -> Self {
        let kind = hit
            .tags
            .iter()
            .find(|(k, _)| matches!(k.as_str(), "class" | "subclass" | "type"))
            .map(|(_, v)| v.to_string())
            .filter(|s| has_cjk || s.is_ascii());

        let height = hit
            .tags
            .iter()
            .find(|(k, _)| matches!(k.as_str(), "h" | "render_height" | "height"))
            .map(|(_, v)| format!("{v}m"));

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

        Self {
            is_hover,
            gid: hit.gid.clone(),
            feature_id: hit.feature_id,
            layer: hit.layer_name.clone(),
            kind,
            height,
            summary: parts.join(" · "),
        }
    }
}

/// Atomic snapshot pushed from `MapRuntime` into `MapUiModel`.
#[derive(Clone, Debug)]
pub struct MapUiSnapshot {
    pub scene_changed: bool,
    pub highlight_changed: bool,
    pub preset: MapPreset,
    pub projection: ProjectionMode,
    pub dark: bool,
    pub show_basemap: bool,
    pub show_buildings: bool,
    pub show_amap_overlay: bool,
    pub show_dual_3d: bool,
    pub show_grid: bool,
    pub has_cjk: bool,
    pub fps: u16,
    pub zoom_centi: i32,
    pub pitch_deg: i16,
    pub bearing_deg: i16,
    pub center_lon_e4: i32,
    pub center_lat_e4: i32,
    pub loaded_tiles: usize,
    pub pending_tiles: usize,
    pub error_tiles: usize,
    pub rendered_features: usize,
    pub rendered_buildings: usize,
    pub provider_badge: String,
    pub picked: Option<PickedFeature>,
}

/// Reactive application UI model registered via `app.add_model(...)`.
///
/// `#[observe]` fields and derived `#[observe]` getters publish ONLY when their values change,
/// keeping idle frames allocation- and redraw-free while driving `MapCanvas`, `MapHighlightCanvas`,
/// the HUD card, toolbar chips, compass readout, and feature inspector reactively.
#[model]
pub struct MapUiModel {
    /// Increments on ANY visual update (including hover/selection) — watched by `MapHighlightCanvas`.
    #[observe]
    pub revision: u64,
    /// Increments ONLY when base map geometry changes (camera, tiles, theme, toggles) — watched by
    /// `MapCanvas` so hover/selection never rebuilds or re-rasterizes the compiled base scene.
    #[observe]
    pub scene_revision: u64,
    #[observe]
    pub preset: MapPreset,
    #[observe]
    pub projection: ProjectionMode,
    #[observe]
    pub dark: bool,
    #[observe]
    pub show_basemap: bool,
    #[observe]
    pub show_buildings: bool,
    #[observe]
    pub show_amap_overlay: bool,
    #[observe]
    pub show_dual_3d: bool,
    #[observe]
    pub show_grid: bool,
    #[observe]
    pub has_cjk: bool,
    #[observe]
    pub fps: u16,
    #[observe]
    pub zoom_centi: i32,
    #[observe]
    pub pitch_deg: i16,
    #[observe]
    pub bearing_deg: i16,
    #[observe]
    pub center_lon_e4: i32,
    #[observe]
    pub center_lat_e4: i32,
    #[observe]
    pub loaded_tiles: usize,
    #[observe]
    pub pending_tiles: usize,
    #[observe]
    pub error_tiles: usize,
    #[observe]
    pub rendered_features: usize,
    #[observe]
    pub rendered_buildings: usize,
    #[observe]
    pub provider_badge: String,
    #[observe]
    pub picked: Option<PickedFeature>,
}

#[model]
impl MapUiModel {
    pub fn from_snapshot(snapshot: MapUiSnapshot) -> Self {
        Self {
            revision: 1,
            scene_revision: 1,
            preset: snapshot.preset,
            projection: snapshot.projection,
            dark: snapshot.dark,
            show_basemap: snapshot.show_basemap,
            show_buildings: snapshot.show_buildings,
            show_amap_overlay: snapshot.show_amap_overlay,
            show_dual_3d: snapshot.show_dual_3d,
            show_grid: snapshot.show_grid,
            has_cjk: snapshot.has_cjk,
            fps: snapshot.fps,
            zoom_centi: snapshot.zoom_centi,
            pitch_deg: snapshot.pitch_deg,
            bearing_deg: snapshot.bearing_deg,
            center_lon_e4: snapshot.center_lon_e4,
            center_lat_e4: snapshot.center_lat_e4,
            loaded_tiles: snapshot.loaded_tiles,
            pending_tiles: snapshot.pending_tiles,
            error_tiles: snapshot.error_tiles,
            rendered_features: snapshot.rendered_features,
            rendered_buildings: snapshot.rendered_buildings,
            provider_badge: snapshot.provider_badge,
            picked: snapshot.picked,
        }
    }

    #[observe]
    pub fn title_text(&self) -> String {
        let preset_name = if self.has_cjk {
            self.preset.label()
        } else {
            self.preset.ascii_label()
        };
        format!("{preset_name} · mirui 0.62.0 · wgpu")
    }

    #[observe]
    pub fn fps_badge(&self) -> String {
        format!("{} FPS", self.fps)
    }

    #[observe]
    pub fn camera_text(&self) -> String {
        format!(
            "{}  z{:.2}  pitch {}°  brg {}°  |  {:.4}, {:.4}",
            self.projection.label(),
            f64::from(self.zoom_centi) / 100.0,
            self.pitch_deg,
            self.bearing_deg,
            f64::from(self.center_lon_e4) / 10_000.0,
            f64::from(self.center_lat_e4) / 10_000.0,
        )
    }

    #[observe]
    pub fn stats_text(&self) -> String {
        let err_suffix = if self.error_tiles > 0 {
            format!(" ({} err)", self.error_tiles)
        } else {
            String::new()
        };
        format!(
            "Tiles: {} ok / {} pending{}  |  Feats: {}  Bldgs: {}",
            self.loaded_tiles,
            self.pending_tiles,
            err_suffix,
            self.rendered_features,
            self.rendered_buildings,
        )
    }

    #[observe]
    pub fn compass_text(&self) -> String {
        format!("N {}°", self.bearing_deg)
    }

    #[observe]
    pub fn projection_label(&self) -> String {
        match self.projection {
            ProjectionMode::Perspective3D => "3D".to_string(),
            ProjectionMode::Globe3D => "Globe".to_string(),
        }
    }

    #[observe]
    pub fn is_globe(&self) -> bool {
        self.projection == ProjectionMode::Globe3D
    }

    #[observe]
    pub fn theme_label(&self) -> String {
        if self.dark {
            "Dark".to_string()
        } else {
            "Light".to_string()
        }
    }

    #[observe]
    pub fn has_picked(&self) -> bool {
        self.picked.is_some()
    }

    #[observe]
    pub fn inspector_text(&self) -> String {
        let Some(picked) = &self.picked else {
            return "Pick: hover/click feature | Drag: pan | Shift+Drag: orbit | G/T/B/1-4"
                .to_string();
        };
        let prefix = if picked.is_hover { "Hover" } else { "Selected" };
        format!("{prefix}: {}", picked.summary)
    }

    /// Synchronize reactive fields from a fresh `MapUiSnapshot`, updating only what changed.
    pub fn sync_snapshot(&mut self, snapshot: MapUiSnapshot) {
        if self.preset != snapshot.preset {
            self.preset = snapshot.preset;
        }
        if self.projection != snapshot.projection {
            self.projection = snapshot.projection;
        }
        if self.dark != snapshot.dark {
            self.dark = snapshot.dark;
        }
        if self.show_basemap != snapshot.show_basemap {
            self.show_basemap = snapshot.show_basemap;
        }
        if self.show_buildings != snapshot.show_buildings {
            self.show_buildings = snapshot.show_buildings;
        }
        if self.show_amap_overlay != snapshot.show_amap_overlay {
            self.show_amap_overlay = snapshot.show_amap_overlay;
        }
        if self.show_dual_3d != snapshot.show_dual_3d {
            self.show_dual_3d = snapshot.show_dual_3d;
        }
        if self.show_grid != snapshot.show_grid {
            self.show_grid = snapshot.show_grid;
        }
        if self.has_cjk != snapshot.has_cjk {
            self.has_cjk = snapshot.has_cjk;
        }
        if self.fps != snapshot.fps {
            self.fps = snapshot.fps;
        }
        if self.zoom_centi != snapshot.zoom_centi {
            self.zoom_centi = snapshot.zoom_centi;
        }
        if self.pitch_deg != snapshot.pitch_deg {
            self.pitch_deg = snapshot.pitch_deg;
        }
        if self.bearing_deg != snapshot.bearing_deg {
            self.bearing_deg = snapshot.bearing_deg;
        }
        if self.center_lon_e4 != snapshot.center_lon_e4 {
            self.center_lon_e4 = snapshot.center_lon_e4;
        }
        if self.center_lat_e4 != snapshot.center_lat_e4 {
            self.center_lat_e4 = snapshot.center_lat_e4;
        }
        if self.loaded_tiles != snapshot.loaded_tiles {
            self.loaded_tiles = snapshot.loaded_tiles;
        }
        if self.pending_tiles != snapshot.pending_tiles {
            self.pending_tiles = snapshot.pending_tiles;
        }
        if self.error_tiles != snapshot.error_tiles {
            self.error_tiles = snapshot.error_tiles;
        }
        if self.rendered_features != snapshot.rendered_features {
            self.rendered_features = snapshot.rendered_features;
        }
        if self.rendered_buildings != snapshot.rendered_buildings {
            self.rendered_buildings = snapshot.rendered_buildings;
        }
        if self.provider_badge != snapshot.provider_badge {
            self.provider_badge = snapshot.provider_badge;
        }
        let picked_changed = self.picked != snapshot.picked;
        if picked_changed {
            self.picked = snapshot.picked;
        }
        if snapshot.scene_changed {
            self.scene_revision = self.scene_revision.wrapping_add(1);
            self.revision = self.revision.wrapping_add(1);
        } else if snapshot.highlight_changed || picked_changed {
            self.revision = self.revision.wrapping_add(1);
        }
    }
}
