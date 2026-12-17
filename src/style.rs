//! Cartographic Light & Dark themes, OpenMapTiles layer styling, road hierarchy,
//! AMap 3D Polyhedron & GeoHUB styling, and label selection helpers.

use mirui::types::Color;

use crate::mvt::Feature;

/// Visual theme for the basemap, 3D buildings, sky, and UI overlays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MapTheme {
    #[default]
    Light,
    Dark,
}

impl MapTheme {
    pub fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// Complete color palette for a cartographic theme.
#[derive(Clone, Copy, Debug)]
pub struct ThemePalette {
    pub land_bg: Color,
    pub sky_top: Color,
    pub sky_mid: Color,
    pub sky_horizon: Color,
    pub fog_color: Color,
    pub space_bg: Color,
    pub globe_ocean_center: Color,
    pub globe_ocean_mid: Color,
    pub globe_ocean_limb: Color,
    pub globe_atmo_inner: Color,
    pub globe_atmo_outer: Color,
    pub globe_graticule: Color,
    pub water_fill: Color,
    pub water_stroke: Color,
    pub waterway_stroke: Color,
    pub park_fill: Color,
    pub grass_fill: Color,
    pub wood_fill: Color,
    pub wetland_fill: Color,
    pub farmland_fill: Color,
    pub sand_fill: Color,
    pub ice_fill: Color,
    pub landuse_residential: Color,
    pub landuse_commercial: Color,
    pub landuse_industrial: Color,
    pub landuse_cemetery: Color,
    pub landuse_stadium: Color,
    pub landuse_other: Color,
    pub aeroway_apron: Color,
    pub aeroway_runway: Color,
    pub aeroway_taxiway: Color,
    pub boundary_country: Color,
    pub boundary_state: Color,
    pub boundary_admin: Color,
    pub building_roof: Color,
    pub building_wall: Color,
    pub building_outline: Color,
    pub label_place: Color,
    pub label_road: Color,
    pub label_water: Color,
    pub label_poi: Color,
    pub label_halo: Color,
    pub grid_line: Color,
    pub hud_bg: Color,
    pub hud_border: Color,
    pub hud_text: Color,
    pub hud_muted: Color,
}

pub const LIGHT_PALETTE: ThemePalette = ThemePalette {
    land_bg: Color::rgb(242, 239, 233),
    sky_top: Color::rgb(112, 166, 224),
    sky_mid: Color::rgb(176, 210, 240),
    sky_horizon: Color::rgb(228, 237, 245),
    fog_color: Color::rgb(225, 234, 244),
    space_bg: Color::rgb(10, 16, 30),
    globe_ocean_center: Color::rgb(58, 128, 198),
    globe_ocean_mid: Color::rgb(35, 92, 158),
    globe_ocean_limb: Color::rgb(18, 52, 102),
    globe_atmo_inner: Color::rgba(110, 185, 255, 95),
    globe_atmo_outer: Color::rgba(70, 145, 235, 40),
    globe_graticule: Color::rgba(190, 220, 250, 70),
    water_fill: Color::rgb(154, 206, 242),
    water_stroke: Color::rgb(122, 182, 224),
    waterway_stroke: Color::rgb(138, 196, 236),
    park_fill: Color::rgb(198, 232, 182),
    grass_fill: Color::rgb(212, 236, 192),
    wood_fill: Color::rgb(182, 220, 164),
    wetland_fill: Color::rgb(184, 218, 206),
    farmland_fill: Color::rgb(236, 234, 206),
    sand_fill: Color::rgb(244, 234, 202),
    ice_fill: Color::rgb(238, 246, 252),
    landuse_residential: Color::rgb(233, 229, 222),
    landuse_commercial: Color::rgb(240, 222, 222),
    landuse_industrial: Color::rgb(226, 222, 230),
    landuse_cemetery: Color::rgb(208, 222, 204),
    landuse_stadium: Color::rgb(202, 232, 198),
    landuse_other: Color::rgb(234, 230, 224),
    aeroway_apron: Color::rgb(218, 214, 222),
    aeroway_runway: Color::rgb(186, 186, 196),
    aeroway_taxiway: Color::rgb(206, 206, 214),
    boundary_country: Color::rgb(138, 118, 152),
    boundary_state: Color::rgb(164, 152, 174),
    boundary_admin: Color::rgb(186, 180, 194),
    building_roof: Color::rgb(224, 218, 210),
    building_wall: Color::rgb(194, 186, 176),
    building_outline: Color::rgb(166, 158, 148),
    label_place: Color::rgb(34, 42, 56),
    label_road: Color::rgb(68, 76, 88),
    label_water: Color::rgb(36, 98, 152),
    label_poi: Color::rgb(78, 86, 100),
    label_halo: Color::rgba(255, 255, 255, 215),
    grid_line: Color::rgb(100, 116, 139),
    hud_bg: Color::rgba(248, 250, 252, 232),
    hud_border: Color::rgba(59, 130, 246, 170),
    hud_text: Color::rgb(15, 23, 42),
    hud_muted: Color::rgb(71, 85, 105),
};

pub const DARK_PALETTE: ThemePalette = ThemePalette {
    land_bg: Color::rgb(15, 23, 42),
    sky_top: Color::rgb(8, 14, 30),
    sky_mid: Color::rgb(18, 30, 56),
    sky_horizon: Color::rgb(34, 48, 74),
    fog_color: Color::rgb(30, 42, 66),
    space_bg: Color::rgb(5, 9, 18),
    globe_ocean_center: Color::rgb(22, 54, 96),
    globe_ocean_mid: Color::rgb(14, 36, 68),
    globe_ocean_limb: Color::rgb(8, 20, 42),
    globe_atmo_inner: Color::rgba(72, 145, 255, 90),
    globe_atmo_outer: Color::rgba(40, 100, 220, 38),
    globe_graticule: Color::rgba(110, 150, 205, 65),
    water_fill: Color::rgb(14, 38, 66),
    water_stroke: Color::rgb(24, 58, 96),
    waterway_stroke: Color::rgb(22, 62, 102),
    park_fill: Color::rgb(24, 52, 42),
    grass_fill: Color::rgb(26, 48, 40),
    wood_fill: Color::rgb(20, 46, 38),
    wetland_fill: Color::rgb(22, 46, 50),
    farmland_fill: Color::rgb(30, 38, 36),
    sand_fill: Color::rgb(46, 44, 38),
    ice_fill: Color::rgb(54, 68, 86),
    landuse_residential: Color::rgb(26, 33, 47),
    landuse_commercial: Color::rgb(38, 32, 48),
    landuse_industrial: Color::rgb(34, 36, 48),
    landuse_cemetery: Color::rgb(28, 44, 40),
    landuse_stadium: Color::rgb(26, 52, 46),
    landuse_other: Color::rgb(28, 35, 49),
    aeroway_apron: Color::rgb(36, 42, 58),
    aeroway_runway: Color::rgb(62, 70, 88),
    aeroway_taxiway: Color::rgb(48, 56, 72),
    boundary_country: Color::rgb(120, 104, 154),
    boundary_state: Color::rgb(86, 82, 112),
    boundary_admin: Color::rgb(66, 70, 92),
    building_roof: Color::rgb(56, 70, 96),
    building_wall: Color::rgb(38, 50, 74),
    building_outline: Color::rgb(78, 96, 128),
    label_place: Color::rgb(232, 240, 252),
    label_road: Color::rgb(188, 202, 224),
    label_water: Color::rgb(118, 184, 242),
    label_poi: Color::rgb(168, 184, 208),
    label_halo: Color::rgba(12, 18, 30, 220),
    grid_line: Color::rgb(148, 163, 184),
    hud_bg: Color::rgba(15, 23, 42, 224),
    hud_border: Color::rgba(62, 110, 255, 165),
    hud_text: Color::rgb(241, 245, 249),
    hud_muted: Color::rgb(148, 163, 184),
};

// AMap 3D Polyhedron styling (Wangjing 3D demo spec).
pub const AMAP_POLY_TOP_COLOR: Color = Color::rgb(123, 175, 249);
pub const AMAP_POLY_TOP_ALPHA: u8 = 230; // ~0.9
pub const AMAP_POLY_SIDE_COLOR: Color = Color::rgb(6, 66, 238);
pub const AMAP_POLY_SIDE_ALPHA: u8 = 230; // ~0.9
pub const AMAP_POLY_HI_TOP_COLOR: Color = Color::rgb(248, 184, 184);
pub const AMAP_POLY_HI_SIDE_COLOR: Color = Color::rgb(247, 108, 99);

// AMap 2D GeoHUB styling (Hangzhou spec).
pub const AMAP_2D_BLUE: Color = Color::rgb(62, 110, 255); // #3E6EFF
pub const AMAP_2D_HIGHLIGHT_RED: Color = Color::rgb(252, 62, 62); // #FC3E3E
pub const AMAP_2D_POINT_BORDER: Color = Color::rgb(255, 255, 255);
pub const AMAP_2D_FILL_ALPHA: u8 = 77; // ~0.3

pub fn palette(theme: MapTheme) -> &'static ThemePalette {
    match theme {
        MapTheme::Light => &LIGHT_PALETTE,
        MapTheme::Dark => &DARK_PALETTE,
    }
}

