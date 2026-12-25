//! Reads the vertices and triangles of meshes.

use std::fmt::Write;

use glam::{Vec2, Vec3, Vec4};
use half::f16;
use ripper_io::{Bytes, Result, UnityVersion, Value, bail};

use crate::game::{AssetId, Game};
use crate::texture::streamed_data;

/// The bones which move a vertex, and how much each of them does.
pub type Weights = ([u16; 4], [f32; 4]);

/// A mesh in the coordinate system of Unity: X to the right, Y up, Z forward. Lists of values which the mesh does not have are empty.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub name: String,
    pub positions: Vec<Vec3>,
    pub normals: Vec<Vec3>,
    pub tangents: Vec<Vec4>,
    pub colors: Vec<Vec4>,
    pub uvs: [Vec<Vec2>; 2],
    pub weights: Vec<Weights>,
    pub parts: Vec<MeshPart>,
    /// The matrices which move vertices into the space of the bones, by columns.
    pub bind_poses: Vec<[f32; 16]>,
}

/// The triangles which use the same material.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshPart {
    pub topology: Topology,
    pub indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Topology {
    #[default]
    Triangles,
    Lines,
    Points,
}

impl Mesh {
    pub fn triangle_count(&self) -> usize {
        self.parts.iter().filter(|p| p.topology == Topology::Triangles).map(|p| p.indices.len() / 3).sum()
    }

    /// The smallest and the largest coordinates.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        self.positions.iter().fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(min, max), &p| (min.min(p), max.max(p)))
    }

    /// Normals which are the same for all triangles at a vertex, for meshes without normals.
    pub fn computed_normals(&self) -> Vec<Vec3> {
        let mut normals = vec![Vec3::ZERO; self.positions.len()];
        for part in self.parts.iter().filter(|p| p.topology == Topology::Triangles) {
            for triangle in part.indices.as_chunks::<3>().0 {
                let [Some(a), Some(b), Some(c)] = [0, 1, 2].map(|i| self.positions.get(triangle[i] as usize).copied()) else { continue };
                let normal = (b - a).cross(c - a);
                triangle.iter().for_each(|&i| normals[i as usize] += normal);
            }
        }
        normals.into_iter().map(|n| n.normalize_or(Vec3::Y)).collect()
    }
}

/// The mesh as an OBJ file. Its axis to the right has the other direction, so the triangles are turned around too.
pub fn to_obj(mesh: &Mesh) -> String {
    let mut text = format!("o {}\n", mesh.name.replace(char::is_whitespace, "_"));
    let count = mesh.positions.len();
    let (has_uvs, has_normals) = (mesh.uvs[0].len() == count, mesh.normals.len() == count);
    for p in &mesh.positions {
        let _ = writeln!(text, "v {} {} {}", -p.x, p.y, p.z);
    }
    for uv in mesh.uvs[0].iter().filter(|_| has_uvs) {
        let _ = writeln!(text, "vt {} {}", uv.x, uv.y);
    }
    for n in mesh.normals.iter().filter(|_| has_normals) {
        let _ = writeln!(text, "vn {} {} {}", -n.x, n.y, n.z);
    }
    let corner = |index: u32| {
        let i = index + 1;
        match (has_uvs, has_normals) {
            (true, true) => format!("{i}/{i}/{i}"),
            (true, false) => format!("{i}/{i}"),
            (false, true) => format!("{i}//{i}"),
            (false, false) => i.to_string(),
        }
    };
    for (number, part) in mesh.parts.iter().enumerate() {
        let (size, keyword) = match part.topology {
            Topology::Triangles => (3, "f"),
            Topology::Lines => (2, "l"),
            Topology::Points => (1, "p"),
        };
        let _ = writeln!(text, "g part_{number}");
        for face in part.indices.chunks_exact(size).filter(|face| face.iter().all(|&i| (i as usize) < count)) {
            let corners: Vec<String> =
                face.iter().rev().map(|&index| if size == 3 { corner(index) } else { (index + 1).to_string() }).collect();
            let _ = writeln!(text, "{keyword} {}", corners.join(" "));
        }
    }
    text
}

/// Reads a mesh. Its data can be in the asset, compressed, or in a separate resource file.
pub fn read_mesh(game: &Game, id: AssetId) -> Result<Mesh> {
    let value = game.read(id)?;
    let vertices = streamed_data(game, &value, "m_VertexData.m_DataSize")?;
    decode_mesh(&value, &vertices, game.version_of(id), game.file(id).content.big_endian)
}

