//! Idiomatic `mirui 0.62.0` declarative UI layer:
//! - [`model`]: reactive `#[model]` (`MapUiModel`) with `#[observe]` fields & derived getters
//! - [`palette`]: Light & Dark `Theme` palettes (`ColorToken`) + `StyleSheetPlugin` classes
//! - [`canvas`]: custom `#[component]` + `#[view]` map viewport layers (`MapCanvas`, `MapHighlightCanvas`)
//! - [`interface`]: declarative `#[compose]` + `ui!` layout and `#[event]` action handlers

pub mod canvas;
pub mod interface;
pub mod model;
pub mod palette;

use std::sync::{Arc, Mutex};

use mirui::app::plugin::Plugin;
use mirui::ecs::World;
use mirui::prelude::*;
use mirui::render::font::FontManager;
use mirui::surface::InputEvent;
use mirui::ui::ComputedRect;

use crate::map_view::{DragMode, MapRuntime, MapStateResource};
use crate::ui::canvas::{map_canvas_view_descriptor, map_highlight_view_descriptor};
use crate::ui::interface::{map_interface, on_keyboard, on_wheel};
pub use crate::ui::model::{MapUiModel, MapUiModelHandle, MapUiSnapshot, PickedFeature};
use crate::ui::palette::{install_themes, stylesheet_plugin, theme_id_for};

/// Scheduled ECS system that drains non-blocking background tile workers, syncs newly rasterized
/// CJK glyphs into `FontManager`, and pushes changed snapshots into `MapUiModel`.
#[system]
fn poll_map_runtime(
    ui: model!(MapUiModel),
    runtime: res!(MapStateResource),
    fonts: res!(FontManager),
    theme: res!(Theme),
    commands: commands!(),
) {
    let snapshot = {
        let mut guard = runtime.lock();
        if guard.viewport_dirty {
            guard.refresh_visible();
        }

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
        if guard.font_atlas.has_cjk() && rev != guard.font_revision_synced {
            guard.font_atlas.install_into_manager(&fonts);
            guard.font_revision_synced = rev;
        }

        if guard.dirty {
            Some(guard.take_ui_snapshot())
        } else {
            None
        }
    };

    if let Some(snapshot) = snapshot {
        let desired_theme = theme_id_for(snapshot.dark);
        if theme.id().as_str() != desired_theme {
            commands.set_theme(desired_theme);
        }
        ui.sync_snapshot(snapshot);
    }
}

/// Minimal pointer plugin solely for continuous map hover picking and left/right/shift drag
/// pan & orbit on the map canvas (ignoring pointer events inside `"controls_bar"`).
struct MapPointerPlugin {
    state: Arc<Mutex<MapRuntime>>,
    ui: MapUiModelHandle,
}

impl MapPointerPlugin {
    fn new(state: Arc<Mutex<MapRuntime>>, ui: MapUiModelHandle) -> Self {
        Self { state, ui }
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

    fn push_if_dirty(&self) {
        let snapshot = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.dirty {
                return;
            }
            guard.take_ui_snapshot()
        };
        self.ui.sync_snapshot(snapshot);
    }
}

impl<B, F> Plugin<B, F> for MapPointerPlugin
where
    B: Surface,
    F: RendererFactory<B>,
{
    fn build(&mut self, _app: &mut App<B, F>) {}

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
                            // Coalesce visible-tile refresh & HUD sync once per frame in poll_map_runtime.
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
                        self.push_if_dirty();
                    }
                    return false;
                }
                let changed = guard.update_hover(fx, fy);
                drop(guard);
                if changed {
                    self.push_if_dirty();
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
                            guard.last_hover_query = None;
                            guard.update_hover(fx, fy);
                            guard.dirty = true;
                        }
                    }
                    was
                };
                if was_dragging {
                    self.push_if_dirty();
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
                    self.push_if_dirty();
                }
                false
            }
            _ => false,
        }
    }
}