/// Fill color for `landcover` layer features.
pub fn landcover_color(feature: &Feature, theme: MapTheme) -> Color {
    let p = palette(theme);
    match feature.prop_str("class").unwrap_or("") {
        "wood" | "forest" => p.wood_fill,
        "grass" | "meadow" | "scrub" => p.grass_fill,
        "wetland" => p.wetland_fill,
        "farmland" | "crop" => p.farmland_fill,
        "sand" | "beach" => p.sand_fill,
        "ice" | "glacier" => p.ice_fill,
        _ => p.grass_fill,
    }
}

/// Fill color for `landuse` layer features.
pub fn landuse_color(feature: &Feature, theme: MapTheme) -> Color {
    let p = palette(theme);
    match feature.prop_str("class").unwrap_or("") {
        "residential" | "suburb" | "neighbourhood" => p.landuse_residential,
        "commercial" | "retail" => p.landuse_commercial,
        "industrial" | "railway" | "quarry" => p.landuse_industrial,
        "cemetery" => p.landuse_cemetery,
        "stadium" | "pitch" | "playground" | "park" | "recreation_ground" => p.landuse_stadium,
        _ => p.landuse_other,
    }
}

/// Fill color for `aeroway` polygon features.
pub fn aeroway_color(feature: &Feature, theme: MapTheme) -> Color {
    let p = palette(theme);
    match feature.prop_str("class").unwrap_or("") {
        "runway" => p.aeroway_runway,
        "taxiway" => p.aeroway_taxiway,
        _ => p.aeroway_apron,
    }
}