fn decode_mesh(value: &Value, vertices: &Bytes, version: UnityVersion, big_endian: bool) -> Result<Mesh> {
    if big_endian {
        bail!("meshes of consoles with another byte order are not supported");
    }
    let mut mesh = Mesh { name: value.str("m_Name").to_owned(), ..Mesh::default() };
    let compressed = value.at("m_CompressedMesh");
    let mut index_data = value.at("m_IndexBuffer").as_bytes().cloned().unwrap_or_default();
    let mut wide_indices = value.int("m_IndexFormat") == 1 && value.get("m_IndexFormat").is_some();
    if value.int("m_MeshCompression") > 0 && compressed.int("m_Vertices.m_NumItems") > 0 {
        read_compressed(compressed, &mut mesh, version);
        let triangles = unpack_integers(compressed.at("m_Triangles"));
        if !triangles.is_empty() {
            index_data = triangles.iter().flat_map(|i| i.to_le_bytes()).collect::<Vec<u8>>().into();
            wide_indices = true;
        }
    } else {
        read_vertex_data(value.at("m_VertexData"), vertices, &mut mesh, version)?;
    }
    if mesh.weights.is_empty() {
        mesh.weights = value.at("m_Skin").items().iter().map(read_weights).collect();
    }
    let matrix = |pose: &Value| {
        let mut result = [0.0; 16];
        for (index, number) in result.iter_mut().enumerate() {
            *number = pose.float(&format!("e{}{}", index % 4, index / 4));
        }
        result
    };
    mesh.bind_poses = value.at("m_BindPose").items().iter().map(matrix).collect();
    let count = mesh.positions.len() as u32;
    let size = if wide_indices { 4 } else { 2 };
    for part in value.at("m_SubMeshes").items() {
        let first = part.int("firstByte") as usize / 2 * size / if wide_indices && value.int("m_IndexFormat") == 1 { 2 } else { 1 };
        let bytes = part.int("indexCount") as usize * size;
        let Some(data) = index_data.get(first..first.saturating_add(bytes)) else { bail!("the triangles are outside of the mesh") };
        let base = part.int("baseVertex") as i32;
        let read = |bytes: &[u8]| {
            if wide_indices {
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            } else {
                u16::from_le_bytes([bytes[0], bytes[1]]).into()
            }
        };
        let raw: Vec<u32> = data.chunks_exact(size).map(|bytes| read(bytes).wrapping_add_signed(base)).collect();
        // Before version 4, the numbers of this field had other meanings.
        let topology = if version >= UnityVersion::new(4, 0, 0) { part.int("topology") } else { part.int("isTriStrip") };
        let part = convert_topology(topology, raw);
        if part.indices.iter().any(|&index| index >= count) {
            bail!("a triangle uses a vertex which does not exist");
        }
        mesh.parts.push(part);
    }
    Ok(mesh)
}

fn convert_topology(topology: i64, raw: Vec<u32>) -> MeshPart {
    let (topology, indices) = match topology {
        1 => {
            let strip = raw.windows(3).enumerate().filter(|(_, t)| t[0] != t[1] && t[1] != t[2] && t[0] != t[2]);
            (Topology::Triangles, strip.flat_map(|(i, t)| if i % 2 == 0 { [t[0], t[1], t[2]] } else { [t[1], t[0], t[2]] }).collect())
        }
        2 => (Topology::Triangles, raw.as_chunks::<4>().0.iter().flat_map(|q| [q[0], q[1], q[2], q[0], q[2], q[3]]).collect()),
        3 => (Topology::Lines, raw),
        4 => (Topology::Lines, raw.windows(2).flatten().copied().collect()),
        5 => (Topology::Points, raw),
        _ => (Topology::Triangles, raw),
    };
    MeshPart { topology, indices }
}

