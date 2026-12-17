//! True 3D building extrusion: meter-to-Mercator vertical scaling, outward-normal back-face
//! culling, directional sun shading, near-plane clipping, and back-to-front painter's depth sorting.

use std::collections::HashSet;

use mirui::types::Color;

use crate::geo::{meters_to_mercator, Camera3D, TileCoord, Vec3};
use crate::mvt::{GeomType, PolygonPart, TilePoint, Value};
use crate::style::{blend_fog, shade_color};
use crate::tiles::WorldPolygonPart;

/// Normalized horizontal sun direction (South-East, slightly elevated) for crisp architectural shading.
const SUN_DIR_X: f64 = 0.58;
const SUN_DIR_Y: f64 = -0.64;

/// A single screen-projected visible vertical side wall of a 3D extruded building.
#[derive(Clone, Debug)]
pub struct ProjectedWall {
    /// Clipped screen-space polygon vertices (usually 4 vertices forming a quad).
    pub screen_poly: Vec<(f64, f64)>,
    /// Shaded wall color (already modulated by directional sun + optional horizon fog).
    pub color: Color,
    /// Alpha opacity `0..=255`.
    pub opa: u8,
    /// Squared distance from camera eye to wall midpoint (for ordering walls within a building).
    pub eye_dist_sq: f64,
}

/// A screen-projected elevated roof polygon (exterior + optional holes).
#[derive(Clone, Debug)]
pub struct ProjectedRoof {
    pub exterior: Vec<(f64, f64)>,
    pub holes: Vec<Vec<(f64, f64)>>,
}

/// Metadata attached to an extruded building for true 3D picking/hit-testing and `gid` highlighting.
#[derive(Clone, Debug)]
pub struct BuildingMeta {
    pub tile: TileCoord,
    pub layer_name: String,
    pub feature_index: usize,
    pub feature_id: Option<u64>,
    pub gid: Option<String>,
    pub highlight_key: Option<String>,
    pub tags: Vec<(String, Value)>,
    pub is_amap_overlay: bool,
}

/// A complete projected 3D extruded building ready for painter's-order rendering and 3D hit-testing.
#[derive(Clone, Debug)]
pub struct ProjectedBuilding {
    pub walls: Vec<ProjectedWall>,
    pub roofs: Vec<ProjectedRoof>,
    pub roof_color: Color,
    pub roof_outline: Color,
    pub roof_opa: u8,
    /// Precomputed screen-space bounding box `(min_sx, min_sy, max_sx, max_sy)` for fast culling & picking.
    pub screen_bbox: (f64, f64, f64, f64),
    /// Camera distance used for back-to-front painter's depth sorting (larger = farther from camera).
    pub sort_depth: f64,
    pub is_highlighted: bool,
    pub meta: BuildingMeta,
}

impl ProjectedBuilding {
    /// Convert metadata into a [`crate::hit_test::HitFeature`] when picked in 3D.
    pub fn to_hit_feature(&self) -> crate::hit_test::HitFeature {
        crate::hit_test::HitFeature {
            tile: self.meta.tile,
            layer_name: self.meta.layer_name.clone(),
            feature_index: self.meta.feature_index,
            feature_id: self.meta.feature_id,
            gid: self.meta.gid.clone(),
            highlight_key: self.meta.highlight_key.clone(),
            geom_type: GeomType::Polygon,
            tags: self.meta.tags.clone(),
        }
    }

    /// Check whether this building matches a picked/selected [`crate::hit_test::HitFeature`].
    #[inline]
    pub fn matches_highlight(&self, hit: &crate::hit_test::HitFeature) -> bool {
        if let Some(target_key) = &hit.highlight_key {
            return self.meta.highlight_key.as_deref() == Some(target_key.as_str());
        }
        self.meta.tile == hit.tile
            && self.meta.layer_name == hit.layer_name
            && self.meta.feature_index == hit.feature_index
    }

    /// Screen-space bounding box dimensions `(width_px, height_px)`.
    #[inline]
    pub fn screen_size(&self) -> (f64, f64) {
        (
            (self.screen_bbox.2 - self.screen_bbox.0).max(0.0),
            (self.screen_bbox.3 - self.screen_bbox.1).max(0.0),
        )
    }
}

/// Compute signed area of a 2D ring in local tangent-plane `(x, y)` (+X East, +Y North).
/// Positive area => CCW winding; Negative area => CW winding.
pub fn local_ring_signed_area(ring: &[(f64, f64)]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    let n = ring.len();
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    sum * 0.5
}