/// Stroke styling for `transportation` roads.
#[derive(Clone, Copy, Debug)]
pub struct RoadStyle {
    pub casing_color: Color,
    pub fill_color: Color,
    pub casing_width: f32,
    pub fill_width: f32,
    pub rank: u8,
    pub is_tunnel: bool,
    pub is_bridge: bool,
    pub layer_order: i32,
    pub dashed: bool,
}

/// Compute zoom-scaled road styling for OpenMapTiles `transportation` features.
/// Returns `None` if the road class should be filtered out at the current zoom for crisp LOD.
pub fn road_style(feature: &Feature, zoom: f64, theme: MapTheme) -> Option<RoadStyle> {
    let class = feature.prop_str("class").unwrap_or("");
    let brunnel = feature.prop_str("brunnel").unwrap_or("");
    let is_tunnel = brunnel == "tunnel";
    let is_bridge = brunnel == "bridge";
    let layer_order = feature.prop_i64("layer").unwrap_or(0).clamp(-5, 5) as i32;

    // LOD zoom filtering so zoomed-out maps stay clean & fast on WGPU.
    let min_zoom = match class {
        "motorway" => 4.0,
        "trunk" => 5.5,
        "primary" => 7.0,
        "secondary" => 9.0,
        "tertiary" => 10.5,
        "rail" | "transit" => 10.0,
        "minor" => 12.2,
        "service" | "track" => 13.5,
        "path" => 14.0,
        _ => 13.0,
    };
    if zoom < min_zoom {
        return None;
    }

    let z_factor = ((zoom - 10.0).max(-3.0) * 0.35 + 1.0).clamp(0.45, 3.0) as f32;
    let light = theme == MapTheme::Light;

    let (fill_color, casing_color, base_w, rank, dashed) = match class {
        "motorway" => (
            if light {
                Color::rgb(245, 166, 66)
            } else {
                Color::rgb(218, 128, 52)
            },
            if light {
                Color::rgb(206, 122, 36)
            } else {
                Color::rgb(122, 68, 26)
            },
            4.2,
            9,
            false,
        ),
        "trunk" => (
            if light {
                Color::rgb(250, 198, 96)
            } else {
                Color::rgb(196, 146, 62)
            },
            if light {
                Color::rgb(214, 152, 56)
            } else {
                Color::rgb(112, 82, 34)
            },
            3.5,
            8,
            false,
        ),
        "primary" => (
            if light {
                Color::rgb(254, 226, 134)
            } else {
                Color::rgb(168, 144, 78)
            },
            if light {
                Color::rgb(216, 184, 88)
            } else {
                Color::rgb(96, 82, 46)
            },
            3.0,
            7,
            false,
        ),
        "secondary" => (
            if light {
                Color::rgb(255, 246, 186)
            } else {
                Color::rgb(114, 122, 142)
            },
            if light {
                Color::rgb(214, 202, 144)
            } else {
                Color::rgb(68, 76, 94)
            },
            2.4,
            6,
            false,
        ),
        "tertiary" => (
            if light {
                Color::rgb(255, 255, 255)
            } else {
                Color::rgb(92, 102, 124)
            },
            if light {
                Color::rgb(212, 208, 200)
            } else {
                Color::rgb(54, 62, 80)
            },
            2.0,
            5,
            false,
        ),
        "minor" => (
            if light {
                Color::rgb(254, 254, 254)
            } else {
                Color::rgb(74, 84, 104)
            },
            if light {
                Color::rgb(216, 212, 206)
            } else {
                Color::rgb(46, 54, 70)
            },
            1.5,
            4,
            false,
        ),
        "service" => (
            if light {
                Color::rgb(248, 248, 246)
            } else {
                Color::rgb(62, 70, 88)
            },
            if light {
                Color::rgb(218, 214, 208)
            } else {
                Color::rgb(42, 48, 64)
            },
            1.1,
            3,
            false,
        ),
        "rail" | "transit" => (
            if light {
                Color::rgb(138, 146, 158)
            } else {
                Color::rgb(112, 126, 152)
            },
            if light {
                Color::rgb(235, 236, 240)
            } else {
                Color::rgb(32, 38, 52)
            },
            1.3,
            2,
            true,
        ),
        "path" | "track" => (
            if light {
                Color::rgb(196, 178, 152)
            } else {
                Color::rgb(96, 92, 88)
            },
            if light {
                Color::rgb(232, 224, 210)
            } else {
                Color::rgb(40, 44, 56)
            },
            0.9,
            1,
            true,
        ),
        _ => return None,
    };

    let fill_width = (base_w * z_factor).clamp(0.8, 14.0);
    let casing_width = fill_width + if is_bridge { 2.4 } else { 1.6 };

    Some(RoadStyle {
        casing_color,
        fill_color,
        casing_width,
        fill_width,
        rank,
        is_tunnel,
        is_bridge,
        layer_order,
        dashed,
    })
}

