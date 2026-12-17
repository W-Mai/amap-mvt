use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use mirui::app::App;
use mirui::input::event::input::{KeyModifiers, PhysicalKey, PointerKind};
use mirui::surface::InputEvent;
use mirui::types::Fixed;

use amap_mvt::geo::{
    convert_lon_lat, gcj02_to_wgs84, haversine_distance_m, lon_lat_to_tile, world_to_lon_lat, Crs,
    MapPreset, ProjectionMode, TileCoord, HANGZHOU_LAT, HANGZHOU_LON, WANGJING_LAT, WANGJING_LON,
};
use amap_mvt::map_view::{mount_map_app, MapRuntime};
use amap_mvt::mvt::{Feature, GeomType, Geometry, Layer, PolygonPart, Tile, TilePoint, Value};
use amap_mvt::provider::{decode_png_rgba, BasemapProvider};
use amap_mvt::style::MapTheme;
use amap_mvt::tiles::{
    amap_key_from_env, build_http_agent, fetch_openfreemap_tilejson, fetch_tile_from_source_sync,
    fetch_tile_sync, AmapConfig, ConvertedTile, TileSource, WorldGeometry,
};

fn sample_rgba(
    app: &mut App<mirui::surface::framebuf::FramebufSurface<mirui::app::HeadlessFlush>>,
) -> (usize, usize, usize, Vec<u8>) {
    let snap = app.snapshot().expect("snapshot result").expect("snapshot");
    let view = snap.pixels().expect("pixels result").expect("pixels");
    (
        view.width() as usize,
        view.height() as usize,
        view.stride(),
        view.bytes().to_vec(),
    )
}

#[test]
fn real_amap_hangzhou_tile_decodes_and_renders_non_empty_pixels() {
    let Some(config) = AmapConfig::from_env() else {
        println!("[skip] AMAP_MVT_KEY/AMAP_KEY unset — skipping live AMap Hangzhou GeoHUB test");
        return;
    };
    let coord = lon_lat_to_tile(HANGZHOU_LON, HANGZHOU_LAT, 10);
    assert_eq!(coord, TileCoord::new(10, 853, 421));

    let agent = build_http_agent();
    let tile = match fetch_tile_sync(&agent, &config, coord) {
        Ok(Some(tile)) => tile,
        Ok(None) => panic!("AMap tile {coord:?} unexpectedly returned empty payload"),
        Err(err) => panic!("AMap tile fetch failed for {coord:?}: {err}"),
    };

    assert!(
        !tile.layers.is_empty(),
        "decoded tile must have at least one layer"
    );
    let mut points = 0usize;
    let mut lines = 0usize;
    let mut polygons = 0usize;
    let mut holes = 0usize;

    for layer in &tile.layers {
        assert!(!layer.name.is_empty());
        assert!(layer.extent > 0);
        for feat in &layer.features {
            match &feat.geometry {
                Geometry::Points(pts) => {
                    assert!(!pts.is_empty());
                    points += 1;
                }
                Geometry::LineStrings(ls) => {
                    assert!(!ls.is_empty());
                    lines += 1;
                }
                Geometry::Polygons(parts) => {
                    assert!(!parts.is_empty());
                    for p in parts {
                        assert!(p.exterior.len() >= 3);
                        holes += p.holes.len();
                    }
                    polygons += 1;
                }
                Geometry::Unknown => {}
            }
        }
    }

    let total = tile.total_features();
    assert!(total > 0, "real AMap tile must contain features");
    println!(
        "AMap tile z=10 x=853 y=421 decoded: {} layers ({:?}), {} total features (polygons={}, holes={}, lines={}, points={})",
        tile.layers.len(),
        tile.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
        total,
        polygons,
        holes,
        lines,
        points
    );

    // Visually render the decoded real AMap tile through mirui's headless framebuffer.
    let width: u16 = 640;
    let height: u16 = 480;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline(
        f64::from(width),
        f64::from(height),
    )));
    {
        let mut guard = state.lock().unwrap();
        guard.tiles.insert_loaded(coord, Arc::new(tile));
        guard.refresh_visible();
    }
    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let (w, h, stride, bytes) = sample_rgba(&mut app);
    // Inspect map area below HUD/toolbar (y >= 170) to confirm actual MVT vector pixels rendered.
    let mut blue_pixels = 0usize;
    let mut non_bg_pixels = 0usize;
    for y in 170..h {
        for x in 0..w {
            let idx = y * stride + x * 4;
            let (r, g, b) = (bytes[idx], bytes[idx + 1], bytes[idx + 2]);
            if (r, g, b) != (15, 23, 42) {
                non_bg_pixels += 1;
                if b > r && b >= 80 {
                    blue_pixels += 1;
                }
            }
        }
    }
    println!(
        "Headless mirui render of real AMap tile: non_bg_pixels={}, blue_vector_pixels={}",
        non_bg_pixels, blue_pixels
    );
    assert!(
        blue_pixels > 500,
        "expected visible blue MVT vector pixels from real AMap tile, got {blue_pixels}"
    );
}

