//! Compiled frame display-list cache, style-bucketed `Path` batching, screen-space disjoint
//! painter's-order 3D building batching, and pre-shaped label layout.
//!
//! When the camera, loaded tile revisions, theme, and layer toggles are unchanged (idle or
//! pointer hover/selection), the entire compiled scene is replayed directly with zero
//! projection, extrusion, depth sorting, path construction, or label shaping.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use mirui::prelude::draw::{CompositeMode, DrawCommand, FillRule, Path};
use mirui::prelude::*;
use mirui::render::canvas::{LineCap, LineJoin, Paint};
use mirui::render::font::Font;
use textflow::shaping::PositionedGlyph;

use crate::extrude::{
    deduplicate_by_gid_ownership, extrude_world_building_parts, sort_buildings_back_to_front,
    AmapBuildingOwnership, BuildingMeta, ProjectedBuilding,
};
use crate::font::shape_map_label;
use crate::geo::{
    lon_lat_to_unit_sphere, world_to_lon_lat, Camera3D, GlobeCamera, MapViewport, ProjectionMode,
    TileCoord, Vec3,
};
use crate::hit_test::{BuildingHitIndex, HitFeature};
use crate::map_view::ActiveOverlay;
use crate::mvt::{Feature, TilePoint};
use crate::provider::{BasemapProvider, DecodedRasterImage};
use crate::style::{
    aeroway_color, amap_polyhedron_height, basemap_building_heights, boundary_style,
    landcover_color, landuse_color, palette, pick_feature_label, road_style, MapTheme, RoadStyle,
    AMAP_2D_BLUE, AMAP_2D_FILL_ALPHA, AMAP_2D_HIGHLIGHT_RED, AMAP_2D_POINT_BORDER,
    AMAP_POLY_HI_SIDE_COLOR, AMAP_POLY_HI_TOP_COLOR, AMAP_POLY_SIDE_ALPHA, AMAP_POLY_SIDE_COLOR,
    AMAP_POLY_TOP_ALPHA, AMAP_POLY_TOP_COLOR,
};
use crate::tiles::{
    ResolvedRasterTile, ResolvedTile, StaticMapFrame, WorldGeometry, WorldPolygonPart,
};

const POINT_RADIUS_PX: i32 = 6;
const STROKE_WIDTH_PX: i32 = 2;
const MAX_BUILDINGS_PER_FRAME: usize = 900;
const MAX_BUILDINGS_FAST_LOD: usize = 450;
const MAX_LABELS_PER_FRAME: usize = 80;
/// Minimum screen bounding box extent (px) to emit roof stroke outlines on 3D buildings.
const MIN_ROOF_OUTLINE_PX: f64 = 22.0;
/// Minimum screen bounding box extent (px) for ground polygons before sub-pixel culling.
const MIN_GROUND_POLY_PX: f64 = 3.0;

/// Deterministic cache key covering all inputs that affect the compiled map geometry.
/// Deliberately excludes pointer hover/selection and HUD FPS so hovering/selecting reuses
/// the cached scene with zero rebuilds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SceneCacheKey {
    pub center_lon_bits: u64,
    pub center_lat_bits: u64,
    pub zoom_bits: u64,
    pub pitch_bits: u64,
    pub bearing_bits: u64,
    pub width_bits: u64,
    pub height_bits: u64,
    pub projection: ProjectionMode,
    pub basemap_rev: u64,
    pub raster_rev: u64,
    pub static_rev: u64,
    pub wangjing_rev: u64,
    pub hangzhou_rev: u64,
    pub font_rev: u64,
    pub theme: MapTheme,
    pub active_overlay: ActiveOverlay,
    pub show_basemap: bool,
    pub show_buildings: bool,
    pub show_amap_overlay: bool,
    pub show_dual_3d: bool,
    pub show_grid: bool,
    pub fast_lod: bool,
    pub rect_x_bits: u32,
    pub rect_y_bits: u32,
}

impl SceneCacheKey {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        viewport: &MapViewport,
        basemap_rev: u64,
        raster_rev: u64,
        static_rev: u64,
        wangjing_rev: u64,
        hangzhou_rev: u64,
        font_rev: u64,
        theme: MapTheme,
        active_overlay: ActiveOverlay,
        show_basemap: bool,
        show_buildings: bool,
        show_amap_overlay: bool,
        show_dual_3d: bool,
        show_grid: bool,
        fast_lod: bool,
        rect: Rect,
    ) -> Self {
        Self {
            center_lon_bits: viewport.center_lon.to_bits(),
            center_lat_bits: viewport.center_lat.to_bits(),
            zoom_bits: viewport.zoom.to_bits(),
            pitch_bits: viewport.pitch.to_bits(),
            bearing_bits: viewport.bearing.to_bits(),
            width_bits: viewport.width.to_bits(),
            height_bits: viewport.height.to_bits(),
            projection: viewport.projection,
            basemap_rev,
            raster_rev,
            static_rev,
            wangjing_rev,
            hangzhou_rev,
            font_rev,
            theme,
            active_overlay,
            show_basemap,
            show_buildings,
            show_amap_overlay,
            show_dual_3d,
            show_grid,
            fast_lod,
            rect_x_bits: rect.x.to_f32().to_bits(),
            rect_y_bits: rect.y.to_f32().to_bits(),
        }
    }
}

/// A compiled, renderer-ready draw primitive cached inside [`CompiledScene`].
#[derive(Clone, Debug)]
pub enum CachedDrawOp {
    FillRect {
        area: Rect,
        color: Color,
        radius: Fixed,
        opa: u8,
    },
    FillQuad {
        area: Rect,
        quad: [Point; 4],
        color: Color,
        opa: u8,
    },
    BorderRect {
        area: Rect,
        color: Color,
        width: Fixed,
        radius: Fixed,
        opa: u8,
    },
    FillPath {
        path: Path,
        color: Color,
        opa: u8,
    },
    StrokePath {
        path: Path,
        color: Color,
        width: Fixed,
        opa: u8,
        cap: LineCap,
        join: LineJoin,
        dashed: bool,
    },
    BlitQuad {
        quad: [Point; 4],
        image: Arc<DecodedRasterImage>,
    },
}

/// Pre-shaped, collision-avoided cartographic label cached inside [`CompiledScene`].
#[derive(Clone, Debug)]
pub struct CachedLabel {
    pub pill: Rect,
    pub pos: Point,
    pub glyphs: Vec<PositionedGlyph>,
    pub use_font_14: bool,
    pub color: Color,
}

#[derive(Clone, Debug)]
pub struct Overlay2DIdentity {
    pub tile: TileCoord,
    pub layer_name: String,
    pub feature_index: usize,
    pub highlight_key: Option<String>,
}

impl Overlay2DIdentity {
    #[inline]
    pub fn matches_highlight(&self, highlight: Option<&HitFeature>) -> bool {
        let Some(hit) = highlight else {
            return false;
        };
        if let Some(target_key) = &hit.highlight_key {
            return self.highlight_key.as_deref() == Some(target_key.as_str());
        }
        hit.tile == self.tile
            && hit.layer_name == self.layer_name
            && hit.feature_index == self.feature_index
    }
}

#[derive(Clone, Debug)]
pub struct Overlay2DPoly {
    pub path: Path,
    pub id: Overlay2DIdentity,
}

#[derive(Clone, Debug)]
pub struct Overlay2DLine {
    pub path: Path,
    pub id: Overlay2DIdentity,
}

#[derive(Clone, Debug)]
pub struct Overlay2DPoint {
    pub area: Rect,
    pub radius: Fixed,
    pub id: Overlay2DIdentity,
}

/// Complete compiled frame display list, spatial building hit-test index, and shaped labels.
#[derive(Clone)]
pub struct CompiledScene {
    pub key: SceneCacheKey,
    pub ground_ops: Vec<CachedDrawOp>,
    pub overlay_2d_polys: Vec<Overlay2DPoly>,
    pub overlay_2d_lines: Vec<Overlay2DLine>,
    pub overlay_2d_points: Vec<Overlay2DPoint>,
    pub building_ops: Vec<CachedDrawOp>,
    pub projected_buildings: Vec<ProjectedBuilding>,
    pub building_hit_index: BuildingHitIndex,
    pub label_halo_color: Color,
    pub labels: Vec<CachedLabel>,
    pub post_label_ops: Vec<CachedDrawOp>,
}

impl CompiledScene {
    /// Total cached draw operations (excluding dynamic hover highlight overlays).
    pub fn cached_op_count(&self) -> usize {
        self.ground_ops.len()
            + self.building_ops.len()
            + self.post_label_ops.len()
            + self.labels.len() * 2
            + self.overlay_2d_polys.len() * 2
            + self.overlay_2d_lines.len()
            + self.overlay_2d_points.len() * 2
    }
}

#[inline]
pub(crate) fn clamp_screen_coord(v: f64) -> Fixed {
    Fixed::from_f32(v.clamp(-30_000.0, 30_000.0) as f32)
}

/// Append a closed ring into `path` directly without intermediate allocations.
fn append_ring_to_path(path: &mut Path, ring: &[(f64, f64)], rx: f64, ry: f64) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let first_x = rx + ring[0].0;
    let first_y = ry + ring[0].1;
    let mut prev_x = first_x;
    let mut prev_y = first_y;
    let mut pts = Vec::with_capacity(ring.len());
    pts.push((first_x, first_y));

    for &(sx0, sy0) in &ring[1..] {
        let sx = rx + sx0;
        let sy = ry + sy0;
        if (sx - prev_x).abs() + (sy - prev_y).abs() < 1.5 {
            continue;
        }
        pts.push((sx, sy));
        prev_x = sx;
        prev_y = sy;
    }

    if pts.len() < 3 {
        return false;
    }

    path.move_to(Point::new(
        clamp_screen_coord(pts[0].0),
        clamp_screen_coord(pts[0].1),
    ));
    for &(sx, sy) in &pts[1..] {
        path.line_to(Point::new(clamp_screen_coord(sx), clamp_screen_coord(sy)));
    }
    path.close();
    true
}

/// Append exterior + holes directly into `path`.
fn append_poly_with_holes(
    path: &mut Path,
    exterior: &[(f64, f64)],
    holes: &[Vec<(f64, f64)>],
    rx: f64,
    ry: f64,
) -> bool {
    if !append_ring_to_path(path, exterior, rx, ry) {
        return false;
    }
    for hole in holes {
        let _ = append_ring_to_path(path, hole, rx, ry);
    }
    true
}

/// Test whether a 4-vertex screen polygon is strictly convex (safe for GPU `DrawCommand::Fill` quad).
fn is_strictly_convex_quad(pts: &[(f64, f64)]) -> bool {
    if pts.len() != 4 {
        return false;
    }
    let mut sign = 0.0f64;
    for i in 0..4 {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % 4];
        let p2 = pts[(i + 2) % 4];
        let cross = (p1.0 - p0.0) * (p2.1 - p1.1) - (p1.1 - p0.1) * (p2.0 - p1.0);
        if cross.abs() < 0.5 {
            return false;
        }
        if sign == 0.0 {
            sign = cross;
        } else if sign * cross < 0.0 {
            return false;
        }
    }
    true
}

