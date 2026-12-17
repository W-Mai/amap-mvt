use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use mirui::app::{App, AppConfig};
use mirui::input::event::input::PointerKind;
use mirui::prelude::draw::DrawCommand;
use mirui::render::canvas::{Canvas, Paint};
use mirui::render::factory::{RendererFactory, SwRendererFactory};
use mirui::render::font::Font;
use mirui::render::path::Path;
use mirui::render::raster::{FillRule, LineCap, LineJoin};
use mirui::render::renderer::{DrawRequest, RenderError, RenderRoute, Renderer};
use mirui::render::texture::Texture;
use mirui::render::wgpu::WgpuRendererFactory;
use mirui::render::{PosedGlyphs, PreparedDraw, SwRenderer};
use mirui::surface::framebuf::FramebufSurface;
use mirui::surface::wgpu_surface::{PresentMode, WgpuConfig, WgpuSurface};
use mirui::surface::{FramebufferAccess, InputEvent, Surface};
use mirui::types::{Color, Fixed, PhysicalRect, Point, Rect, Viewport};

use amap_mvt::font::CjkFontAtlas;
use amap_mvt::geo::MapPreset;
use amap_mvt::map_view::{mount_map_app, MapRuntime};
use amap_mvt::tiles::{
    amap_key_from_env, build_http_agent, fetch_openfreemap_tilejson_cached,
    fetch_tile_from_source_cached, AmapConfig, DiskTileCache, TileSource,
    OPENFREEMAP_FALLBACK_TEMPLATE,
};

#[derive(Default, Debug, Clone)]
struct DrawCounts {
    fill_rect: usize,
    fill_quad: usize,
    border: usize,
    line: usize,
    fill_path: usize,
    fill_path_cmds: usize,
    stroke_path: usize,
    stroke_path_cmds: usize,
    glyph_run: usize,
    blit: usize,
    other: usize,
}

impl DrawCounts {
    fn total(&self) -> usize {
        self.fill_rect
            + self.fill_quad
            + self.border
            + self.line
            + self.fill_path
            + self.stroke_path
            + self.glyph_run
            + self.blit
            + self.other
    }

    fn record(&mut self, cmd: &DrawCommand) {
        match cmd {
            DrawCommand::Fill { quad: Some(_), .. } => self.fill_quad += 1,
            DrawCommand::Fill { quad: None, .. } => self.fill_rect += 1,
            DrawCommand::Border { .. } => self.border += 1,
            DrawCommand::Line { .. } => self.line += 1,
            DrawCommand::FillPath { path, .. } => {
                self.fill_path += 1;
                self.fill_path_cmds += path.commands().len();
            }
            DrawCommand::StrokePath { path, .. } => {
                self.stroke_path += 1;
                self.stroke_path_cmds += path.commands().len();
            }
            DrawCommand::GlyphRun { .. } | DrawCommand::PosedGlyphRun { .. } => self.glyph_run += 1,
            DrawCommand::Blit { .. } => self.blit += 1,
            _ => self.other += 1,
        }
    }
}

struct CountingFactory {
    inner: SwRendererFactory,
    counts: Rc<RefCell<DrawCounts>>,
    skip_raster: bool,
}

impl mirui::core::cache::InspectCaches for CountingFactory {}

struct CountingRenderer<'a> {
    inner: SwRenderer<'a>,
    counts: Rc<RefCell<DrawCounts>>,
    skip_raster: bool,
}

impl<B: FramebufferAccess + Surface> RendererFactory<B> for CountingFactory {
    type Renderer<'a>
        = CountingRenderer<'a>
    where
        Self: 'a,
        B: 'a;

    fn make<'a>(&'a mut self, backend: &'a mut B, transform: &Viewport) -> CountingRenderer<'a> {
        CountingRenderer {
            inner: self.inner.make(backend, transform),
            counts: Rc::clone(&self.counts),
            skip_raster: self.skip_raster,
        }
    }
}