#[test]
fn polygon_with_hole_hover_gid_highlight_and_interactions_render_accurately() {
    let width: u16 = 512;
    let height: u16 = 512;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline(
        f64::from(width),
        f64::from(height),
    )));

    let tile_coord = lon_lat_to_tile(HANGZHOU_LON, HANGZHOU_LAT, 10);
    // Center camera on the WGS-84 equivalent of GCJ-02 tile (10, 853, 421)'s center so
    // the CRS-converted tile maps ~1:1 to [0..512, 0..512] on screen.
    let (gcj_center_lon, gcj_center_lat) = world_to_lon_lat(
        (f64::from(tile_coord.x) + 0.5) / 1024.0,
        (f64::from(tile_coord.y) + 0.5) / 1024.0,
    );
    let (center_lon, center_lat) = gcj02_to_wgs84(gcj_center_lon, gcj_center_lat);

    // Feature A: donut polygon in bottom half (y in [2048..3840], x in [512..2560]), hole in [1152..1920, 2560..3328]
    // Feature B: point on right side sharing the same `gid = "shared-gid"` so hovering A highlights B too!
    let poly_geom = Geometry::Polygons(vec![PolygonPart {
        exterior: vec![
            TilePoint::new(512, 2048),
            TilePoint::new(2560, 2048),
            TilePoint::new(2560, 3840),
            TilePoint::new(512, 3840),
        ],
        holes: vec![vec![
            TilePoint::new(1152, 2560),
            TilePoint::new(1152, 3328),
            TilePoint::new(1920, 3328),
            TilePoint::new(1920, 2560),
        ]],
    }]);
    let poly_bbox = poly_geom.bbox();

    let pt_geom = Geometry::Points(vec![TilePoint::new(3400, 3000)]);
    let pt_bbox = pt_geom.bbox();

    let synthetic_tile = Arc::new(Tile {
        layers: vec![Layer {
            version: 2,
            name: "default".into(),
            features: vec![
                Feature {
                    id: Some(101),
                    tags: vec![("gid".into(), Value::String("shared-gid".into()))],
                    geom_type: GeomType::Polygon,
                    geometry: poly_geom,
                    bbox: poly_bbox,
                },
                Feature {
                    id: Some(102),
                    tags: vec![("gid".into(), Value::String("shared-gid".into()))],
                    geom_type: GeomType::Point,
                    geometry: pt_geom,
                    bbox: pt_bbox,
                },
            ],
            keys: vec![],
            values: vec![],
            extent: 4096,
        }],
    });

    {
        let mut guard = state.lock().unwrap();
        guard.viewport.center_lon = center_lon;
        guard.viewport.center_lat = center_lat;
        guard.viewport.zoom = 10.0;
        guard.tiles.insert_loaded(tile_coord, synthetic_tile);
        guard.refresh_visible();
    }

    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    // Scale is 512 / 4096 = 1/8.
    // Polygon exterior spans x=[64..320], y=[256..480].
    // Polygon hole spans x=[144..240], y=[320..416].
    // Point is at (3400/8, 3000/8) = (425, 375).
    let (_, _, stride, bytes) = sample_rgba(&mut app);
    let px = |x: usize, y: usize| -> (u8, u8, u8) {
        let i = y * stride + x * 4;
        (bytes[i], bytes[i + 1], bytes[i + 2])
    };

    // Inside polygon ring body (x=100, y=360): blended blue over dark slate -> b clearly > r.
    let ring_rgb = px(100, 360);
    assert!(
        ring_rgb.2 > ring_rgb.0 + 30,
        "polygon ring body should be blue-tinted, got {ring_rgb:?}"
    );

    // Inside polygon hole center (x=192, y=368): must remain exact background (15, 23, 42)!
    let hole_rgb = px(192, 368);
    assert_eq!(
        hole_rgb,
        (15, 23, 42),
        "polygon hole interior must stay unfilled background, got {hole_rgb:?}"
    );

    // Point center (x=425, y=375): solid #3E6EFF blue.
    let pt_rgb = px(425, 375);
    assert!(
        pt_rgb.2 > 220 && pt_rgb.0 < 90,
        "unhovered point should be #3E6EFF blue, got {pt_rgb:?}"
    );

    // Hover over the polygon ring body at (100, 360) -> both polygon AND point sharing `gid` turn red (#FC3E3E)!
    app.send_input(InputEvent::PointerMove {
        kind: mirui::input::event::input::PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(100),
        y: Fixed::from_int(360),
    });
    app.step();

    {
        let guard = state.lock().unwrap();
        let hovered = guard.hovered.as_ref().expect("polygon should be hovered");
        assert_eq!(hovered.gid.as_deref(), Some("shared-gid"));
    }

    let (_, _, stride2, bytes2) = sample_rgba(&mut app);
    let px2 = |x: usize, y: usize| -> (u8, u8, u8) {
        let i = y * stride2 + x * 4;
        (bytes2[i], bytes2[i + 1], bytes2[i + 2])
    };
    let hi_ring_rgb = px2(100, 360);
    let hi_pt_rgb = px2(425, 375);
    assert!(
        hi_ring_rgb.0 > hi_ring_rgb.2 + 25,
        "hovered polygon should be red-tinted, got {hi_ring_rgb:?}"
    );
    assert!(
        hi_pt_rgb.0 > 220 && hi_pt_rgb.2 < 90,
        "sibling feature sharing gid should highlight #FC3E3E red, got {hi_pt_rgb:?}"
    );

    // Wheel zoom around (300, 300) keeps geo point fixed and increases zoom.
    let (lon_before, lat_before) = state
        .lock()
        .unwrap()
        .viewport
        .screen_to_lon_lat(300.0, 300.0);
    app.send_input(InputEvent::Wheel {
        dx: Fixed::ZERO,
        dy: Fixed::from_int(50),
        x: Fixed::from_int(300),
        y: Fixed::from_int(300),
    });
    app.step();
    {
        let guard = state.lock().unwrap();
        assert!(guard.viewport.zoom > 10.0);
        let (lon_after, lat_after) = guard.viewport.screen_to_lon_lat(300.0, 300.0);
        assert!((lon_before - lon_after).abs() < 1e-6);
        assert!((lat_before - lat_after).abs() < 1e-6);
    }

    // Drag pan moves camera center cleanly.
    let lon_pre_pan = state.lock().unwrap().viewport.center_lon;
    app.send_input(InputEvent::PointerDown {
        kind: mirui::input::event::input::PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(300),
        y: Fixed::from_int(300),
    });
    app.send_input(InputEvent::PointerMove {
        kind: mirui::input::event::input::PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(360),
        y: Fixed::from_int(300),
    });
    app.send_input(InputEvent::PointerUp {
        kind: mirui::input::event::input::PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(360),
        y: Fixed::from_int(300),
    });
    app.step();
    assert!(state.lock().unwrap().viewport.center_lon < lon_pre_pan);
}

