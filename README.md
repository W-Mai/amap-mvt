# amap-mvt

[![CI](https://github.com/W-Mai/amap-mvt/actions/workflows/ci.yml/badge.svg)](https://github.com/W-Mai/amap-mvt/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![mirui 0.62.0](https://img.shields.io/badge/mirui-0.62.0-orange.svg)](https://crates.io/crates/mirui)
[![Rust 2021](https://img.shields.io/badge/Rust-2021-black.svg)](https://www.rust-lang.org/)

![amap-mvt Light and Dark 3D Lujiazui split showcase](docs/assets/hero-lujiazui-split.png)

*3D Perspective rendering of Shanghai Lujiazui (`z15.5`, `pitch 60°`, `bearing 25°`) in **Light** and **Dark** cartographic themes — powered by `mirui` (`wgpu`) and OpenFreeMap Planet MVT tiles.*

A hand-crafted **Mapbox Vector Tile (MVT v2.1)** decoder and full multi-layer **3D vector & raster map renderer** in Rust, powered by the published crates.io release of **`mirui 0.62.0`** (`wgpu` backend), **OpenFreeMap Planet** global basemap tiles (default, works out of the box with no API key), a **pluggable AMap HTTP basemap provider layer** (`mvt` / `png` / `staticmap`), accurate **Mars coordinate (`GCJ-02 ↔ WGS-84`)** alignment, multi-level disk + in-memory + scene display-list caching, and optional **AMap GeoHUB** 2D/3D vector overlays.

## Highlights

- **Zero external Protobuf/MVT crates** — from-scratch Protobuf wire reader (`src/protobuf.rs`) and MVT v2.1 decoder (`src/mvt.rs`) supporting raw and gzip-compressed payloads, delta-ZigZag geometry streams, and shoelace exterior/hole ring classification.
- **Multi-Level Caching & Batched Rendering**:
  - **Persistent Local Disk Cache (`~/.cache/amap-mvt`)**: caches downloaded raw OpenFreeMap MVT `.pbf` tiles, TileJSON, AMap GeoHUB `.pbf` tiles, PNG raster tiles, and StaticMap PNGs using atomic temp-file + `rename` writes (`AMAP_CACHE_DIR` / `AMAP_DISABLE_DISK_CACHE=1`).
  - **Zero Main-Thread Blocking**: TileJSON discovery, disk I/O, HTTP fetches, MVT/PNG decoding, `GCJ-02 → WGS-84` coordinate conversion, per-feature/part world Mercator bounding boxes, and label extraction all run on background worker threads; the UI thread drains `Arc<Tile>` / `Arc<ConvertedTile>` via non-blocking `try_recv()` into bounded in-memory LRU caches.
  - **Compiled Scene Display-List & O(1) Spatial Hit-Test Cache (`src/scene.rs`, `src/hit_test.rs`)**: caches compiled ground paths, painter-layered 3D buildings, shaped labels, and a `16×12` screen-space building picking grid keyed by `(camera, viewport, tile_revisions, theme, toggles)`. Hovering/selecting reuses the cached scene with zero rebuilds and renders only the highlighted feature overlay.
  - **Style-Batched `Path` Merging & Interactive LOD**: merges ground polygons, roads, waterways, boundaries, and screen-disjoint painter depth layers into style-bucketed `Path`s (cutting draw calls from **14,113** down to **~423** per frame), with lightweight fast-LOD during active drag/orbit that restores full crisp vector detail on release.
  - **Fast `cargo run` Out-of-the-Box**: `Cargo.toml` sets `[profile.dev] opt-level = 1` and `[profile.dev.package."*"] opt-level = 3` so `mirui`, `lyon`, `wgpu`, `fontdue`, `flate2`, and `png` run at full optimized speed even in default dev builds.
- **Pluggable Basemap Provider Layer (`src/provider.rs`)** — keeps **OpenFreeMap Planet (`WGS-84`)** active by default with zero configuration (keyless out-of-the-box!), while cleanly supporting `.env` / environment-driven authorized AMap modes (`openfreemap`, `mvt`, `png`, `staticmap`).
- **Accurate Mars Coordinate (`GCJ-02 ↔ WGS-84`) Alignment**:
  - Krasovsky-ellipsoid `wgs84_to_gcj02` and 5-iteration fixed-point `gcj02_to_wgs84` (`< 1e-7°` / `< 1 cm` round-trip precision with standard out-of-China passthrough).
  - Converts AMap GeoHUB overlays (`Crs::Gcj02`) into the active `scene_crs` once per tile on background worker threads (`ConvertedTile`) — zero per-frame iterative trig.
  - Shifts the overlay frustum into `Crs::Gcj02` with edge padding so the ~543 m datum shift never clips border tiles, and aligns 3D/2D picking pixel-for-pixel.
- **True 3D Projection Modes**:
  - **`ProjectionMode::Perspective3D`** (default) — 4×4 MVP perspective camera (`zoom 1.0..=18.5`, `pitch 0°..=65°`, `bearing -180°..=180°`, `fov_y = 45°`), exact clip-space Sutherland-Hodgman near-plane clipping, ray–ground-plane `screen_to_world` intersection, geographically accurate meter-to-Mercator 3D extrusion, back-face culled directionally lit walls, sky gradient, horizon fog, and front-to-back 3D picking.
  - **`ProjectionMode::Globe3D`** — 3D Earth sphere projection with outer atmosphere halo, limb-darkened shaded ocean sphere, batched lat/lon graticule, front-hemisphere horizon culling, and curved low-zoom vector/raster tiles with place labels.

## Showcase

![amap-mvt 3D Globe spherical projection showcase](docs/assets/showcase-globe-3d.png)

*`ProjectionMode::Globe3D` spherical Earth projection (`z3.2`) with atmospheric limb halo, curved vector coastlines, political borders, and multi-script CJK place labels.*

## Architecture

| Module | Responsibility |
| --- | --- |
| [`src/protobuf.rs`](src/protobuf.rs) | Hand-crafted Protocol Buffers wire reader (varint, ZigZag, fixed32/64, length-delimited, packed repeated `uint32`). |
| [`src/mvt.rs`](src/mvt.rs) | Hand-crafted MVT v2.1 decoder (raw & gzip, layers, features, values, geometry streams, polygon ring winding & holes). |
| [`src/geo.rs`](src/geo.rs) | Web Mercator, `Crs` (`Wgs84` / `Gcj02`), `wgs84_to_gcj02` / `gcj02_to_wgs84`, CRS-shifted frustum tile selection, 4×4 3D Perspective MVP `Camera3D`, exact clip-space near-plane clipping, and `GlobeCamera` spherical projection. |
| [`src/provider.rs`](src/provider.rs) | Pure-Rust `.env` auto-loader, `BasemapProvider` (`openfreemap` / `mvt` / `png` / `staticmap`), URL placeholder substitution, official StaticMap URL builder, and PNG → RGBA8888 decoder. |
| [`src/tiles.rs`](src/tiles.rs) | Persistent atomic `DiskTileCache`, bounded in-memory LRU `TileManager` / `RasterTileManager` / `StaticMapManager`, non-blocking OpenFreeMap TileJSON discovery, and off-thread `ConvertedTile` CRS + bbox + label precomputation. |
| [`src/style.rs`](src/style.rs) | Light & Dark cartographic palettes, OpenMapTiles layer & road hierarchy styling, AMap 3D Polyhedron & 2D styling, and CJK/ASCII label selection. |
| [`src/extrude.rs`](src/extrude.rs) | Meter-to-Mercator 3D building extrusion with world-bbox frustum quick-reject, sub-pixel & sliver-wall culling, boundary-edge seam wall suppression, cross-tile `gid` ownership deduplication, directional shading, and painter's depth sorting. |
| [`src/scene.rs`](src/scene.rs) | `CompiledScene` display-list cache, `SceneCacheKey`, style-bucketed `PolyBatcher` / `LineBatcher`, layered topological painter's building batching, interactive drag LOD, and zero-rebuild hover highlight overlay. |
| [`src/font.rs`](src/font.rs) | Safe macOS CJK TTF/TTC system font loader and dynamic 8-bit coverage atlas `FontProvider` for `mirui 0.62.0`. |
| [`src/hit_test.rs`](src/hit_test.rs) | O(1) `16×12` spatial-grid `BuildingHitIndex` for 3D front-to-back building picking, plus CRS-aligned ray–ground-plane polygon/line/point hit-testing. |
| [`src/map_view.rs`](src/map_view.rs) | Core `MapRuntime` state, tile/overlay coordination, camera actions, and `MapStateResource`. |
| [`src/ui/`](src/ui/mod.rs) | Idiomatic `mirui 0.62.0` declarative UI: [`model.rs`](src/ui/model.rs) (`#[model]` reactive `MapUiModel`), [`palette.rs`](src/ui/palette.rs) (Light & Dark `Theme`/`ColorToken` palettes + `StyleSheetPlugin` classes), [`canvas.rs`](src/ui/canvas.rs) (`#[component]`/`#[view]` `MapCanvas` & `MapHighlightCanvas` via `map_canvas::bind`), [`interface.rs`](src/ui/interface.rs) (100% declarative `#[compose]`/`ui!`, `#[event]` actions, built-in `ICON_*` icons), and [`mod.rs`](src/ui/mod.rs) (`#[system]` tile polling & app mounting). |
| [`src/main.rs`](src/main.rs) | Minimal desktop entry using `App::builder(surface).with_config(AppConfig::desktop()).with_factory(WgpuRendererFactory::new()).with_fonts(...)`, `StdInstantClockPlugin`, `FrameRateCapPlugin::new(60)`, and `update_tick()`/`tick()`. |

## Disk Cache & Performance Notes

### Persistent Disk Tile Cache
Raw downloaded tile payloads (OpenFreeMap `.pbf` & TileJSON, AMap GeoHUB `.pbf`, PNG raster tiles, and StaticMap PNGs) are cached on disk using atomic temp-file + `rename` writes so subsequent launches and pans load tiles in **~0.4–0.5 ms/tile** with zero network round-trips:

| Environment Variable | Default | Description |
| --- | --- | --- |
| `AMAP_CACHE_DIR` | `~/.cache/amap-mvt` | Override root directory for the local disk tile cache. |
| `AMAP_DISABLE_DISK_CACHE` | *(unset / `0`)* | Set to `1` (or `true`) to disable reading/writing the local disk cache. |

### Dev vs Release Performance
- `Cargo.toml` configures `[profile.dev] opt-level = 1` and `[profile.dev.package."*"] opt-level = 3`, so plain `cargo run` already executes `mirui`, `lyon`, `wgpu`, `fontdue`, `flate2`, and `png` with full optimizations (delivering ~58 FPS interactive pan/orbit in dev and ~73 FPS in `--release` on macOS Metal).
- Startup is completely non-blocking on the network: cached TileJSON loads from disk in `< 1 ms`, or discovers asynchronously on background worker threads on cold cache.
- Idle frames perform zero map rebuilds and zero GPU redraws (`~0.02 ms`).

## Obtaining & Configuring Your Own AMap Key

No API keys are hardcoded or committed in this repository. **Without any AMap key configured**, `amap-mvt` runs cleanly out of the box with **OpenFreeMap Planet** basemap, 3D extruded buildings, and **Globe3D**, while skipping AMap GeoHUB overlay requests gracefully (showing `AMap overlay: set AMAP_MVT_KEY in .env` in the HUD).

To enable AMap GeoHUB 3D/2D overlays or official AMap basemap modes:

1. Visit the **AMap Open Platform Console**: <https://console.amap.com/dev/key/app>
2. Register or sign in to your AMap developer account.
3. Open **Application Management (`应用管理`)** → **My Applications (`我的应用`)** and create a new application (`创建新应用`).
4. Click **Add Key (`添加 Key`)** on your application:
   - Choose **`Web服务`** (`Web Service`) for official AMap StaticMap (`AMAP_BASEMAP_MODE=staticmap`) and AMap GeoHUB REST MVT endpoints (`AMAP_MVT_KEY`), or use your organization's authorized enterprise tile key for custom `mvt` / `png` URL templates.
5. Copy [`.env.example`](.env.example) to `.env` (which is gitignored — **never commit `.env` or real API keys**) and fill in your key:

```env
# Optional: enable AMap GeoHUB Wangjing 3D & Hangzhou MVT overlays
AMAP_MVT_KEY=your_amap_key_here
# Optional: custom GeoHUB dataset UUID
# AMAP_MVT_ID=
```

At startup `amap-mvt` automatically reads `.env` without overriding any already-exported shell environment variables.

### Pluggable Basemap Modes (`.env`)

`amap-mvt` uses a clean pluggable provider architecture (`src/provider.rs`) so you can run keyless out of the box or switch to authorized AMap services via `.env` / environment variables:

| Mode (`AMAP_BASEMAP_MODE`) | Default CRS | API Key Required | Data Source & Rendering |
| --- | --- | --- | --- |
| `openfreemap` *(default)* | `WGS-84` | No | Global **OpenFreeMap Planet** MVT vector basemap + 3D buildings (`GCJ-02 → WGS-84` overlay alignment). |
| `mvt` | `GCJ-02` | Yes (`AMAP_KEY`) | Custom authorized AMap MVT `.pbf` vector tile URL template (`AMAP_BASEMAP_URL`). |
| `png` | `GCJ-02` | Yes (`AMAP_KEY`) | Custom authorized AMap PNG raster tile URL template (`AMAP_BASEMAP_URL`), warped onto the 3D ground plane. |
| `staticmap` | `GCJ-02` | Yes (`AMAP_KEY`) | Official AMap Web Service v3 StaticMap PNG ground plane with debounced camera fetches. |

#### 1. Default OpenFreeMap Planet (no key required)
```env
AMAP_BASEMAP_MODE=openfreemap
```
Active scene CRS is `WGS-84`; if `AMAP_MVT_KEY` is also set, AMap Wangjing 3D and Hangzhou overlays (`GCJ-02`) are automatically converted to `WGS-84` (`HUD: Basemap: OpenFreeMap (WGS-84) | Overlay: GCJ-02→WGS-84`).

#### 2. Custom Authorized AMap MVT Vector Tiles (`mvt`)
```env
AMAP_BASEMAP_MODE=mvt
AMAP_KEY=your_company_amap_key
AMAP_SECURITY_CODE=optional_jscode
AMAP_BASEMAP_URL=https://tiles.example.com/amap/v1/{z}/{x}/{y}.pbf?key={key}&scale={scale}
AMAP_BASEMAP_CRS=gcj02
```

#### 3. Custom Authorized AMap PNG Raster Tiles (`png`)
```env
AMAP_BASEMAP_MODE=png
AMAP_KEY=your_company_amap_key
AMAP_BASEMAP_URL=https://tiles.example.com/amap/raster/{z}/{x}/{y}.png?scale={scale}&key={key}
AMAP_BASEMAP_CRS=gcj02
AMAP_BASEMAP_SCALE=2
```
Supports `{z}`, `{x}`, `{y}`, `[z]`, `[x]`, `[y]`, `{key}`, `{jscode}`, and `{scale}` placeholders.

#### 4. Official AMap Web Service v3 StaticMap (`staticmap`)
```env
AMAP_BASEMAP_MODE=staticmap
AMAP_KEY=your_amap_webservice_key
AMAP_BASEMAP_SCALE=2
# Optional: AMAP_STATIC_STYLE=
```
Uses `https://restapi.amap.com/v3/staticmap?location={lon},{lat}&zoom={z}&size={w}*{h}&scale={scale}&key={key}` with debounced camera fetches rendered onto the tilted 3D ground plane beneath 3D extruded buildings.

## City / View Presets (Toolbar & Keys `1`–`4`)

1. **望京3D** (`1`, default startup): native GCJ-02 `[116.468662, 39.986784]` (auto-converted to `scene_crs`), `z=15.2`, `pitch=58°`, `bearing=-20°` — basemap + 3D extruded buildings (with aligned AMap 3D Polyhedron overlay when `AMAP_MVT_KEY` is configured; press `D` or click `Dual3D` to compare both side-by-side).
2. **杭州MVT** (`2`): native GCJ-02 `[120.101743, 30.241665]` (auto-converted to `scene_crs`), `z=11.0`, `pitch=45°`, `bearing=0°` — basemap + aligned AMap Hangzhou GeoHUB overlay (when `AMAP_MVT_KEY` is configured).
3. **陆家嘴3D** (`3`): native WGS-84 `[121.5005, 31.2397]` (auto-converted to `scene_crs`), `z=15.5`, `pitch=60°`, `bearing=25°` — basemap + dense per-building sorted 3D skyscrapers.
4. **地球3D** (`4`): `[110.0, 30.0]`, `z=2.2` — `Globe3D` spherical Earth projection.

## Controls

### Mouse / Trackpad
- **Left-drag**: Pan accurately along the tilted ground plane (or rotate the Earth in `Globe3D`).
- **Right-drag** or **`Shift` + Left-drag**: Orbit camera `bearing` and `pitch`.
- **Scroll wheel**: Smooth cursor-anchored zoom.
- **Hover / Click**: O(1) spatial-grid 3D picking highlighting the picked feature (and sibling `gid` features) and showing tags (`gid`, `name`, `class`, `render_height`/`h`, `layer`) in the HUD.

### Keyboard
- `Q` / `E`: Rotate bearing `-10°` / `+10°`
- `R` / `F`: Increase / decrease pitch (`+5°` / `-5°`)
- `+` / `-`: Zoom in / out
- `G`: Toggle `Perspective3D` / `Globe3D`
- `T`: Toggle **Light** / **Dark** theme
- `B`: Toggle 3D buildings
- `D`: Toggle **`Dual3D`** (side-by-side OpenFreeMap + AMap Wangjing 3D buildings)
- `1`–`4`: Switch city / view presets (`望京3D`, `杭州MVT`, `陆家嘴3D`, `地球3D`)
- `0`: Reset North (`bearing = 0°`) & pitch (`pitch = 0°`)

## Running & Testing

```sh
# Launch the interactive wgpu desktop renderer (fast out of the box with optimized dev deps)
cargo run

# Or run full release build
cargo run --release

# Run all unit tests, OpenFreeMap/3D/Globe/PNG/cache tests (live AMap GeoHUB tests auto-skip when keyless)
cargo test

# Run deterministic offline checks matching GitHub Actions CI (no network required)
cargo test --lib
cargo test --test amap_and_render -- --skip live_ --skip real_amap_ --skip headless_globe_3d_

# Run repeatable Wangjing3D benchmark (set PROFILE_WGPU=1 to include live Metal WGPU frame timing)
cargo run --release --example profile_wangjing

# Lint all targets cleanly
cargo clippy --all-targets -- -D warnings

# Format Rust code and mirui `ui! { ... }` blocks (requires `mircc 0.62.0+`)
cargo fmt
mircc fmt src/
mircc fmt --check src/

# Build debug / release binary
cargo build
cargo build --release
```

## Map Data & Attribution

- Default global vector basemap tiles are served by **[OpenFreeMap](https://openfreemap.org/)** using the **[OpenMapTiles](https://openmaptiles.org/)** schema and map data **© [OpenStreetMap contributors](https://www.openstreetmap.org/copyright)** (ODbL).
- Optional AMap GeoHUB vector overlays and AMap StaticMap / enterprise basemap modes require your own authorized key from the [AMap Open Platform](https://lbs.amap.com/) and are subject to AMap's terms of service.

## License

Licensed under the [MIT License](LICENSE) — Copyright (c) 2026 Benign X.