/// Try converting a 4-vertex screen polygon into a safe GPU `FillQuad` `(area, quad)`.
fn try_make_safe_quad(pts: &[(f64, f64)], rx: f64, ry: f64) -> Option<(Rect, [Point; 4])> {
    if pts.len() != 4 || !is_strictly_convex_quad(pts) {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut quad = [Point::new(Fixed::ZERO, Fixed::ZERO); 4];
    let mut max_abs = 0.0f64;
    for (i, &(x, y)) in pts.iter().enumerate() {
        let sx = rx + x;
        let sy = ry + y;
        min_x = min_x.min(sx);
        max_x = max_x.max(sx);
        min_y = min_y.min(sy);
        max_y = max_y.max(sy);
        max_abs = max_abs.max(sx.abs()).max(sy.abs());
        quad[i] = Point::new(clamp_screen_coord(sx), clamp_screen_coord(sy));
    }
    let w = (max_x - min_x).max(1.0);
    let h = (max_y - min_y).max(1.0);
    if max_abs < 1_600.0 && w < 2_400.0 && h < 2_400.0 {
        let area = Rect::new(
            clamp_screen_coord(min_x),
            clamp_screen_coord(min_y),
            clamp_screen_coord(w),
            clamp_screen_coord(h),
        );
        Some((area, quad))
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FillBucketKey {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    opa: u8,
}

impl FillBucketKey {
    #[inline]
    fn new(color: Color, opa: u8) -> Self {
        Self {
            r: color.r,
            g: color.g,
            b: color.b,
            a: color.a,
            opa,
        }
    }

    #[inline]
    fn color(self) -> Color {
        Color::rgba(self.r, self.g, self.b, self.a)
    }
}

/// Merges arbitrary filled polygons sharing `(color, opa)` into a single batched `Path` per bucket,
/// preserving deterministic first-seen style order.
struct PolyBatcher {
    index: HashMap<FillBucketKey, usize>,
    buckets: Vec<(FillBucketKey, Path)>,
}

impl PolyBatcher {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            buckets: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.index.clear();
        self.buckets.clear();
    }

    fn path_mut(&mut self, color: Color, opa: u8) -> &mut Path {
        let key = FillBucketKey::new(color, opa);
        if let Some(&idx) = self.index.get(&key) {
            &mut self.buckets[idx].1
        } else {
            let idx = self.buckets.len();
            self.index.insert(key, idx);
            self.buckets.push((key, Path::new()));
            &mut self.buckets[idx].1
        }
    }

    fn add_polygon(
        &mut self,
        exterior: &[(f64, f64)],
        holes: &[Vec<(f64, f64)>],
        rx: f64,
        ry: f64,
        color: Color,
        opa: u8,
    ) -> bool {
        let path = self.path_mut(color, opa);
        append_poly_with_holes(path, exterior, holes, rx, ry)
    }

    fn flush_into(&mut self, ops: &mut Vec<CachedDrawOp>) {
        for (key, path) in self.buckets.drain(..) {
            if !path.commands().is_empty() {
                ops.push(CachedDrawOp::FillPath {
                    path,
                    color: key.color(),
                    opa: key.opa,
                });
            }
        }
        self.index.clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct StrokeBucketKey {
    r: u8,
    g: u8,
    b: u8,
    a: u8,
    opa: u8,
    width_tenths: u16,
    cap: u8,
    join: u8,
    dashed: bool,
}

impl StrokeBucketKey {
    #[inline]
    fn new(color: Color, width: f32, opa: u8, cap: LineCap, join: LineJoin, dashed: bool) -> Self {
        let width_tenths = (width.max(0.5) * 10.0).round().clamp(5.0, 2000.0) as u16;
        let cap_id = match cap {
            LineCap::Butt => 0,
            LineCap::Round => 1,
            LineCap::Square => 2,
        };
        let join_id = match join {
            LineJoin::Miter => 0,
            LineJoin::Round => 1,
            LineJoin::Bevel => 2,
        };
        Self {
            r: color.r,
            g: color.g,
            b: color.b,
            a: color.a,
            opa,
            width_tenths,
            cap: cap_id,
            join: join_id,
            dashed,
        }
    }

    #[inline]
    fn color(self) -> Color {
        Color::rgba(self.r, self.g, self.b, self.a)
    }

    #[inline]
    fn width_fixed(self) -> Fixed {
        Fixed::from_f32(f32::from(self.width_tenths) / 10.0)
    }

    #[inline]
    fn line_cap(self) -> LineCap {
        match self.cap {
            1 => LineCap::Round,
            2 => LineCap::Square,
            _ => LineCap::Butt,
        }
    }

    #[inline]
    fn line_join(self) -> LineJoin {
        match self.join {
            1 => LineJoin::Round,
            2 => LineJoin::Bevel,
            _ => LineJoin::Miter,
        }
    }
}

/// Merges polylines/outlines sharing `(color, width, opa, cap, join, dashed)` into a single
/// batched `StrokePath` per style bucket.
struct LineBatcher {
    index: HashMap<StrokeBucketKey, usize>,
    buckets: Vec<(StrokeBucketKey, Path)>,
}

impl LineBatcher {
    fn new() -> Self {
        Self {
            index: HashMap::new(),
            buckets: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.index.clear();
        self.buckets.clear();
    }

    fn path_mut(
        &mut self,
        color: Color,
        width: f32,
        opa: u8,
        cap: LineCap,
        join: LineJoin,
        dashed: bool,
    ) -> &mut Path {
        let key = StrokeBucketKey::new(color, width, opa, cap, join, dashed);
        if let Some(&idx) = self.index.get(&key) {
            &mut self.buckets[idx].1
        } else {
            let idx = self.buckets.len();
            self.index.insert(key, idx);
            self.buckets.push((key, Path::new()));
            &mut self.buckets[idx].1
        }
    }

    fn flush_into(&mut self, ops: &mut Vec<CachedDrawOp>) {
        for (key, path) in self.buckets.drain(..) {
            if !path.commands().is_empty() {
                ops.push(CachedDrawOp::StrokePath {
                    path,
                    color: key.color(),
                    width: key.width_fixed(),
                    opa: key.opa,
                    cap: key.line_cap(),
                    join: key.line_join(),
                    dashed: key.dashed,
                });
            }
        }
        self.index.clear();
    }
}

type ScreenPolyWithHoles = (Vec<(f64, f64)>, Vec<Vec<(f64, f64)>>);

/// Project a pre-converted `scene_crs` ground polygon part (exterior + holes) in `Perspective3D`
/// with fast world-bbox quick-reject, exact near-plane clipping, and sub-pixel culling.
fn project_world_ground_part_3d(
    cam: &Camera3D,
    part: &WorldPolygonPart,
) -> Option<ScreenPolyWithHoles> {
    // Fast 4-corner world-bbox rejection on the Z=0 ground plane.
    if let Some(wb) = part.bbox {
        let corners = [
            cam.world_to_local(wb.min_wx, wb.min_wy, 0.0),
            cam.world_to_local(wb.max_wx, wb.min_wy, 0.0),
            cam.world_to_local(wb.max_wx, wb.max_wy, 0.0),
            cam.world_to_local(wb.min_wx, wb.max_wy, 0.0),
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
            let pad = 32.0;
            if bmax_x < -pad
                || bmin_x > cam.width + pad
                || bmax_y < -pad
                || bmin_y > cam.height + pad
            {
                return None;
            }
            if (bmax_x - bmin_x) < MIN_GROUND_POLY_PX && (bmax_y - bmin_y) < MIN_GROUND_POLY_PX {
                return None;
            }
        }
    }

    let ext_3d: Vec<Vec3> = part
        .exterior
        .iter()
        .map(|&(wx, wy)| cam.world_to_local(wx, wy, 0.0))
        .collect();
    let ext = cam.project_polygon_local(&ext_3d);
    if ext.len() < 3 {
        return None;
    }

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(sx, sy) in &ext {
        min_x = min_x.min(sx);
        max_x = max_x.max(sx);
        min_y = min_y.min(sy);
        max_y = max_y.max(sy);
    }
    let pad = 32.0;
    if max_x < -pad || min_x > cam.width + pad || max_y < -pad || min_y > cam.height + pad {
        return None;
    }
    if (max_x - min_x) < MIN_GROUND_POLY_PX && (max_y - min_y) < MIN_GROUND_POLY_PX {
        return None;
    }

    let mut holes = Vec::new();
    for h in &part.holes {
        if h.len() < 3 {
            continue;
        }
        let h_3d: Vec<Vec3> = h
            .iter()
            .map(|&(wx, wy)| cam.world_to_local(wx, wy, 0.0))
            .collect();
        let h_screen = cam.project_polygon_local(&h_3d);
        if h_screen.len() >= 3 {
            holes.push(h_screen);
        }
    }
    Some((ext, holes))
}

/// Append a pre-converted `scene_crs` ground linestring into an existing batched `Path`.
fn append_world_ground_polyline_3d(
    path: &mut Path,
    cam: &Camera3D,
    line: &[(f64, f64)],
    rx: f64,
    ry: f64,
) -> bool {
    if line.len() < 2 {
        return false;
    }
    let mut has_seg = false;
    let mut last_end: Option<(f64, f64)> = None;
    let pad = 48.0;

    for seg in line.windows(2) {
        let a = cam.world_to_local(seg[0].0, seg[0].1, 0.0);
        let b = cam.world_to_local(seg[1].0, seg[1].1, 0.0);
        let Some((sa, sb)) = cam.project_segment_local(a, b) else {
            last_end = None;
            continue;
        };
        let min_x = sa.0.min(sb.0);
        let max_x = sa.0.max(sb.0);
        let min_y = sa.1.min(sb.1);
        let max_y = sa.1.max(sb.1);
        if max_x < -pad || min_x > cam.width + pad || max_y < -pad || min_y > cam.height + pad {
            last_end = None;
            continue;
        }
        let ax = rx + sa.0;
        let ay = ry + sa.1;
        let bx = rx + sb.0;
        let by = ry + sb.1;
        if (bx - ax).abs() + (by - ay).abs() < 2.5 {
            continue;
        }
        let contiguous = last_end.is_some_and(|(lx, ly)| (lx - ax).abs() + (ly - ay).abs() < 2.8);
        if !contiguous {
            path.move_to(Point::new(clamp_screen_coord(ax), clamp_screen_coord(ay)));
        }
        path.line_to(Point::new(clamp_screen_coord(bx), clamp_screen_coord(by)));
        last_end = Some((bx, by));
        has_seg = true;
    }

    has_seg
}

/// Fast 4-corner world-bbox visibility check on the Z=0 ground plane for line features.
fn world_bbox_possibly_visible_3d(cam: &Camera3D, wb: Option<crate::tiles::WorldBBox>) -> bool {
    let Some(wb) = wb else {
        return true;
    };
    let corners = [
        cam.world_to_local(wb.min_wx, wb.min_wy, 0.0),
        cam.world_to_local(wb.max_wx, wb.min_wy, 0.0),
        cam.world_to_local(wb.max_wx, wb.max_wy, 0.0),
        cam.world_to_local(wb.min_wx, wb.max_wy, 0.0),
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
        return false;
    }
    if !any_behind {
        let pad = 56.0;
        if bmax_x < -pad || bmin_x > cam.width + pad || bmax_y < -pad || bmin_y > cam.height + pad {
            return false;
        }
    }
    true
}

fn push_projected_blit_if_valid(
    ops: &mut Vec<CachedDrawOp>,
    pts: [(f64, f64); 4],
    rx: f64,
    ry: f64,
    viewport_w: f64,
    viewport_h: f64,
    image: &Arc<DecodedRasterImage>,
) -> bool {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in &pts {
        let sx = rx + x;
        let sy = ry + y;
        if !x.is_finite() || !y.is_finite() || sx.abs() > 1_400.0 || sy.abs() > 1_400.0 {
            return false;
        }
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    if max_x < -32.0 || min_x > viewport_w + 32.0 || max_y < -32.0 || min_y > viewport_h + 32.0 {
        return true;
    }
    if !is_strictly_convex_quad(&pts) {
        return false;
    }
    let quad = [
        Point::new(
            clamp_screen_coord(rx + pts[0].0),
            clamp_screen_coord(ry + pts[0].1),
        ),
        Point::new(
            clamp_screen_coord(rx + pts[1].0),
            clamp_screen_coord(ry + pts[1].1),
        ),
        Point::new(
            clamp_screen_coord(rx + pts[2].0),
            clamp_screen_coord(ry + pts[2].1),
        ),
        Point::new(
            clamp_screen_coord(rx + pts[3].0),
            clamp_screen_coord(ry + pts[3].1),
        ),
    ];
    ops.push(CachedDrawOp::BlitQuad {
        quad,
        image: Arc::clone(image),
    });
    true
}

fn push_raster_quad_3d(
    ops: &mut Vec<CachedDrawOp>,
    cam: &Camera3D,
    world_bounds: (f64, f64, f64, f64),
    image: &Arc<DecodedRasterImage>,
    rx: f64,
    ry: f64,
) {
    let (x0, y0, x1, y1) = world_bounds;
    let corners_3d = [
        cam.world_to_local(x0, y0, 0.0),
        cam.world_to_local(x1, y0, 0.0),
        cam.world_to_local(x1, y1, 0.0),
        cam.world_to_local(x0, y1, 0.0),
    ];

    if let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
        cam.project_local(corners_3d[0]),
        cam.project_local(corners_3d[1]),
        cam.project_local(corners_3d[2]),
        cam.project_local(corners_3d[3]),
    ) {
        if push_projected_blit_if_valid(ops, [p0, p1, p2, p3], rx, ry, cam.width, cam.height, image)
        {
            return;
        }
    }

    // Foreground tile straddles near plane: pre-crop 4×4 sub-quads ONCE into cached DecodedRasterImages.
    let grid = 4u16;
    let dx = (x1 - x0) / f64::from(grid);
    let dy = (y1 - y0) / f64::from(grid);
    for gy in 0..grid {
        let wy0 = y0 + f64::from(gy) * dy;
        let wy1 = y0 + f64::from(gy + 1) * dy;
        let py0 = ((u32::from(gy) * u32::from(image.height)) / u32::from(grid)) as u16;
        let py1 = ((u32::from(gy + 1) * u32::from(image.height)) / u32::from(grid)) as u16;
        for gx in 0..grid {
            let wx0 = x0 + f64::from(gx) * dx;
            let wx1 = x0 + f64::from(gx + 1) * dx;
            let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
                cam.project_local(cam.world_to_local(wx0, wy0, 0.0)),
                cam.project_local(cam.world_to_local(wx1, wy0, 0.0)),
                cam.project_local(cam.world_to_local(wx1, wy1, 0.0)),
                cam.project_local(cam.world_to_local(wx0, wy1, 0.0)),
            ) else {
                continue;
            };
            let px0 = ((u32::from(gx) * u32::from(image.width)) / u32::from(grid)) as u16;
            let px1 = ((u32::from(gx + 1) * u32::from(image.width)) / u32::from(grid)) as u16;
            let Some((cw, ch, crop_rgba)) = image.crop_rgba(px0, py0, px1, py1) else {
                continue;
            };
            let Ok(sub_img) = DecodedRasterImage::from_rgba(cw, ch, crop_rgba) else {
                continue;
            };
            let sub_arc = Arc::new(sub_img);
            let _ = push_projected_blit_if_valid(
                ops,
                [p0, p1, p2, p3],
                rx,
                ry,
                cam.width,
                cam.height,
                &sub_arc,
            );
        }
    }
}

fn push_raster_tile_globe(
    ops: &mut Vec<CachedDrawOp>,
    globe: &GlobeCamera,
    coord: TileCoord,
    image: &Arc<DecodedRasterImage>,
    rx: f64,
    ry: f64,
) {
    let (x0, y0, x1, y1) = coord.world_bounds();
    let grid = 2u16;
    let dx = (x1 - x0) / f64::from(grid);
    let dy = (y1 - y0) / f64::from(grid);
    for gy in 0..grid {
        let wy0 = y0 + f64::from(gy) * dy;
        let wy1 = y0 + f64::from(gy + 1) * dy;
        let py0 = ((u32::from(gy) * u32::from(image.height)) / u32::from(grid)) as u16;
        let py1 = ((u32::from(gy + 1) * u32::from(image.height)) / u32::from(grid)) as u16;
        for gx in 0..grid {
            let wx0 = x0 + f64::from(gx) * dx;
            let wx1 = x0 + f64::from(gx + 1) * dx;
            let (Some(p0), Some(p1), Some(p2), Some(p3)) = (
                globe.project_world(wx0, wy0),
                globe.project_world(wx1, wy0),
                globe.project_world(wx1, wy1),
                globe.project_world(wx0, wy1),
            ) else {
                continue;
            };
            let px0 = ((u32::from(gx) * u32::from(image.width)) / u32::from(grid)) as u16;
            let px1 = ((u32::from(gx + 1) * u32::from(image.width)) / u32::from(grid)) as u16;
            let Some((cw, ch, crop_rgba)) = image.crop_rgba(px0, py0, px1, py1) else {
                continue;
            };
            let Ok(sub_img) = DecodedRasterImage::from_rgba(cw, ch, crop_rgba) else {
                continue;
            };
            let sub_arc = Arc::new(sub_img);
            let _ = push_projected_blit_if_valid(
                ops,
                [p0, p1, p2, p3],
                rx,
                ry,
                globe.width,
                globe.height,
                &sub_arc,
            );
        }
    }
}

fn lerp_color(a: Color, b: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color::rgb(
        (f64::from(a.r) * inv + f64::from(b.r) * t).round() as u8,
        (f64::from(a.g) * inv + f64::from(b.g) * t).round() as u8,
        (f64::from(a.b) * inv + f64::from(b.b) * t).round() as u8,
    )
}

fn push_sky_and_horizon(
    ops: &mut Vec<CachedDrawOp>,
    rect: Rect,
    cam: &Camera3D,
    pitch: f64,
    theme: MapTheme,
) {
    let p = palette(theme);
    ops.push(CachedDrawOp::FillRect {
        area: rect,
        color: p.land_bg,
        radius: Fixed::ZERO,
        opa: 255,
    });

    if pitch <= 10.0 {
        return;
    }
    let Some(hy) = cam.horizon_y else {
        return;
    };
    let sky_bottom = (hy + 22.0).clamp(0.0, cam.height);
    if sky_bottom <= 1.0 {
        return;
    }

    let bands = 14usize;
    let rx = f64::from(rect.x.to_f32());
    let ry = f64::from(rect.y.to_f32());
    let band_h = sky_bottom / bands as f64;
    for i in 0..bands {
        let t = (i as f64 + 0.5) / bands as f64;
        let color = if t < 0.55 {
            lerp_color(p.sky_top, p.sky_mid, t / 0.55)
        } else {
            lerp_color(p.sky_mid, p.sky_horizon, (t - 0.55) / 0.45)
        };
        let y0 = ry + i as f64 * band_h;
        ops.push(CachedDrawOp::FillRect {
            area: Rect::new(
                clamp_screen_coord(rx),
                clamp_screen_coord(y0),
                rect.w,
                clamp_screen_coord(band_h + 1.5),
            ),
            color,
            radius: Fixed::ZERO,
            opa: 255,
        });
    }
}

fn push_horizon_fog(
    ops: &mut Vec<CachedDrawOp>,
    rect: Rect,
    cam: &Camera3D,
    pitch: f64,
    theme: MapTheme,
) {
    if pitch <= 15.0 {
        return;
    }
    let Some(hy) = cam.horizon_y else {
        return;
    };
    if hy > cam.height || hy < -cam.height * 0.5 {
        return;
    }
    let p = palette(theme);
    let rx = f64::from(rect.x.to_f32());
    let ry = f64::from(rect.y.to_f32());
    let fog_h = (cam.height * 0.16).clamp(32.0, 140.0);
    let start_y = (hy - 8.0).max(0.0);
    let bands = 8usize;
    let step = fog_h / bands as f64;
    for i in 0..bands {
        let t = i as f64 / bands as f64;
        let alpha = ((1.0 - t).powf(1.6) * 195.0).round() as u8;
        if alpha < 6 {
            continue;
        }
        ops.push(CachedDrawOp::FillRect {
            area: Rect::new(
                clamp_screen_coord(rx),
                clamp_screen_coord(ry + start_y + i as f64 * step),
                rect.w,
                clamp_screen_coord(step + 1.2),
            ),
            color: p.fog_color,
            radius: Fixed::ZERO,
            opa: alpha,
        });
    }
}

struct PendingLabel {
    text: String,
    sx: f64,
    sy: f64,
    priority: i32,
    size_px: u16,
    color: Color,
}

#[allow(clippy::too_many_arguments)]
fn collect_resolved_tile_labels(
    labels: &mut Vec<PendingLabel>,
    seen_texts: &mut HashSet<String>,
    rt: &ResolvedTile,
    project_world_fn: &impl Fn(f64, f64) -> Option<(f64, f64)>,
    zoom: f64,
    theme: MapTheme,
    has_cjk: bool,
    width: f64,
    height: f64,
) {
    let p = palette(theme);
    for (layer_idx, layer) in rt.tile.layers.iter().enumerate() {
        let Some(wlayer) = rt.converted.layers.get(layer_idx) else {
            continue;
        };
        let (base_prio, size_px, color) = match layer.name.as_str() {
            "place" | "label" => (100, 14u16, p.label_place),
            "aerodrome_label" if zoom >= 9.5 => (70, 12u16, p.label_poi),
            "water_name" if zoom >= 8.0 => (60, 12u16, p.label_water),
            "transportation_name" if zoom >= 12.0 => (40, 11u16, p.label_road),
            "poi" if zoom >= 14.2 => (20, 11u16, p.label_poi),
            _ => continue,
        };

        for (feat_idx, feat) in layer.features.iter().enumerate() {
            let Some(wfeat) = wlayer.features.get(feat_idx) else {
                continue;
            };
            let Some(text) = pick_feature_label(feat, has_cjk) else {
                continue;
            };
            if text.chars().count() > 22 || !seen_texts.insert(text.clone()) {
                continue;
            }
            let anchor = match &wfeat.geometry {
                WorldGeometry::Points(pts) => pts.first().copied(),
                WorldGeometry::LineStrings(lines) => {
                    lines.first().and_then(|l| l.get(l.len() / 2).copied())
                }
                WorldGeometry::Polygons(parts) => parts.first().and_then(|part| {
                    if part.exterior.is_empty() {
                        return None;
                    }
                    let mut sx = 0.0f64;
                    let mut sy = 0.0f64;
                    for &(wx, wy) in &part.exterior {
                        sx += wx;
                        sy += wy;
                    }
                    let n = part.exterior.len() as f64;
                    Some((sx / n, sy / n))
                }),
                WorldGeometry::Unknown => None,
            };
            let Some((wx, wy)) = anchor else {
                continue;
            };
            let Some((sx, sy)) = project_world_fn(wx, wy) else {
                continue;
            };
            if sx < 24.0 || sx > width - 24.0 || sy < 24.0 || sy > height - 24.0 {
                continue;
            }
            let rank_bonus = match feat.prop_str("class").unwrap_or("") {
                "continent" | "country" => 50,
                "state" | "province" | "city" => 35,
                "town" | "suburb" | "quarter" => 20,
                "neighbourhood" | "village" => 10,
                _ => 0,
            };
            let rank_penalty = feat.prop_i64("rank").unwrap_or(10).clamp(0, 30) as i32;
            labels.push(PendingLabel {
                text,
                sx,
                sy,
                priority: base_prio + rank_bonus - rank_penalty,
                size_px,
                color,
            });
        }
    }
}

fn compile_collision_avoided_labels(
    mut labels: Vec<PendingLabel>,
    font_14: &Font,
    font_12: &Font,
    rx: f64,
    ry: f64,
) -> Vec<CachedLabel> {
    labels.sort_by_key(|a| std::cmp::Reverse(a.priority));
    let mut placed: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(MAX_LABELS_PER_FRAME);
    let mut out = Vec::with_capacity(MAX_LABELS_PER_FRAME);

    for label in labels {
        if placed.len() >= MAX_LABELS_PER_FRAME {
            break;
        }
        let use_font_14 = label.size_px >= 13;
        let font = if use_font_14 { font_14 } else { font_12 };
        let (glyphs, w, h) = shape_map_label(font, &label.text);
        if glyphs.is_empty() || w < 2.0 {
            continue;
        }
        let pad_x = 6.0;
        let pad_y = 3.0;
        let x0 = label.sx - w * 0.5 - pad_x;
        let y0 = label.sy - h * 0.5 - pad_y;
        let x1 = label.sx + w * 0.5 + pad_x;
        let y1 = label.sy + h * 0.5 + pad_y;

        let collides = placed
            .iter()
            .any(|&(px0, py0, px1, py1)| x0 < px1 && x1 > px0 && y0 < py1 && y1 > py0);
        if collides {
            continue;
        }
        placed.push((x0, y0, x1, y1));

        let pill = Rect::new(
            clamp_screen_coord(rx + x0 + 2.0),
            clamp_screen_coord(ry + y0 + 1.0),
            clamp_screen_coord((x1 - x0 - 4.0).max(4.0)),
            clamp_screen_coord((y1 - y0 - 2.0).max(4.0)),
        );
        let pos = Point::new(
            clamp_screen_coord(rx + label.sx - w * 0.5),
            clamp_screen_coord(ry + label.sy - h * 0.5),
        );
        out.push(CachedLabel {
            pill,
            pos,
            glyphs,
            use_font_14,
            color: label.color,
        });
    }
    out
}

/// Emit sorted back-to-front 3D buildings using exact **Layered Painter's Topological Packing**:
/// - Assigns each building (back-to-front) to the lowest screen-disjoint layer strictly above any
///   farther building whose screen bounding box it overlaps (`L(far) < L(near)` is guaranteed!).
/// - Collapses hundreds of overlapping flushes down to ~10–25 exact painter depth layers.
/// - Keeps 3D walls on fast GPU `Fill { quad: Some(...) }` (zero Lyon tessellation).
/// - Uses fast GPU `Fill { quad: Some(...) }` for convex 4-gon roofs without holes, and merges
///   all non-quad roofs and prominent roof outlines within each layer into batched `Path`s.
fn emit_buildings_painter_batched(
    buildings: &[ProjectedBuilding],
    _width: f64,
    _height: f64,
    rx: f64,
    ry: f64,
    fast_lod: bool,
    ops: &mut Vec<CachedDrawOp>,
) {
    struct DepthLayer {
        bboxes: Vec<(f64, f64, f64, f64)>,
        indices: Vec<usize>,
    }

    let mut layers: Vec<DepthLayer> = Vec::with_capacity(24);
    let min_bldg_px = if fast_lod { 6.0 } else { 3.5 };

    for (bidx, bldg) in buildings.iter().enumerate() {
        let (bw, bh) = bldg.screen_size();
        if bw < min_bldg_px && bh < min_bldg_px {
            continue;
        }
        let (min_x, min_y, max_x, max_y) = bldg.screen_bbox;
        let mut target_layer = 0usize;
        for lidx in (0..layers.len()).rev() {
            let overlaps = layers[lidx].bboxes.iter().any(|&(bx0, by0, bx1, by1)| {
                min_x < bx1 && max_x > bx0 && min_y < by1 && max_y > by0
            });
            if overlaps {
                target_layer = lidx + 1;
                break;
            }
        }
        if target_layer == layers.len() {
            layers.push(DepthLayer {
                bboxes: Vec::with_capacity(32),
                indices: Vec::with_capacity(32),
            });
        }
        layers[target_layer]
            .bboxes
            .push((min_x, min_y, max_x, max_y));
        layers[target_layer].indices.push(bidx);
    }

    let mut wall_polys = PolyBatcher::new();
    let mut roof_polys = PolyBatcher::new();
    let mut roof_outlines = LineBatcher::new();

    for layer in &layers {
        for &bidx in &layer.indices {
            let bldg = &buildings[bidx];
            let (bw, bh) = bldg.screen_size();
            let emit_walls = bw.max(bh) >= if fast_lod { 12.0 } else { 8.0 };
            let emit_outline = !fast_lod && bw.max(bh) >= MIN_ROOF_OUTLINE_PX;

            // Batch walls within each disjoint painter depth layer by quantized directional-lit
            // color so WGPU submits ~80 batched buffers instead of ~8,000 per-wall Metal buffers.
            if emit_walls {
                for wall in &bldg.walls {
                    wall_polys.add_polygon(&wall.screen_poly, &[], rx, ry, wall.color, wall.opa);
                }
            }

            for roof in &bldg.roofs {
                roof_polys.add_polygon(
                    &roof.exterior,
                    &roof.holes,
                    rx,
                    ry,
                    bldg.roof_color,
                    bldg.roof_opa,
                );

                if emit_outline {
                    let out_path = roof_outlines.path_mut(
                        bldg.roof_outline,
                        0.9,
                        175,
                        LineCap::Butt,
                        LineJoin::Bevel,
                        false,
                    );
                    append_poly_with_holes(out_path, &roof.exterior, &roof.holes, rx, ry);
                }
            }
        }

        wall_polys.flush_into(ops);
        roof_polys.flush_into(ops);
        roof_outlines.flush_into(ops);
    }
}

/// Compile the full `Perspective3D` multi-layer vector & raster scene into a reusable [`CompiledScene`].
#[allow(clippy::too_many_arguments)]
pub fn compile_perspective_3d_scene(
    key: SceneCacheKey,
    rect: Rect,
    viewport: &MapViewport,
    theme: MapTheme,
    basemap_provider: &BasemapProvider,
    active_overlay: ActiveOverlay,
    show_basemap: bool,
    show_buildings: bool,
    show_amap_overlay: bool,
    show_dual_3d: bool,
    show_grid: bool,
    fast_lod: bool,
    basemap_resolved: &[ResolvedTile],
    raster_resolved: &[ResolvedRasterTile],
    static_frame: Option<&StaticMapFrame>,
    overlay_loaded: &[ResolvedTile],
    visible_grid_tiles: &[TileCoord],
    font_14: &Font,
    font_12: &Font,
    has_cjk: bool,
) -> CompiledScene {
    let cam = viewport.camera_3d();
    let p = palette(theme);
    let rx = f64::from(rect.x.to_f32());
    let ry = f64::from(rect.y.to_f32());

    let mut ground_ops: Vec<CachedDrawOp> = Vec::with_capacity(96);
    let mut overlay_2d_polys: Vec<Overlay2DPoly> = Vec::new();
    let mut overlay_2d_lines: Vec<Overlay2DLine> = Vec::new();
    let mut overlay_2d_points: Vec<Overlay2DPoint> = Vec::new();
    let mut building_ops: Vec<CachedDrawOp> = Vec::with_capacity(512);
    let mut post_label_ops: Vec<CachedDrawOp> = Vec::new();

    // 1. Atmospheric sky gradient + land background.
    push_sky_and_horizon(&mut ground_ops, rect, &cam, viewport.pitch, theme);

    // 2a. Raster PNG tile or official AMap StaticMap ground plane.
    if show_basemap {
        if basemap_provider.is_raster_tiles() && !raster_resolved.is_empty() {
            for rt in raster_resolved {
                push_raster_quad_3d(
                    &mut ground_ops,
                    &cam,
                    rt.coord.world_bounds(),
                    &rt.image,
                    rx,
                    ry,
                );
            }
        } else if basemap_provider.is_staticmap() {
            if let Some(frame) = static_frame {
                push_raster_quad_3d(
                    &mut ground_ops,
                    &cam,
                    frame.world_bounds,
                    &frame.image,
                    rx,
                    ry,
                );
            }
        }
    }

    // 2b. Vector basemap ground polygon layers — batched into one Path per style bucket per layer group!
    if show_basemap && basemap_provider.is_vector() && !basemap_resolved.is_empty() {
        let ground_layer_groups: [(&[&str], &str); 5] = [
            (&["landcover", "land", "vegetation"], "landcover"),
            (&["landuse", "region", "aoi"], "landuse"),
            (&["park", "green"], "park"),
            (&["water", "lake", "ocean"], "water"),
            (&["aeroway"], "aeroway"),
        ];
        let mut poly_batcher = PolyBatcher::new();
        let mut water_outline_batcher = LineBatcher::new();

        for &(aliases, kind) in &ground_layer_groups {
            poly_batcher.clear();
            water_outline_batcher.clear();
            for rt in basemap_resolved {
                for &alias in aliases {
                    let Some((layer, wlayer)) = rt.layer_pair(alias) else {
                        continue;
                    };
                    for (feat_idx, feat) in layer.features.iter().enumerate() {
                        let Some(WorldGeometry::Polygons(parts)) =
                            wlayer.features.get(feat_idx).map(|f| &f.geometry)
                        else {
                            continue;
                        };
                        let (fill_color, is_water) = match kind {
                            "landcover" => (landcover_color(feat, theme), false),
                            "landuse" => (landuse_color(feat, theme), false),
                            "park" => (p.park_fill, false),
                            "water" => (p.water_fill, true),
                            "aeroway" => (aeroway_color(feat, theme), false),
                            _ => continue,
                        };
                        for part in parts {
                            if let Some((ext, holes)) = project_world_ground_part_3d(&cam, part) {
                                poly_batcher.add_polygon(&ext, &holes, rx, ry, fill_color, 255);
                                if is_water {
                                    let stroke_path = water_outline_batcher.path_mut(
                                        p.water_stroke,
                                        1.0,
                                        200,
                                        LineCap::Butt,
                                        LineJoin::Bevel,
                                        false,
                                    );
                                    append_poly_with_holes(stroke_path, &ext, &holes, rx, ry);
                                }
                            }
                        }
                    }
                }
            }
            poly_batcher.flush_into(&mut ground_ops);
            water_outline_batcher.flush_into(&mut ground_ops);
        }

        // 3. Waterways, aeroway lines, and admin boundaries — batched by style bucket!
        let mut line_batcher = LineBatcher::new();
        for rt in basemap_resolved {
            for water_alias in ["waterway", "river"] {
                if let Some((layer, wlayer)) = rt.layer_pair(water_alias) {
                    for (feat_idx, feat) in layer.features.iter().enumerate() {
                        let Some(wfeat) = wlayer.features.get(feat_idx) else {
                            continue;
                        };
                        if !world_bbox_possibly_visible_3d(&cam, wfeat.bbox) {
                            continue;
                        }
                        if let WorldGeometry::LineStrings(lines) = &wfeat.geometry {
                            let w = match feat.prop_str("class").unwrap_or("") {
                                "river" | "canal" => {
                                    (1.8 + (viewport.zoom - 10.0).max(0.0) * 0.35) as f32
                                }
                                _ => 1.1,
                            };
                            let path = line_batcher.path_mut(
                                p.waterway_stroke,
                                w,
                                235,
                                LineCap::Butt,
                                LineJoin::Bevel,
                                false,
                            );
                            for line in lines {
                                append_world_ground_polyline_3d(path, &cam, line, rx, ry);
                            }
                        }
                    }
                }
            }
        }
        line_batcher.flush_into(&mut ground_ops);

        for rt in basemap_resolved {
            if let Some((layer, wlayer)) = rt.layer_pair("aeroway") {
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some(wfeat) = wlayer.features.get(feat_idx) else {
                        continue;
                    };
                    if !world_bbox_possibly_visible_3d(&cam, wfeat.bbox) {
                        continue;
                    }
                    if let WorldGeometry::LineStrings(lines) = &wfeat.geometry {
                        let (col, w) = match feat.prop_str("class").unwrap_or("") {
                            "runway" => (p.aeroway_runway, 4.5f32),
                            _ => (p.aeroway_taxiway, 2.0f32),
                        };
                        let path = line_batcher.path_mut(
                            col,
                            w,
                            245,
                            LineCap::Butt,
                            LineJoin::Bevel,
                            false,
                        );
                        for line in lines {
                            append_world_ground_polyline_3d(path, &cam, line, rx, ry);
                        }
                    }
                }
            }
        }
        line_batcher.flush_into(&mut ground_ops);

        for rt in basemap_resolved {
            if let Some((layer, wlayer)) = rt.layer_pair("boundary") {
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some((col, w, dashed)) = boundary_style(feat, viewport.zoom, theme) else {
                        continue;
                    };
                    let Some(wfeat) = wlayer.features.get(feat_idx) else {
                        continue;
                    };
                    if !world_bbox_possibly_visible_3d(&cam, wfeat.bbox) {
                        continue;
                    }
                    if let WorldGeometry::LineStrings(lines) = &wfeat.geometry {
                        let path = line_batcher.path_mut(
                            col,
                            w,
                            210,
                            LineCap::Butt,
                            LineJoin::Bevel,
                            dashed,
                        );
                        for line in lines {
                            append_world_ground_polyline_3d(path, &cam, line, rx, ry);
                        }
                    }
                }
            }
        }
        line_batcher.flush_into(&mut ground_ops);

        // 4. Transportation roads sorted by (layer_order, brunnel_order, road_rank), batched per rank/style!
        struct RoadItem<'a> {
            lines: &'a [Vec<(f64, f64)>],
            style: RoadStyle,
            sort_key: (i32, u8, u8),
        }
        let mut roads: Vec<RoadItem<'_>> = Vec::new();
        let is_custom_mvt = matches!(basemap_provider, BasemapProvider::AMapVectorMvt { .. });
        for rt in basemap_resolved {
            for road_alias in ["transportation", "road", "roads", "highway"] {
                let Some((layer, wlayer)) = rt.layer_pair(road_alias) else {
                    continue;
                };
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some(wfeat) = wlayer.features.get(feat_idx) else {
                        continue;
                    };
                    if !world_bbox_possibly_visible_3d(&cam, wfeat.bbox) {
                        continue;
                    }
                    let WorldGeometry::LineStrings(lines) = &wfeat.geometry else {
                        continue;
                    };
                    let style = road_style(feat, viewport.zoom, theme).or_else(|| {
                        is_custom_mvt.then(|| RoadStyle {
                            casing_color: p.building_outline,
                            fill_color: if theme == MapTheme::Light {
                                Color::rgb(252, 248, 220)
                            } else {
                                Color::rgb(96, 108, 132)
                            },
                            casing_width: 3.2,
                            fill_width: 1.8,
                            rank: 5,
                            is_tunnel: false,
                            is_bridge: false,
                            layer_order: 0,
                            dashed: false,
                        })
                    });
                    let Some(style) = style else {
                        continue;
                    };
                    let brunnel_rank = if style.is_tunnel {
                        0u8
                    } else if style.is_bridge {
                        2u8
                    } else {
                        1u8
                    };
                    roads.push(RoadItem {
                        lines,
                        style,
                        sort_key: (style.layer_order, brunnel_rank, style.rank),
                    });
                }
            }
        }
        roads.sort_by_key(|r| r.sort_key);

        // Casing pass: batch by (brunnel_rank, road_rank, style) — skipped during active drag LOD for 60fps.
        if !fast_lod {
            let mut prev_group: Option<(u8, u8)> = None;
            for road in &roads {
                if road.style.is_tunnel || road.style.dashed || road.style.fill_width < 2.8 {
                    continue;
                }
                let grp = (road.sort_key.1, road.sort_key.2);
                if prev_group != Some(grp) {
                    line_batcher.flush_into(&mut ground_ops);
                    prev_group = Some(grp);
                }
                let path = line_batcher.path_mut(
                    road.style.casing_color,
                    road.style.casing_width,
                    245,
                    LineCap::Butt,
                    LineJoin::Bevel,
                    false,
                );
                for line in road.lines {
                    append_world_ground_polyline_3d(path, &cam, line, rx, ry);
                }
            }
            line_batcher.flush_into(&mut ground_ops);
        }

        // Fill pass: batch by (brunnel_rank, road_rank, style); during fast_lod skip micro paths (rank <= 2).
        let mut prev_group: Option<(u8, u8)> = None;
        for road in &roads {
            if fast_lod && road.style.rank <= 2 {
                continue;
            }
            let grp = (road.sort_key.1, road.sort_key.2);
            if prev_group != Some(grp) {
                line_batcher.flush_into(&mut ground_ops);
                prev_group = Some(grp);
            }
            let opa = if road.style.is_tunnel { 135 } else { 255 };
            let path = line_batcher.path_mut(
                road.style.fill_color,
                road.style.fill_width,
                opa,
                LineCap::Butt,
                LineJoin::Bevel,
                road.style.dashed,
            );
            for line in road.lines {
                append_world_ground_polyline_3d(path, &cam, line, rx, ry);
            }
        }
        line_batcher.flush_into(&mut ground_ops);

        // Fallback styling for unrecognized layers in custom AMapVectorMvt feeds (batched).
        if is_custom_mvt {
            poly_batcher.clear();
            line_batcher.clear();
            for rt in basemap_resolved {
                for (layer_idx, layer) in rt.tile.layers.iter().enumerate() {
                    if matches!(
                        layer.name.as_str(),
                        "landcover"
                            | "land"
                            | "vegetation"
                            | "landuse"
                            | "region"
                            | "aoi"
                            | "park"
                            | "green"
                            | "water"
                            | "lake"
                            | "ocean"
                            | "aeroway"
                            | "waterway"
                            | "river"
                            | "boundary"
                            | "transportation"
                            | "road"
                            | "roads"
                            | "highway"
                            | "building"
                            | "buildings"
                            | "building_3d"
                            | "place"
                            | "label"
                            | "aerodrome_label"
                            | "water_name"
                            | "transportation_name"
                            | "poi"
                    ) {
                        continue;
                    }
                    let Some(wlayer) = rt.converted.layers.get(layer_idx) else {
                        continue;
                    };
                    for wfeat in &wlayer.features {
                        match &wfeat.geometry {
                            WorldGeometry::Polygons(parts) => {
                                for part in parts {
                                    if let Some((ext, holes)) =
                                        project_world_ground_part_3d(&cam, part)
                                    {
                                        poly_batcher.add_polygon(
                                            &ext,
                                            &holes,
                                            rx,
                                            ry,
                                            p.landuse_other,
                                            200,
                                        );
                                        let out_p = line_batcher.path_mut(
                                            p.building_outline,
                                            0.8,
                                            160,
                                            LineCap::Butt,
                                            LineJoin::Round,
                                            false,
                                        );
                                        append_poly_with_holes(out_p, &ext, &holes, rx, ry);
                                    }
                                }
                            }
                            WorldGeometry::LineStrings(lines) => {
                                let out_l = line_batcher.path_mut(
                                    p.boundary_admin,
                                    1.2,
                                    210,
                                    LineCap::Round,
                                    LineJoin::Round,
                                    false,
                                );
                                for line in lines {
                                    append_world_ground_polyline_3d(out_l, &cam, line, rx, ry);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            poly_batcher.flush_into(&mut ground_ops);
            line_batcher.flush_into(&mut ground_ops);
        }
    }

    // 5. AMap 2D GeoHUB Overlay (pre-projected once into cached Paths/Rects for zero-rebuild hover highlight).
    if show_amap_overlay
        && active_overlay == ActiveOverlay::Hangzhou2D
        && !overlay_loaded.is_empty()
    {
        let r = Fixed::from_int(POINT_RADIUS_PX);
        let d = Fixed::from_int(POINT_RADIUS_PX * 2);
        let pt_pad = f64::from(POINT_RADIUS_PX + STROKE_WIDTH_PX + 2);

        for rt in overlay_loaded {
            for (layer_idx, layer) in rt.tile.layers.iter().enumerate() {
                let Some(wlayer) = rt.converted.layers.get(layer_idx) else {
                    continue;
                };
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some(wfeat) = wlayer.features.get(feat_idx) else {
                        continue;
                    };
                    let id = Overlay2DIdentity {
                        tile: rt.coord,
                        layer_name: layer.name.clone(),
                        feature_index: feat_idx,
                        highlight_key: feat.highlight_key(),
                    };
                    match &wfeat.geometry {
                        WorldGeometry::Polygons(parts) => {
                            let mut path = Path::new();
                            let mut any = false;
                            for part in parts {
                                if let Some((ext, holes)) = project_world_ground_part_3d(&cam, part)
                                {
                                    if append_poly_with_holes(&mut path, &ext, &holes, rx, ry) {
                                        any = true;
                                    }
                                }
                            }
                            if any {
                                overlay_2d_polys.push(Overlay2DPoly { path, id });
                            }
                        }
                        WorldGeometry::LineStrings(lines) => {
                            let mut path = Path::new();
                            let mut any = false;
                            for line in lines {
                                if append_world_ground_polyline_3d(&mut path, &cam, line, rx, ry) {
                                    any = true;
                                }
                            }
                            if any {
                                overlay_2d_lines.push(Overlay2DLine { path, id });
                            }
                        }
                        WorldGeometry::Points(pts) => {
                            for &(wx, wy) in pts {
                                let local = cam.world_to_local(wx, wy, 0.0);
                                let Some((sx, sy)) = cam.project_local(local) else {
                                    continue;
                                };
                                if sx < -pt_pad
                                    || sx > cam.width + pt_pad
                                    || sy < -pt_pad
                                    || sy > cam.height + pt_pad
                                {
                                    continue;
                                }
                                let cx = clamp_screen_coord(rx + sx);
                                let cy = clamp_screen_coord(ry + sy);
                                overlay_2d_points.push(Overlay2DPoint {
                                    area: Rect::new(cx - r, cy - r, d, d),
                                    radius: r,
                                    id: id.clone(),
                                });
                            }
                        }
                        WorldGeometry::Unknown => {}
                    }
                }
            }
        }
    }

    // 6. Horizon distance fog band before 3D buildings.
    push_horizon_fog(&mut building_ops, rect, &cam, viewport.pitch, theme);

    // 7. True 3D Extruded Buildings (vector basemap `building` + AMap Wangjing 3D Polyhedron `default`).
    let mut buildings: Vec<ProjectedBuilding> = Vec::new();
    let fog_opt = (viewport.pitch > 15.0).then_some(p.fog_color);

    let amap_wangjing_active = show_amap_overlay
        && active_overlay == ActiveOverlay::Wangjing3D
        && !overlay_loaded.is_empty();
    let suppress_basemap_buildings = amap_wangjing_active && !show_dual_3d;

    if show_basemap
        && basemap_provider.is_vector()
        && show_buildings
        && !suppress_basemap_buildings
        && viewport.zoom >= 12.5
    {
        for rt in basemap_resolved {
            for bldg_alias in ["building", "buildings", "building_3d"] {
                let Some((layer, wlayer)) = rt.layer_pair(bldg_alias) else {
                    continue;
                };
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some(WorldGeometry::Polygons(parts)) =
                        wlayer.features.get(feat_idx).map(|f| &f.geometry)
                    else {
                        continue;
                    };
                    let (min_h, h) = basemap_building_heights(feat);
                    let multi_part = parts.len() > 1;
                    for (part_idx, part) in parts.iter().enumerate() {
                        let highlight_key = if multi_part {
                            Some(format!(
                                "part:{}:{}:{}:{}:{}",
                                rt.coord.z, rt.coord.x, rt.coord.y, feat_idx, part_idx
                            ))
                        } else {
                            feat.highlight_key()
                        };
                        let meta = BuildingMeta {
                            tile: rt.coord,
                            layer_name: layer.name.clone(),
                            feature_index: feat_idx,
                            feature_id: feat.id,
                            gid: feat.gid(),
                            highlight_key,
                            tags: feat.tags.clone(),
                            is_amap_overlay: false,
                        };
                        if let Some(b) = extrude_world_building_parts(
                            &cam,
                            std::slice::from_ref(part),
                            min_h,
                            h,
                            p.building_roof,
                            p.building_wall,
                            p.building_outline,
                            245,
                            245,
                            fog_opt,
                            viewport.pitch,
                            false,
                            true,
                            meta,
                        ) {
                            buildings.push(b);
                        }
                    }
                }
            }
        }
    }

    if amap_wangjing_active {
        struct AmapBldgRef<'a> {
            rt: &'a ResolvedTile,
            layer_name: &'a str,
            feat_idx: usize,
            feat: &'a Feature,
            parts: &'a [WorldPolygonPart],
        }
        let mut refs: Vec<AmapBldgRef<'_>> = Vec::new();
        let mut gid_candidates: Vec<AmapBuildingOwnership> = Vec::new();
        let mut unkeyed_indices: Vec<usize> = Vec::new();

        for rt in overlay_loaded {
            for (layer_idx, layer) in rt.tile.layers.iter().enumerate() {
                let Some(wlayer) = rt.converted.layers.get(layer_idx) else {
                    continue;
                };
                for (feat_idx, feat) in layer.features.iter().enumerate() {
                    let Some(WorldGeometry::Polygons(parts)) =
                        wlayer.features.get(feat_idx).map(|f| &f.geometry)
                    else {
                        continue;
                    };
                    if parts.is_empty() {
                        continue;
                    }
                    let payload_index = refs.len();
                    let total_area: f64 = parts.iter().map(|p| p.tile_area).sum();
                    let any_inside = parts.iter().any(|p| p.centroid_inside_tile);
                    refs.push(AmapBldgRef {
                        rt,
                        layer_name: &layer.name,
                        feat_idx,
                        feat,
                        parts,
                    });
                    if let Some(gid) = feat.gid() {
                        gid_candidates.push(AmapBuildingOwnership {
                            gid,
                            tile: rt.coord,
                            centroid_inside_tile: any_inside,
                            tile_area: total_area,
                            payload_index,
                        });
                    } else {
                        unkeyed_indices.push(payload_index);
                    }
                }
            }
        }

        let mut kept_indices = deduplicate_by_gid_ownership(&mut gid_candidates);
        kept_indices.extend(unkeyed_indices);

        for idx in kept_indices {
            let item = &refs[idx];
            let h = amap_polyhedron_height(item.feat).unwrap_or(18.0);
            for part in item.parts {
                let meta = BuildingMeta {
                    tile: item.rt.coord,
                    layer_name: item.layer_name.to_string(),
                    feature_index: item.feat_idx,
                    feature_id: item.feat.id,
                    gid: item.feat.gid(),
                    highlight_key: item.feat.highlight_key(),
                    tags: item.feat.tags.clone(),
                    is_amap_overlay: true,
                };
                if let Some(b) = extrude_world_building_parts(
                    &cam,
                    std::slice::from_ref(part),
                    0.0,
                    h,
                    AMAP_POLY_TOP_COLOR,
                    AMAP_POLY_SIDE_COLOR,
                    Color::rgb(174, 208, 255),
                    AMAP_POLY_TOP_ALPHA,
                    AMAP_POLY_SIDE_ALPHA,
                    fog_opt,
                    viewport.pitch,
                    false,
                    true,
                    meta,
                ) {
                    buildings.push(b);
                }
            }
        }
    }

    sort_buildings_back_to_front(&mut buildings);
    let bldg_cap = if fast_lod {
        MAX_BUILDINGS_FAST_LOD
    } else {
        MAX_BUILDINGS_PER_FRAME
    };
    if buildings.len() > bldg_cap {
        let drain_count = buildings.len() - bldg_cap;
        buildings.drain(0..drain_count);
    }

    emit_buildings_painter_batched(
        &buildings,
        cam.width,
        cam.height,
        rx,
        ry,
        fast_lod,
        &mut building_ops,
    );
    let building_hit_index = BuildingHitIndex::build(&buildings, cam.width, cam.height);

    // 8. Collision-avoided cartographic labels (pre-shaped once per scene build!).
    let labels = if show_basemap && basemap_provider.is_vector() && !basemap_resolved.is_empty() {
        let mut pending = Vec::new();
        let mut seen_texts = HashSet::new();
        let project_world_fn = |wx: f64, wy: f64| cam.project_world(wx, wy, 0.0);
        for rt in basemap_resolved {
            collect_resolved_tile_labels(
                &mut pending,
                &mut seen_texts,
                rt,
                &project_world_fn,
                viewport.zoom,
                theme,
                has_cjk,
                cam.width,
                cam.height,
            );
        }
        compile_collision_avoided_labels(pending, font_14, font_12, rx, ry)
    } else {
        Vec::new()
    };

    // 9. Optional 3D tile grid overlay — batched into ONE StrokePath!
    if show_grid && !visible_grid_tiles.is_empty() {
        let mut grid_path = Path::new();
        for &coord in visible_grid_tiles {
            let (x0, y0, x1, y1) = coord.world_bounds();
            let corners = [
                cam.world_to_local(x0, y0, 0.0),
                cam.world_to_local(x1, y0, 0.0),
                cam.world_to_local(x1, y1, 0.0),
                cam.world_to_local(x0, y1, 0.0),
            ];
            for i in 0..4 {
                if let Some((sa, sb)) = cam.project_segment_local(corners[i], corners[(i + 1) % 4])
                {
                    grid_path.move_to(Point::new(
                        clamp_screen_coord(rx + sa.0),
                        clamp_screen_coord(ry + sa.1),
                    ));
                    grid_path.line_to(Point::new(
                        clamp_screen_coord(rx + sb.0),
                        clamp_screen_coord(ry + sb.1),
                    ));
                }
            }
        }
        if !grid_path.commands().is_empty() {
            post_label_ops.push(CachedDrawOp::StrokePath {
                path: grid_path,
                color: p.grid_line,
                width: Fixed::ONE,
                opa: 150,
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                dashed: false,
            });
        }
    }

    CompiledScene {
        key,
        ground_ops,
        overlay_2d_polys,
        overlay_2d_lines,
        overlay_2d_points,
        building_ops,
        projected_buildings: buildings,
        building_hit_index,
        label_halo_color: p.label_halo,
        labels,
        post_label_ops,
    }
}

fn tile_ring_to_globe_view(
    globe: &GlobeCamera,
    tile: TileCoord,
    extent: u32,
    ring: &[TilePoint],
) -> Vec<Vec3> {
    if ring.len() < 3 {
        return Vec::new();
    }
    let max_step_tile = f64::from(extent) / 8.0;
    let mut out = Vec::with_capacity(ring.len() * 2);
    let n = ring.len();
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        let dx = f64::from(b.x - a.x);
        let dy = f64::from(b.y - a.y);
        let dist = (dx * dx + dy * dy).sqrt();
        let steps = ((dist / max_step_tile).ceil() as usize).clamp(1, 8);
        for s in 0..steps {
            let t = s as f64 / steps as f64;
            let tx = (f64::from(a.x) + dx * t).round() as i32;
            let ty = (f64::from(a.y) + dy * t).round() as i32;
            let (wx, wy) = tile.tile_point_to_world(extent, TilePoint::new(tx, ty));
            let (lon, lat) = world_to_lon_lat(wx, wy);
            out.push(globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon, lat)));
        }
    }
    out
}