fn read_weights(value: &Value) -> Weights {
    let list = |name: &str, first: &str| -> [f32; 4] {
        let field = value.at(name);
        std::array::from_fn(|i| {
            if field.items().is_empty() {
                value.float(&format!("{first}[{i}]"))
            } else {
                field.items().get(i).and_then(Value::as_f32).unwrap_or_default()
            }
        })
    };
    (list("boneIndex", "boneIndex").map(|i| i as u16), list("weight", "weight"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VertexFormat {
    Float,
    Half,
    UNorm8,
    SNorm8,
    UNorm16,
    SNorm16,
    UInt8,
    SInt8,
    UInt16,
    SInt16,
    UInt32,
    SInt32,
}

impl VertexFormat {
    fn new(number: i64, version: UnityVersion) -> Option<Self> {
        use VertexFormat::*;
        let new = [Float, Half, UNorm8, SNorm8, UNorm16, SNorm16, UInt8, SInt8, UInt16, SInt16, UInt32, SInt32];
        let middle = [Float, Half, UNorm8, UNorm8, SNorm8, UNorm16, SNorm16, UInt8, SInt8, UInt16, SInt16, UInt32, SInt32];
        let old = [Float, Half, UNorm8, UNorm8, UInt32];
        let index = usize::try_from(number).ok()?;
        if version >= UnityVersion::first(2019, 1) {
            new.get(index).copied()
        } else if version >= UnityVersion::first(2017, 1) {
            middle.get(index).copied()
        } else {
            old.get(index).copied()
        }
    }

    fn size(self) -> usize {
        use VertexFormat::*;
        match self {
            UNorm8 | SNorm8 | UInt8 | SInt8 => 1,
            Half | UNorm16 | SNorm16 | UInt16 | SInt16 => 2,
            Float | UInt32 | SInt32 => 4,
        }
    }

    fn read(self, data: &[u8]) -> f32 {
        use VertexFormat::*;
        let two = || [data[0], data[1]];
        let four = || [data[0], data[1], data[2], data[3]];
        match self {
            Float => f32::from_le_bytes(four()),
            Half => f16::from_le_bytes(two()).to_f32(),
            UNorm8 => f32::from(data[0]) / 255.0,
            SNorm8 => (f32::from(data[0] as i8) / 127.0).max(-1.0),
            UNorm16 => f32::from(u16::from_le_bytes(two())) / 65535.0,
            SNorm16 => (f32::from(i16::from_le_bytes(two())) / 32767.0).max(-1.0),
            UInt8 => data[0].into(),
            SInt8 => (data[0] as i8).into(),
            UInt16 => u16::from_le_bytes(two()).into(),
            SInt16 => i16::from_le_bytes(two()).into(),
            UInt32 => u32::from_le_bytes(four()) as f32,
            SInt32 => i32::from_le_bytes(four()) as f32,
        }
    }
}

struct Channel {
    stream: usize,
    offset: usize,
    format: VertexFormat,
    dimension: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Semantic {
    Position,
    Normal,
    Tangent,
    Color,
    Uv(usize),
    BlendWeight,
    BlendIndices,
}

fn semantic(index: usize, version: UnityVersion) -> Option<Semantic> {
    use Semantic::*;
    if version >= UnityVersion::first(2018, 1) {
        [Position, Normal, Tangent, Color, Uv(0), Uv(1), Uv(2), Uv(3), Uv(4), Uv(5), Uv(6), Uv(7), BlendWeight, BlendIndices]
            .get(index)
            .copied()
    } else if version >= UnityVersion::first(5, 0) {
        [Position, Normal, Color, Uv(0), Uv(1), Uv(2), Uv(3), Tangent].get(index).copied()
    } else {
        [Position, Normal, Color, Uv(0), Uv(1), Tangent].get(index).copied()
    }
}

fn read_vertex_data(value: &Value, data: &[u8], mesh: &mut Mesh, version: UnityVersion) -> Result<()> {
    let count = value.int("m_VertexCount") as usize;
    if count == 0 {
        return Ok(());
    }
    let mut channels = Vec::new();
    for (index, channel) in value.at("m_Channels").items().iter().enumerate() {
        // The upper bits are only for the engine.
        let dimension = channel.int("dimension") as usize & 15;
        if dimension == 0 {
            continue;
        }
        let Some(format) = VertexFormat::new(channel.int("format"), version) else { bail!("unknown format of vertices") };
        // Old versions store a color as one number.
        let (format, dimension) = if format == VertexFormat::UNorm8 && dimension == 1 { (format, 4) } else { (format, dimension) };
        channels.push((
            semantic(index, version),
            Channel { stream: channel.int("stream") as usize, offset: channel.int("offset") as usize, format, dimension },
        ));
    }
    if channels.is_empty() {
        bail!("the vertices have no description");
    }
    let stream_count = channels.iter().map(|(_, c)| c.stream).max().unwrap_or(0) + 1;
    if stream_count > 8 {
        bail!("the description of the vertices is wrong");
    }
    let mut streams = Vec::new();
    let mut start = 0;
    for stream in 0..stream_count {
        let stride: usize = channels
            .iter()
            .filter(|(_, c)| c.stream == stream)
            .map(|(_, c)| (c.offset + c.format.size() * c.dimension).next_multiple_of(4))
            .max()
            .unwrap_or(0);
        streams.push((start, stride));
        start = (start + stride * count).next_multiple_of(16);
    }
    for (semantic, channel) in channels {
        let (start, stride) = streams[channel.stream];
        let size = channel.format.size();
        let first = start + channel.offset;
        if first + stride * (count - 1) + size * channel.dimension > data.len() {
            bail!("the mesh has fewer vertices than it should");
        }
        let vertex = |i: usize| {
            let at = first + i * stride;
            let mut result = Vec4::ZERO;
            for part in 0..channel.dimension.min(4) {
                result[part] = channel.format.read(&data[at + part * size..]);
            }
            result
        };
        let vertices = (0..count).map(vertex);
        match semantic {
            Some(Semantic::Position) => mesh.positions = vertices.map(Vec4::truncate).collect(),
            Some(Semantic::Normal) => mesh.normals = vertices.map(Vec4::truncate).collect(),
            Some(Semantic::Tangent) => mesh.tangents = vertices.collect(),
            Some(Semantic::Color) => mesh.colors = vertices.collect(),
            Some(Semantic::Uv(set @ 0..=1)) => mesh.uvs[set] = vertices.map(|v| v.truncate().truncate()).collect(),
            Some(Semantic::BlendWeight) => {
                mesh.weights.resize(count, Weights::default());
                mesh.weights.iter_mut().zip(vertices).for_each(|(w, v)| w.1 = v.to_array());
            }
            Some(Semantic::BlendIndices) => {
                let has_weights = !mesh.weights.is_empty();
                mesh.weights.resize(count, Weights::default());
                for (weights, vertex) in mesh.weights.iter_mut().zip(vertices) {
                    weights.0 = vertex.to_array().map(|i| i as u16);
                    if !has_weights {
                        weights.1 = [1.0, 0.0, 0.0, 0.0];
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn unpack_integers(value: &Value) -> Vec<u32> {
    let count = value.int("m_NumItems") as usize;
    let bits = value.int("m_BitSize") as usize;
    let data = value.at("m_Data").as_bytes().cloned().unwrap_or_default();
    if bits == 0 || bits > 32 || count * bits > data.len() * 8 {
        return if bits == 0 { vec![0; count.min(1 << 24)] } else { Vec::new() };
    }
    (0..count)
        .map(|index| {
            let start = index * bits;
            let mut result = 0u64;
            for (i, &byte) in data[start / 8..(start + bits).div_ceil(8)].iter().enumerate() {
                result |= u64::from(byte) << (i * 8);
            }
            (result >> (start % 8)) as u32 & ((1u64 << bits) - 1) as u32
        })
        .collect()
}

fn unpack_floats(value: &Value) -> Vec<f32> {
    let bits = value.int("m_BitSize");
    let (start, range) = (value.float("m_Start"), value.float("m_Range"));
    let maximum = ((1u64 << bits.clamp(0, 32)) - 1).max(1) as f32;
    unpack_integers(value).into_iter().map(|i| start + i as f32 / maximum * range).collect()
}

fn read_compressed(value: &Value, mesh: &mut Mesh, version: UnityVersion) {
    let vectors = |numbers: &[f32]| -> Vec<Vec3> { numbers.as_chunks::<3>().0.iter().map(|&v| Vec3::from(v)).collect() };
    mesh.positions = vectors(&unpack_floats(value.at("m_Vertices")));
    let count = mesh.positions.len();
    // Only two parts of a normal are stored. The third follows from the length, and its sign is stored separately.
    let units = |name: &str, signs: &[u32], step: usize| -> Vec<Vec3> {
        let numbers = unpack_floats(value.at(name));
        numbers
            .chunks_exact(2)
            .enumerate()
            .map(|(i, xy)| {
                let rest = 1.0 - xy[0] * xy[0] - xy[1] * xy[1];
                let vector =
                    if rest >= 0.0 { Vec3::new(xy[0], xy[1], rest.sqrt()) } else { Vec3::new(xy[0], xy[1], 0.0).normalize_or_zero() };
                if signs.get(i * step).is_some_and(|&s| s == 0) { vector * Vec3::new(1.0, 1.0, -1.0) } else { vector }
            })
            .collect()
    };
    mesh.normals = units("m_Normals", &unpack_integers(value.at("m_NormalSigns")), 1);
    let signs = unpack_integers(value.at("m_TangentSigns"));
    mesh.tangents = units("m_Tangents", &signs, 2)
        .into_iter()
        .enumerate()
        .map(|(i, t)| t.extend(if signs.get(i * 2 + 1).is_some_and(|&s| s > 0) { 1.0 } else { -1.0 }))
        .collect();
    let uvs = unpack_floats(value.at("m_UV"));
    let info = value.int("m_UVInfo") as u32;
    if info != 0 && version >= UnityVersion::first(5, 0) {
        let mut position = 0;
        for set in 0..8 {
            let bits = info >> (set * 4) & 15;
            if bits & 4 == 0 {
                continue;
            }
            let dimension = (bits & 3) as usize + 1;
            if let (Some(list), Some(numbers)) = (mesh.uvs.get_mut(set), uvs.get(position..position + count * dimension)) {
                *list = numbers.chunks_exact(dimension).map(|n| Vec2::new(n[0], n.get(1).copied().unwrap_or_default())).collect();
            }
            position += count * dimension;
        }
    } else {
        for (list, numbers) in mesh.uvs.iter_mut().zip(uvs.chunks_exact(count.max(1) * 2)) {
            *list = numbers.chunks_exact(2).map(Vec2::from_slice).collect();
        }
    }
    let colors = unpack_floats(value.at("m_FloatColors"));
    if colors.len() == count * 4 {
        mesh.colors = colors.chunks_exact(4).map(Vec4::from_slice).collect();
    }
    read_compressed_weights(value, mesh);
}

/// Weights are parts of 31. The last one of a vertex is left out if it follows from the others.
fn read_compressed_weights(value: &Value, mesh: &mut Mesh) {
    let weights = unpack_integers(value.at("m_Weights"));
    if weights.is_empty() {
        return;
    }
    let mut bones = unpack_integers(value.at("m_BoneIndices")).into_iter();
    let mut result = vec![Weights::default(); mesh.positions.len()];
    let (mut vertex, mut slot, mut sum) = (0, 0, 0);
    for weight in weights {
        if vertex >= result.len() {
            break;
        }
        result[vertex].0[slot] = bones.next().unwrap_or_default() as u16;
        result[vertex].1[slot] = weight as f32 / 31.0;
        slot += 1;
        sum += weight;
        if sum >= 31 {
            (vertex, slot, sum) = (vertex + 1, 0, 0);
        } else if slot == 3 {
            result[vertex].0[3] = bones.next().unwrap_or_default() as u16;
            result[vertex].1[3] = 31u32.saturating_sub(sum) as f32 / 31.0;
            (vertex, slot, sum) = (vertex + 1, 0, 0);
        }
    }
    mesh.weights = result;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_keep_the_direction_of_triangles() {
        assert_eq!(convert_topology(1, vec![0, 1, 2, 3]).indices, [0, 1, 2, 2, 1, 3]);
        assert_eq!(convert_topology(1, vec![0, 1, 1, 2]).indices, Vec::<u32>::new());
        assert_eq!(convert_topology(2, vec![0, 1, 2, 3]).indices, [0, 1, 2, 0, 2, 3]);
        assert_eq!(convert_topology(4, vec![0, 1, 2]), MeshPart { topology: Topology::Lines, indices: vec![0, 1, 1, 2] });
    }

    #[test]
    fn normals_are_computed_from_triangles() {
        let mesh = Mesh {
            positions: vec![Vec3::ZERO, Vec3::Y, Vec3::X],
            parts: vec![MeshPart { topology: Topology::Triangles, indices: vec![0, 1, 2] }],
            ..Mesh::default()
        };
        assert_eq!(mesh.computed_normals(), [Vec3::NEG_Z; 3]);
        assert_eq!(mesh.bounds(), (Vec3::ZERO, Vec3::new(1.0, 1.0, 0.0)));
    }

    #[test]
    fn models_have_the_other_direction_to_the_right() {
        let mesh = Mesh {
            name: "a b".to_owned(),
            positions: vec![Vec3::ZERO, Vec3::X, Vec3::Y],
            uvs: [vec![Vec2::ZERO, Vec2::X, Vec2::Y], Vec::new()],
            parts: vec![MeshPart { topology: Topology::Triangles, indices: vec![0, 1, 2, 0, 1, 9] }],
            ..Default::default()
        };
        let text = to_obj(&mesh);
        assert!(text.starts_with("o a_b\nv -0 0 0\nv -1 0 0\n") || text.starts_with("o a_b\nv 0 0 0\nv -1 0 0\n"), "{text}");
        // The second triangle has a point which does not exist.
        assert!(text.ends_with("g part_0\nf 3/3 2/2 1/1\n"), "{text}");
    }
}