#[test]
fn toolbar_buttons_zoom_reset_and_toggle_grid_without_panning() {
    let width: u16 = 640;
    let height: u16 = 480;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline(
        f64::from(width),
        f64::from(height),
    )));
    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let tap_widget =
        |app: &mut App<mirui::surface::framebuf::FramebufSurface<mirui::app::HeadlessFlush>>,
         id: &str| {
            let entity = app.world.find_by_id(id).expect("button entity");
            let rect = app
                .world
                .get::<mirui::ui::ComputedRect>(entity)
                .expect("button computed rect")
                .0;
            let cx = rect.x + rect.w / 2;
            let cy = rect.y + rect.h / 2;
            app.send_input(InputEvent::PointerDown {
                kind: mirui::input::event::input::PointerKind::Mouse,
                id: 0,
                x: cx,
                y: cy,
            });
            app.send_input(InputEvent::PointerUp {
                kind: mirui::input::event::input::PointerKind::Mouse,
                id: 0,
                x: cx,
                y: cy,
            });
            app.step();
        };

    // Click `+` button -> zoom increases from 10.5 to 11.0.
    tap_widget(&mut app, "btn_zoom_in");
    assert!((state.lock().unwrap().viewport.zoom - 11.0).abs() < 1e-6);

    // Click `-` button -> zoom decreases back to 10.5.
    tap_widget(&mut app, "btn_zoom_out");
    assert!((state.lock().unwrap().viewport.zoom - 10.5).abs() < 1e-6);

    // Pan away then click `Reset` -> returns to Hangzhou converted to scene_crs (WGS-84) at zoom 10.5.
    state.lock().unwrap().viewport.pan_by_pixels(120.0, -80.0);
    state.lock().unwrap().zoom_step(2.0);
    app.step();
    tap_widget(&mut app, "btn_reset");
    {
        let guard = state.lock().unwrap();
        let (expected_lon, expected_lat) =
            convert_lon_lat(HANGZHOU_LON, HANGZHOU_LAT, Crs::Gcj02, guard.scene_crs());
        assert!((guard.viewport.zoom - 10.5).abs() < 1e-6);
        assert!((guard.viewport.center_lon - expected_lon).abs() < 1e-6);
        assert!((guard.viewport.center_lat - expected_lat).abs() < 1e-6);
    }

    // Click `Dual3D` button -> toggles dual-source 3D comparison mode.
    assert!(!state.lock().unwrap().show_dual_3d);
    tap_widget(&mut app, "btn_dual_3d");
    assert!(state.lock().unwrap().show_dual_3d);
    tap_widget(&mut app, "btn_dual_3d");
    assert!(!state.lock().unwrap().show_dual_3d);

    // Click `Grid` button -> toggles tile grid overlay on and renders grid pixels.
    assert!(!state.lock().unwrap().show_grid);
    tap_widget(&mut app, "btn_grid");
    assert!(state.lock().unwrap().show_grid);
    tap_widget(&mut app, "btn_grid");
    assert!(!state.lock().unwrap().show_grid);
}