fn push_circle_op(
    ops: &mut Vec<CachedDrawOp>,
    cx: f64,
    cy: f64,
    radius: f64,
    color: Color,
    opa: u8,
) {
    let r = clamp_screen_coord(radius.max(1.0));
    let d = clamp_screen_coord((radius * 2.0).max(2.0));
    ops.push(CachedDrawOp::FillRect {
        area: Rect::new(
            clamp_screen_coord(cx - radius),
            clamp_screen_coord(cy - radius),
            d,
            d,
        ),
        color,
        radius: r,
        opa,
    });
}

fn append_globe_seg(path: &mut Path, globe: &GlobeCamera, v0: Vec3, v1: Vec3, rx: f64, ry: f64) {
    let Some((c0, c1)) = globe.clip_view_segment(v0, v1) else {
        return;
    };
    let (Some(s0), Some(s1)) = (globe.project_view_point(c0), globe.project_view_point(c1)) else {
        return;
    };
    path.move_to(Point::new(
        clamp_screen_coord(rx + s0.0),
        clamp_screen_coord(ry + s0.1),
    ));
    path.line_to(Point::new(
        clamp_screen_coord(rx + s1.0),
        clamp_screen_coord(ry + s1.1),
    ));
}

/// Compile the full `Globe3D` scene with batched graticule, polygons, and boundaries.
#[allow(clippy::too_many_arguments)]
pub fn compile_globe_3d_scene(
    key: SceneCacheKey,
    rect: Rect,
    viewport: &MapViewport,
    theme: MapTheme,
    basemap_provider: &BasemapProvider,
    show_basemap: bool,
    show_grid: bool,
    basemap_resolved: &[ResolvedTile],
    raster_resolved: &[ResolvedRasterTile],
    font_14: &Font,
    font_12: &Font,
    has_cjk: bool,
) -> CompiledScene {
    let globe = viewport.globe_camera();
    let p = palette(theme);
    let rx = f64::from(rect.x.to_f32());
    let ry = f64::from(rect.y.to_f32());
    let cx = rx + globe.center_sx;
    let cy = ry + globe.center_sy;

    let mut ground_ops: Vec<CachedDrawOp> = Vec::with_capacity(64);
    let mut post_label_ops: Vec<CachedDrawOp> = Vec::with_capacity(4);

    // 1. Deep space backdrop.
    ground_ops.push(CachedDrawOp::FillRect {
        area: rect,
        color: p.space_bg,
        radius: Fixed::ZERO,
        opa: 255,
    });

    // 2. Outer atmosphere halo & shaded ocean sphere.
    push_circle_op(
        &mut ground_ops,
        cx,
        cy,
        globe.radius_px * 1.13,
        p.globe_atmo_outer,
        p.globe_atmo_outer.a,
    );
    push_circle_op(
        &mut ground_ops,
        cx,
        cy,
        globe.radius_px * 1.06,
        p.globe_atmo_inner,
        p.globe_atmo_inner.a,
    );
    push_circle_op(
        &mut ground_ops,
        cx,
        cy,
        globe.radius_px,
        p.globe_ocean_limb,
        255,
    );
    push_circle_op(
        &mut ground_ops,
        cx - globe.radius_px * 0.04,
        cy - globe.radius_px * 0.04,
        globe.radius_px * 0.93,
        p.globe_ocean_mid,
        240,
    );
    push_circle_op(
        &mut ground_ops,
        cx - globe.radius_px * 0.14,
        cy - globe.radius_px * 0.14,
        globe.radius_px * 0.72,
        p.globe_ocean_center,
        190,
    );

    // 3. Lat/lon graticule — batched into 3 StrokePaths instead of ~450 individual Lines!
    let mut grat_batcher = LineBatcher::new();
    for lat in [-60, -30, 0, 30, 60] {
        let lat_f = f64::from(lat);
        let opa = if lat == 0 { 105 } else { 60 };
        let path = grat_batcher.path_mut(
            p.globe_graticule,
            1.0,
            opa,
            LineCap::Butt,
            LineJoin::Miter,
            false,
        );
        let mut lon = -180.0;
        while lon < 180.0 {
            let next_lon = lon + 8.0;
            let v0 = globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon, lat_f));
            let v1 = globe.world_sphere_to_view(lon_lat_to_unit_sphere(next_lon, lat_f));
            append_globe_seg(path, &globe, v0, v1, rx, ry);
            lon = next_lon;
        }
    }
    let mer_path = grat_batcher.path_mut(
        p.globe_graticule,
        1.0,
        55,
        LineCap::Butt,
        LineJoin::Miter,
        false,
    );
    for lon_i in (-180..180).step_by(30) {
        let lon_f = f64::from(lon_i);
        let mut lat: f64 = -84.0;
        while lat < 84.0 {
            let next_lat = (lat + 8.0_f64).min(84.0);
            let v0 = globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon_f, lat));
            let v1 = globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon_f, next_lat));
            append_globe_seg(mer_path, &globe, v0, v1, rx, ry);
            lat = next_lat;
        }
    }
    grat_batcher.flush_into(&mut ground_ops);

    // 4a. Raster PNG tiles on globe.
    if show_basemap && basemap_provider.is_raster_tiles() && !raster_resolved.is_empty() {
        for rt in raster_resolved {
            push_raster_tile_globe(&mut ground_ops, &globe, rt.coord, &rt.image, rx, ry);
        }
    }

    // 4b. Vector tiles on globe — batched by style!
    let mut labels = Vec::new();
    if show_basemap && basemap_provider.is_vector() && !basemap_resolved.is_empty() {
        let mut poly_batcher = PolyBatcher::new();
        let tile_quad_ring = [
            TilePoint::new(0, 0),
            TilePoint::new(4096, 0),
            TilePoint::new(4096, 4096),
            TilePoint::new(0, 4096),
        ];
        for rt in basemap_resolved {
            let view_ring = tile_ring_to_globe_view(&globe, rt.coord, 4096, &tile_quad_ring);
            let screen = globe.project_clipped_view_polygon(&view_ring);
            if screen.len() >= 3 {
                poly_batcher.add_polygon(&screen, &[], rx, ry, p.land_bg, 255);
            }
        }
        poly_batcher.flush_into(&mut ground_ops);

        for &target_layer in &["landcover", "park", "water"] {
            poly_batcher.clear();
            for rt in basemap_resolved {
                let Some(layer) = rt.tile.layer(target_layer) else {
                    continue;
                };
                for feat in &layer.features {
                    let crate::mvt::Geometry::Polygons(parts) = &feat.geometry else {
                        continue;
                    };
                    let fill_color = match target_layer {
                        "landcover" => landcover_color(feat, theme),
                        "park" => p.park_fill,
                        "water" => p.globe_ocean_mid,
                        _ => continue,
                    };
                    for part in parts {
                        let ext_view =
                            tile_ring_to_globe_view(&globe, rt.coord, layer.extent, &part.exterior);
                        let ext_screen = globe.project_clipped_view_polygon(&ext_view);
                        if ext_screen.len() < 3 {
                            continue;
                        }
                        let mut holes = Vec::new();
                        for h in &part.holes {
                            let hv = tile_ring_to_globe_view(&globe, rt.coord, layer.extent, h);
                            let hs = globe.project_clipped_view_polygon(&hv);
                            if hs.len() >= 3 {
                                holes.push(hs);
                            }
                        }
                        poly_batcher.add_polygon(&ext_screen, &holes, rx, ry, fill_color, 255);
                    }
                }
            }
            poly_batcher.flush_into(&mut ground_ops);
        }

        let mut line_batcher = LineBatcher::new();
        for rt in basemap_resolved {
            if let Some(layer) = rt.tile.layer("boundary") {
                for feat in &layer.features {
                    let Some((col, w, _)) = boundary_style(feat, viewport.zoom, theme) else {
                        continue;
                    };
                    if let crate::mvt::Geometry::LineStrings(lines) = &feat.geometry {
                        let path = line_batcher.path_mut(
                            col,
                            w,
                            215,
                            LineCap::Butt,
                            LineJoin::Round,
                            false,
                        );
                        for line in lines {
                            for seg in line.windows(2) {
                                let (wx0, wy0) = rt.coord.tile_point_to_world(layer.extent, seg[0]);
                                let (wx1, wy1) = rt.coord.tile_point_to_world(layer.extent, seg[1]);
                                let (lon0, lat0) = world_to_lon_lat(wx0, wy0);
                                let (lon1, lat1) = world_to_lon_lat(wx1, wy1);
                                let v0 =
                                    globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon0, lat0));
                                let v1 =
                                    globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon1, lat1));
                                append_globe_seg(path, &globe, v0, v1, rx, ry);
                            }
                        }
                    }
                }
            }
            if let Some(layer) = rt.tile.layer("transportation") {
                for feat in &layer.features {
                    let Some(style) = road_style(feat, viewport.zoom, theme) else {
                        continue;
                    };
                    if style.rank < 8 {
                        continue;
                    }
                    if let crate::mvt::Geometry::LineStrings(lines) = &feat.geometry {
                        let path = line_batcher.path_mut(
                            style.fill_color,
                            1.4,
                            220,
                            LineCap::Butt,
                            LineJoin::Round,
                            false,
                        );
                        for line in lines {
                            for seg in line.windows(2) {
                                let (wx0, wy0) = rt.coord.tile_point_to_world(layer.extent, seg[0]);
                                let (wx1, wy1) = rt.coord.tile_point_to_world(layer.extent, seg[1]);
                                let (lon0, lat0) = world_to_lon_lat(wx0, wy0);
                                let (lon1, lat1) = world_to_lon_lat(wx1, wy1);
                                let v0 =
                                    globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon0, lat0));
                                let v1 =
                                    globe.world_sphere_to_view(lon_lat_to_unit_sphere(lon1, lat1));
                                append_globe_seg(path, &globe, v0, v1, rx, ry);
                            }
                        }
                    }
                }
            }
        }
        line_batcher.flush_into(&mut ground_ops);

        if show_grid {
            let mut grid_path = Path::new();
            for rt in basemap_resolved {
                let view_pts = tile_ring_to_globe_view(&globe, rt.coord, 4096, &tile_quad_ring);
                for i in 0..view_pts.len() {
                    append_globe_seg(
                        &mut grid_path,
                        &globe,
                        view_pts[i],
                        view_pts[(i + 1) % view_pts.len()],
                        rx,
                        ry,
                    );
                }
            }
            if !grid_path.commands().is_empty() {
                ground_ops.push(CachedDrawOp::StrokePath {
                    path: grid_path,
                    color: p.grid_line,
                    width: Fixed::ONE,
                    opa: 120,
                    cap: LineCap::Butt,
                    join: LineJoin::Miter,
                    dashed: false,
                });
            }
        }

        let mut pending = Vec::new();
        let mut seen = HashSet::new();
        let project_world_fn = |wx: f64, wy: f64| globe.project_world(wx, wy);
        for rt in basemap_resolved {
            collect_resolved_tile_labels(
                &mut pending,
                &mut seen,
                rt,
                &project_world_fn,
                viewport.zoom,
                theme,
                has_cjk,
                globe.width,
                globe.height,
            );
        }
        labels = compile_collision_avoided_labels(pending, font_14, font_12, rx, ry);
    }

    // Crisp rim highlight around the globe limb.
    let r = clamp_screen_coord(globe.radius_px);
    let d = clamp_screen_coord(globe.radius_px * 2.0);
    post_label_ops.push(CachedDrawOp::BorderRect {
        area: Rect::new(
            clamp_screen_coord(cx - globe.radius_px),
            clamp_screen_coord(cy - globe.radius_px),
            d,
            d,
        ),
        color: p.globe_atmo_inner,
        width: Fixed::from_int(2),
        radius: r,
        opa: 170,
    });

    CompiledScene {
        key,
        ground_ops,
        overlay_2d_polys: Vec::new(),
        overlay_2d_lines: Vec::new(),
        overlay_2d_points: Vec::new(),
        building_ops: Vec::new(),
        projected_buildings: Vec::new(),
        building_hit_index: BuildingHitIndex::default(),
        label_halo_color: p.label_halo,
        labels,
        post_label_ops,
    }
}