/// Stroke width and color for `boundary` layer features.
pub fn boundary_style(feature: &Feature, zoom: f64, theme: MapTheme) -> Option<(Color, f32, bool)> {
    if feature.prop_i64("maritime").unwrap_or(0) == 1 {
        return None;
    }
    let admin = feature.prop_i64("admin_level").unwrap_or(6);
    let p = palette(theme);
    match admin {
        2 => Some((
            p.boundary_country,
            (1.4 + (zoom * 0.08) as f32).min(2.6),
            false,
        )),
        3 | 4 if zoom >= 3.5 => Some((p.boundary_state, 1.3, true)),
        5 | 6 if zoom >= 8.5 => Some((p.boundary_admin, 1.0, true)),
        _ => None,
    }
}

/// Extract the best display name for a feature given whether CJK glyphs are available.
/// Prefers `name:zh` -> `name` -> `name:en` when CJK is loaded; otherwise falls back safely to ASCII/`name:en`.
pub fn pick_feature_label(feature: &Feature, has_cjk: bool) -> Option<String> {
    if has_cjk {
        for key in ["name:zh", "name:zh-Hans", "name", "name:en", "name_en"] {
            if let Some(s) = feature
                .prop_str(key)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_string());
            }
        }
        None
    } else {
        for key in ["name:en", "name_en", "name:latin", "name"] {
            if let Some(s) = feature
                .prop_str(key)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if s.is_ascii() {
                    return Some(s.to_string());
                }
            }
        }
        None
    }
}