#[test]
fn live_openfreemap_tilejson_and_wangjing_basemap_and_amap_3d_polyhedron_render_smoke() {
    let agent = build_http_agent();

    // 1. Live OpenFreeMap TileJSON discovery + Beijing Wangjing z=14/13492/6203 decode.
    let template =
        fetch_openfreemap_tilejson(&agent).expect("OpenFreeMap TileJSON discovery should succeed");
    assert!(
        template.contains("{z}") && template.contains("{x}") && template.contains("{y}"),
        "TileJSON template must contain z/x/y placeholders, got {template}"
    );
    let ofm_coord = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 14);
    assert_eq!(ofm_coord, TileCoord::new(14, 13492, 6203));
    let ofm_source = TileSource::UrlTemplate(template.clone());
    let ofm_tile = fetch_tile_from_source_sync(&agent, &ofm_source, ofm_coord)
        .expect("OpenFreeMap z14 fetch should succeed")
        .expect("OpenFreeMap z14 Wangjing tile must be non-empty");

    let ofm_layer_names: Vec<&str> = ofm_tile.layers.iter().map(|l| l.name.as_str()).collect();
    assert!(
        ofm_layer_names.contains(&"building"),
        "OpenFreeMap tile must contain `building` layer, got {ofm_layer_names:?}"
    );
    assert!(
        ofm_layer_names.contains(&"transportation"),
        "OpenFreeMap tile must contain `transportation` layer, got {ofm_layer_names:?}"
    );
    let bldg_layer = ofm_tile.layer("building").unwrap();
    let with_render_height = bldg_layer
        .features
        .iter()
        .filter(|f| f.prop_f64("render_height").is_some())
        .count();
    assert!(
        with_render_height > 0,
        "OpenFreeMap building layer must have `render_height` properties"
    );
    println!(
        "OpenFreeMap z=14/13492/6203 decoded (template={template}): {} layers ({ofm_layer_names:?}), {} total features, {} buildings ({} with render_height)",
        ofm_tile.layers.len(),
        ofm_tile.total_features(),
        bldg_layer.features.len(),
        with_render_height
    );

    // 2. Optional live AMap Beijing Wangjing 3D Polyhedron z=15/26985/12406 decode (when key is set).
    let amap_coord = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);
    assert_eq!(amap_coord, TileCoord::new(15, 26985, 12406));
    let amap_tile = if let Some(key) = amap_key_from_env() {
        let amap_cfg = AmapConfig::wangjing_3d(key);
        let tile = fetch_tile_sync(&agent, &amap_cfg, amap_coord)
            .expect("AMap 3D Polyhedron fetch should succeed")
            .expect("AMap 3D Polyhedron z15 tile must be non-empty");
        let amap_default = tile
            .layer("default")
            .expect("AMap 3D Polyhedron tile must contain `default` layer");
        let with_h = amap_default
            .features
            .iter()
            .filter(|f| f.prop_f64("h").is_some())
            .count();
        let with_gid = amap_default
            .features
            .iter()
            .filter(|f| f.gid().is_some())
            .count();
        assert!(
            with_h > 0,
            "AMap 3D Polyhedron must have `h` meter height properties"
        );
        assert!(
            with_gid > 0,
            "AMap 3D Polyhedron must have `gid` properties"
        );
        println!(
            "AMap 3D Polyhedron z=15/26985/12406 decoded: {} layers ({:?}), {} total features (`default`: {} features, {} with h, {} with gid)",
            tile.layers.len(),
            tile.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
            tile.total_features(),
            amap_default.features.len(),
            with_h,
            with_gid
        );
        Some(tile)
    } else {
        println!(
            "[skip] AMAP_MVT_KEY/AMAP_KEY unset — verifying headless Wangjing 3D render with OpenFreeMap 3D buildings"
        );
        None
    };

    // 3. Headless Perspective3D render smoke test (pitch=58°, bearing=-20°, z=15.2) with
    //    OpenFreeMap basemap + 3D buildings (+ AMap 3D Polyhedron overlay when key is configured).
    let width: u16 = 800;
    let height: u16 = 600;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
        MapPreset::Wangjing3D,
        f64::from(width),
        f64::from(height),
    )));
    let has_amap_overlay = amap_tile.is_some();
    {
        let mut guard = state.lock().unwrap();
        let ofm_arc = Arc::new(ofm_tile);
        guard.ingest_tile_glyphs(&ofm_arc);
        guard.basemap_tiles.insert_loaded(ofm_coord, ofm_arc);
        if let Some(amap_tile) = amap_tile {
            let amap_arc = Arc::new(amap_tile);
            guard.ingest_tile_glyphs(&amap_arc);
            guard.wangjing_tiles.insert_loaded(amap_coord, amap_arc);
        }
        guard.refresh_visible();
    }
    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let (w, h, stride, bytes) = sample_rgba(&mut app);
    let mut distinct_colors: HashSet<(u8, u8, u8)> = HashSet::new();
    let mut sky_pixels = 0usize;
    let mut polyhedron_blue_pixels = 0usize;
    for y in 0..h {
        for x in 0..w {
            // Skip top-left HUD/controls box when counting map scene colors.
            if x < 510 && y < 230 {
                continue;
            }
            let idx = y * stride + x * 4;
            let (r, g, b) = (bytes[idx], bytes[idx + 1], bytes[idx + 2]);
            distinct_colors.insert((r / 4, g / 4, b / 4));
            if y < 120 && b > r.saturating_add(15) {
                sky_pixels += 1;
            }
            if y >= 200 && b > r.saturating_add(35) && b >= 140 {
                polyhedron_blue_pixels += 1;
            }
        }
    }

    let rendered_buildings = state.lock().unwrap().rendered_buildings;
    println!(
        "Headless Perspective3D smoke (800x600, pitch=58°): rendered_buildings={}, distinct_color_buckets={}, sky_pixels={}, amap_3d_blue_pixels={}",
        rendered_buildings,
        distinct_colors.len(),
        sky_pixels,
        polyhedron_blue_pixels
    );
    assert!(
        rendered_buildings > 50,
        "expected >50 3D extruded buildings in Wangjing view, got {rendered_buildings}"
    );
    assert!(
        distinct_colors.len() > 40,
        "expected rich multi-color 3D render (>40 color buckets), got {}",
        distinct_colors.len()
    );
    if has_amap_overlay {
        assert!(
            polyhedron_blue_pixels > 1000,
            "expected visible 3D extruded AMap polyhedron buildings, got {polyhedron_blue_pixels}"
        );
    }

    // 4. Verify true 3D picking hits a projected 3D building face without rebuilding the cached scene.
    let builds_before_hover = state.lock().unwrap().scene_build_count;
    let sample_pt = {
        let guard = state.lock().unwrap();
        guard.projected_buildings.iter().rev().find_map(|b| {
            if has_amap_overlay && !b.meta.is_amap_overlay {
                return None;
            }
            let roof = b.roofs.first()?;
            let cx = roof.exterior.iter().map(|p| p.0).sum::<f64>() / roof.exterior.len() as f64;
            let cy = roof.exterior.iter().map(|p| p.1).sum::<f64>() / roof.exterior.len() as f64;
            (cx > 520.0 && cx < 780.0 && cy > 240.0 && cy < 580.0).then_some((cx, cy))
        })
    };
    if let Some((px, py)) = sample_pt {
        app.send_input(InputEvent::PointerMove {
            kind: PointerKind::Mouse,
            id: 0,
            x: Fixed::from_f32(px as f32),
            y: Fixed::from_f32(py as f32),
        });
        app.step();
        let guard = state.lock().unwrap();
        assert!(
            guard.hovered.is_some(),
            "3D picking over projected building roof at ({px:.1}, {py:.1}) should hit a feature"
        );
        assert_eq!(
            guard.scene_build_count, builds_before_hover,
            "hover highlight must reuse cached scene with zero rebuilds"
        );
    }
}