fn replay_ops(
    paint: &mut mirui::prelude::draw::PaintCtx<'_>,
    ops: &[CachedDrawOp],
    transform: mirui::types::Transform,
    clip: Rect,
) {
    let dash_pattern = [Fixed::from_int(5), Fixed::from_int(4)];
    for op in ops {
        match op {
            CachedDrawOp::FillRect {
                area,
                color,
                radius,
                opa,
            } => {
                paint.draw_clipped(
                    &DrawCommand::Fill {
                        area: *area,
                        transform,
                        quad: None,
                        color: *color,
                        radius: *radius,
                        opa: *opa,
                    },
                    clip,
                );
            }
            CachedDrawOp::FillQuad {
                area,
                quad,
                color,
                opa,
            } => {
                paint.draw_clipped(
                    &DrawCommand::Fill {
                        area: *area,
                        transform,
                        quad: Some(*quad),
                        color: *color,
                        radius: Fixed::ZERO,
                        opa: *opa,
                    },
                    clip,
                );
            }
            CachedDrawOp::BorderRect {
                area,
                color,
                width,
                radius,
                opa,
            } => {
                paint.draw_clipped(
                    &DrawCommand::Border {
                        area: *area,
                        transform,
                        quad: None,
                        color: *color,
                        width: *width,
                        radius: *radius,
                        opa: *opa,
                    },
                    clip,
                );
            }
            CachedDrawOp::FillPath { path, color, opa } => {
                let solid = Paint::Color((*color).into());
                paint.draw_clipped(
                    &DrawCommand::FillPath {
                        path,
                        transform,
                        paint: &solid,
                        opa: *opa,
                        fill_rule: FillRule::NonZero,
                    },
                    clip,
                );
            }
            CachedDrawOp::StrokePath {
                path,
                color,
                width,
                opa,
                cap,
                join,
                dashed,
            } => {
                let solid = Paint::Color((*color).into());
                let dash: &[Fixed] = if *dashed { &dash_pattern } else { &[] };
                paint.draw_clipped(
                    &DrawCommand::StrokePath {
                        path,
                        transform,
                        paint: &solid,
                        width: *width,
                        opa: *opa,
                        line_cap: *cap,
                        line_join: *join,
                        miter_limit: Fixed::from_int(4),
                        dash,
                    },
                    clip,
                );
            }
            CachedDrawOp::BlitQuad { quad, image } => {
                if let Some(tex) = image.as_mirui_texture() {
                    paint.draw_clipped(
                        &DrawCommand::Blit {
                            pos: quad[0],
                            size: Point::new(
                                Fixed::from_int(i32::from(image.width)),
                                Fixed::from_int(i32::from(image.height)),
                            ),
                            transform,
                            quad: Some(*quad),
                            texture: &tex,
                            opa: 255,
                            radius: Fixed::ZERO,
                            composite: CompositeMode::SourceOver,
                        },
                        clip,
                    );
                }
            }
        }
    }
}

