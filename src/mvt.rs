//! Hand-crafted Mapbox Vector Tile (MVT v2.1) decoder built directly on [`crate::protobuf`].

use core::fmt;
use std::io::Read;

use flate2::read::GzDecoder;

use crate::protobuf::{zigzag_decode_32, ProtobufError, ProtobufReader, WireType};

pub const DEFAULT_EXTENT: u32 = 4096;

const CMD_MOVE_TO: u32 = 1;
const CMD_LINE_TO: u32 = 2;
const CMD_CLOSE_PATH: u32 = 7;

#[derive(Clone, Debug, PartialEq)]
pub enum MvtError {
    Protobuf(ProtobufError),
    Gzip(String),
    InvalidGeometryCommand(u32),
    TruncatedGeometryStream,
    UnexpectedGeometryCommand { geom_type: GeomType, cmd_id: u32 },
}

impl fmt::Display for MvtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Protobuf(e) => write!(f, "protobuf decode error: {e}"),
            Self::Gzip(msg) => write!(f, "gzip decompression error: {msg}"),
            Self::InvalidGeometryCommand(cmd) => write!(f, "unknown MVT geometry command id {cmd}"),
            Self::TruncatedGeometryStream => write!(f, "truncated MVT geometry command stream"),
            Self::UnexpectedGeometryCommand { geom_type, cmd_id } => write!(
                f,
                "unexpected command id {cmd_id} for MVT geometry type {geom_type:?}"
            ),
        }
    }
}

impl std::error::Error for MvtError {}

impl From<ProtobufError> for MvtError {
    fn from(value: ProtobufError) -> Self {
        Self::Protobuf(value)
    }
}

/// Decoded Mapbox Vector Tile containing zero or more layers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tile {
    pub layers: Vec<Layer>,
}

impl Tile {
    pub fn total_features(&self) -> usize {
        self.layers.iter().map(|l| l.features.len()).sum()
    }

