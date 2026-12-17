//! Declarative `#[compose]` interface and `#[event]` action handlers for the 3D vector map.

use mirui::prelude::*;
use mirui::ui::widgets::ButtonSize;
use mirui::ui::{ComputedRect, IgnoreHitTest};

use crate::geo::MapPreset;
use crate::map_view::MapStateResource;
use crate::ui::canvas::map_viewport;
use crate::ui::model::MapUiModel;
use crate::ui::palette::theme_id_for;

/// Marker component attached to the interactive controls toolbar for hit-test exclusion.
#[component]
pub struct ControlsBar;

/// Layer visibility toggles wired through a single shared `#[event]` handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayerToggle {
    Basemap,
    Buildings,
    AmapOverlay,
    Dual3D,
    Grid,
}

#[event]
fn on_select_preset(ui: model!(MapUiModel), preset: MapPreset, runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.apply_preset(preset);
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_toggle_projection(ui: model!(MapUiModel), runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.toggle_projection();
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_toggle_theme(ui: model!(MapUiModel), runtime: res!(MapStateResource), commands: commands!()) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.toggle_theme();
        guard.take_ui_snapshot()
    };
    let dark = snapshot.dark;
    ui.sync_snapshot(snapshot);
    commands.set_theme(theme_id_for(dark));
}

