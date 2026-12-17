use std::sync::{Arc, Mutex};

use mirui::app::plugins::{FrameRateCapPlugin, StdInstantClockPlugin};
use mirui::prelude::*;
use mirui::render::wgpu::WgpuRendererFactory;
use mirui::surface::wgpu_surface::{PresentMode, WgpuConfig, WgpuSurface};

use amap_mvt::map_view::MapRuntime;
use amap_mvt::provider::load_dotenv_default;
use amap_mvt::tiles::MapSourcesConfig;
use amap_mvt::ui::mount_map_ui;

const WINDOW_WIDTH: u16 = 1360;
const WINDOW_HEIGHT: u16 = 860;

fn main() {
    // Load optional `.env` before reading config (never overrides already-exported shell env vars).
    let _ = load_dotenv_default();
    // Non-blocking startup: reads local disk cache if warm and defers TileJSON HTTP discovery to workers.
    let config = MapSourcesConfig::from_env_nonblocking();

    // Initialize MapRuntime (including CJK font atlas & background tile workers) BEFORE opening the
    // native window so the macOS runloop never stalls on an un-pumped window during startup.
    let mut runtime = MapRuntime::new(f64::from(WINDOW_WIDTH), f64::from(WINDOW_HEIGHT), config);
    let font_manager = runtime.font_atlas.create_font_manager();
    runtime.font_revision_synced = runtime.font_atlas.revision();
    let state = Arc::new(Mutex::new(runtime));

    // Use vsync-paced presentation and 1x samples (native Retina 2x HiDPI already provides crisp
    // 4x physical pixel density without the 4x MSAA bandwidth cost on dense vector maps).
    let wgpu_config = WgpuConfig {
        present_mode: Some(PresentMode::AutoVsync),
        samples: 1,
        ..WgpuConfig::default()
    };
    let surface = WgpuSurface::with_config(
        "AMap + OpenFreeMap 3D Vector Map (mirui 0.62.0 · wgpu)",
        WINDOW_WIDTH,
        WINDOW_HEIGHT,
        wgpu_config,
    )
    .expect("initialize WgpuSurface");

    let mut app = App::builder(surface)
        .with_config(AppConfig::desktop())
        .with_factory(WgpuRendererFactory::new())
        .with_fonts(font_manager)
        .build();
    app.with_default_systems();
    app.add_plugin(StdInstantClockPlugin);
    app.add_plugin(FrameRateCapPlugin::new(60));
    let _ui = mount_map_ui(&mut app, state);

    // Pump macOS winit events and settle layout once before the first GPU present so transient
    // startup SurfaceUnavailable warnings never fire, then drive via 60 FPS paced demand ticks.
    if !app.update_tick() {
        while !app.tick() {}
    }
}