/// Compute outward horizontal unit normal `(nx, ny)` for edge `a -> b` given whether the ring is CCW.
#[inline]
pub fn outward_wall_normal(a: (f64, f64), b: (f64, f64), is_ccw: bool) -> Option<(f64, f64)> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 1e-6 {
        return None;
    }
    // For a CCW ring in (+X right, +Y up), the outward normal points to the RIGHT of edge (dx, dy): (dy, -dx).
    // For a CW ring, the outward normal points to the LEFT of edge (dx, dy): (-dy, dx).
    if is_ccw {
        Some((dy / len, -dx / len))
    } else {
        Some((-dy / len, dx / len))
    }
}

/// Test whether a vertical wall with outward normal `(nx, ny)` at midpoint `(mx, my)` faces the camera eye.
#[inline]
pub fn is_wall_front_facing(nx: f64, ny: f64, mx: f64, my: f64, eye: Vec3) -> bool {
    let to_eye_x = eye.x - mx;
    let to_eye_y = eye.y - my;
    nx * to_eye_x + ny * to_eye_y > 0.0
}

/// Compute directional wall shading multiplier in `[0.55, 1.18]` from outward horizontal normal,
/// quantized into 4 crisp architectural lighting bins so batched walls share style buckets cleanly.
#[inline]
pub fn wall_sun_shade(nx: f64, ny: f64) -> f64 {
    let dot = (nx * SUN_DIR_X + ny * SUN_DIR_Y).clamp(-1.0, 1.0);
    let raw = 0.84 + 0.30 * dot;
    (raw * 4.5).round() / 4.5
}