    pub fn layer(&self, name: &str) -> Option<&Layer> {
        self.layers.iter().find(|l| l.name == name)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub version: u32,
    pub name: String,
    pub features: Vec<Feature>,
    pub keys: Vec<String>,
    pub values: Vec<Value>,
    pub extent: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    String(String),
    Float(f32),
    Double(f64),
    Int(i64),
    Uint(u64),
    Sint(i64),
    Bool(bool),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(f64::from(*v)),
            Self::Double(v) => Some(*v),
            Self::Int(v) => Some(*v as f64),
            Self::Uint(v) => Some(*v as f64),
            Self::Sint(v) => Some(*v as f64),
            Self::String(s) => s.trim().parse::<f64>().ok(),
            Self::Bool(_) => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) | Self::Sint(v) => Some(*v),
            Self::Uint(v) => i64::try_from(*v).ok(),
            Self::Float(v) => Some(*v as i64),
            Self::Double(v) => Some(*v as i64),
            Self::String(s) => s.trim().parse::<i64>().ok(),
            Self::Bool(_) => None,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(s) => write!(f, "{s}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Double(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Uint(v) => write!(f, "{v}"),
            Self::Sint(v) => write!(f, "{v}"),
            Self::Bool(v) => write!(f, "{v}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GeomType {
    #[default]
    Unknown = 0,
    Point = 1,
    LineString = 2,
    Polygon = 3,
}

impl GeomType {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Point,
            2 => Self::LineString,
            3 => Self::Polygon,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Point => "Point",
            Self::LineString => "LineString",
            Self::Polygon => "Polygon",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TilePoint {
    pub x: i32,
    pub y: i32,
}

impl TilePoint {
    #[inline]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileBBox {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
}

impl TileBBox {
    fn from_points<'a>(pts: impl Iterator<Item = &'a TilePoint>) -> Option<Self> {
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut any = false;
        for pt in pts {
            any = true;
            min_x = min_x.min(pt.x);
            min_y = min_y.min(pt.y);
            max_x = max_x.max(pt.x);
            max_y = max_y.max(pt.y);
        }
        any.then_some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }
}

/// A single exterior ring (normalized clockwise in MVT y-down space) and its interior holes
/// (normalized counter-clockwise in MVT y-down space).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolygonPart {
    pub exterior: Vec<TilePoint>,
    pub holes: Vec<Vec<TilePoint>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Geometry {
    Unknown,
    Points(Vec<TilePoint>),
    LineStrings(Vec<Vec<TilePoint>>),
    Polygons(Vec<PolygonPart>),
}

impl Geometry {
    pub fn bbox(&self) -> Option<TileBBox> {
        match self {
            Self::Unknown => None,
            Self::Points(pts) => TileBBox::from_points(pts.iter()),
            Self::LineStrings(lines) => {
                TileBBox::from_points(lines.iter().flat_map(|line| line.iter()))
            }
            Self::Polygons(parts) => TileBBox::from_points(
                parts
                    .iter()
                    .flat_map(|part| part.exterior.iter().chain(part.holes.iter().flatten())),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Feature {
    pub id: Option<u64>,
    pub tags: Vec<(String, Value)>,
    pub geom_type: GeomType,
    pub geometry: Geometry,
    pub bbox: Option<TileBBox>,
}

impl Feature {
    /// Look up a property value by key.
    pub fn prop(&self, key: &str) -> Option<&Value> {
        self.tags.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Look up a string property value by key.
    pub fn prop_str(&self, key: &str) -> Option<&str> {
        self.prop(key).and_then(Value::as_str)
    }

    /// Look up a numeric `f64` property value by key.
    pub fn prop_f64(&self, key: &str) -> Option<f64> {
        self.prop(key).and_then(Value::as_f64)
    }

    /// Look up an integer `i64` property value by key.
    pub fn prop_i64(&self, key: &str) -> Option<i64> {
        self.prop(key).and_then(Value::as_i64)
    }

    /// Returns the stringified `gid` property if present.
    pub fn gid(&self) -> Option<String> {
        self.prop("gid").map(ToString::to_string)
    }

    /// Returns the canonical highlight grouping key: `gid` property when present,
    /// otherwise the feature's numeric `id`.
    pub fn highlight_key(&self) -> Option<String> {
        if let Some(gid) = self.gid() {
            return Some(format!("gid:{gid}"));
        }
        self.id.map(|id| format!("id:{id}"))
    }
}

struct RawFeature {
    id: Option<u64>,
    tag_indices: Vec<u32>,
    geom_type: GeomType,
    raw_geometry: Vec<u32>,
}

/// Decode an MVT v2.1 tile from raw protobuf bytes or gzip-compressed bytes (`0x1f 0x8b`).
pub fn decode_tile(bytes: &[u8]) -> Result<Tile, MvtError> {
    if bytes.is_empty() {
        return Ok(Tile::default());
    }

    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut decoder = GzDecoder::new(bytes);
        let mut decompressed = Vec::new();
        decoder
            .read_to_end(&mut decompressed)
            .map_err(|e| MvtError::Gzip(e.to_string()))?;
        return decode_tile_raw(&decompressed);
    }

    decode_tile_raw(bytes)
}

fn decode_tile_raw(bytes: &[u8]) -> Result<Tile, MvtError> {
    let mut reader = ProtobufReader::new(bytes);
    let mut layers = Vec::new();

    while let Some((field, wire)) = reader.read_tag()? {
        match (field, wire) {
            (3, WireType::LengthDelimited) => {
                let layer_bytes = reader.read_bytes()?;
                layers.push(decode_layer(layer_bytes)?);
            }
            _ => reader.skip_field(wire)?,
        }
    }

    Ok(Tile { layers })
}

fn decode_layer(bytes: &[u8]) -> Result<Layer, MvtError> {
    let mut reader = ProtobufReader::new(bytes);
    let mut version: u32 = 1;
    let mut name = String::new();
    let mut raw_features = Vec::new();
    let mut keys = Vec::new();
    let mut values = Vec::new();
    let mut extent: u32 = DEFAULT_EXTENT;

    while let Some((field, wire)) = reader.read_tag()? {
        match (field, wire) {
            (15, WireType::Varint) => version = reader.read_uint32()?,
            (1, WireType::LengthDelimited) => name = reader.read_string()?.to_string(),
            (2, WireType::LengthDelimited) => {
                let feat_bytes = reader.read_bytes()?;
                raw_features.push(decode_raw_feature(feat_bytes)?);
            }
            (3, WireType::LengthDelimited) => keys.push(reader.read_string()?.to_string()),
            (4, WireType::LengthDelimited) => {
                let val_bytes = reader.read_bytes()?;
                if let Some(val) = decode_value(val_bytes)? {
                    values.push(val);
                } else {
                    values.push(Value::String(String::new()));
                }
            }
            (5, WireType::Varint) => extent = reader.read_uint32()?,
            _ => reader.skip_field(wire)?,
        }
    }

    let extent = if extent == 0 { DEFAULT_EXTENT } else { extent };
    let mut features = Vec::with_capacity(raw_features.len());
    for raw in raw_features {
        let mut tags = Vec::with_capacity(raw.tag_indices.len() / 2);
        for &[k_idx, v_idx] in raw.tag_indices.as_chunks::<2>().0 {
            let k_idx = k_idx as usize;
            let v_idx = v_idx as usize;
            if let (Some(k), Some(v)) = (keys.get(k_idx), values.get(v_idx)) {
                tags.push((k.clone(), v.clone()));
            }
        }
        let geometry = decode_geometry(raw.geom_type, &raw.raw_geometry)?;
        let bbox = geometry.bbox();
        features.push(Feature {
            id: raw.id,
            tags,
            geom_type: raw.geom_type,
            geometry,
            bbox,
        });
    }

    Ok(Layer {
        version,
        name,
        features,
        keys,
        values,
        extent,
    })
}

fn decode_raw_feature(bytes: &[u8]) -> Result<RawFeature, MvtError> {
    let mut reader = ProtobufReader::new(bytes);
    let mut id = None;
    let mut tag_indices = Vec::new();
    let mut geom_type = GeomType::Unknown;
    let mut raw_geometry = Vec::new();

    while let Some((field, wire)) = reader.read_tag()? {
        match (field, wire) {
            (1, WireType::Varint) => id = Some(reader.read_varint()?),
            (2, _) => reader.read_packed_or_single_uint32(wire, &mut tag_indices)?,
            (3, WireType::Varint) => geom_type = GeomType::from_u32(reader.read_uint32()?),
            (4, _) => reader.read_packed_or_single_uint32(wire, &mut raw_geometry)?,
            _ => reader.skip_field(wire)?,
        }
    }

    Ok(RawFeature {
        id,
        tag_indices,
        geom_type,
        raw_geometry,
    })
}

fn decode_value(bytes: &[u8]) -> Result<Option<Value>, MvtError> {
    let mut reader = ProtobufReader::new(bytes);
    let mut out = None;

    while let Some((field, wire)) = reader.read_tag()? {
        match (field, wire) {
            (1, WireType::LengthDelimited) => {
                out = Some(Value::String(reader.read_string()?.to_string()));
            }
            (2, WireType::Fixed32) => out = Some(Value::Float(reader.read_float()?)),
            (3, WireType::Fixed64) => out = Some(Value::Double(reader.read_double()?)),
            (4, WireType::Varint) => out = Some(Value::Int(reader.read_int64()?)),
            (5, WireType::Varint) => out = Some(Value::Uint(reader.read_varint()?)),
            (6, WireType::Varint) => out = Some(Value::Sint(reader.read_sint64()?)),
            (7, WireType::Varint) => out = Some(Value::Bool(reader.read_bool()?)),
            _ => reader.skip_field(wire)?,
        }
    }

    Ok(out)
}

/// Twice the signed shoelace area of a closed ring in MVT y-down tile coordinates.
///
/// In MVT v2.1 (origin top-left, +X right, +Y down):
/// - Positive area (`> 0`): clockwise (exterior ring)
/// - Negative area (`< 0`): counter-clockwise (interior hole ring)
pub fn ring_signed_double_area(ring: &[TilePoint]) -> i64 {
    if ring.len() < 3 {
        return 0;
    }
    let mut area: i64 = 0;
    let n = ring.len();
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        area += i64::from(a.x) * i64::from(b.y) - i64::from(b.x) * i64::from(a.y);
    }
    area
}

/// Decode an MVT v2.1 geometry command stream into structured geometry.
pub fn decode_geometry(geom_type: GeomType, cmds: &[u32]) -> Result<Geometry, MvtError> {
    match geom_type {
        GeomType::Unknown => Ok(Geometry::Unknown),
        GeomType::Point => decode_points(cmds),
        GeomType::LineString => decode_linestrings(cmds),
        GeomType::Polygon => decode_polygons(cmds),
    }
}

fn decode_points(cmds: &[u32]) -> Result<Geometry, MvtError> {
    let mut points = Vec::new();
    let mut i = 0;
    let mut cx: i64 = 0;
    let mut cy: i64 = 0;

    while i < cmds.len() {
        let cmd_int = cmds[i];
        i += 1;
        let cmd_id = cmd_int & 0x7;
        let count = (cmd_int >> 3) as usize;
        if cmd_id != CMD_MOVE_TO {
            return Err(MvtError::UnexpectedGeometryCommand {
                geom_type: GeomType::Point,
                cmd_id,
            });
        }
        if i + count * 2 > cmds.len() {
            return Err(MvtError::TruncatedGeometryStream);
        }
        for _ in 0..count {
            let dx = i64::from(zigzag_decode_32(cmds[i]));
            let dy = i64::from(zigzag_decode_32(cmds[i + 1]));
            i += 2;
            cx += dx;
            cy += dy;
            points.push(TilePoint::new(cx as i32, cy as i32));
        }
    }

    Ok(Geometry::Points(points))
}

fn decode_linestrings(cmds: &[u32]) -> Result<Geometry, MvtError> {
    let mut lines: Vec<Vec<TilePoint>> = Vec::new();
    let mut current: Vec<TilePoint> = Vec::new();
    let mut i = 0;
    let mut cx: i64 = 0;
    let mut cy: i64 = 0;

    while i < cmds.len() {
        let cmd_int = cmds[i];
        i += 1;
        let cmd_id = cmd_int & 0x7;
        let count = (cmd_int >> 3) as usize;
        match cmd_id {
            CMD_MOVE_TO => {
                if i + count * 2 > cmds.len() {
                    return Err(MvtError::TruncatedGeometryStream);
                }
                for _ in 0..count {
                    if current.len() >= 2 {
                        lines.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                    let dx = i64::from(zigzag_decode_32(cmds[i]));
                    let dy = i64::from(zigzag_decode_32(cmds[i + 1]));
                    i += 2;
                    cx += dx;
                    cy += dy;
                    current.push(TilePoint::new(cx as i32, cy as i32));
                }
            }
            CMD_LINE_TO => {
                if i + count * 2 > cmds.len() {
                    return Err(MvtError::TruncatedGeometryStream);
                }
                for _ in 0..count {
                    let dx = i64::from(zigzag_decode_32(cmds[i]));
                    let dy = i64::from(zigzag_decode_32(cmds[i + 1]));
                    i += 2;
                    cx += dx;
                    cy += dy;
                    current.push(TilePoint::new(cx as i32, cy as i32));
                }
            }
            CMD_CLOSE_PATH => {
                // Non-standard for LineString, tolerate gracefully if encountered.
                if let Some(&first) = current.first() {
                    if current.last() != Some(&first) {
                        current.push(first);
                    }
                }
            }
            other => return Err(MvtError::InvalidGeometryCommand(other)),
        }
    }

    if current.len() >= 2 {
        lines.push(current);
    }

    Ok(Geometry::LineStrings(lines))
}

fn decode_polygons(cmds: &[u32]) -> Result<Geometry, MvtError> {
    let mut raw_rings: Vec<Vec<TilePoint>> = Vec::new();
    let mut current: Vec<TilePoint> = Vec::new();
    let mut i = 0;
    let mut cx: i64 = 0;
    let mut cy: i64 = 0;

    while i < cmds.len() {
        let cmd_int = cmds[i];
        i += 1;
        let cmd_id = cmd_int & 0x7;
        let count = (cmd_int >> 3) as usize;
        match cmd_id {
            CMD_MOVE_TO => {
                if i + count * 2 > cmds.len() {
                    return Err(MvtError::TruncatedGeometryStream);
                }
                for _ in 0..count {
                    if current.len() >= 3 {
                        raw_rings.push(std::mem::take(&mut current));
                    } else {
                        current.clear();
                    }
                    let dx = i64::from(zigzag_decode_32(cmds[i]));
                    let dy = i64::from(zigzag_decode_32(cmds[i + 1]));
                    i += 2;
                    cx += dx;
                    cy += dy;
                    current.push(TilePoint::new(cx as i32, cy as i32));
                }
            }
            CMD_LINE_TO => {
                if i + count * 2 > cmds.len() {
                    return Err(MvtError::TruncatedGeometryStream);
                }
                for _ in 0..count {
                    let dx = i64::from(zigzag_decode_32(cmds[i]));
                    let dy = i64::from(zigzag_decode_32(cmds[i + 1]));
                    i += 2;
                    cx += dx;
                    cy += dy;
                    current.push(TilePoint::new(cx as i32, cy as i32));
                }
            }
            CMD_CLOSE_PATH => {
                // ClosePath consumes no parameters; finalize ring if valid.
                if current.len() >= 3 {
                    // Remove trailing duplicate of start vertex if present so area/winding is clean.
                    if current.len() > 3 && current.first() == current.last() {
                        current.pop();
                    }
                    raw_rings.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
            other => return Err(MvtError::InvalidGeometryCommand(other)),
        }
    }

    if current.len() >= 3 {
        if current.len() > 3 && current.first() == current.last() {
            current.pop();
        }
        raw_rings.push(current);
    }

    let mut parts: Vec<PolygonPart> = Vec::new();
    for mut ring in raw_rings {
        let area = ring_signed_double_area(&ring);
        if area == 0 {
            continue;
        }
        if area > 0 {
            // MVT v2.1 exterior ring (clockwise in y-down space).
            parts.push(PolygonPart {
                exterior: ring,
                holes: Vec::new(),
            });
        } else if let Some(last) = parts.last_mut() {
            // MVT v2.1 interior hole ring (counter-clockwise in y-down space).
            last.holes.push(ring);
        } else {
            // Non-standard reversed winding before any exterior ring: flip to CW exterior.
            ring.reverse();
            parts.push(PolygonPart {
                exterior: ring,
                holes: Vec::new(),
            });
        }
    }

    Ok(Geometry::Polygons(parts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn cmd(id: u32, count: u32) -> u32 {
        (id & 0x7) | (count << 3)
    }

    fn zz(v: i32) -> u32 {
        ((v << 1) ^ (v >> 31)) as u32
    }

    fn encode_varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn push_ld(field: u32, data: &[u8], out: &mut Vec<u8>) {
        encode_varint((u64::from(field) << 3) | 2, out);
        encode_varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn push_varint_field(field: u32, val: u64, out: &mut Vec<u8>) {
        encode_varint(u64::from(field) << 3, out);
        encode_varint(val, out);
    }

    fn push_packed_u32(field: u32, vals: &[u32], out: &mut Vec<u8>) {
        let mut packed = Vec::new();
        for &v in vals {
            encode_varint(u64::from(v), &mut packed);
        }
        push_ld(field, &packed, out);
    }

    #[test]
    fn decode_point_and_multipoint() {
        // MVT v2.1 spec example: MultiPoint (5, 7), (3, 2)
        // MoveTo(2), (5, 7), (-2, -5)
        let cmds = [cmd(1, 2), zz(5), zz(7), zz(-2), zz(-5)];
        let geom = decode_geometry(GeomType::Point, &cmds).unwrap();
        assert_eq!(
            geom,
            Geometry::Points(vec![TilePoint::new(5, 7), TilePoint::new(3, 2)])
        );
    }

    #[test]
    fn decode_multilinestring_with_delta_cursor() {
        // MVT v2.1 spec example: MultiLineString
        // Line 1: (2, 2) -> (2, 10) -> (10, 10)
        // Line 2: (1, 1) -> (3, 5)
        let cmds = [
            cmd(1, 1),
            zz(2),
            zz(2),
            cmd(2, 2),
            zz(0),
            zz(8),
            zz(8),
            zz(0),
            cmd(1, 1),
            zz(-9),
            zz(-9),
            cmd(2, 1),
            zz(2),
            zz(4),
        ];
        let geom = decode_geometry(GeomType::LineString, &cmds).unwrap();
        assert_eq!(
            geom,
            Geometry::LineStrings(vec![
                vec![
                    TilePoint::new(2, 2),
                    TilePoint::new(2, 10),
                    TilePoint::new(10, 10),
                ],
                vec![TilePoint::new(1, 1), TilePoint::new(3, 5)],
            ])
        );
    }

    #[test]
    fn decode_multipolygon_with_exterior_and_hole_winding() {
        // MVT v2.1 spec MultiPolygon example:
        // Polygon 1 exterior (CW in y-down): (0,0) -> (10,0) -> (10,10) -> (0,10)
        // Polygon 2 exterior (CW in y-down): (11,11) -> (20,11) -> (20,20) -> (11,20)
        // Polygon 2 hole (CCW in y-down):    (13,13) -> (13,17) -> (17,17) -> (17,13)
        let cmds = [
            // Poly 1 exterior
            cmd(1, 1),
            zz(0),
            zz(0),
            cmd(2, 3),
            zz(10),
            zz(0),
            zz(0),
            zz(10),
            zz(-10),
            zz(0),
            cmd(7, 1),
            // Poly 2 exterior (delta from last vertex (0,10) -> (11,11) = (+11,+1))
            cmd(1, 1),
            zz(11),
            zz(1),
            cmd(2, 3),
            zz(9),
            zz(0),
            zz(0),
            zz(9),
            zz(-9),
            zz(0),
            cmd(7, 1),
            // Poly 2 hole (delta from (11,20) -> (13,13) = (+2,-7))
            cmd(1, 1),
            zz(2),
            zz(-7),
            cmd(2, 3),
            zz(0),
            zz(4),
            zz(4),
            zz(0),
            zz(0),
            zz(-4),
            cmd(7, 1),
        ];

        let geom = decode_geometry(GeomType::Polygon, &cmds).unwrap();
        let Geometry::Polygons(parts) = geom else {
            panic!("expected Polygons");
        };
        assert_eq!(parts.len(), 2);
        assert!(ring_signed_double_area(&parts[0].exterior) > 0);
        assert!(parts[0].holes.is_empty());

        assert!(ring_signed_double_area(&parts[1].exterior) > 0);
        assert_eq!(parts[1].holes.len(), 1);
        assert!(ring_signed_double_area(&parts[1].holes[0]) < 0);
        assert_eq!(
            parts[1].holes[0],
            vec![
                TilePoint::new(13, 13),
                TilePoint::new(13, 17),
                TilePoint::new(17, 17),
                TilePoint::new(17, 13),
            ]
        );
    }

    #[test]
    fn decode_full_tile_raw_and_gzipped_with_all_value_types() {
        let mut feature_buf = Vec::new();
        push_varint_field(1, 42, &mut feature_buf); // id = 42
        push_packed_u32(
            2,
            &[0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6],
            &mut feature_buf,
        );
        push_varint_field(3, 1, &mut feature_buf); // Point
        push_packed_u32(4, &[cmd(1, 1), zz(100), zz(200)], &mut feature_buf);

        let mut layer_buf = Vec::new();
        push_varint_field(15, 2, &mut layer_buf); // version = 2
        push_ld(1, b"default", &mut layer_buf); // name
        push_ld(2, &feature_buf, &mut layer_buf); // feature
        for k in ["gid", "f", "d", "i", "u", "s", "b"] {
            push_ld(3, k.as_bytes(), &mut layer_buf);
        }

        // Value 0: string "hz-1"
        let mut v0 = Vec::new();
        push_ld(1, b"hz-1", &mut v0);
        push_ld(4, &v0, &mut layer_buf);

        // Value 1: float 1.5
        let mut v1 = Vec::new();
        encode_varint((2 << 3) | 5, &mut v1);
        v1.extend_from_slice(&1.5f32.to_le_bytes());
        push_ld(4, &v1, &mut layer_buf);

        // Value 2: double 2.75
        let mut v2 = Vec::new();
        encode_varint((3 << 3) | 1, &mut v2);
        v2.extend_from_slice(&2.75f64.to_le_bytes());
        push_ld(4, &v2, &mut layer_buf);

        // Value 3: int -7
        let mut v3 = Vec::new();
        push_varint_field(4, (-7i64) as u64, &mut v3);
        push_ld(4, &v3, &mut layer_buf);

        // Value 4: uint 99
        let mut v4 = Vec::new();
        push_varint_field(5, 99, &mut v4);
        push_ld(4, &v4, &mut layer_buf);

        // Value 5: sint -13 (zigzag = 25)
        let mut v5 = Vec::new();
        push_varint_field(6, 25, &mut v5);
        push_ld(4, &v5, &mut layer_buf);

        // Value 6: bool true
        let mut v6 = Vec::new();
        push_varint_field(7, 1, &mut v6);
        push_ld(4, &v6, &mut layer_buf);

        // Omit extent to verify default 4096.
        let mut tile_buf = Vec::new();
        push_ld(3, &layer_buf, &mut tile_buf);

        let raw_tile = decode_tile(&tile_buf).unwrap();
        assert_eq!(raw_tile.layers.len(), 1);
        let layer = &raw_tile.layers[0];
        assert_eq!(layer.version, 2);
        assert_eq!(layer.name, "default");
        assert_eq!(layer.extent, 4096);
        assert_eq!(layer.features.len(), 1);
        let feat = &layer.features[0];
        assert_eq!(feat.id, Some(42));
        assert_eq!(feat.gid().as_deref(), Some("hz-1"));
        assert_eq!(feat.highlight_key().as_deref(), Some("gid:hz-1"));
        assert_eq!(
            feat.tags,
            vec![
                ("gid".to_string(), Value::String("hz-1".to_string())),
                ("f".to_string(), Value::Float(1.5)),
                ("d".to_string(), Value::Double(2.75)),
                ("i".to_string(), Value::Int(-7)),
                ("u".to_string(), Value::Uint(99)),
                ("s".to_string(), Value::Sint(-13)),
                ("b".to_string(), Value::Bool(true)),
            ]
        );
        assert_eq!(
            feat.geometry,
            Geometry::Points(vec![TilePoint::new(100, 200)])
        );

        // Gzipped payload must decode identically.
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&tile_buf).unwrap();
        let gz_bytes = encoder.finish().unwrap();
        assert_eq!(&gz_bytes[..2], &[0x1f, 0x8b]);
        let gz_tile = decode_tile(&gz_bytes).unwrap();
        assert_eq!(gz_tile, raw_tile);
    }
}
