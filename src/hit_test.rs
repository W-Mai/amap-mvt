//! Screen-space and true 3D geometry hit-testing for extruded 3D buildings (roofs + side walls),
//! ground polygons (with holes), LineStrings, and Points.

use std::sync::Arc;

use crate::extrude::ProjectedBuilding;
use crate::geo::{lon_lat_to_world, MapViewport, ProjectionMode, TileCoord};
use crate::mvt::{Feature, GeomType, Geometry, PolygonPart, Tile, TilePoint, Value};
use crate::tiles::{ResolvedTile, WorldGeometry, WorldPolygonPart};

/// Hit-test tolerance for point markers (matches 6px marker radius + slight hover cushion).
pub const POINT_HIT_RADIUS_PX: f64 = 8.0;
/// Hit-test tolerance for polylines.
pub const LINE_HIT_TOLERANCE_PX: f64 = 6.0;

#[derive(Clone, Debug, PartialEq)]
pub struct HitFeature {
    pub tile: TileCoord,
    pub layer_name: String,
    pub feature_index: usize,
    pub feature_id: Option<u64>,
    pub gid: Option<String>,
    pub highlight_key: Option<String>,
    pub geom_type: GeomType,
    pub tags: Vec<(String, Value)>,
}

/// Squared distance from point `p` to line segment `a`..`b`.
pub fn point_to_segment_dist_sq(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let ab_len_sq = abx * abx + aby * aby;
    if ab_len_sq <= 1e-12 {
        return apx * apx + apy * apy;
    }
    let t = ((apx * abx + apy * aby) / ab_len_sq).clamp(0.0, 1.0);
    let cx = ax + t * abx;
    let cy = ay + t * aby;
    let dx = px - cx;
    let dy = py - cy;
    dx * dx + dy * dy
}