/// Build a projected 3D extruded building from MVT polygon parts.
/// Returns `None` if completely outside the camera frustum or clipped away.
#[allow(clippy::too_many_arguments)]
pub fn extrude_building_parts(
    cam: &Camera3D,
    tile: TileCoord,
    extent: u32,
    parts: &[PolygonPart],
    min_height_m: f64,
    height_m: f64,
    base_roof_color: Color,
    base_wall_color: Color,
    base_outline_color: Color,
    roof_opa: u8,
    wall_opa: u8,
    fog_color: Option<Color>,
    pitch_deg: f64,
    is_highlighted: bool,
    meta: BuildingMeta,
) -> Option<ProjectedBuilding> {
    if parts.is_empty() || height_m <= 0.1 {
        return None;
    }

    let z_min = if min_height_m > 0.01 {
        meters_to_mercator(min_height_m, cam.center_lat) * cam.world_px
    } else {
        0.0
    };
    let z_max = meters_to_mercator(height_m, cam.center_lat) * cam.world_px;
    let inv_n = 1.0 / f64::from(1u32 << tile.z);
    let inv_ext = 1.0 / f64::from(extent.max(1));

    let to_local_xy = |pt: TilePoint| -> (f64, f64) {
        let wx = (f64::from(tile.x) + f64::from(pt.x) * inv_ext) * inv_n;
        let wy = (f64::from(tile.y) + f64::from(pt.y) * inv_ext) * inv_n;
        (
            (wx - cam.center_wx) * cam.world_px,
            -(wy - cam.center_wy) * cam.world_px,
        )
    };

    let mut walls = Vec::new();
    let mut roofs = Vec::new();
    let mut min_sx = f64::INFINITY;
    let mut max_sx = f64::NEG_INFINITY;
    let mut min_sy = f64::INFINITY;
    let mut max_sy = f64::NEG_INFINITY;

    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut count = 0usize;

    for part in parts {
        if part.exterior.len() < 3 {
            continue;
        }
        let local_ext: Vec<(f64, f64)> = part.exterior.iter().map(|&p| to_local_xy(p)).collect();
        let area = local_ring_signed_area(&local_ext);
        if area.abs() < 1e-4 {
            continue;
        }
        let is_ccw = area > 0.0;

        for &(lx, ly) in &local_ext {
            sum_x += lx;
            sum_y += ly;
            count += 1;
        }

        // Project elevated roof exterior ring.
        let roof_3d: Vec<Vec3> = local_ext
            .iter()
            .map(|&(lx, ly)| Vec3::new(lx, ly, z_max))
            .collect();
        let roof_ext_screen = cam.project_polygon_local(&roof_3d);
        if roof_ext_screen.len() >= 3 {
            for &(sx, sy) in &roof_ext_screen {
                min_sx = min_sx.min(sx);
                max_sx = max_sx.max(sx);
                min_sy = min_sy.min(sy);
                max_sy = max_sy.max(sy);
            }
            let mut roof_holes = Vec::new();
            for hole in &part.holes {
                if hole.len() < 3 {
                    continue;
                }
                let hole_3d: Vec<Vec3> = hole
                    .iter()
                    .map(|&p| {
                        let (lx, ly) = to_local_xy(p);
                        Vec3::new(lx, ly, z_max)
                    })
                    .collect();
                let h_screen = cam.project_polygon_local(&hole_3d);
                if h_screen.len() >= 3 {
                    roof_holes.push(h_screen);
                }
            }
            roofs.push(ProjectedRoof {
                exterior: roof_ext_screen,
                holes: roof_holes,
            });
        }

        // Emit back-face culled vertical side walls when pitched or tall enough to be visible.
        if pitch_deg > 1.5 && (z_max - z_min) > 0.25 {
            let n = local_ext.len();
            for i in 0..n {
                let a = local_ext[i];
                let b = local_ext[(i + 1) % n];
                let Some((nx, ny)) = outward_wall_normal(a, b, is_ccw) else {
                    continue;
                };
                let mx = (a.0 + b.0) * 0.5;
                let my = (a.1 + b.1) * 0.5;
                if !is_wall_front_facing(nx, ny, mx, my, cam.eye) {
                    continue;
                }
                let quad_3d = [
                    Vec3::new(a.0, a.1, z_min),
                    Vec3::new(b.0, b.1, z_min),
                    Vec3::new(b.0, b.1, z_max),
                    Vec3::new(a.0, a.1, z_max),
                ];
                let screen_poly = cam.project_polygon_local(&quad_3d);
                if screen_poly.len() < 3 {
                    continue;
                }
                let mut wmin_x = f64::INFINITY;
                let mut wmax_x = f64::NEG_INFINITY;
                let mut wmin_y = f64::INFINITY;
                let mut wmax_y = f64::NEG_INFINITY;
                for &(sx, sy) in &screen_poly {
                    wmin_x = wmin_x.min(sx);
                    wmax_x = wmax_x.max(sx);
                    wmin_y = wmin_y.min(sy);
                    wmax_y = wmax_y.max(sy);
                }
                // Skip degenerate / sub-pixel sliver walls (< 1.5 px in width OR height, or off-screen).
                let pad_w = 24.0;
                if wmax_x < -pad_w
                    || wmin_x > cam.width + pad_w
                    || wmax_y < -pad_w
                    || wmin_y > cam.height + pad_w
                    || (wmax_x - wmin_x) < 1.5
                    || (wmax_y - wmin_y) < 1.5
                {
                    continue;
                }
                min_sx = min_sx.min(wmin_x);
                max_sx = max_sx.max(wmax_x);
                min_sy = min_sy.min(wmin_y);
                max_sy = max_sy.max(wmax_y);
                let shade = wall_sun_shade(nx, ny);
                let wall_mid = Vec3::new(mx, my, (z_min + z_max) * 0.5);
                let eye_dist_sq = cam.distance_sq_to_eye(wall_mid);
                walls.push(ProjectedWall {
                    screen_poly,
                    color: shade_color(base_wall_color, shade),
                    opa: wall_opa,
                    eye_dist_sq,
                });
            }
        }
    }

    if (roofs.is_empty() && walls.is_empty()) || count == 0 {
        return None;
    }

    // Screen-space viewport & sub-pixel culling.
    let pad = 24.0;
    if max_sx < -pad || min_sx > cam.width + pad || max_sy < -pad || min_sy > cam.height + pad {
        return None;
    }
    if (max_sx - min_sx) < 2.0 && (max_sy - min_sy) < 2.0 {
        return None;
    }

    // Sort internal walls back-to-front by camera distance.
    walls.sort_by(|a, b| b.eye_dist_sq.total_cmp(&a.eye_dist_sq));

    let centroid = Vec3::new(
        sum_x / count as f64,
        sum_y / count as f64,
        (z_min + z_max) * 0.5,
    );
    let sort_depth = cam.distance_to_eye(centroid);

    // Optional subtle horizon distance fog when pitch > 15°.
    let fog_t = if let Some(fog) = fog_color {
        if pitch_deg > 15.0 && !is_highlighted {
            let start = cam.cam_dist * 1.6;
            let end = cam.cam_dist * 5.0;
            let raw_t = ((sort_depth - start) / (end - start)).clamp(0.0, 0.50);
            // Quantize atmospheric fog to 2 smooth horizon bands so batched walls/roofs share buckets.
            let t = (raw_t * 4.0).round() / 4.0;
            if t > 0.01 {
                for wall in &mut walls {
                    wall.color = blend_fog(wall.color, fog, t);
                }
                t
            } else {
                0.0
            }
        } else {
            0.0
        }
    } else {
        0.0
    };

    let roof_color = match (fog_color, fog_t > 0.01) {
        (Some(fog), true) => blend_fog(base_roof_color, fog, fog_t),
        _ => base_roof_color,
    };
    let roof_outline = match (fog_color, fog_t > 0.01) {
        (Some(fog), true) => blend_fog(base_outline_color, fog, fog_t),
        _ => base_outline_color,
    };

    Some(ProjectedBuilding {
        walls,
        roofs,
        roof_color,
        roof_outline,
        roof_opa,
        screen_bbox: (min_sx, min_sy, max_sx, max_sy),
        sort_depth,
        is_highlighted,
        meta,
    })
}