impl Renderer for CountingRenderer<'_> {
    type TargetState = ();

    fn route(&self, request: &DrawRequest<'_, '_>) -> Result<RenderRoute, RenderError> {
        self.inner.route(request)
    }

    fn prepare<'data>(
        &mut self,
        request: DrawRequest<'_, 'data>,
        route: RenderRoute,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Result<PreparedDraw<'data>, RenderError>> {
        self.inner.prepare(request, route, cx)
    }

    fn submit(&mut self, draw: &PreparedDraw<'_>) -> Result<(), RenderError> {
        self.counts.borrow_mut().record(draw.request().command);
        if self.skip_raster {
            Ok(())
        } else {
            self.inner.submit(draw)
        }
    }

    fn flush(&mut self) -> Result<(), RenderError> {
        if self.skip_raster {
            Ok(())
        } else {
            Renderer::flush(&mut self.inner)
        }
    }
}

impl Canvas for CountingRenderer<'_> {
    fn fill_path(&mut self, path: &Path, clip: &Rect, paint: &Paint, opa: u8, fill_rule: FillRule) {
        if !self.skip_raster {
            self.inner.fill_path(path, clip, paint, opa, fill_rule);
        }
    }
    fn stroke_path(
        &mut self,
        path: &Path,
        clip: &Rect,
        width: Fixed,
        paint: &Paint,
        opa: u8,
        cap: LineCap,
        join: LineJoin,
        miter_limit: Fixed,
        dash: &[Fixed],
    ) {
        if !self.skip_raster {
            self.inner
                .stroke_path(path, clip, width, paint, opa, cap, join, miter_limit, dash);
        }
    }
    fn blit(
        &mut self,
        src: &Texture,
        src_rect: &Rect,
        dst: Point,
        dst_size: Point,
        clip: &Rect,
        opa: u8,
        radius: Fixed,
        composite: mirui::prelude::draw::CompositeMode,
    ) {
        if !self.skip_raster {
            self.inner
                .blit(src, src_rect, dst, dst_size, clip, opa, radius, composite);
        }
    }
    fn clear(&mut self, area: &PhysicalRect, color: &Color) {
        if !self.skip_raster {
            self.inner.clear(area, color);
        }
    }
    fn draw_glyph_run(
        &mut self,
        pos: &Point,
        glyphs: &[textflow::shaping::PositionedGlyph],
        font: &Font,
        clip: &Rect,
        color: &Color,
        opa: u8,
    ) {
        if !self.skip_raster {
            self.inner
                .draw_glyph_run(pos, glyphs, font, clip, color, opa);
        }
    }
    fn draw_posed_glyph_run(
        &mut self,
        pos: &Point,
        glyphs: PosedGlyphs<'_>,
        font: &Font,
        clip: &Rect,
        color: &Color,
        opa: u8,
    ) {
        if !self.skip_raster {
            self.inner
                .draw_posed_glyph_run(pos, glyphs, font, clip, color, opa);
        }
    }
    fn flush(&mut self) -> Result<(), RenderError> {
        if self.skip_raster {
            Ok(())
        } else {
            Canvas::flush(&mut self.inner)
        }
    }
}