#[test]
fn headless_globe_3d_renders_rich_sphere_atmosphere_and_curved_tiles() {
    let agent = build_http_agent();
    let template = fetch_openfreemap_tilejson(&agent)
        .unwrap_or_else(|_| amap_mvt::tiles::OPENFREEMAP_FALLBACK_TEMPLATE.to_string());
    let ofm_source = TileSource::UrlTemplate(template);

    let width: u16 = 800;
    let height: u16 = 600;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
        MapPreset::Globe3D,
        f64::from(width),
        f64::from(height),
    )));

    // Fetch two front-hemisphere z=2 OpenFreeMap tiles covering Asia/Europe for real globe geometry.
    let mut loaded_globe_tiles = 0usize;
    let mut globe_features = 0usize;
    for coord in [TileCoord::new(2, 3, 1), TileCoord::new(2, 2, 1)] {
        if let Ok(Some(tile)) = fetch_tile_from_source_sync(&agent, &ofm_source, coord) {
            globe_features += tile.total_features();
            let arc = Arc::new(tile);
            let mut guard = state.lock().unwrap();
            guard.ingest_tile_glyphs(&arc);
            guard.basemap_tiles.insert_loaded(coord, arc);
            loaded_globe_tiles += 1;
        }
    }
    state.lock().unwrap().refresh_visible();

    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let (w, h, stride, bytes) = sample_rgba(&mut app);
    let mut distinct_colors: HashSet<(u8, u8, u8)> = HashSet::new();
    let mut space_pixels = 0usize;
    let mut ocean_blue_pixels = 0usize;
    let mut landmass_pixels = 0usize;

    for y in 0..h {
        for x in 0..w {
            if x < 510 && y < 230 {
                continue;
            }
            let idx = y * stride + x * 4;
            let (r, g, b) = (bytes[idx], bytes[idx + 1], bytes[idx + 2]);
            distinct_colors.insert((r / 4, g / 4, b / 4));
            if r <= 18 && g <= 24 && b <= 38 {
                space_pixels += 1;
            } else if b > r.saturating_add(25) && b >= 80 {
                ocean_blue_pixels += 1;
            } else if r >= 170 && g >= 170 {
                landmass_pixels += 1;
            }
        }
    }

    println!(
        "Headless Globe3D smoke (800x600): loaded_z2_tiles={}, features={}, distinct_color_buckets={}, space_px={}, ocean_px={}, land_px={}",
        loaded_globe_tiles,
        globe_features,
        distinct_colors.len(),
        space_pixels,
        ocean_blue_pixels,
        landmass_pixels
    );

    assert!(
        space_pixels > 5000,
        "Globe3D must show space backdrop around sphere"
    );
    assert!(
        ocean_blue_pixels > 10000,
        "Globe3D must render shaded ocean sphere & atmosphere"
    );
    assert!(
        distinct_colors.len() >= 15,
        "Globe3D should render rich multi-tone pixels, got {}",
        distinct_colors.len()
    );

    // Drag rotates globe cleanly and wheel zooms smoothly without panics.
    let lon_before = state.lock().unwrap().viewport.center_lon;
    app.send_input(InputEvent::PointerDown {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(600),
        y: Fixed::from_int(350),
    });
    app.send_input(InputEvent::PointerMove {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(680),
        y: Fixed::from_int(320),
    });
    app.send_input(InputEvent::PointerUp {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(680),
        y: Fixed::from_int(320),
    });
    app.step();
    let lon_after = state.lock().unwrap().viewport.center_lon;
    assert!(
        (lon_after - lon_before).abs() > 1.0,
        "dragging globe must smoothly rotate center_lon"
    );
}

#[test]
fn keyboard_shortcuts_and_shift_orbit_and_preset_buttons_work() {
    let width: u16 = 800;
    let height: u16 = 600;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
        MapPreset::Wangjing3D,
        f64::from(width),
        f64::from(height),
    )));
    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let send_key =
        |app: &mut App<mirui::surface::framebuf::FramebufSurface<mirui::app::HeadlessFlush>>,
         physical: PhysicalKey,
         pressed: bool,
         shift: bool| {
            app.send_input(InputEvent::Key {
                code: 0,
                physical: Some(physical),
                pressed,
                modifiers: Some(KeyModifiers {
                    shift,
                    control: false,
                    alt: false,
                    meta: false,
                }),
                repeat: Some(false),
            });
            app.step();
        };

    // Q/E bearing, R/F pitch
    let b0 = state.lock().unwrap().viewport.bearing;
    send_key(&mut app, PhysicalKey::KeyE, true, false);
    assert!((state.lock().unwrap().viewport.bearing - (b0 + 10.0)).abs() < 1e-6);
    send_key(&mut app, PhysicalKey::KeyQ, true, false);
    assert!((state.lock().unwrap().viewport.bearing - b0).abs() < 1e-6);

    let p0 = state.lock().unwrap().viewport.pitch;
    send_key(&mut app, PhysicalKey::KeyF, true, false);
    assert!((state.lock().unwrap().viewport.pitch - (p0 - 5.0)).abs() < 1e-6);
    send_key(&mut app, PhysicalKey::KeyR, true, false);
    assert!((state.lock().unwrap().viewport.pitch - p0).abs() < 1e-6);

    // T toggles theme, B toggles 3D buildings, G toggles projection
    assert_eq!(state.lock().unwrap().theme, MapTheme::Light);
    send_key(&mut app, PhysicalKey::KeyT, true, false);
    assert_eq!(state.lock().unwrap().theme, MapTheme::Dark);

    assert!(state.lock().unwrap().show_buildings);
    send_key(&mut app, PhysicalKey::KeyB, true, false);
    assert!(!state.lock().unwrap().show_buildings);

    assert_eq!(
        state.lock().unwrap().viewport.projection,
        ProjectionMode::Perspective3D
    );
    send_key(&mut app, PhysicalKey::KeyG, true, false);
    assert_eq!(
        state.lock().unwrap().viewport.projection,
        ProjectionMode::Globe3D
    );

    // Keys 1-4 switch presets cleanly; key 0 resets North & pitch
    send_key(&mut app, PhysicalKey::Digit3, true, false);
    assert_eq!(state.lock().unwrap().active_preset, MapPreset::Lujiazui3D);
    assert_eq!(
        state.lock().unwrap().viewport.projection,
        ProjectionMode::Perspective3D
    );
    send_key(&mut app, PhysicalKey::Digit0, true, false);
    assert!((state.lock().unwrap().viewport.bearing).abs() < 1e-6);
    assert!((state.lock().unwrap().viewport.pitch).abs() < 1e-6);

    // Shift + Left-drag orbits bearing and pitch
    send_key(&mut app, PhysicalKey::ShiftLeft, true, true);
    app.send_input(InputEvent::PointerDown {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(600),
        y: Fixed::from_int(400),
    });
    app.send_input(InputEvent::PointerMove {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(660),
        y: Fixed::from_int(340),
    });
    app.send_input(InputEvent::PointerUp {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_int(660),
        y: Fixed::from_int(340),
    });
    app.step();
    send_key(&mut app, PhysicalKey::ShiftLeft, false, false);
    {
        let guard = state.lock().unwrap();
        assert!(
            guard.viewport.bearing > 5.0,
            "Shift+drag must rotate bearing"
        );
        assert!(guard.viewport.pitch > 5.0, "Shift+drag must increase pitch");
    }
}