/// Build a projected 3D extruded building from pre-converted `scene_crs` [`WorldPolygonPart`]s.
/// Zero CRS trigonometry runs here (coordinates are already cached in `scene_crs`), and
/// tile-boundary clipped edges (`part.boundary_edges[i]`) suppress false seam walls.
#[allow(clippy::too_many_arguments)]
pub fn extrude_world_building_parts(
    cam: &Camera3D,
    parts: &[WorldPolygonPart],
    min_height_m: f64,
    height_m: f64,
    base_roof_color: Color,
    base_wall_color: Color,
    base_outline_color: Color,
    roof_opa: u8,
    wall_opa: u8,
    fog_color: Option<Color>,
    pitch_deg: f64,
    is_highlighted: bool,
    suppress_boundary_walls: bool,
    meta: BuildingMeta,
) -> Option<ProjectedBuilding> {
    if parts.is_empty() || height_m <= 0.1 {
        return None;
    }

    let z_min = if min_height_m > 0.01 {
        meters_to_mercator(min_height_m, cam.center_lat) * cam.world_px
    } else {
        0.0
    };
    let z_max = meters_to_mercator(height_m, cam.center_lat) * cam.world_px;

    let to_local_xy = |(wx, wy): (f64, f64)| -> (f64, f64) {
        (
            (wx - cam.center_wx) * cam.world_px,
            -(wy - cam.center_wy) * cam.world_px,
        )
    };

    // Fast 8-corner world-bbox frustum & sub-pixel quick-reject for single-part buildings
    // (avoids allocating rings and running Sutherland-Hodgman clipping for off-screen/tiny buildings).
    if parts.len() == 1 {
        if let Some(wb) = parts[0].bbox {
            let (lx0, ly0) = to_local_xy((wb.min_wx, wb.min_wy));
            let (lx1, ly1) = to_local_xy((wb.max_wx, wb.max_wy));
            let corners = [
                Vec3::new(lx0, ly0, z_min),
                Vec3::new(lx1, ly0, z_min),
                Vec3::new(lx1, ly1, z_min),
                Vec3::new(lx0, ly1, z_min),
                Vec3::new(lx0, ly0, z_max),
                Vec3::new(lx1, ly0, z_max),
                Vec3::new(lx1, ly1, z_max),
                Vec3::new(lx0, ly1, z_max),
            ];
            let mut all_behind = true;
            let mut any_behind = false;
            let mut bmin_x = f64::INFINITY;
            let mut bmax_x = f64::NEG_INFINITY;
            let mut bmin_y = f64::INFINITY;
            let mut bmax_y = f64::NEG_INFINITY;
            for c in corners {
                let clip = cam.local_to_clip(c);
                if clip.z + clip.w < 0.0 || clip.w < cam.near * 0.5 {
                    any_behind = true;
                } else {
                    all_behind = false;
                    let (sx, sy) = cam.clip_to_screen(clip);
                    bmin_x = bmin_x.min(sx);
                    bmax_x = bmax_x.max(sx);
                    bmin_y = bmin_y.min(sy);
                    bmax_y = bmax_y.max(sy);
                }
            }
            if all_behind {
                return None;
            }
            if !any_behind {
                let pad = 28.0;
                if bmax_x < -pad
                    || bmin_x > cam.width + pad
                    || bmax_y < -pad
                    || bmin_y > cam.height + pad
                {
                    return None;
                }
                if (bmax_x - bmin_x) < 2.0 && (bmax_y - bmin_y) < 2.0 {
                    return None;
                }
            }
        }
    }

    let mut walls = Vec::new();
    let mut roofs = Vec::new();
    let mut min_sx = f64::INFINITY;
    let mut max_sx = f64::NEG_INFINITY;
    let mut min_sy = f64::INFINITY;
    let mut max_sy = f64::NEG_INFINITY;

    let mut sum_x = 0.0;
    let mut sum_y = 0.0;
    let mut count = 0usize;

    for part in parts {
        if part.exterior.len() < 3 {
            continue;
        }
        let local_ext: Vec<(f64, f64)> = part.exterior.iter().map(|&w| to_local_xy(w)).collect();
        let area = local_ring_signed_area(&local_ext);
        if area.abs() < 1e-4 {
            continue;
        }
        let is_ccw = area > 0.0;

        for &(lx, ly) in &local_ext {
            sum_x += lx;
            sum_y += ly;
            count += 1;
        }

        let roof_3d: Vec<Vec3> = local_ext
            .iter()
            .map(|&(lx, ly)| Vec3::new(lx, ly, z_max))
            .collect();
        let roof_ext_screen = cam.project_polygon_local(&roof_3d);
        if roof_ext_screen.len() >= 3 {
            for &(sx, sy) in &roof_ext_screen {
                min_sx = min_sx.min(sx);
                max_sx = max_sx.max(sx);
                min_sy = min_sy.min(sy);
                max_sy = max_sy.max(sy);
            }
            let mut roof_holes = Vec::new();
            for hole in &part.holes {
                if hole.len() < 3 {
                    continue;
                }
                let hole_3d: Vec<Vec3> = hole
                    .iter()
                    .map(|&w| {
                        let (lx, ly) = to_local_xy(w);
                        Vec3::new(lx, ly, z_max)
                    })
                    .collect();
                let h_screen = cam.project_polygon_local(&hole_3d);
                if h_screen.len() >= 3 {
                    roof_holes.push(h_screen);
                }
            }
            roofs.push(ProjectedRoof {
                exterior: roof_ext_screen,
                holes: roof_holes,
            });
        }

        if pitch_deg > 1.5 && (z_max - z_min) > 0.25 {
            let n = local_ext.len();
            for i in 0..n {
                if suppress_boundary_walls && part.boundary_edges.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let a = local_ext[i];
                let b = local_ext[(i + 1) % n];
                let Some((nx, ny)) = outward_wall_normal(a, b, is_ccw) else {
                    continue;
                };
                let mx = (a.0 + b.0) * 0.5;
                let my = (a.1 + b.1) * 0.5;
                if !is_wall_front_facing(nx, ny, mx, my, cam.eye) {
                    continue;
                }
                let quad_3d = [
                    Vec3::new(a.0, a.1, z_min),
                    Vec3::new(b.0, b.1, z_min),
                    Vec3::new(b.0, b.1, z_max),
                    Vec3::new(a.0, a.1, z_max),
                ];
                let screen_poly = cam.project_polygon_local(&quad_3d);
                if screen_poly.len() < 3 {
                    continue;
                }
                let mut wmin_x = f64::INFINITY;
                let mut wmax_x = f64::NEG_INFINITY;
                let mut wmin_y = f64::INFINITY;
                let mut wmax_y = f64::NEG_INFINITY;
                for &(sx, sy) in &screen_poly {
                    wmin_x = wmin_x.min(sx);
                    wmax_x = wmax_x.max(sx);
                    wmin_y = wmin_y.min(sy);
                    wmax_y = wmax_y.max(sy);
                }
                // Skip degenerate / sub-pixel sliver walls (< 1.5 px in width OR height, or off-screen).
                let pad_w = 24.0;
                if wmax_x < -pad_w
                    || wmin_x > cam.width + pad_w
                    || wmax_y < -pad_w
                    || wmin_y > cam.height + pad_w
                    || (wmax_x - wmin_x) < 1.5
                    || (wmax_y - wmin_y) < 1.5
                {
                    continue;
                }
                min_sx = min_sx.min(wmin_x);
                max_sx = max_sx.max(wmax_x);
                min_sy = min_sy.min(wmin_y);
                max_sy = max_sy.max(wmax_y);
                let shade = wall_sun_shade(nx, ny);
                let wall_mid = Vec3::new(mx, my, (z_min + z_max) * 0.5);
                let eye_dist_sq = cam.distance_sq_to_eye(wall_mid);
                walls.push(ProjectedWall {
                    screen_poly,
                    color: shade_color(base_wall_color, shade),
                    opa: wall_opa,
                    eye_dist_sq,
                });
            }
        }
    }

    if (roofs.is_empty() && walls.is_empty()) || count == 0 {
        return None;
    }

    let pad = 24.0;
    if max_sx < -pad || min_sx > cam.width + pad || max_sy < -pad || min_sy > cam.height + pad {
        return None;
    }
    if (max_sx - min_sx) < 2.0 && (max_sy - min_sy) < 2.0 {
        return None;
    }

    walls.sort_by(|a, b| b.eye_dist_sq.total_cmp(&a.eye_dist_sq));

    let centroid = Vec3::new(
        sum_x / count as f64,
        sum_y / count as f64,
        (z_min + z_max) * 0.5,
    );
    let sort_depth = cam.distance_to_eye(centroid);

    let fog_t = if let Some(fog) = fog_color {
        if pitch_deg > 15.0 && !is_highlighted {
            let start = cam.cam_dist * 1.6;
            let end = cam.cam_dist * 5.0;
            let raw_t = ((sort_depth - start) / (end - start)).clamp(0.0, 0.50);
            // Quantize atmospheric fog to 2 smooth horizon bands so batched walls/roofs share buckets.
            let t = (raw_t * 4.0).round() / 4.0;
            if t > 0.01 {
                for wall in &mut walls {
                    wall.color = blend_fog(wall.color, fog, t);
                }
                t
            } else {
                0.0
            }
        } else {
            0.0
        }
    } else {
        0.0
    };

    let roof_color = match (fog_color, fog_t > 0.01) {
        (Some(fog), true) => blend_fog(base_roof_color, fog, fog_t),
        _ => base_roof_color,
    };
    let roof_outline = match (fog_color, fog_t > 0.01) {
        (Some(fog), true) => blend_fog(base_outline_color, fog, fog_t),
        _ => base_outline_color,
    };

    Some(ProjectedBuilding {
        walls,
        roofs,
        roof_color,
        roof_outline,
        roof_opa,
        screen_bbox: (min_sx, min_sy, max_sx, max_sy),
        sort_depth,
        is_highlighted,
        meta,
    })
}