/// Ray-casting point-in-ring test in arbitrary 2D coordinates.
pub fn point_in_ring(px: f64, py: f64, ring: &[(f64, f64)]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let n = ring.len();
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = ring[i];
        let (xj, yj) = ring[j];
        let crosses = ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if crosses {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Ray-casting point-in-ring test directly in tile coordinates (`TilePoint`).
pub fn tile_point_in_ring(px: f64, py: f64, ring: &[TilePoint]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let n = ring.len();
    let mut j = n - 1;
    for i in 0..n {
        let xi = f64::from(ring[i].x);
        let yi = f64::from(ring[i].y);
        let xj = f64::from(ring[j].x);
        let yj = f64::from(ring[j].y);
        let crosses = ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if crosses {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Point-in-polygon-part test: inside `exterior` and NOT inside any interior `hole`.
pub fn tile_point_in_polygon_part(px: f64, py: f64, part: &PolygonPart) -> bool {
    if !tile_point_in_ring(px, py, &part.exterior) {
        return false;
    }
    for hole in &part.holes {
        if tile_point_in_ring(px, py, hole) {
            return false;
        }
    }
    true
}

/// Hit-test a single feature given cursor `(cx, cy)` in screen pixels and tile screen rect `(ox, oy, tile_px)`.
pub fn hit_test_feature(
    feature: &Feature,
    extent: u32,
    ox: f64,
    oy: f64,
    tile_px: f64,
    cursor_x: f64,
    cursor_y: f64,
) -> Option<f64> {
    if tile_px <= 1e-6 {
        return None;
    }
    let extent_f = f64::from(extent.max(1));
    let scale = tile_px / extent_f;

    let tx = (cursor_x - ox) / scale;
    let ty = (cursor_y - oy) / scale;
    let pad_tile = match feature.geom_type {
        GeomType::Point => POINT_HIT_RADIUS_PX / scale,
        GeomType::LineString => LINE_HIT_TOLERANCE_PX / scale,
        GeomType::Polygon => 0.0,
        GeomType::Unknown => return None,
    };

    if let Some(bbox) = feature.bbox {
        if tx < f64::from(bbox.min_x) - pad_tile
            || tx > f64::from(bbox.max_x) + pad_tile
            || ty < f64::from(bbox.min_y) - pad_tile
            || ty > f64::from(bbox.max_y) + pad_tile
        {
            return None;
        }
    }

    match &feature.geometry {
        Geometry::Points(pts) => {
            let max_d2 = POINT_HIT_RADIUS_PX * POINT_HIT_RADIUS_PX;
            let mut best: Option<f64> = None;
            for pt in pts {
                let sx = ox + f64::from(pt.x) * scale;
                let sy = oy + f64::from(pt.y) * scale;
                let dx = cursor_x - sx;
                let dy = cursor_y - sy;
                let d2 = dx * dx + dy * dy;
                if d2 <= max_d2 && best.is_none_or(|b| d2 < b) {
                    best = Some(d2);
                }
            }
            best
        }
        Geometry::LineStrings(lines) => {
            let max_d2 = LINE_HIT_TOLERANCE_PX * LINE_HIT_TOLERANCE_PX;
            let mut best: Option<f64> = None;
            for line in lines {
                for seg in line.windows(2) {
                    let ax = ox + f64::from(seg[0].x) * scale;
                    let ay = oy + f64::from(seg[0].y) * scale;
                    let bx = ox + f64::from(seg[1].x) * scale;
                    let by = oy + f64::from(seg[1].y) * scale;
                    let d2 = point_to_segment_dist_sq(cursor_x, cursor_y, ax, ay, bx, by);
                    if d2 <= max_d2 && best.is_none_or(|b| d2 < b) {
                        best = Some(d2);
                    }
                }
            }
            best
        }
        Geometry::Polygons(parts) => {
            for part in parts {
                if tile_point_in_polygon_part(tx, ty, part) {
                    return Some(0.0);
                }
            }
            None
        }
        Geometry::Unknown => None,
    }
}

/// Compact 2D screen-space spatial grid accelerating front-to-back 3D building hover picking
/// from O(N) scans to O(1) cell lookups.
#[derive(Clone, Debug, Default)]
pub struct BuildingHitIndex {
    width: f64,
    height: f64,
    cols: usize,
    rows: usize,
    cells: Vec<Vec<usize>>,
}

impl BuildingHitIndex {
    const GRID_COLS: usize = 16;
    const GRID_ROWS: usize = 12;

    /// Build a front-to-back spatial grid index from `buildings_back_to_front`.
    pub fn build(buildings_back_to_front: &[ProjectedBuilding], width: f64, height: f64) -> Self {
        let cols = Self::GRID_COLS;
        let rows = Self::GRID_ROWS;
        let w = width.max(1.0);
        let h = height.max(1.0);
        let mut cells = vec![Vec::new(); cols * rows];

        // Insert in reverse (front-to-back) so each cell's indices are already ordered nearest-first!
        for (idx, bldg) in buildings_back_to_front.iter().enumerate().rev() {
            let (min_x, min_y, max_x, max_y) = bldg.screen_bbox;
            if max_x < 0.0 || min_x > w || max_y < 0.0 || min_y > h {
                continue;
            }
            let c0 = ((min_x / w) * cols as f64)
                .floor()
                .clamp(0.0, (cols - 1) as f64) as usize;
            let c1 = ((max_x / w) * cols as f64)
                .floor()
                .clamp(0.0, (cols - 1) as f64) as usize;
            let r0 = ((min_y / h) * rows as f64)
                .floor()
                .clamp(0.0, (rows - 1) as f64) as usize;
            let r1 = ((max_y / h) * rows as f64)
                .floor()
                .clamp(0.0, (rows - 1) as f64) as usize;
            for r in r0..=r1 {
                let row_off = r * cols;
                for c in c0..=c1 {
                    cells[row_off + c].push(idx);
                }
            }
        }

        Self {
            width: w,
            height: h,
            cols,
            rows,
            cells,
        }
    }

    /// Query the nearest 3D building under `(cursor_x, cursor_y)` in O(1) cell lookup time.
    pub fn hit_test(
        &self,
        buildings_back_to_front: &[ProjectedBuilding],
        cursor_x: f64,
        cursor_y: f64,
    ) -> Option<HitFeature> {
        if self.cells.is_empty()
            || cursor_x < 0.0
            || cursor_x > self.width
            || cursor_y < 0.0
            || cursor_y > self.height
        {
            return None;
        }
        let col = ((cursor_x / self.width) * self.cols as f64)
            .floor()
            .clamp(0.0, (self.cols - 1) as f64) as usize;
        let row = ((cursor_y / self.height) * self.rows as f64)
            .floor()
            .clamp(0.0, (self.rows - 1) as f64) as usize;

        for &idx in &self.cells[row * self.cols + col] {
            let Some(bldg) = buildings_back_to_front.get(idx) else {
                continue;
            };
            if hit_test_single_building(bldg, cursor_x, cursor_y) {
                return Some(bldg.to_hit_feature());
            }
        }
        None
    }
}

#[inline]
fn hit_test_single_building(bldg: &ProjectedBuilding, cursor_x: f64, cursor_y: f64) -> bool {
    let (min_x, min_y, max_x, max_y) = bldg.screen_bbox;
    if cursor_x < min_x || cursor_x > max_x || cursor_y < min_y || cursor_y > max_y {
        return false;
    }
    for roof in &bldg.roofs {
        if point_in_ring(cursor_x, cursor_y, &roof.exterior)
            && !roof
                .holes
                .iter()
                .any(|hole| point_in_ring(cursor_x, cursor_y, hole))
        {
            return true;
        }
    }
    for wall in bldg.walls.iter().rev() {
        if point_in_ring(cursor_x, cursor_y, &wall.screen_poly) {
            return true;
        }
    }
    false
}

/// Hit-test projected 3D extruded buildings front-to-back (assuming `buildings` is sorted back-to-front).
/// Tests roof polygons (respecting holes) and visible vertical side-wall faces for each building,
/// pruned first by each building's precomputed `screen_bbox`.
pub fn hit_test_projected_buildings(
    buildings_back_to_front: &[ProjectedBuilding],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    // Iterate in reverse (front-to-back) so the nearest occluding building wins.
    for bldg in buildings_back_to_front.iter().rev() {
        if hit_test_single_building(bldg, cursor_x, cursor_y) {
            return Some(bldg.to_hit_feature());
        }
    }
    None
}

/// Hit-test all visible loaded tiles under viewport cursor `(cursor_x, cursor_y)`.
/// Works seamlessly in both flat 2D and tilted 3D perspective (using ray–ground-plane intersection).
/// Prioritizes Points over LineStrings over Polygons (matching visual draw order).
pub fn hit_test_tiles(
    viewport: &MapViewport,
    tiles: &[(TileCoord, Arc<Tile>)],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    if viewport.projection == ProjectionMode::Perspective3D
        && viewport.pitch.abs() < 1e-4
        && viewport.bearing.abs() < 1e-4
    {
        return hit_test_tiles_2d(viewport, tiles, cursor_x, cursor_y);
    }

    let ground_world = viewport.screen_to_world(cursor_x, cursor_y);
    let cam_3d =
        (viewport.projection == ProjectionMode::Perspective3D).then(|| viewport.camera_3d());
    let globe_cam =
        (viewport.projection == ProjectionMode::Globe3D).then(|| viewport.globe_camera());

    let project_pt = |coord: TileCoord, extent: u32, pt: TilePoint| -> Option<(f64, f64)> {
        let (wx, wy) = coord.tile_point_to_world(extent, pt);
        if let Some(cam) = &cam_3d {
            cam.project_world(wx, wy, 0.0)
        } else if let Some(globe) = &globe_cam {
            globe.project_world(wx, wy)
        } else {
            None
        }
    };

    let mut best_point: Option<(f64, HitFeature)> = None;
    let mut best_line: Option<(f64, HitFeature)> = None;
    let mut best_poly: Option<HitFeature> = None;

    let pt_max_d2 = POINT_HIT_RADIUS_PX * POINT_HIT_RADIUS_PX;
    let line_max_d2 = LINE_HIT_TOLERANCE_PX * LINE_HIT_TOLERANCE_PX;

    for (coord, tile) in tiles {
        let n_f = f64::from(1u32 << coord.z);
        let tile_cursor = ground_world
            .map(|(wx, wy)| (wx * n_f - f64::from(coord.x), wy * n_f - f64::from(coord.y)));

        for layer in tile.layers.iter().rev() {
            let ext_f = f64::from(layer.extent.max(1));
            let tx_ty = tile_cursor.map(|(u, v)| (u * ext_f, v * ext_f));

            for (feature_index, feature) in layer.features.iter().enumerate().rev() {
                let make_hit = || HitFeature {
                    tile: *coord,
                    layer_name: layer.name.clone(),
                    feature_index,
                    feature_id: feature.id,
                    gid: feature.gid(),
                    highlight_key: feature.highlight_key(),
                    geom_type: feature.geom_type,
                    tags: feature.tags.clone(),
                };

                match &feature.geometry {
                    Geometry::Points(pts) => {
                        for &pt in pts {
                            let Some((sx, sy)) = project_pt(*coord, layer.extent, pt) else {
                                continue;
                            };
                            let d2 = (cursor_x - sx).powi(2) + (cursor_y - sy).powi(2);
                            if d2 <= pt_max_d2 && best_point.as_ref().is_none_or(|(d, _)| d2 < *d) {
                                best_point = Some((d2, make_hit()));
                            }
                        }
                    }
                    Geometry::LineStrings(lines) => {
                        // Coarse tile-space rejection when ground ray exists.
                        if let (Some((tx, ty)), Some(b)) = (tx_ty, feature.bbox) {
                            let pad = ext_f * 0.25;
                            if tx < f64::from(b.min_x) - pad
                                || tx > f64::from(b.max_x) + pad
                                || ty < f64::from(b.min_y) - pad
                                || ty > f64::from(b.max_y) + pad
                            {
                                continue;
                            }
                        }
                        let mut best_d2: Option<f64> = None;
                        for line in lines {
                            for seg in line.windows(2) {
                                let (Some((ax, ay)), Some((bx, by))) = (
                                    project_pt(*coord, layer.extent, seg[0]),
                                    project_pt(*coord, layer.extent, seg[1]),
                                ) else {
                                    continue;
                                };
                                let d2 =
                                    point_to_segment_dist_sq(cursor_x, cursor_y, ax, ay, bx, by);
                                if d2 <= line_max_d2 && best_d2.is_none_or(|d| d2 < d) {
                                    best_d2 = Some(d2);
                                }
                            }
                        }
                        if let Some(d2) = best_d2 {
                            if best_line.as_ref().is_none_or(|(d, _)| d2 < *d) {
                                best_line = Some((d2, make_hit()));
                            }
                        }
                    }
                    Geometry::Polygons(parts) => {
                        if best_poly.is_some() {
                            continue;
                        }
                        let Some((tx, ty)) = tx_ty else {
                            continue;
                        };
                        if let Some(b) = feature.bbox {
                            if tx < f64::from(b.min_x)
                                || tx > f64::from(b.max_x)
                                || ty < f64::from(b.min_y)
                                || ty > f64::from(b.max_y)
                            {
                                continue;
                            }
                        }
                        if parts.iter().any(|p| tile_point_in_polygon_part(tx, ty, p)) {
                            best_poly = Some(make_hit());
                        }
                    }
                    Geometry::Unknown => {}
                }
            }
        }
    }

    best_point
        .map(|(_, hit)| hit)
        .or_else(|| best_line.map(|(_, hit)| hit))
        .or(best_poly)
}

/// Fast 2D hit-test path when pitch == 0 and bearing == 0.
fn hit_test_tiles_2d(
    viewport: &MapViewport,
    tiles: &[(TileCoord, Arc<Tile>)],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    let mut best_point: Option<(f64, HitFeature)> = None;
    let mut best_line: Option<(f64, HitFeature)> = None;
    let mut best_poly: Option<HitFeature> = None;

    for (coord, tile) in tiles {
        let (ox, oy, tile_px) = viewport.tile_rect_screen(*coord);
        let margin = tile_px * 0.25 + POINT_HIT_RADIUS_PX;
        if cursor_x < ox - margin
            || cursor_x > ox + tile_px + margin
            || cursor_y < oy - margin
            || cursor_y > oy + tile_px + margin
        {
            continue;
        }

        for layer in tile.layers.iter().rev() {
            for (feature_index, feature) in layer.features.iter().enumerate().rev() {
                let Some(dist_sq) =
                    hit_test_feature(feature, layer.extent, ox, oy, tile_px, cursor_x, cursor_y)
                else {
                    continue;
                };
                let make_hit = || HitFeature {
                    tile: *coord,
                    layer_name: layer.name.clone(),
                    feature_index,
                    feature_id: feature.id,
                    gid: feature.gid(),
                    highlight_key: feature.highlight_key(),
                    geom_type: feature.geom_type,
                    tags: feature.tags.clone(),
                };
                match feature.geom_type {
                    GeomType::Point => {
                        if best_point.as_ref().is_none_or(|(d, _)| dist_sq < *d) {
                            best_point = Some((dist_sq, make_hit()));
                        }
                    }
                    GeomType::LineString => {
                        if best_line.as_ref().is_none_or(|(d, _)| dist_sq < *d) {
                            best_line = Some((dist_sq, make_hit()));
                        }
                    }
                    GeomType::Polygon => {
                        if best_poly.is_none() {
                            best_poly = Some(make_hit());
                        }
                    }
                    GeomType::Unknown => {}
                }
            }
        }
    }

    best_point
        .map(|(_, hit)| hit)
        .or_else(|| best_line.map(|(_, hit)| hit))
        .or(best_poly)
}

/// True 3D picking: tests front-to-back across projected 3D building roof/side-wall faces first,
/// then overlay tiles (Points -> LineStrings -> Polygons), then basemap tiles.
pub fn hit_test_3d(
    viewport: &MapViewport,
    projected_buildings: &[ProjectedBuilding],
    overlay_tiles: &[(TileCoord, Arc<Tile>)],
    basemap_tiles: &[(TileCoord, Arc<Tile>)],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    if let Some(hit) = hit_test_projected_buildings(projected_buildings, cursor_x, cursor_y) {
        return Some(hit);
    }
    if let Some(hit) = hit_test_tiles(viewport, overlay_tiles, cursor_x, cursor_y) {
        return Some(hit);
    }
    hit_test_tiles(viewport, basemap_tiles, cursor_x, cursor_y)
}

/// Point-in-polygon-part test directly in normalized Web Mercator `scene_crs` coordinates.
pub fn world_point_in_polygon_part(wx: f64, wy: f64, part: &WorldPolygonPart) -> bool {
    if !point_in_ring(wx, wy, &part.exterior) {
        return false;
    }
    for hole in &part.holes {
        if point_in_ring(wx, wy, hole) {
            return false;
        }
    }
    true
}

/// CRS-aligned hit-testing across resolved tiles using each tile's cached `ConvertedTile`
/// coordinates in `scene_crs` (so GCJ-02 overlays pick identically to how they render).
pub fn hit_test_resolved_tiles(
    viewport: &MapViewport,
    tiles: &[ResolvedTile],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    let flat_2d = viewport.projection == ProjectionMode::Perspective3D
        && viewport.pitch.abs() < 1e-4
        && viewport.bearing.abs() < 1e-4;
    let (center_wx, center_wy) = lon_lat_to_world(viewport.center_lon, viewport.center_lat);
    let world_px = viewport.world_size_px();
    let half_w = viewport.width * 0.5;
    let half_h = viewport.height * 0.5;

    let ground_world = if flat_2d {
        Some((
            center_wx + (cursor_x - half_w) / world_px,
            center_wy + (cursor_y - half_h) / world_px,
        ))
    } else {
        viewport.screen_to_world(cursor_x, cursor_y)
    };
    let cam_3d = (!flat_2d && viewport.projection == ProjectionMode::Perspective3D)
        .then(|| viewport.camera_3d());
    let globe_cam =
        (viewport.projection == ProjectionMode::Globe3D).then(|| viewport.globe_camera());

    let project_world_pt = |wx: f64, wy: f64| -> Option<(f64, f64)> {
        if flat_2d {
            Some((
                (wx - center_wx) * world_px + half_w,
                (wy - center_wy) * world_px + half_h,
            ))
        } else if let Some(cam) = &cam_3d {
            cam.project_world(wx, wy, 0.0)
        } else if let Some(globe) = &globe_cam {
            globe.project_world(wx, wy)
        } else {
            None
        }
    };

    let mut best_point: Option<(f64, HitFeature)> = None;
    let mut best_line: Option<(f64, HitFeature)> = None;
    let mut best_poly: Option<HitFeature> = None;

    let pt_max_d2 = POINT_HIT_RADIUS_PX * POINT_HIT_RADIUS_PX;
    let line_max_d2 = LINE_HIT_TOLERANCE_PX * LINE_HIT_TOLERANCE_PX;
    let line_world_pad = (LINE_HIT_TOLERANCE_PX * 3.0) / world_px.max(1.0);
    let point_world_pad = (POINT_HIT_RADIUS_PX * 4.0) / world_px.max(1.0);

    // If cursor ray points above the horizon in Perspective3D, no ground geometry can be hit.
    if viewport.projection == ProjectionMode::Perspective3D && ground_world.is_none() {
        return None;
    }

    for rt in tiles {
        // Coarse per-tile world-bounds rejection using the exact `target_crs` converted bbox.
        if let (Some((gwx, gwy)), Some(tb)) = (ground_world, rt.converted.world_bbox) {
            let tile_pad = (line_world_pad * 8.0).max(point_world_pad * 6.0);
            if !tb.contains_padded(gwx, gwy, tile_pad) {
                continue;
            }
        }
        for (layer_idx, layer) in rt.tile.layers.iter().enumerate().rev() {
            let Some(wlayer) = rt.converted.layers.get(layer_idx) else {
                continue;
            };
            for (feature_index, feature) in layer.features.iter().enumerate().rev() {
                let Some(wfeat) = wlayer.features.get(feature_index) else {
                    continue;
                };
                let make_hit = || HitFeature {
                    tile: rt.coord,
                    layer_name: layer.name.clone(),
                    feature_index,
                    feature_id: feature.id,
                    gid: feature.gid(),
                    highlight_key: feature.highlight_key(),
                    geom_type: feature.geom_type,
                    tags: feature.tags.clone(),
                };

                match &wfeat.geometry {
                    WorldGeometry::Points(pts) => {
                        if let (Some((gwx, gwy)), Some(bbox)) = (ground_world, wfeat.bbox) {
                            if !bbox.contains_padded(gwx, gwy, point_world_pad * 6.0) {
                                continue;
                            }
                        }
                        for &(wx, wy) in pts {
                            let Some((sx, sy)) = project_world_pt(wx, wy) else {
                                continue;
                            };
                            let d2 = (cursor_x - sx).powi(2) + (cursor_y - sy).powi(2);
                            if d2 <= pt_max_d2 && best_point.as_ref().is_none_or(|(d, _)| d2 < *d) {
                                best_point = Some((d2, make_hit()));
                            }
                        }
                    }
                    WorldGeometry::LineStrings(lines) => {
                        if let (Some((gwx, gwy)), Some(bbox)) = (ground_world, wfeat.bbox) {
                            if !bbox.contains_padded(gwx, gwy, line_world_pad * 8.0) {
                                continue;
                            }
                        }
                        let mut best_d2: Option<f64> = None;
                        for line in lines {
                            for seg in line.windows(2) {
                                let (Some((ax, ay)), Some((bx, by))) = (
                                    project_world_pt(seg[0].0, seg[0].1),
                                    project_world_pt(seg[1].0, seg[1].1),
                                ) else {
                                    continue;
                                };
                                let d2 =
                                    point_to_segment_dist_sq(cursor_x, cursor_y, ax, ay, bx, by);
                                if d2 <= line_max_d2 && best_d2.is_none_or(|d| d2 < d) {
                                    best_d2 = Some(d2);
                                }
                            }
                        }
                        if let Some(d2) = best_d2 {
                            if best_line.as_ref().is_none_or(|(d, _)| d2 < *d) {
                                best_line = Some((d2, make_hit()));
                            }
                        }
                    }
                    WorldGeometry::Polygons(parts) => {
                        if best_poly.is_some() {
                            continue;
                        }
                        let Some((gwx, gwy)) = ground_world else {
                            continue;
                        };
                        if let Some(bbox) = wfeat.bbox {
                            if !bbox.contains_padded(gwx, gwy, 0.0) {
                                continue;
                            }
                        }
                        if parts
                            .iter()
                            .any(|p| world_point_in_polygon_part(gwx, gwy, p))
                        {
                            best_poly = Some(make_hit());
                        }
                    }
                    WorldGeometry::Unknown => {}
                }
            }
        }
    }

    best_point
        .map(|(_, hit)| hit)
        .or_else(|| best_line.map(|(_, hit)| hit))
        .or(best_poly)
}

/// True 3D picking using CRS-aligned resolved tiles and projected 3D buildings.
pub fn hit_test_3d_resolved(
    viewport: &MapViewport,
    projected_buildings: &[ProjectedBuilding],
    overlay_tiles: &[ResolvedTile],
    basemap_tiles: &[ResolvedTile],
    cursor_x: f64,
    cursor_y: f64,
) -> Option<HitFeature> {
    if let Some(hit) = hit_test_projected_buildings(projected_buildings, cursor_x, cursor_y) {
        return Some(hit);
    }
    if let Some(hit) = hit_test_resolved_tiles(viewport, overlay_tiles, cursor_x, cursor_y) {
        return Some(hit);
    }
    hit_test_resolved_tiles(viewport, basemap_tiles, cursor_x, cursor_y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mvt::{Layer, TileBBox};

    #[test]
    fn point_radius_hit_test() {
        let feat = Feature {
            id: Some(1),
            tags: vec![],
            geom_type: GeomType::Point,
            geometry: Geometry::Points(vec![TilePoint::new(2048, 2048)]),
            bbox: Some(TileBBox {
                min_x: 2048,
                min_y: 2048,
                max_x: 2048,
                max_y: 2048,
            }),
        };
        assert!(hit_test_feature(&feat, 4096, 0.0, 0.0, 512.0, 260.0, 256.0).is_some());
        assert!(hit_test_feature(&feat, 4096, 0.0, 0.0, 512.0, 270.0, 256.0).is_none());
    }

    #[test]
    fn segment_distance_hit_test() {
        let feat = Feature {
            id: Some(2),
            tags: vec![],
            geom_type: GeomType::LineString,
            geometry: Geometry::LineStrings(vec![vec![
                TilePoint::new(0, 2048),
                TilePoint::new(4096, 2048),
            ]]),
            bbox: Some(TileBBox {
                min_x: 0,
                min_y: 2048,
                max_x: 4096,
                max_y: 2048,
            }),
        };
        assert!(hit_test_feature(&feat, 4096, 0.0, 0.0, 512.0, 200.0, 260.0).is_some());
        assert!(hit_test_feature(&feat, 4096, 0.0, 0.0, 512.0, 200.0, 270.0).is_none());
    }

    #[test]
    fn polygon_with_hole_hit_test() {
        let part = PolygonPart {
            exterior: vec![
                TilePoint::new(0, 0),
                TilePoint::new(1000, 0),
                TilePoint::new(1000, 1000),
                TilePoint::new(0, 1000),
            ],
            holes: vec![vec![
                TilePoint::new(300, 300),
                TilePoint::new(300, 700),
                TilePoint::new(700, 700),
                TilePoint::new(700, 300),
            ]],
        };
        let geom = Geometry::Polygons(vec![part]);
        let bbox = geom.bbox();
        let feat = Feature {
            id: Some(3),
            tags: vec![("gid".into(), Value::String("poly-hole".into()))],
            geom_type: GeomType::Polygon,
            geometry: geom,
            bbox,
        };

        assert!(hit_test_feature(&feat, 1000, 0.0, 0.0, 1000.0, 150.0, 150.0).is_some());
        assert!(hit_test_feature(&feat, 1000, 0.0, 0.0, 1000.0, 500.0, 500.0).is_none());
        assert!(hit_test_feature(&feat, 1000, 0.0, 0.0, 1000.0, 1200.0, 500.0).is_none());
    }

    #[test]
    fn hit_test_tiles_prefers_point_over_polygon() {
        let mut vp = MapViewport::new(512.0, 512.0);
        vp.zoom = 10.0;
        let center_tile = crate::geo::lon_lat_to_tile(vp.center_lon, vp.center_lat, 10);
        let (ox, oy, tile_px) = vp.tile_rect_screen(center_tile);

        let poly = Feature {
            id: Some(10),
            tags: vec![("gid".into(), Value::String("bg-poly".into()))],
            geom_type: GeomType::Polygon,
            geometry: Geometry::Polygons(vec![PolygonPart {
                exterior: vec![
                    TilePoint::new(0, 0),
                    TilePoint::new(4096, 0),
                    TilePoint::new(4096, 4096),
                    TilePoint::new(0, 4096),
                ],
                holes: vec![],
            }]),
            bbox: Some(TileBBox {
                min_x: 0,
                min_y: 0,
                max_x: 4096,
                max_y: 4096,
            }),
        };
        let point = Feature {
            id: Some(20),
            tags: vec![("gid".into(), Value::String("top-pt".into()))],
            geom_type: GeomType::Point,
            geometry: Geometry::Points(vec![TilePoint::new(2048, 2048)]),
            bbox: Some(TileBBox {
                min_x: 2048,
                min_y: 2048,
                max_x: 2048,
                max_y: 2048,
            }),
        };
        let tile = Arc::new(Tile {
            layers: vec![Layer {
                version: 2,
                name: "default".into(),
                features: vec![poly, point],
                keys: vec![],
                values: vec![],
                extent: 4096,
            }],
        });

        let pt_x = ox + tile_px * 0.5;
        let pt_y = oy + tile_px * 0.5;
        let hit = hit_test_tiles(&vp, &[(center_tile, tile.clone())], pt_x, pt_y).unwrap();
        assert_eq!(hit.gid.as_deref(), Some("top-pt"));
        assert_eq!(hit.geom_type, GeomType::Point);

        let hit2 = hit_test_tiles(&vp, &[(center_tile, tile)], ox + 20.0, oy + 20.0).unwrap();
        assert_eq!(hit2.gid.as_deref(), Some("bg-poly"));
        assert_eq!(hit2.geom_type, GeomType::Polygon);
    }
}