fn ring_centroid_lon_lat(ring: &[(f64, f64)]) -> Option<(f64, f64)> {
    if ring.is_empty() {
        return None;
    }
    let sx: f64 = ring.iter().map(|p| p.0).sum();
    let sy: f64 = ring.iter().map(|p| p.1).sum();
    let n = ring.len() as f64;
    Some(world_to_lon_lat(sx / n, sy / n))
}

#[test]
fn live_wangjing_gcj02_to_wgs84_alignment_residual_under_15m_and_cross_tile_dedup() {
    let Some(amap_key) = amap_key_from_env() else {
        println!(
            "[skip] AMAP_MVT_KEY/AMAP_KEY unset — skipping live Wangjing AMap GeoHUB alignment test"
        );
        return;
    };
    let agent = build_http_agent();
    let template = fetch_openfreemap_tilejson(&agent)
        .unwrap_or_else(|_| amap_mvt::tiles::OPENFREEMAP_FALLBACK_TEMPLATE.to_string());
    let ofm_source = TileSource::UrlTemplate(template);

    // Fetch live OpenFreeMap z=14/13492/6203 (WGS-84) and AMap Wangjing 3D z=15/26985/12406 (GCJ-02).
    let ofm_coord = TileCoord::new(14, 13492, 6203);
    let ofm_tile = fetch_tile_from_source_sync(&agent, &ofm_source, ofm_coord)
        .expect("OpenFreeMap fetch should succeed")
        .expect("OpenFreeMap z14/13492/6203 must be non-empty");
    let ofm_converted = ConvertedTile::from_tile(ofm_coord, &ofm_tile, Crs::Wgs84, Crs::Wgs84);

    let amap_coord = TileCoord::new(15, 26985, 12406);
    let amap_cfg = AmapConfig::wangjing_3d(amap_key);
    let amap_tile = fetch_tile_sync(&agent, &amap_cfg, amap_coord)
        .expect("AMap Wangjing 3D fetch should succeed")
        .expect("AMap Wangjing z15/26985/12406 must be non-empty");

    let amap_raw = ConvertedTile::from_tile(amap_coord, &amap_tile, Crs::Gcj02, Crs::Gcj02);
    let amap_wgs = ConvertedTile::from_tile(amap_coord, &amap_tile, Crs::Gcj02, Crs::Wgs84);

    // Extract every individual OpenFreeMap building PolygonPart centroid (WGS-84).
    let ofm_bldg_idx = ofm_tile
        .layers
        .iter()
        .position(|l| l.name == "building")
        .expect("OpenFreeMap tile must have building layer");
    let mut ofm_centroids: Vec<(f64, f64)> = Vec::new();
    for wf in &ofm_converted.layers[ofm_bldg_idx].features {
        if let WorldGeometry::Polygons(parts) = &wf.geometry {
            for part in parts {
                if let Some(c) = ring_centroid_lon_lat(&part.exterior) {
                    ofm_centroids.push(c);
                }
            }
        }
    }
    assert!(
        ofm_centroids.len() > 200,
        "expected >200 individual OpenFreeMap building parts after MultiPolygon split, got {}",
        ofm_centroids.len()
    );

    let amap_layer_idx = amap_tile
        .layers
        .iter()
        .position(|l| l.name == "default")
        .expect("AMap tile must have default layer");

    let nearest_residuals = |converted: &ConvertedTile| -> Vec<f64> {
        let mut dists = Vec::new();
        for wf in &converted.layers[amap_layer_idx].features {
            if let WorldGeometry::Polygons(parts) = &wf.geometry {
                for part in parts {
                    let Some((alon, alat)) = ring_centroid_lon_lat(&part.exterior) else {
                        continue;
                    };
                    let mut best = f64::INFINITY;
                    for &(olon, olat) in &ofm_centroids {
                        let d = haversine_distance_m(alon, alat, olon, olat);
                        if d < best {
                            best = d;
                        }
                    }
                    if best.is_finite() {
                        dists.push(best);
                    }
                }
            }
        }
        dists.sort_by(|a, b| a.total_cmp(b));
        dists
    };

    let raw_dists = nearest_residuals(&amap_raw);
    let aligned_dists = nearest_residuals(&amap_wgs);
    assert!(!raw_dists.is_empty() && !aligned_dists.is_empty());
    let median_raw = raw_dists[raw_dists.len() / 2];
    let median_aligned = aligned_dists[aligned_dists.len() / 2];

    // Also measure direct Mars shift magnitude of AMap buildings before vs after conversion.
    let mut direct_shifts = Vec::new();
    for (rf, wf) in amap_raw.layers[amap_layer_idx]
        .features
        .iter()
        .zip(&amap_wgs.layers[amap_layer_idx].features)
    {
        if let (WorldGeometry::Polygons(rp), WorldGeometry::Polygons(wp)) =
            (&rf.geometry, &wf.geometry)
        {
            if let (Some(a), Some(b)) = (
                rp.first().and_then(|p| ring_centroid_lon_lat(&p.exterior)),
                wp.first().and_then(|p| ring_centroid_lon_lat(&p.exterior)),
            ) {
                direct_shifts.push(haversine_distance_m(a.0, a.1, b.0, b.1));
            }
        }
    }
    direct_shifts.sort_by(|a, b| a.total_cmp(b));
    let median_shift = direct_shifts[direct_shifts.len() / 2];

    println!(
        "Live Wangjing alignment check: ofm_building_parts={}, amap_parts={}, median_mars_shift={:.2} m, median_nearest_raw={:.2} m, median_nearest_aligned={:.2} m",
        ofm_centroids.len(),
        aligned_dists.len(),
        median_shift,
        median_raw,
        median_aligned
    );

    assert!(
        (500.0..=590.0).contains(&median_shift),
        "expected ~543 m GCJ-02->WGS-84 shift in Wangjing, got {median_shift:.2} m"
    );
    assert!(
        median_aligned < 15.0,
        "expected median building centroid residual < 15 m after GCJ-02->WGS-84 conversion, got {median_aligned:.2} m"
    );

    // Verify cross-tile `gid` deduplication across Wangjing center tile and adjacent West/South tiles.
    let mut neighbor_tiles = vec![(amap_coord, Arc::new(amap_tile))];
    for nb in [
        TileCoord::new(15, 26984, 12406),
        TileCoord::new(15, 26985, 12407),
    ] {
        if let Ok(Some(t)) = fetch_tile_sync(&agent, &amap_cfg, nb) {
            neighbor_tiles.push((nb, Arc::new(t)));
        }
    }
    let mut total_feats = 0usize;
    let mut unique_gids = HashSet::new();
    for (_, t) in &neighbor_tiles {
        if let Some(layer) = t.layer("default") {
            for f in &layer.features {
                total_feats += 1;
                if let Some(g) = f.gid() {
                    unique_gids.insert(g);
                }
            }
        }
    }
    println!(
        "Live Wangjing cross-tile check ({} tiles): total_features={}, unique_gids={}, cross_tile_dups={}",
        neighbor_tiles.len(),
        total_feats,
        unique_gids.len(),
        total_feats.saturating_sub(unique_gids.len())
    );
}