/// Candidate record used to deterministically deduplicate cross-tile AMap 3D buildings by `gid`.
#[derive(Clone, Debug)]
pub struct AmapBuildingOwnership {
    pub gid: String,
    pub tile: TileCoord,
    pub centroid_inside_tile: bool,
    pub tile_area: f64,
    pub payload_index: usize,
}

/// Deterministically select one owning tile per unique `gid` across adjacent tiles.
/// Prefers instances whose centroid lies inside `[0..extent]`, then largest footprint area,
/// tie-broken deterministically by `(tile.z, tile.x, tile.y)` so adjacent tiles never double-render.
pub fn deduplicate_by_gid_ownership(candidates: &mut [AmapBuildingOwnership]) -> Vec<usize> {
    candidates.sort_by(|a, b| {
        b.centroid_inside_tile
            .cmp(&a.centroid_inside_tile)
            .then_with(|| b.tile_area.total_cmp(&a.tile_area))
            .then_with(|| a.tile.z.cmp(&b.tile.z))
            .then_with(|| a.tile.x.cmp(&b.tile.x))
            .then_with(|| a.tile.y.cmp(&b.tile.y))
            .then_with(|| a.payload_index.cmp(&b.payload_index))
    });
    let mut seen: HashSet<String> = HashSet::with_capacity(candidates.len());
    let mut kept = Vec::with_capacity(candidates.len());
    for c in candidates.iter() {
        if seen.insert(c.gid.clone()) {
            kept.push(c.payload_index);
        }
    }
    kept
}