/// Mount the declarative `mirui 0.62.0` map UI (themes, stylesheet, custom map views, reactive
/// `MapUiModel`, keyboard/wheel `#[event]`s, tile-polling `#[system]`, and root `ui!` composition)
/// onto an `App` that already has its `FontManager` and default systems configured (e.g. via
/// `App::builder(surface).with_fonts(...)`).
pub fn mount_map_ui<B, F>(app: &mut App<B, F>, state: Arc<Mutex<MapRuntime>>) -> MapUiModelHandle
where
    B: Surface,
    F: RendererFactory<B>,
{
    let (init_snapshot, has_cjk, dark) = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let has_cjk = guard.font_atlas.has_cjk();
        let dark = guard.theme.is_dark();
        let snap = guard.take_ui_snapshot();
        (snap, has_cjk, dark)
    };

    install_themes(app, dark);
    app.add_plugin(stylesheet_plugin());
    app.with_widget(map_canvas_view_descriptor());
    app.with_widget(map_highlight_view_descriptor());
    app.add_resource(MapStateResource(Arc::clone(&state)));

    let ui = app
        .add_model(MapUiModel::from_snapshot(init_snapshot))
        .finish();

    app.add_system(poll_map_runtime::system(ui.clone()));
    app.on_event(Key::EVENT, on_keyboard::callback(ui.clone()));
    app.on_event(Wheel::EVENT, on_wheel::callback(ui.clone()));
    app.add_plugin(MapPointerPlugin::new(state, ui.clone()));

    let root = app.spawn_root().id();
    app.compose(root, map_interface(ui.clone(), has_cjk));

    ui
}

/// Convenience mounter that also installs `FontManager` via `App::set_fonts` and enables
/// `app.with_default_systems()` (ideal for headless tests and `App::headless(...)` harnesses).
pub fn mount_map_app<B, F>(app: &mut App<B, F>, state: Arc<Mutex<MapRuntime>>) -> MapUiModelHandle
where
    B: Surface,
    F: RendererFactory<B>,
{
    let font_manager = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let fm = guard.font_atlas.create_font_manager();
        guard.font_revision_synced = guard.font_atlas.revision();
        fm
    };
    app.set_fonts(font_manager);
    app.with_default_systems();
    mount_map_ui(app, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::MapPreset;
    use crate::ui::palette::{THEME_DARK_ID, THEME_LIGHT_ID};
    use mirui::input::event::input::PointerKind;

    fn tap_by_id<B: Surface, F: RendererFactory<B>>(app: &mut App<B, F>, id: &str) {
        let entity = app.world.find_by_id(id).expect("widget id present");
        let rect = app
            .world
            .get::<ComputedRect>(entity)
            .expect("widget computed rect")
            .0;
        let cx = rect.x + rect.w / 2;
        let cy = rect.y + rect.h / 2;
        app.send_input(InputEvent::PointerDown {
            kind: PointerKind::Mouse,
            id: 0,
            x: cx,
            y: cy,
        });
        app.send_input(InputEvent::PointerUp {
            kind: PointerKind::Mouse,
            id: 0,
            x: cx,
            y: cy,
        });
        app.step();
    }

    #[test]
    fn declarative_ui_switches_themes_presets_and_reactive_model_cleanly() {
        let mut app = App::headless(800, 600);
        let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
            MapPreset::Wangjing3D,
            800.0,
            600.0,
        )));
        let ui = mount_map_app(&mut app, Arc::clone(&state));
        app.step();

        // HUD and toolbar have crisp non-zero floating card rects.
        let hud_rect = app
            .world
            .get::<ComputedRect>(app.world.find_by_id("hud_panel").unwrap())
            .unwrap()
            .0;
        let bar_rect = app
            .world
            .get::<ComputedRect>(app.world.find_by_id("controls_bar").unwrap())
            .unwrap()
            .0;
        assert!(hud_rect.w > Fixed::from_int(400) && hud_rect.h > Fixed::from_int(80));
        assert!(bar_rect.w > Fixed::from_int(400) && bar_rect.h > Fixed::from_int(80));

        // Initial theme is Light (`amap-light`); tapping `btn_theme` switches BOTH map & mirui Theme.
        assert_eq!(app.theme().id().as_str(), THEME_LIGHT_ID);
        assert!(!ui.dark());
        tap_by_id(&mut app, "btn_theme");
        assert_eq!(app.theme().id().as_str(), THEME_DARK_ID);
        assert!(ui.dark());
        assert!(state.lock().unwrap().theme.is_dark());

        // Preset chip switches active preset reactively.
        assert_eq!(ui.preset(), MapPreset::Wangjing3D);
        tap_by_id(&mut app, "btn_preset_lujiazui");
        assert_eq!(ui.preset(), MapPreset::Lujiazui3D);
        assert_eq!(state.lock().unwrap().active_preset, MapPreset::Lujiazui3D);

        // Projection toggle updates `ui.is_globe()` and runtime projection.
        assert!(!ui.is_globe());
        tap_by_id(&mut app, "btn_projection");
        assert!(ui.is_globe());
    }
}