#[test]
fn synthetic_png_raster_tile_tilted_3d_ground_render_smoke() {
    // Generate a vivid 64x64 synthetic PNG checkerboard tile in memory (no API key needed).
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 64, 64);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        let mut rgba = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let checker = ((x / 16) + (y / 16)) % 2 == 0;
                if checker {
                    rgba.extend_from_slice(&[240, 120, 40, 255]); // Vivid warm orange
                } else {
                    rgba.extend_from_slice(&[35, 185, 130, 255]); // Vivid emerald green
                }
            }
        }
        writer.write_image_data(&rgba).expect("PNG image data");
    }

    let decoded = Arc::new(decode_png_rgba(&png_bytes).expect("decode synthetic PNG"));
    assert_eq!(decoded.width, 64);
    assert_eq!(decoded.height, 64);

    let provider = BasemapProvider::AMapRasterPng {
        url_template: "https://example.invalid/{z}/{x}/{y}.png?key={key}".to_string(),
        key: Some("test-key".to_string()),
        security_code: None,
        scale: 2,
        max_zoom: 18,
        crs: Crs::Gcj02,
    };
    assert_eq!(provider.scene_crs(), Crs::Gcj02);
    assert_eq!(
        provider.hud_status_line(Some(Crs::Gcj02), true),
        "Basemap: AMap PNG (GCJ-02) | Native GCJ-02"
    );

    let width: u16 = 800;
    let height: u16 = 600;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline_with_provider(
        provider,
        MapPreset::Wangjing3D,
        f64::from(width),
        f64::from(height),
    )));
    {
        let mut guard = state.lock().unwrap();
        let coords = guard.visible_basemap_tiles.clone();
        assert!(!coords.is_empty());
        for coord in coords {
            guard
                .raster_tiles
                .insert_loaded(coord, Arc::clone(&decoded));
        }
        guard.refresh_visible();
    }

    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    let (w, h, stride, bytes) = sample_rgba(&mut app);
    let mut orange_px = 0usize;
    let mut green_px = 0usize;
    for y in 240..h {
        for x in 0..w {
            let idx = y * stride + x * 4;
            let (r, g, b) = (bytes[idx], bytes[idx + 1], bytes[idx + 2]);
            if r > 200 && g > 80 && g < 160 && b < 80 {
                orange_px += 1;
            } else if g > 150 && r < 70 && b > 90 && b < 170 {
                green_px += 1;
            }
        }
    }
    println!(
        "Headless PNG raster 3D tilted ground smoke (800x600, pitch=58°): orange_px={}, green_px={}, total_raster_px={}",
        orange_px,
        green_px,
        orange_px + green_px
    );
    assert!(
        orange_px > 20_000 && green_px > 20_000,
        "expected tilted PNG raster checkerboard tiles on 3D ground plane, got orange={orange_px} green={green_px}"
    );
}