/// Extract building top and base heights in meters from an OpenFreeMap `building` feature.
pub fn basemap_building_heights(feature: &Feature) -> (f64, f64) {
    let height = feature
        .prop_f64("render_height")
        .or_else(|| feature.prop_f64("height"))
        .filter(|h| h.is_finite() && *h > 0.5)
        .unwrap_or(12.0)
        .clamp(2.5, 700.0);
    let min_height = feature
        .prop_f64("render_min_height")
        .or_else(|| feature.prop_f64("min_height"))
        .filter(|h| h.is_finite() && *h >= 0.0)
        .unwrap_or(0.0)
        .min(height - 0.5)
        .max(0.0);
    (min_height, height)
}

/// Extract building height in meters from an AMap 3D Polyhedron feature (`h` property).
pub fn amap_polyhedron_height(feature: &Feature) -> Option<f64> {
    feature
        .prop_f64("h")
        .or_else(|| feature.prop_f64("height"))
        .filter(|h| h.is_finite() && *h > 0.5)
        .map(|h| h.clamp(1.0, 800.0))
}

/// Modulate an RGB color by a scalar directional lighting factor (`0.35..=1.25`).
#[inline]
pub fn shade_color(color: Color, factor: f64) -> Color {
    let f = factor.clamp(0.3, 1.3);
    Color::rgba(
        (f64::from(color.r) * f).round().clamp(0.0, 255.0) as u8,
        (f64::from(color.g) * f).round().clamp(0.0, 255.0) as u8,
        (f64::from(color.b) * f).round().clamp(0.0, 255.0) as u8,
        color.a,
    )
}

/// Blend `color` toward `fog` by `t in [0, 1]`.
#[inline]
pub fn blend_fog(color: Color, fog: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color::rgba(
        (f64::from(color.r) * inv + f64::from(fog.r) * t).round() as u8,
        (f64::from(color.g) * inv + f64::from(fog.g) * t).round() as u8,
        (f64::from(color.b) * inv + f64::from(fog.b) * t).round() as u8,
        color.a,
    )
}