/// Replay the static base layers of a [`CompiledScene`] (sky, raster, batched ground,
/// batched 3D buildings, labels, and post-label overlays) suitable for GPU `OffscreenRender` caching.
#[allow(clippy::too_many_arguments)]
pub fn replay_base_scene(
    paint: &mut mirui::prelude::draw::PaintCtx<'_>,
    scene: &CompiledScene,
    font_14: &Font,
    font_12: &Font,
    transform: mirui::types::Transform,
    clip: Rect,
) {
    // 1. Ground ops (sky, raster, batched polygons, waterways, boundaries, batched roads).
    replay_ops(paint, &scene.ground_ops, transform, clip);

    // 2. Horizon fog + batched 3D buildings.
    replay_ops(paint, &scene.building_ops, transform, clip);

    // 3. Pre-shaped collision-avoided labels.
    for label in &scene.labels {
        paint.draw_clipped(
            &DrawCommand::Fill {
                area: label.pill,
                transform,
                quad: None,
                color: scene.label_halo_color,
                radius: Fixed::from_int(4),
                opa: scene.label_halo_color.a,
            },
            clip,
        );
        let font = if label.use_font_14 { font_14 } else { font_12 };
        paint.draw_clipped(
            &DrawCommand::GlyphRun {
                pos: label.pos,
                transform,
                glyphs: &label.glyphs,
                font,
                color: label.color,
                opa: 255,
            },
            clip,
        );
    }

    // 4. Post-label foreground ops (tile grid, globe rim border).
    replay_ops(paint, &scene.post_label_ops, transform, clip);
}