#[event]
fn on_toggle_layer(ui: model!(MapUiModel), layer: LayerToggle, runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        match layer {
            LayerToggle::Basemap => guard.toggle_basemap(),
            LayerToggle::Buildings => guard.toggle_buildings(),
            LayerToggle::AmapOverlay => guard.toggle_amap_overlay(),
            LayerToggle::Dual3D => guard.toggle_dual_3d(),
            LayerToggle::Grid => guard.toggle_grid(),
        }
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_reset_north(ui: model!(MapUiModel), runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.reset_north();
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_adjust_pitch(ui: model!(MapUiModel), delta_deg: i8, runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.viewport.adjust_pitch(f64::from(delta_deg));
        guard.refresh_visible();
        guard.dirty = true;
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_zoom_step(ui: model!(MapUiModel), delta_tenths: i8, runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.zoom_step(f64::from(delta_tenths) / 10.0);
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

#[event]
fn on_reset_view(ui: model!(MapUiModel), runtime: res!(MapStateResource)) {
    let snapshot = {
        let mut guard = runtime.lock();
        guard.reset_view();
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
}

/// Application-level keyboard shortcut handler (`Q/E/R/F`, `+/-`, `G/T/B/D`, `1-4`, `0`, `Shift`).
#[event]
pub fn on_keyboard(
    input: event!(Key),
    ui: model!(MapUiModel),
    runtime: res!(MapStateResource),
    commands: commands!(),
) -> bool {
    let mut theme_changed_to = None;
    let snapshot = {
        let mut guard = runtime.lock();
        if let Some(mods) = input.modifiers {
            guard.shift_down = mods.shift;
        }
        if matches!(
            input.physical,
            Some(PhysicalKey::ShiftLeft | PhysicalKey::ShiftRight)
        ) {
            guard.shift_down = input.pressed;
        }
        if !input.pressed {
            return false;
        }
        let Some(key) = input.physical else {
            return false;
        };
        let handled = match key {
            PhysicalKey::KeyQ => {
                guard.viewport.adjust_bearing(-10.0);
                guard.refresh_visible();
                guard.dirty = true;
                true
            }
            PhysicalKey::KeyE => {
                guard.viewport.adjust_bearing(10.0);
                guard.refresh_visible();
                guard.dirty = true;
                true
            }
            PhysicalKey::KeyR => {
                guard.viewport.adjust_pitch(5.0);
                guard.refresh_visible();
                guard.dirty = true;
                true
            }
            PhysicalKey::KeyF => {
                guard.viewport.adjust_pitch(-5.0);
                guard.refresh_visible();
                guard.dirty = true;
                true
            }
            PhysicalKey::Equal | PhysicalKey::NumpadAdd => {
                guard.zoom_step(0.5);
                true
            }
            PhysicalKey::Minus | PhysicalKey::NumpadSubtract => {
                guard.zoom_step(-0.5);
                true
            }
            PhysicalKey::KeyG => {
                guard.toggle_projection();
                true
            }
            PhysicalKey::KeyT => {
                guard.toggle_theme();
                theme_changed_to = Some(guard.theme.is_dark());
                true
            }
            PhysicalKey::KeyB => {
                guard.toggle_buildings();
                true
            }
            PhysicalKey::KeyD => {
                guard.toggle_dual_3d();
                true
            }
            PhysicalKey::Digit1 => {
                guard.apply_preset(MapPreset::Wangjing3D);
                true
            }
            PhysicalKey::Digit2 => {
                guard.apply_preset(MapPreset::HangzhouMvt);
                true
            }
            PhysicalKey::Digit3 => {
                guard.apply_preset(MapPreset::Lujiazui3D);
                true
            }
            PhysicalKey::Digit4 => {
                guard.apply_preset(MapPreset::Globe3D);
                true
            }
            PhysicalKey::Digit0 => {
                guard.reset_north_and_pitch();
                true
            }
            _ => false,
        };
        if handled {
            Some(guard.take_ui_snapshot())
        } else {
            None
        }
    };

    if let Some(snapshot) = snapshot {
        ui.sync_snapshot(snapshot);
        if let Some(dark) = theme_changed_to {
            commands.set_theme(theme_id_for(dark));
        }
        true
    } else {
        false
    }
}

/// Application-level wheel zoom handler centered at the cursor (ignores scrolling over controls).
#[event]
pub fn on_wheel(
    input: event!(Wheel),
    ui: model!(MapUiModel),
    runtime: res!(MapStateResource),
    controls: query!(ControlsBar, ComputedRect),
) -> bool {
    for (_, rect) in controls {
        let r = rect.0;
        if input.x >= r.x && input.x <= r.x + r.w && input.y >= r.y && input.y <= r.y + r.h {
            return false;
        }
    }
    let fx = f64::from(input.x.to_f32());
    let fy = f64::from(input.y.to_f32());
    let delta_zoom = (f64::from(input.dy.to_f32()) * 0.008).clamp(-0.85, 0.85);
    if delta_zoom.abs() <= 1e-6 {
        return true;
    }
    let snapshot = {
        let mut guard = runtime.lock();
        guard.pointer_pos = Some((fx, fy));
        guard.viewport.zoom_at_screen_point(delta_zoom, fx, fy);
        guard.viewport_dirty = true;
        guard.last_hover_query = None;
        guard.dirty = true;
        guard.take_ui_snapshot()
    };
    ui.sync_snapshot(snapshot);
    true
}

#[compose]
fn preset_chip(
    ui: model!(MapUiModel),
    preset: MapPreset,
    id: &'static str,
    label: &'static str,
) -> Entity {
    ui! {
        Button (
            id: id,
            size: ButtonSize::Compact,
            class: ${ ("chip", (ui.preset() == preset).then_some("chip.active")) },
            grow: 1,
            text: label
        ) on Tap(on_select_preset::callback(ui, preset))
    }
}

#[compose]
fn layer_chip(
    ui: model!(MapUiModel),
    layer: LayerToggle,
    id: &'static str,
    label: &'static str,
    active: prop!(bool),
) -> Entity {
    ui! {
        Button (
            id: id,
            size: ButtonSize::Compact,
            class: ${ ("chip", active.get().then_some("chip.active")) },
            grow: 1,
            text: label
        ) on Tap(on_toggle_layer::callback(ui, layer))
    }
}

#[compose]
fn hud_card(ui: model!(MapUiModel)) -> Entity {
    ui! {
        Column (
            id: "hud_panel",
            class: "hud-card",
            align: AlignItems::Stretch
        ) [
            IgnoreHitTest,
        ] {
            Row (align: AlignItems::Center, gap: 6, height: 20) {
                Text (text: ${ ui.title_text() }, class: "hud-title", grow: 1)
                View (class: "badge", style: StylePreset::FIXED) {
                    Text (text: ${ ui.fps_badge() }, class: "hud-badge-text")
                }
            }
            Text (text: ${ ui.provider_badge() }, class: "hud-provider")
            Text (text: ${ ui.camera_text() }, class: "hud-camera")
            Text (text: ${ ui.stats_text() }, class: "hud-meta")
            Text (
                text: ${ ui.inspector_text() },
                class: ${ if ui.has_picked() { "hud-inspector" } else { "hud-inspector.idle" } }
            )
        }
    }
}

#[compose]
fn controls_toolbar(ui: model!(MapUiModel), has_cjk: bool) -> Entity {
    let p1 = if has_cjk {
        MapPreset::Wangjing3D.label()
    } else {
        "Wangjing"
    };
    let p2 = if has_cjk {
        MapPreset::HangzhouMvt.label()
    } else {
        "Hangzhou"
    };
    let p3 = if has_cjk {
        MapPreset::Lujiazui3D.label()
    } else {
        "Lujiazui"
    };
    let p4 = if has_cjk {
        MapPreset::Globe3D.label()
    } else {
        "Globe3D"
    };

    ui! {
        Column (
            id: "controls_bar",
            class: "toolbar",
            align: AlignItems::Stretch
        ) [
            ControlsBar,
        ] {
            Row (gap: 5, align: AlignItems::Center) {
                preset_chip (ui, MapPreset::Wangjing3D, "btn_preset_wangjing", p1)
                preset_chip (ui, MapPreset::HangzhouMvt, "btn_preset_hangzhou", p2)
                preset_chip (ui, MapPreset::Lujiazui3D, "btn_preset_lujiazui", p3)
                preset_chip (ui, MapPreset::Globe3D, "btn_preset_globe", p4)
            }
            Row (gap: 4, align: AlignItems::Center) {
                Button (
                    id: "btn_projection",
                    size: ButtonSize::Compact,
                    class: ${ ("chip", ui.is_globe().then_some("chip.active")) },
                    grow: 1,
                    text: ${ ui.projection_label() }
                ) on Tap(on_toggle_projection::callback(ui))
                Button (
                    id: "btn_theme",
                    size: ButtonSize::Compact,
                    class: ${ ("chip", ui.dark().then_some("chip.active")) },
                    grow: 1,
                    text: ${ ui.theme_label() }
                ) on Tap(on_toggle_theme::callback(ui))
                layer_chip (
                    ui,
                    LayerToggle::Basemap,
                    "btn_basemap",
                    "Base",
                    ${ ui.show_basemap() }
                )
                layer_chip (
                    ui,
                    LayerToggle::Buildings,
                    "btn_buildings",
                    "3D",
                    ${ ui.show_buildings() }
                )
                layer_chip (
                    ui,
                    LayerToggle::AmapOverlay,
                    "btn_amap",
                    "AMap",
                    ${ ui.show_amap_overlay() }
                )
                layer_chip (
                    ui,
                    LayerToggle::Dual3D,
                    "btn_dual_3d",
                    "Dual3D",
                    ${ ui.show_dual_3d() }
                )
                layer_chip (
                    ui,
                    LayerToggle::Grid,
                    "btn_grid",
                    "Grid",
                    ${ ui.show_grid() }
                )
            }
            Row (gap: 5, align: AlignItems::Center) {
                Button (
                    id: "btn_compass",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 82,
                    gap: 4
                ) {
                    Icon (path: ICON_ARROW_UP, color: ColorToken::Primary, frame: 13)
                    Text (text: ${ ui.compass_text() }, font_size: 11)
                } on Tap(on_reset_north::callback(ui))
                Button (
                    id: "btn_pitch_down",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 72,
                    gap: 3
                ) {
                    Icon (path: ICON_CHEVRON_DOWN, color: ColorToken::OnSurface, frame: 13)
                    Text ("Pitch", font_size: 11)
                } on Tap(on_adjust_pitch::callback(ui, -10))
                Button (
                    id: "btn_pitch_up",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 72,
                    gap: 3
                ) {
                    Icon (path: ICON_CHEVRON_UP, color: ColorToken::OnSurface, frame: 13)
                    Text ("Pitch", font_size: 11)
                } on Tap(on_adjust_pitch::callback(ui, 10))
                Spacer ()
                Button (
                    id: "btn_zoom_out",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 42
                ) {
                    Icon (path: ICON_MINUS, color: ColorToken::OnSurface, frame: 14)
                } on Tap(on_zoom_step::callback(ui, -5))
                Button (
                    id: "btn_zoom_in",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 42
                ) {
                    Icon (path: ICON_PLUS, color: ColorToken::OnSurface, frame: 14)
                } on Tap(on_zoom_step::callback(ui, 5))
                Button (
                    id: "btn_reset",
                    size: ButtonSize::Compact,
                    class: "icon-btn",
                    width: 74,
                    gap: 4
                ) {
                    Icon (path: ICON_HOME, color: ColorToken::OnSurface, frame: 13)
                    Text ("Reset", font_size: 11)
                } on Tap(on_reset_view::callback(ui))
            }
        }
    }
}

/// Root declarative map interface: full-viewport custom map canvas + floating HUD & controls.
#[compose]
pub fn map_interface(ui: model!(MapUiModel), has_cjk: bool) {
    ui! {
        Stack (style: StylePreset::FILL) {
            map_viewport (ui)
            Column (
                padding: (10, 8),
                gap: 6,
                align: AlignItems::FlexStart
            ) [
                IgnoreHitTest,
            ] {
                hud_card (ui)
                controls_toolbar (ui, has_cjk)
            }
        }
    };
}
