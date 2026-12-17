use std::sync::{Arc, Mutex};

use mirui::app::App;
use mirui::app::plugins::{FrameRateCapPlugin, StdInstantClockPlugin};
use mirui::render::wgpu::WgpuRendererFactory;
use mirui::surface::wgpu_surface::{PresentMode, WgpuConfig, WgpuSurface};

use amap_mvt::map_view::{MapRuntime, mount_map_app};
use amap_mvt::provider::load_dotenv_default;
use amap_mvt::tiles::MapSourcesConfig;

const WINDOW_WIDTH: u16 = 1360;
const WINDOW_HEIGHT: u16 = 860;

fn main() {
    // Load optional `.env` before reading config (never overrides already-exported shell env vars).
    let _ = load_dotenv_default();
    // Non-blocking startup: reads local disk cache if warm and defers TileJSON HTTP discovery to workers.
    let config = MapSourcesConfig::from_env_nonblocking();

    // Initialize MapRuntime (including CJK font atlas & background tile workers) BEFORE opening the
    // native window so the macOS runloop never stalls on an un-pumped window during startup.
    let state = Arc::new(Mutex::new(MapRuntime::new(
        f64::from(WINDOW_WIDTH),
        f64::from(WINDOW_HEIGHT),
        config,
    )));

    // Use vsync-paced presentation and 1x samples (native Retina 2x HiDPI already provides crisp
    // 4x physical pixel density without the 4x MSAA bandwidth cost on dense vector maps).
    let wgpu_config = WgpuConfig {
        present_mode: Some(PresentMode::AutoVsync),
        samples: 1,
        ..WgpuConfig::default()
    };
    let backend = WgpuSurface::with_config(
        "AMap + OpenFreeMap 3D Vector Map (mirui 0.61.2 · wgpu)",
        WINDOW_WIDTH,
        WINDOW_HEIGHT,
        wgpu_config,
    )
    .expect("initialize WgpuSurface");

    let mut app = App::with_factory(backend, WgpuRendererFactory::new());
    app.add_plugin(StdInstantClockPlugin);
    app.add_plugin(FrameRateCapPlugin::new(60));
    let _hud = mount_map_app(&mut app, state);

    // Drive via demand-driven ticks (which pump macOS window events before the first render and
    // gracefully defer transient SurfaceUnavailable states while occluded/initializing).
    while !app.tick() {}
}