/// Replay ONLY the interactive highlight overlay (2D Hangzhou features + hovered/selected 3D building(s)).
/// Runs cheaply on hover/selection changes while the cached GPU `MapBaseCanvas` texture stays untouched!
#[allow(clippy::too_many_arguments)]
pub fn replay_highlight_overlay(
    paint: &mut mirui::prelude::draw::PaintCtx<'_>,
    scene: &CompiledScene,
    rect: Rect,
    highlight: Option<&HitFeature>,
    transform: mirui::types::Transform,
    clip: Rect,
) {
    let rx = f64::from(rect.x.to_f32());
    let ry = f64::from(rect.y.to_f32());

    // 1. Cached 2D Hangzhou overlay features with zero-rebuild hover/selection highlight.
    if !scene.overlay_2d_polys.is_empty()
        || !scene.overlay_2d_lines.is_empty()
        || !scene.overlay_2d_points.is_empty()
    {
        let stroke_w = Fixed::from_int(STROKE_WIDTH_PX);
        for &highlight_pass in &[false, true] {
            if highlight_pass && highlight.is_none() {
                continue;
            }
            let base_color = if highlight_pass {
                AMAP_2D_HIGHLIGHT_RED
            } else {
                AMAP_2D_BLUE
            };
            let fill_paint = Paint::Color(base_color.into());

            for poly in &scene.overlay_2d_polys {
                if poly.id.matches_highlight(highlight) != highlight_pass {
                    continue;
                }
                paint.draw_clipped(
                    &DrawCommand::FillPath {
                        path: &poly.path,
                        transform,
                        paint: &fill_paint,
                        opa: AMAP_2D_FILL_ALPHA,
                        fill_rule: FillRule::NonZero,
                    },
                    clip,
                );
                paint.draw_clipped(
                    &DrawCommand::StrokePath {
                        path: &poly.path,
                        transform,
                        paint: &fill_paint,
                        width: stroke_w,
                        opa: 255,
                        line_cap: LineCap::Butt,
                        line_join: LineJoin::Bevel,
                        miter_limit: Fixed::from_int(4),
                        dash: &[],
                    },
                    clip,
                );
            }

            for line in &scene.overlay_2d_lines {
                if line.id.matches_highlight(highlight) != highlight_pass {
                    continue;
                }
                paint.draw_clipped(
                    &DrawCommand::StrokePath {
                        path: &line.path,
                        transform,
                        paint: &fill_paint,
                        width: stroke_w,
                        opa: 255,
                        line_cap: LineCap::Butt,
                        line_join: LineJoin::Bevel,
                        miter_limit: Fixed::from_int(4),
                        dash: &[],
                    },
                    clip,
                );
            }

            for pt in &scene.overlay_2d_points {
                if pt.id.matches_highlight(highlight) != highlight_pass {
                    continue;
                }
                paint.draw_clipped(
                    &DrawCommand::Fill {
                        area: pt.area,
                        transform,
                        quad: None,
                        color: base_color,
                        radius: pt.radius,
                        opa: 255,
                    },
                    clip,
                );
                paint.draw_clipped(
                    &DrawCommand::Border {
                        area: pt.area,
                        transform,
                        quad: None,
                        color: AMAP_2D_POINT_BORDER,
                        width: stroke_w,
                        radius: pt.radius,
                        opa: 255,
                    },
                    clip,
                );
            }
        }
    }

    // 2. Dynamic 3D building highlight overlay ONLY for matching hovered/selected building(s).
    if let Some(hit) = highlight {
        if !scene.projected_buildings.is_empty() {
            let mut hi_ops = Vec::new();
            let mut hi_roof_polys = PolyBatcher::new();
            let mut hi_outlines = LineBatcher::new();
            for bldg in &scene.projected_buildings {
                if !bldg.matches_highlight(hit) {
                    continue;
                }
                let wall_opa = if bldg.meta.is_amap_overlay {
                    AMAP_POLY_SIDE_ALPHA
                } else {
                    245
                };
                let roof_opa = if bldg.meta.is_amap_overlay {
                    AMAP_POLY_TOP_ALPHA
                } else {
                    245
                };
                let outline_col = if bldg.meta.is_amap_overlay {
                    Color::rgb(255, 224, 224)
                } else {
                    AMAP_POLY_HI_SIDE_COLOR
                };

                for wall in &bldg.walls {
                    if let Some((area, quad)) = try_make_safe_quad(&wall.screen_poly, rx, ry) {
                        hi_ops.push(CachedDrawOp::FillQuad {
                            area,
                            quad,
                            color: AMAP_POLY_HI_SIDE_COLOR,
                            opa: wall_opa,
                        });
                    } else {
                        hi_roof_polys.add_polygon(
                            &wall.screen_poly,
                            &[],
                            rx,
                            ry,
                            AMAP_POLY_HI_SIDE_COLOR,
                            wall_opa,
                        );
                    }
                }
                hi_roof_polys.flush_into(&mut hi_ops);

                for roof in &bldg.roofs {
                    hi_roof_polys.add_polygon(
                        &roof.exterior,
                        &roof.holes,
                        rx,
                        ry,
                        AMAP_POLY_HI_TOP_COLOR,
                        roof_opa,
                    );
                    let out_p = hi_outlines.path_mut(
                        outline_col,
                        1.2,
                        230,
                        LineCap::Butt,
                        LineJoin::Bevel,
                        false,
                    );
                    append_poly_with_holes(out_p, &roof.exterior, &roof.holes, rx, ry);
                }
                hi_roof_polys.flush_into(&mut hi_ops);
                hi_outlines.flush_into(&mut hi_ops);
            }
            if !hi_ops.is_empty() {
                replay_ops(paint, &hi_ops, transform, clip);
            }
        }
    }
}