/// Sort extruded buildings back-to-front by camera distance (painter's algorithm).
/// Farther buildings are drawn first; closer buildings occlude them cleanly.
pub fn sort_buildings_back_to_front(buildings: &mut [ProjectedBuilding]) {
    buildings.sort_by(|a, b| b.sort_depth.total_cmp(&a.sort_depth));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::{lon_lat_to_tile, MapPreset, MapViewport, WANGJING_LAT, WANGJING_LON};

    fn make_square_part(x0: i32, y0: i32, size: i32) -> PolygonPart {
        PolygonPart {
            exterior: vec![
                TilePoint::new(x0, y0),
                TilePoint::new(x0 + size, y0),
                TilePoint::new(x0 + size, y0 + size),
                TilePoint::new(x0, y0 + size),
            ],
            holes: vec![],
        }
    }

    #[test]
    fn meter_to_mercator_scales_with_latitude_cosine() {
        let eq = meters_to_mercator(100.0, 0.0);
        let bj = meters_to_mercator(100.0, 40.0);
        assert!(
            bj > eq,
            "higher latitude must have larger Mercator vertical scale"
        );
        let expected_ratio = 1.0 / 40.0_f64.to_radians().cos();
        assert!(((bj / eq) - expected_ratio).abs() < 1e-6);
    }

    #[test]
    fn side_wall_backface_culling_emits_only_front_faces() {
        // Looking straight North (bearing=0, pitch=55°): camera is to the South (-Y).
        // A square building centered at the target should expose ONLY its South wall (1 face, or 2 if angled),
        // never all 4 walls!
        let mut vp = MapViewport::from_preset(MapPreset::Wangjing3D, 1280.0, 800.0);
        vp.bearing = 0.0;
        vp.pitch = 55.0;
        let cam = vp.camera_3d();
        let tile = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);
        let part = make_square_part(1800, 1800, 400);

        let bldg = extrude_building_parts(
            &cam,
            tile,
            4096,
            &[part],
            0.0,
            80.0,
            Color::rgb(123, 175, 249),
            Color::rgb(6, 66, 238),
            Color::rgb(255, 255, 255),
            230,
            230,
            None,
            vp.pitch,
            false,
            BuildingMeta {
                tile,
                layer_name: "default".into(),
                feature_index: 0,
                feature_id: Some(1),
                gid: Some("g1".into()),
                highlight_key: Some("gid:g1".into()),
                tags: vec![],
                is_amap_overlay: true,
            },
        )
        .expect("building should project");

        assert!(
            !bldg.walls.is_empty() && bldg.walls.len() <= 2,
            "backface culling on convex square must keep 1 or 2 front walls, got {}",
            bldg.walls.len()
        );
        assert_eq!(bldg.roofs.len(), 1);
        // Roof must project higher (smaller screen Y) than the base of the walls.
        let avg_roof_y: f64 = bldg.roofs[0].exterior.iter().map(|p| p.1).sum::<f64>()
            / bldg.roofs[0].exterior.len() as f64;
        let max_wall_y: f64 = bldg
            .walls
            .iter()
            .flat_map(|w| w.screen_poly.iter().map(|p| p.1))
            .fold(f64::NEG_INFINITY, f64::max);
        assert!(
            avg_roof_y < max_wall_y,
            "extruded roof must rise upward on screen"
        );
    }

    #[test]
    fn painters_depth_sort_orders_far_buildings_before_near_buildings() {
        let mut vp = MapViewport::from_preset(MapPreset::Wangjing3D, 1280.0, 800.0);
        vp.bearing = 0.0;
        vp.pitch = 55.0;
        let cam = vp.camera_3d();
        let tile = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);

        // Smaller tile Y is further North (farther from South-positioned camera).
        let north_part = make_square_part(1800, 600, 300);
        // Larger tile Y is further South (closer to South-positioned camera).
        let south_part = make_square_part(1800, 3200, 300);

        let make_meta = |gid: &str| BuildingMeta {
            tile,
            layer_name: "default".into(),
            feature_index: 0,
            feature_id: None,
            gid: Some(gid.into()),
            highlight_key: Some(format!("gid:{gid}")),
            tags: vec![],
            is_amap_overlay: true,
        };

        let near_bldg = extrude_building_parts(
            &cam,
            tile,
            4096,
            &[south_part],
            0.0,
            60.0,
            Color::rgb(123, 175, 249),
            Color::rgb(6, 66, 238),
            Color::rgb(255, 255, 255),
            230,
            230,
            None,
            vp.pitch,
            false,
            make_meta("near"),
        )
        .unwrap();
        let far_bldg = extrude_building_parts(
            &cam,
            tile,
            4096,
            &[north_part],
            0.0,
            60.0,
            Color::rgb(123, 175, 249),
            Color::rgb(6, 66, 238),
            Color::rgb(255, 255, 255),
            230,
            230,
            None,
            vp.pitch,
            false,
            make_meta("far"),
        )
        .unwrap();

        let mut list = vec![near_bldg, far_bldg];
        sort_buildings_back_to_front(&mut list);
        assert_eq!(list[0].meta.gid.as_deref(), Some("far"));
        assert_eq!(list[1].meta.gid.as_deref(), Some("near"));
        assert!(list[0].sort_depth > list[1].sort_depth);
    }

    #[test]
    fn multipolygon_parts_split_into_distinct_buildings_and_depths() {
        let mut vp = MapViewport::from_preset_in_crs(
            MapPreset::Wangjing3D,
            crate::geo::Crs::Gcj02,
            1280.0,
            800.0,
        );
        vp.bearing = 0.0;
        vp.pitch = 55.0;
        let cam = vp.camera_3d();
        let tile = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);

        let parts = vec![
            make_square_part(1800, 700, 260),
            make_square_part(1800, 3100, 260),
        ];
        let mut split_buildings = Vec::new();
        for part in &parts {
            let b = extrude_building_parts(
                &cam,
                tile,
                4096,
                std::slice::from_ref(part),
                0.0,
                50.0,
                Color::rgb(224, 218, 210),
                Color::rgb(194, 186, 176),
                Color::rgb(166, 158, 148),
                245,
                245,
                None,
                vp.pitch,
                false,
                BuildingMeta {
                    tile,
                    layer_name: "building".into(),
                    feature_index: 0,
                    feature_id: Some(99),
                    gid: None,
                    highlight_key: Some("id:99".into()),
                    tags: vec![],
                    is_amap_overlay: false,
                },
            )
            .expect("each split polygon part should project");
            split_buildings.push(b);
        }
        assert_eq!(split_buildings.len(), 2);
        assert!(
            (split_buildings[0].sort_depth - split_buildings[1].sort_depth).abs() > 10.0,
            "split MultiPolygon parts must have distinct painter sort depths"
        );
    }

    #[test]
    fn gid_ownership_deduplicates_cross_tile_buildings_and_suppresses_seam_walls() {
        let mut candidates = vec![
            AmapBuildingOwnership {
                gid: "1001".into(),
                tile: TileCoord::new(15, 26984, 12406),
                centroid_inside_tile: false,
                tile_area: 12000.0,
                payload_index: 0,
            },
            AmapBuildingOwnership {
                gid: "1001".into(),
                tile: TileCoord::new(15, 26985, 12406),
                centroid_inside_tile: true,
                tile_area: 54000.0,
                payload_index: 1,
            },
            AmapBuildingOwnership {
                gid: "1002".into(),
                tile: TileCoord::new(15, 26985, 12406),
                centroid_inside_tile: true,
                tile_area: 30000.0,
                payload_index: 2,
            },
        ];
        let kept = deduplicate_by_gid_ownership(&mut candidates);
        assert_eq!(kept.len(), 2);
        assert!(
            kept.contains(&1),
            "interior larger footprint must win ownership for gid 1001"
        );
        assert!(kept.contains(&2));
        assert!(
            !kept.contains(&0),
            "duplicate neighbor tile copy must be dropped"
        );

        // Verify boundary_edges suppresses vertical side walls along clipped tile border.
        let mut vp = MapViewport::from_preset_in_crs(
            MapPreset::Wangjing3D,
            crate::geo::Crs::Gcj02,
            1280.0,
            800.0,
        );
        vp.bearing = 0.0;
        vp.pitch = 55.0;
        let cam = vp.camera_3d();
        let tile = lon_lat_to_tile(WANGJING_LON, WANGJING_LAT, 15);
        let tile_mvt = crate::mvt::Tile {
            layers: vec![crate::mvt::Layer {
                version: 2,
                name: "default".into(),
                features: vec![crate::mvt::Feature {
                    id: Some(1),
                    tags: vec![],
                    geom_type: GeomType::Polygon,
                    geometry: crate::mvt::Geometry::Polygons(vec![PolygonPart {
                        exterior: vec![
                            TilePoint::new(1800, 3600),
                            TilePoint::new(2200, 3600),
                            TilePoint::new(2200, 4096),
                            TilePoint::new(1800, 4096),
                        ],
                        holes: vec![],
                    }]),
                    bbox: None,
                }],
                keys: vec![],
                values: vec![],
                extent: 4096,
            }],
        };
        let converted = crate::tiles::ConvertedTile::from_tile(
            tile,
            &tile_mvt,
            crate::geo::Crs::Gcj02,
            crate::geo::Crs::Gcj02,
        );
        let crate::tiles::WorldGeometry::Polygons(wparts) =
            &converted.layers[0].features[0].geometry
        else {
            panic!("expected polygon");
        };
        assert!(
            wparts[0].boundary_edges[2],
            "south clipped edge y=4096 must be marked as boundary edge"
        );
        let meta = BuildingMeta {
            tile,
            layer_name: "default".into(),
            feature_index: 0,
            feature_id: Some(1),
            gid: Some("seam".into()),
            highlight_key: Some("gid:seam".into()),
            tags: vec![],
            is_amap_overlay: true,
        };
        let with_seam = extrude_world_building_parts(
            &cam,
            wparts,
            0.0,
            60.0,
            Color::rgb(123, 175, 249),
            Color::rgb(6, 66, 238),
            Color::rgb(255, 255, 255),
            230,
            230,
            None,
            vp.pitch,
            false,
            false,
            meta.clone(),
        )
        .unwrap();
        let no_seam = extrude_world_building_parts(
            &cam,
            wparts,
            0.0,
            60.0,
            Color::rgb(123, 175, 249),
            Color::rgb(6, 66, 238),
            Color::rgb(255, 255, 255),
            230,
            230,
            None,
            vp.pitch,
            false,
            true,
            meta,
        )
        .unwrap();
        assert!(
            no_seam.walls.len() < with_seam.walls.len(),
            "boundary-edge suppression must omit the false south tile-clip seam wall"
        );
    }
}