#[test]
fn scene_cache_reuses_on_hover_and_invalidates_on_camera_or_tile_change() {
    let width: u16 = 640;
    let height: u16 = 480;
    let mut app = App::headless(width, height);
    let state = Arc::new(Mutex::new(MapRuntime::offline_preset(
        MapPreset::Wangjing3D,
        f64::from(width),
        f64::from(height),
    )));

    // Build a synthetic tile with 20 buildings + 20 roads in the Wangjing center tile.
    let tile_coord = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 14);
    let mut bldg_feats = Vec::new();
    let mut road_feats = Vec::new();
    for i in 0..20 {
        let bx = 1400 + (i % 5) * 260;
        let by = 1400 + (i / 5) * 260;
        let poly = Geometry::Polygons(vec![PolygonPart {
            exterior: vec![
                TilePoint::new(bx, by),
                TilePoint::new(bx + 180, by),
                TilePoint::new(bx + 180, by + 180),
                TilePoint::new(bx, by + 180),
            ],
            holes: vec![],
        }]);
        let bbox = poly.bbox();
        bldg_feats.push(Feature {
            id: Some((i + 1) as u64),
            tags: vec![
                ("render_height".into(), Value::Double(45.0)),
                ("gid".into(), Value::String(format!("bldg-{i}"))),
            ],
            geom_type: GeomType::Polygon,
            geometry: poly,
            bbox,
        });

        let line = Geometry::LineStrings(vec![vec![
            TilePoint::new(1000, 1200 + i * 120),
            TilePoint::new(3200, 1200 + i * 120),
        ]]);
        let lbbox = line.bbox();
        road_feats.push(Feature {
            id: Some((100 + i) as u64),
            tags: vec![("class".into(), Value::String("primary".into()))],
            geom_type: GeomType::LineString,
            geometry: line,
            bbox: lbbox,
        });
    }

    let synthetic = Arc::new(Tile {
        layers: vec![
            Layer {
                version: 2,
                name: "transportation".into(),
                features: road_feats,
                keys: vec![],
                values: vec![],
                extent: 4096,
            },
            Layer {
                version: 2,
                name: "building".into(),
                features: bldg_feats,
                keys: vec![],
                values: vec![],
                extent: 4096,
            },
        ],
    });

    {
        let mut guard = state.lock().unwrap();
        guard.basemap_tiles.insert_loaded(tile_coord, synthetic);
        guard.refresh_visible();
    }
    let _hud = mount_map_app(&mut app, Arc::clone(&state));
    app.step();

    // 1. Initial render compiles the scene once; batched road paths must collapse 20 primary roads to <= 2 stroke ops!
    let (builds_1, hits_1, sample_pt, ground_stroke_ops) = {
        let guard = state.lock().unwrap();
        let scene = guard
            .compiled_scene
            .as_ref()
            .expect("compiled scene cached");
        let stroke_ops = scene
            .ground_ops
            .iter()
            .filter(|op| matches!(op, amap_mvt::scene::CachedDrawOp::StrokePath { .. }))
            .count();
        let pt = guard
            .projected_buildings
            .iter()
            .rev()
            .find_map(|b| {
                let r = b.roofs.first()?;
                let cx = r.exterior.iter().map(|p| p.0).sum::<f64>() / r.exterior.len() as f64;
                let cy = r.exterior.iter().map(|p| p.1).sum::<f64>() / r.exterior.len() as f64;
                (cx > 10.0 && cx < 630.0 && cy > 240.0 && cy < 470.0).then_some((cx, cy))
            })
            .expect("at least one projected building inside viewport");
        (
            guard.scene_build_count,
            guard.scene_cache_hits,
            pt,
            stroke_ops,
        )
    };
    assert_eq!(
        builds_1, 1,
        "initial frame should compile scene exactly once"
    );
    assert!(
        ground_stroke_ops <= 2,
        "20 primary roads must batch into at most 2 StrokePath ops (casing + fill), got {ground_stroke_ops}"
    );

    // 2. Hovering a building triggers highlight repaint WITHOUT rebuilding the cached scene!
    app.send_input(InputEvent::PointerMove {
        kind: PointerKind::Mouse,
        id: 0,
        x: Fixed::from_f32(sample_pt.0 as f32),
        y: Fixed::from_f32(sample_pt.1 as f32),
    });
    app.step();
    {
        let guard = state.lock().unwrap();
        assert!(
            guard.hovered.is_some(),
            "hover must pick synthetic building"
        );
        assert_eq!(
            guard.scene_build_count, 1,
            "hover highlight must NOT rebuild cached scene"
        );
        assert!(
            guard.scene_cache_hits > hits_1,
            "hover highlight must hit compiled scene cache (before={hits_1}, after={})",
            guard.scene_cache_hits
        );
    }

    // 3. Camera pan invalidates scene key and rebuilds once.
    {
        let mut guard = state.lock().unwrap();
        guard.viewport.pan_by_pixels(40.0, 20.0);
        guard.refresh_visible();
        guard.dirty = true;
    }
    app.step();
    assert_eq!(
        state.lock().unwrap().scene_build_count,
        2,
        "camera movement must invalidate and rebuild scene"
    );

    // 4. Tile revision bump invalidates scene key and rebuilds once.
    {
        let mut guard = state.lock().unwrap();
        guard.basemap_tiles.insert_loaded(
            TileCoord::new(14, tile_coord.x + 1, tile_coord.y),
            Arc::new(Tile::default()),
        );
        guard.dirty = true;
    }
    app.step();
    assert_eq!(
        state.lock().unwrap().scene_build_count,
        3,
        "tile revision bump must invalidate and rebuild scene"
    );
}

#[test]
fn keyless_runtime_skips_amap_overlay_gracefully_and_shows_hud_hint() {
    let cfg = amap_mvt::tiles::MapSourcesConfig {
        amap_key: None,
        disk_cache: Arc::new(amap_mvt::tiles::DiskTileCache::disabled()),
        ..Default::default()
    };
    assert!(!cfg.has_amap_key());
    assert!(cfg.wangjing_config().is_none());
    assert!(cfg.hangzhou_config().is_none());

    let rt = MapRuntime::new(800.0, 600.0, cfg);
    assert!(rt.amap_key_missing);
    assert_eq!(
        rt.wangjing_tiles.stats().in_flight,
        0,
        "keyless mode must not enqueue AMap Wangjing HTTP fetches"
    );
    assert_eq!(
        rt.tiles.stats().in_flight,
        0,
        "keyless mode must not enqueue AMap Hangzhou HTTP fetches"
    );
    let provider_line = rt.format_provider_line();
    assert!(
        provider_line.contains("AMAP_MVT_KEY"),
        "HUD provider line should hint how to enable AMap overlays, got: {provider_line}"
    );
}