/// Replay a complete [`CompiledScene`] including its highlight overlay in a single pass.
#[allow(clippy::too_many_arguments)]
pub fn replay_compiled_scene(
    paint: &mut mirui::prelude::draw::PaintCtx<'_>,
    scene: &CompiledScene,
    rect: Rect,
    highlight: Option<&HitFeature>,
    font_14: &Font,
    font_12: &Font,
    transform: mirui::types::Transform,
    clip: Rect,
) {
    replay_base_scene(paint, scene, font_14, font_12, transform, clip);
    replay_highlight_overlay(paint, scene, rect, highlight, transform, clip);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_batcher_merges_same_style_polygons_and_lines_into_single_paths() {
        let mut poly_batcher = PolyBatcher::new();
        let red = Color::rgb(200, 40, 40);
        let blue = Color::rgb(40, 80, 220);

        for i in 0..25 {
            let x = f64::from(i * 10);
            let sq = vec![(x, 0.0), (x + 8.0, 0.0), (x + 8.0, 8.0), (x, 8.0)];
            poly_batcher.add_polygon(&sq, &[], 0.0, 0.0, red, 255);
        }
        for i in 0..15 {
            let x = f64::from(i * 10);
            let sq = vec![(x, 20.0), (x + 8.0, 20.0), (x + 8.0, 28.0), (x, 28.0)];
            poly_batcher.add_polygon(&sq, &[], 0.0, 0.0, blue, 255);
        }
        let mut ops = Vec::new();
        poly_batcher.flush_into(&mut ops);
        assert_eq!(
            ops.len(),
            2,
            "40 polygons across 2 styles must merge into exactly 2 batched FillPath ops"
        );

        let mut line_batcher = LineBatcher::new();
        for i in 0..30 {
            let p = line_batcher.path_mut(red, 2.0, 255, LineCap::Round, LineJoin::Round, false);
            let y = Fixed::from_int(i * 4);
            p.move_to(Point::new(Fixed::ZERO, y));
            p.line_to(Point::new(Fixed::from_int(100), y));
        }
        let mut line_ops = Vec::new();
        line_batcher.flush_into(&mut line_ops);
        assert_eq!(
            line_ops.len(),
            1,
            "30 lines sharing one style must merge into exactly 1 batched StrokePath op"
        );
    }
}