fn main() {
    let profile = if cfg!(debug_assertions) {
        "dev"
    } else {
        "release"
    };
    println!("=== amap-mvt AFTER-FIX PROFILE ({profile}, Wangjing3D 1360x860) ===");

    let disk_cache = DiskTileCache::from_env();
    let t0 = Instant::now();
    let agent = build_http_agent();
    let template = fetch_openfreemap_tilejson_cached(&agent, &disk_cache)
        .unwrap_or_else(|_| OPENFREEMAP_FALLBACK_TEMPLATE.to_string());
    println!(
        "TileJSON discovery (cached): {:.2} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );

    let t_font = Instant::now();
    let _atlas = CjkFontAtlas::try_load_system();
    println!(
        "CjkFontAtlas::try_load_system(): {:.2} ms",
        t_font.elapsed().as_secs_f64() * 1000.0
    );

    let width: u16 = 1360;
    let height: u16 = 860;
    let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
        MapPreset::Wangjing3D,
        f64::from(width),
        f64::from(height),
    )));

    let (base_coords, wj_coords) = {
        let g = state.lock().unwrap();
        (g.visible_basemap_tiles.clone(), g.visible_tiles.clone())
    };
    println!(
        "Visible coords: basemap={}, wangjing={}",
        base_coords.len(),
        wj_coords.len()
    );

    // Deduplicate clamped coords and load real live tiles (populates disk cache on 1st pass).
    let ofm_source = TileSource::UrlTemplate(template);
    let amap_source = amap_key_from_env().map(|k| TileSource::Amap(AmapConfig::wangjing_3d(k)));

    let t_fetch = Instant::now();
    let mut loaded_base = 0usize;
    let mut seen_base = std::collections::HashSet::new();
    let mut unique_base = Vec::new();
    for &raw in &base_coords {
        let c = raw.clamp_zoom(14);
        if !seen_base.insert(c) {
            continue;
        }
        unique_base.push(c);
        if let Ok(Some(tile)) = fetch_tile_from_source_cached(&agent, &ofm_source, &disk_cache, c) {
            let arc = Arc::new(tile);
            let mut g = state.lock().unwrap();
            g.ingest_tile_glyphs(&arc);
            g.basemap_tiles.insert_loaded(c, arc);
            loaded_base += 1;
        }
    }
    let mut loaded_wj = 0usize;
    let mut seen_wj = std::collections::HashSet::new();
    let mut unique_wj = Vec::new();
    if let Some(ref amap_src) = amap_source {
        for &raw in &wj_coords {
            let c = raw.clamp_zoom(16);
            if !seen_wj.insert(c) {
                continue;
            }
            unique_wj.push(c);
            if let Ok(Some(tile)) = fetch_tile_from_source_cached(&agent, amap_src, &disk_cache, c)
            {
                let arc = Arc::new(tile);
                let mut g = state.lock().unwrap();
                g.ingest_tile_glyphs(&arc);
                g.wangjing_tiles.insert_loaded(c, arc);
                loaded_wj += 1;
            }
        }
    }
    state.lock().unwrap().refresh_visible();
    let fetch_ms = t_fetch.elapsed().as_secs_f64() * 1000.0;

    // Measure warm disk cache hit latency (read + MVT decode) for all loaded tiles!
    let t_disk_hit = Instant::now();
    let mut disk_loaded = 0usize;
    for &c in &unique_base {
        if let Ok(Some(_)) = fetch_tile_from_source_cached(&agent, &ofm_source, &disk_cache, c) {
            disk_loaded += 1;
        }
    }
    if let Some(ref amap_src) = amap_source {
        for &c in &unique_wj {
            if let Ok(Some(_)) = fetch_tile_from_source_cached(&agent, amap_src, &disk_cache, c) {
                disk_loaded += 1;
            }
        }
    }
    let disk_hit_total_ms = t_disk_hit.elapsed().as_secs_f64() * 1000.0;
    let disk_hit_per_tile_ms = disk_hit_total_ms / disk_loaded.max(1) as f64;

    println!(
        "Loaded live tiles: basemap={loaded_base}, wangjing={loaded_wj} in {fetch_ms:.2} ms (total features={})",
        state.lock().unwrap().rendered_features
    );
    println!(
        "Warm disk-cache hit + decode ({disk_loaded} tiles): total={disk_hit_total_ms:.2} ms ({disk_hit_per_tile_ms:.2} ms/tile) | cache stats={:?}",
        disk_cache.stats()
    );

    // 1. Measure pure CPU scene build + DrawCommand counts (skip_raster = true)
    let counts = Rc::new(RefCell::new(DrawCounts::default()));
    {
        let fb = FramebufSurface::new(width, height, |_, _| {});
        let factory = CountingFactory {
            inner: SwRendererFactory::new(),
            counts: Rc::clone(&counts),
            skip_raster: true,
        };
        let mut app = App::builder(fb)
            .with_config(AppConfig::desktop())
            .with_factory(factory)
            .build();
        let _hud = mount_map_app(&mut app, Arc::clone(&state));

        let t_cold_cpu = Instant::now();
        app.step();
        let cold_cpu_ms = t_cold_cpu.elapsed().as_secs_f64() * 1000.0;
        let cold_counts = counts.borrow().clone();

        counts.borrow_mut().clone_from(&DrawCounts::default());
        let t_idle_cpu = Instant::now();
        app.step();
        let idle_cpu_ms = t_idle_cpu.elapsed().as_secs_f64() * 1000.0;
        let idle_counts = counts.borrow().clone();

        // Pick a building point and ground point for hover tests
        let bldg_pt = {
            let g = state.lock().unwrap();
            g.projected_buildings
                .iter()
                .rev()
                .find_map(|b| {
                    let r = b.roofs.first()?;
                    let cx = r.exterior.iter().map(|p| p.0).sum::<f64>() / r.exterior.len() as f64;
                    let cy = r.exterior.iter().map(|p| p.1).sum::<f64>() / r.exterior.len() as f64;
                    (cx > 550.0 && cx < 1300.0 && cy > 260.0 && cy < 820.0).then_some((cx, cy))
                })
                .unwrap_or((800.0, 500.0))
        };

        // Direct hit_test timing
        let t_pick_bldg = Instant::now();
        let hit_bldg = state.lock().unwrap().pick_at(bldg_pt.0, bldg_pt.1);
        let pick_bldg_ms = t_pick_bldg.elapsed().as_secs_f64() * 1000.0;

        let t_pick_miss = Instant::now();
        let _hit_sky = state.lock().unwrap().pick_at(900.0, 20.0);
        let pick_miss_ms = t_pick_miss.elapsed().as_secs_f64() * 1000.0;

        // Stationary hover move (building -> different pixel -> empty)
        counts.borrow_mut().clone_from(&DrawCounts::default());
        let t_hover_cpu = Instant::now();
        app.send_input(InputEvent::PointerMove {
            kind: PointerKind::Mouse,
            id: 0,
            x: Fixed::from_f32(bldg_pt.0 as f32),
            y: Fixed::from_f32(bldg_pt.1 as f32),
        });
        app.step();
        let hover_cpu_ms = t_hover_cpu.elapsed().as_secs_f64() * 1000.0;
        let hover_counts = counts.borrow().clone();

        // Pan 5 frames (CPU only)
        let t_pan_cpu = Instant::now();
        for i in 0..5 {
            state.lock().unwrap().viewport.pan_by_pixels(25.0, 12.0);
            state.lock().unwrap().refresh_visible();
            state.lock().unwrap().dirty = true;
            app.step();
            let _ = i;
        }
        let pan_cpu_avg_ms = t_pan_cpu.elapsed().as_secs_f64() * 1000.0 / 5.0;

        // Capture compiled_scene breakdown BEFORE resetting preset
        let (
            g_fill,
            g_fill_cmds,
            g_stroke,
            g_stroke_cmds,
            b_quad,
            b_fill,
            b_fill_cmds,
            b_stroke,
            b_stroke_cmds,
        ) = {
            let g = state.lock().unwrap();
            g.compiled_scene
                .as_ref()
                .map(|s| {
                    use amap_mvt::scene::CachedDrawOp;
                    let mut gf = 0;
                    let mut gfc = 0;
                    let mut gs = 0;
                    let mut gsc = 0;
                    for o in &s.ground_ops {
                        match o {
                            CachedDrawOp::FillPath { path, .. } => {
                                gf += 1;
                                gfc += path.commands().len();
                            }
                            CachedDrawOp::StrokePath { path, .. } => {
                                gs += 1;
                                gsc += path.commands().len();
                            }
                            _ => {}
                        }
                    }
                    let mut bq = 0;
                    let mut bf = 0;
                    let mut bfc = 0;
                    let mut bs = 0;
                    let mut bsc = 0;
                    for o in &s.building_ops {
                        match o {
                            CachedDrawOp::FillQuad { .. } => {
                                bq += 1;
                            }
                            CachedDrawOp::FillPath { path, .. } => {
                                bf += 1;
                                bfc += path.commands().len();
                            }
                            CachedDrawOp::StrokePath { path, .. } => {
                                bs += 1;
                                bsc += path.commands().len();
                            }
                            _ => {}
                        }
                    }
                    (gf, gfc, gs, gsc, bq, bf, bfc, bs, bsc)
                })
                .unwrap_or_default()
        };

        // Reset back to Wangjing3D for full raster benchmark
        state.lock().unwrap().apply_preset(MapPreset::Wangjing3D);

        println!("--- CPU Scene Build (no raster) ---");
        {
            let g = state.lock().unwrap();
            println!(
                "Rendered buildings: {} | scene_builds={} scene_cache_hits={} | ground(FillPath={g_fill}/{g_fill_cmds}cmds, StrokePath={g_stroke}/{g_stroke_cmds}cmds) bldg(FillQuad={b_quad}, FillPath={b_fill}/{b_fill_cmds}cmds, StrokePath={b_stroke}/{b_stroke_cmds}cmds)",
                g.rendered_buildings, g.scene_build_count, g.scene_cache_hits
            );
        }
        println!(
            "Cold frame CPU: {cold_cpu_ms:.2} ms | draws={} ({cold_counts:?})",
            cold_counts.total()
        );
        println!(
            "Idle frame CPU: {idle_cpu_ms:.2} ms | draws={}",
            idle_counts.total()
        );
        println!("Hover pick_at(building, hit={}): {pick_bldg_ms:.3} ms | pick_at(sky): {pick_miss_ms:.3} ms", hit_bldg.is_some());
        println!(
            "Hover move frame CPU: {hover_cpu_ms:.2} ms | draws={}",
            hover_counts.total()
        );
        println!("Pan frame CPU avg (5 frames): {pan_cpu_avg_ms:.2} ms");
    }

    // 2. Full App::headless (includes Lyon tessellation + SW rasterization)
    {
        let mut app = App::headless(width, height);
        let _hud = mount_map_app(&mut app, Arc::clone(&state));

        let t_cold = Instant::now();
        app.step();
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

        let t_idle = Instant::now();
        app.step();
        let idle_ms = t_idle.elapsed().as_secs_f64() * 1000.0;

        let bldg_pt = {
            let g = state.lock().unwrap();
            g.projected_buildings
                .iter()
                .rev()
                .find_map(|b| {
                    let r = b.roofs.first()?;
                    let cx = r.exterior.iter().map(|p| p.0).sum::<f64>() / r.exterior.len() as f64;
                    let cy = r.exterior.iter().map(|p| p.1).sum::<f64>() / r.exterior.len() as f64;
                    (cx > 550.0 && cx < 1300.0 && cy > 260.0 && cy < 820.0).then_some((cx, cy))
                })
                .unwrap_or((800.0, 500.0))
        };

        let t_hover = Instant::now();
        app.send_input(InputEvent::PointerMove {
            kind: PointerKind::Mouse,
            id: 0,
            x: Fixed::from_f32(bldg_pt.0 as f32),
            y: Fixed::from_f32(bldg_pt.1 as f32),
        });
        app.step();
        let hover_ms = t_hover.elapsed().as_secs_f64() * 1000.0;

        let pan_frames = 3;
        let t_pan = Instant::now();
        for _ in 0..pan_frames {
            state.lock().unwrap().viewport.pan_by_pixels(20.0, 10.0);
            state.lock().unwrap().refresh_visible();
            state.lock().unwrap().dirty = true;
            app.step();
        }
        let pan_avg_ms = t_pan.elapsed().as_secs_f64() * 1000.0 / f64::from(pan_frames);

        println!("--- Full mirui Headless SW Frame (CPU + SW Scanline Raster) ---");
        println!(
            "Cold frame:  {cold_ms:.2} ms ({:.1} FPS)",
            1000.0 / cold_ms.max(0.01)
        );
        println!("Idle frame:  {idle_ms:.2} ms");
        println!(
            "Hover frame: {hover_ms:.2} ms ({:.1} FPS)",
            1000.0 / hover_ms.max(0.01)
        );
        println!(
            "Pan avg ({pan_frames}f): {pan_avg_ms:.2} ms ({:.1} FPS)",
            1000.0 / pan_avg_ms.max(0.01)
        );
    }

    // 3. Real WGPU Metal GPU frame timing benchmark (cold, idle, hover, pan/orbit)
    if std::env::var("PROFILE_WGPU").as_deref() == Ok("1") {
        state.lock().unwrap().apply_preset(MapPreset::Wangjing3D);
        let wgpu_config = WgpuConfig {
            present_mode: Some(PresentMode::AutoNoVsync),
            samples: 1,
            ..WgpuConfig::default()
        };
        let backend =
            WgpuSurface::with_config("amap-mvt WGPU Benchmark", width, height, wgpu_config)
                .expect("init WgpuSurface");
        let mut app = App::builder(backend)
            .with_config(AppConfig::desktop())
            .with_factory(WgpuRendererFactory::new())
            .build();
        let _hud = mount_map_app(&mut app, Arc::clone(&state));

        // Warm up 2 ticks so Metal shader pipelines compile once and window maps cleanly.
        app.step();
        app.step();

        // Measure pure render() frames (CPU + Lyon + Metal GPU submit, without occluded pump_app_events jitter)
        {
            let mut g = state.lock().unwrap();
            g.compiled_scene = None;
            g.dirty = true;
        }
        let t_cold = Instant::now();
        let cold_ok = app.render().is_ok();
        let cold_wgpu_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

        let t_idle = Instant::now();
        let _ = app.render_dirty();
        let idle_wgpu_ms = t_idle.elapsed().as_secs_f64() * 1000.0;

        let bldg_pt = {
            let g = state.lock().unwrap();
            g.projected_buildings
                .iter()
                .rev()
                .find_map(|b| {
                    let r = b.roofs.first()?;
                    let cx = r.exterior.iter().map(|p| p.0).sum::<f64>() / r.exterior.len() as f64;
                    let cy = r.exterior.iter().map(|p| p.1).sum::<f64>() / r.exterior.len() as f64;
                    (cx > 550.0 && cx < 1300.0 && cy > 260.0 && cy < 820.0).then_some((cx, cy))
                })
                .unwrap_or((800.0, 500.0))
        };

        let hover_iters = 5;
        let mut hover_ok = 0usize;
        let t_hover = Instant::now();
        for i in 0..hover_iters {
            let px = if i % 2 == 0 { bldg_pt.0 } else { 900.0 };
            let py = if i % 2 == 0 { bldg_pt.1 } else { 20.0 };
            app.send_input(InputEvent::PointerMove {
                kind: PointerKind::Mouse,
                id: 0,
                x: Fixed::from_f32(px as f32),
                y: Fixed::from_f32(py as f32),
            });
            if app.render_dirty().is_ok() {
                hover_ok += 1;
            }
        }
        let hover_wgpu_ms = t_hover.elapsed().as_secs_f64() * 1000.0 / f64::from(hover_iters);

        let pan_frames = 10;
        let mut pan_ok = 0usize;
        let t_pan = Instant::now();
        // Simulate interactive drag pan/orbit (enables fast_lod while dragging, restores full detail on release).
        app.send_input(InputEvent::PointerDown {
            kind: PointerKind::Mouse,
            id: 0,
            x: Fixed::from_int(700),
            y: Fixed::from_int(450),
        });
        for i in 0..pan_frames {
            app.send_input(InputEvent::PointerMove {
                kind: PointerKind::Mouse,
                id: 0,
                x: Fixed::from_int(700 + (i + 1) * 14),
                y: Fixed::from_int(450 + (i + 1) * 6),
            });
            app.step();
            if state.lock().unwrap().scene_build_count > 0 {
                pan_ok += 1;
            }
        }
        app.send_input(InputEvent::PointerUp {
            kind: PointerKind::Mouse,
            id: 0,
            x: Fixed::from_int(700 + pan_frames * 14),
            y: Fixed::from_int(450 + pan_frames * 6),
        });
        app.step();
        let pan_wgpu_ms = t_pan.elapsed().as_secs_f64() * 1000.0 / f64::from(pan_frames + 1);

        println!("--- Real WGPU Metal Frame (CPU + Lyon + Metal GPU) ---");
        println!(
            "Cold frame (ok={cold_ok}):  {cold_wgpu_ms:.2} ms ({:.1} FPS)",
            1000.0 / cold_wgpu_ms.max(0.01)
        );
        println!("Idle frame (render_dirty): {idle_wgpu_ms:.2} ms");
        println!(
            "Hover avg ({hover_ok}/{hover_iters} ok): {hover_wgpu_ms:.2} ms ({:.1} FPS)",
            1000.0 / hover_wgpu_ms.max(0.01)
        );
        println!(
            "Pan/Orbit avg ({pan_ok}/{pan_frames} ok): {pan_wgpu_ms:.2} ms ({:.1} FPS)",
            1000.0 / pan_wgpu_ms.max(0.01)
        );
    }
}
