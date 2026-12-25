//! Reads the compiled programs of a shader. They are in one compressed part for each graphics system.

use ripper_io::{Bytes, Error, Reader, Result, UnityVersion, Value};

/// The programs of a shader for one graphics system
pub struct Blob {
    /// Offset, length and segment of each program
    entries: Vec<(usize, usize, usize)>,
    segments: Vec<Segment>,
}

/// A part of the programs, which is only unpacked when it is needed: large shaders have gigabytes of programs.
struct Segment {
    packed: Bytes,
    size: usize,
    unpacked: Option<Vec<u8>>,
}

impl Segment {
    fn data(&mut self) -> Result<&[u8]> {
        if self.unpacked.is_none() {
            let data = lz4_flex::block::decompress(&self.packed, self.size);
            self.unpacked = Some(data.map_err(|e| Error::new(format!("the programs cannot be unpacked: {e}")))?);
        }
        Ok(self.unpacked.as_deref().unwrap_or_default())
    }
}

/// The versions of the format in which something was added
const LOCAL_KEYWORDS: i32 = 201806140;
const ONE_KEYWORD_LIST: i32 = 202012090;
const TEMPORARY_REGISTERS: i32 = 201608170;
const STRUCTS: i32 = 201708220;
const TEXTURE_FLAGS: i32 = 201802150;

/// A compiled program
#[derive(Debug, Default)]
pub struct Program {
    pub kind: i32,
    pub keywords: Vec<String>,
    pub data: Vec<u8>,
    /// Which data of a mesh belongs to which input: the channel and the number of the input
    pub channels: Vec<(u32, u32)>,
}

/// The names and places of what a program uses
#[derive(Clone, Debug, Default)]
pub struct Parameters {
    /// Values which are in no buffer
    pub globals: Buffer,
    pub buffers: Vec<Buffer>,
    pub textures: Vec<Texture>,
    /// Names of constant buffers with their slots
    pub buffer_slots: Vec<(String, i32)>,
    /// Structured buffers with their slots
    pub structured: Vec<(String, i32)>,
    /// Buffers and textures which can be written, with their slots
    pub writable: Vec<(String, i32)>,
    /// Samplers which belong to no texture: their settings and slots
    pub samplers: Vec<(u32, i32)>,
}

#[derive(Clone, Debug, Default)]
pub struct Buffer {
    pub name: String,
    pub size: i32,
    pub fields: Vec<Field>,
}

/// A value in a constant buffer
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Field {
    pub name: String,
    /// 0 is float, 1 int, 2 bool, 3 half, 4 short and 5 uint.
    pub kind: i32,
    /// The rows of a matrix, or 1
    pub rows: i32,
    pub columns: i32,
    pub is_matrix: bool,
    /// The number of elements of an array, or 0
    pub count: i32,
    pub offset: i32,
    /// Fields of a structure, whose offsets are relative to it
    pub fields: Vec<Field>,
    /// The size of a structure
    pub size: i32,
}

#[derive(Clone, Debug)]
pub struct Texture {
    pub name: String,
    pub slot: i32,
    /// The slot of its sampler, or -1
    pub sampler: i32,
    /// 2 is 2D, 3 is 3D, 4 is a cube, 5 is an array and 6 is an array of cubes.
    pub dimension: u8,
    pub is_multisampled: bool,
}

/// The numbers which belong to one graphics system: one, or one for each segment
fn numbers(value: &Value, index: usize) -> Vec<usize> {
    match value.items().get(index) {
        Some(Value::Array(_, items)) => items.iter().filter_map(|v| usize::try_from(v.as_i64()?).ok()).collect(),
        Some(number) => number.as_i64().and_then(|n| usize::try_from(n).ok()).into_iter().collect(),
        None => Vec::new(),
    }
}

impl Blob {
    /// Unpacks the programs for the graphics system with the given place in `platforms`.
    pub fn read(shader: &Value, index: usize) -> Result<Blob> {
        let data = shader.path("compressedBlob").and_then(Value::as_bytes).ok_or_else(|| Error::new("the shader has no programs"))?;
        let [offsets, packed, sizes] = ["offsets", "compressedLengths", "decompressedLengths"].map(|name| numbers(shader.at(name), index));
        let mut segments = Vec::new();
        for ((offset, packed), size) in offsets.into_iter().zip(packed).zip(sizes) {
            let end = offset.checked_add(packed).filter(|&end| end <= data.len()).ok_or_else(|| Error::new("programs behind the end"))?;
            if size > 1 << 30 {
                return Err(Error::new("the programs are too large"));
            }
            segments.push(Segment { packed: data.slice(offset..end), size, unpacked: None });
        }
        let has_segments = matches!(shader.at("offsets").items().first(), Some(Value::Array(..)));
        let mut reader = Reader::little(segments.first_mut().ok_or_else(|| Error::new("the shader has no programs"))?.data()?);
        let count = reader.count(if has_segments { 12 } else { 8 })?;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let (offset, length) = (reader.u32()? as usize, reader.u32()? as usize);
            entries.push((offset, length, if has_segments { reader.u32()? as usize } else { 0 }));
        }
        Ok(Blob { entries, segments })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn entry(&mut self, index: usize) -> Result<Reader<'_>> {
        let &(offset, length, segment) = self.entries.get(index).ok_or_else(|| Error::new("the program does not exist"))?;
        // At most one other segment stays unpacked, besides the first one with the table.
        (1..self.segments.len()).filter(|&other| other != segment).for_each(|other| self.segments[other].unpacked = None);
        let segment = self.segments.get_mut(segment).ok_or_else(|| Error::new("the program is in no segment"))?;
        let data = offset.checked_add(length).and_then(|end| segment.data().ok()?.get(offset..end));
        Ok(Reader::little(data.ok_or_else(|| Error::new("the program is behind the end"))?))
    }

    /// A program and what it uses. Newer versions of Unity keep these in different entries.
    pub fn program(&mut self, index: usize, parameters: Option<usize>) -> Result<(Program, Parameters)> {
        let mut reader = self.entry(index)?;
        let version = reader.i32()?;
        let program = read_program(&mut reader, version)?;
        if let Some(parameters) = parameters {
            reader = self.entry(parameters)?;
            reader.i32()?;
        }
        let parameters = if reader.remaining() == 0 { Parameters::default() } else { read_parameters(&mut reader, version)? };
        if reader.remaining() != 0 {
            return Err(Error::new(format!("{} bytes after the parameters of a program", reader.remaining())));
        }
        Ok((program, parameters))
    }
}

fn string(reader: &mut Reader) -> Result<String> {
    let length = reader.count(1)?;
    let text = String::from_utf8_lossy(reader.bytes(length)?).into_owned();
    reader.align(4)?;
    Ok(text)
}

fn read_program(reader: &mut Reader, version: i32) -> Result<Program> {
    if !(201509030..203000000).contains(&version) {
        return Err(Error::new(format!("version {version} of the programs is not known")));
    }
    let kind = reader.i32()?;
    // The numbers of instructions of several kinds
    reader.bytes(if version >= TEMPORARY_REGISTERS { 16 } else { 12 })?;
    let mut keywords = Vec::new();
    for _ in 0..if (LOCAL_KEYWORDS..ONE_KEYWORD_LIST).contains(&version) { 2 } else { 1 } {
        for _ in 0..reader.count(4)? {
            keywords.push(string(reader)?);
        }
    }
    let length = reader.count(1)?;
    let data = reader.bytes(length)?.to_vec();
    reader.align(4)?;
    reader.i32()?;
    let channels = (0..reader.count(8)?).map(|_| Ok((reader.u32()?, reader.u32()?))).collect::<Result<_>>()?;
    Ok(Program { kind, keywords, data, channels })
}

fn read_fields(reader: &mut Reader) -> Result<Vec<Field>> {
    (0..reader.count(28)?)
        .map(|_| {
            let name = string(reader)?;
            let (kind, rows, columns) = (reader.i32()?, reader.i32()?, reader.i32()?);
            let is_matrix = reader.i32()? > 0;
            let (count, offset) = (reader.i32()?, reader.i32()?);
            Ok(Field { name, kind, rows, columns, is_matrix, count, offset, ..Default::default() })
        })
        .collect()
}

fn read_parameters(reader: &mut Reader, version: i32) -> Result<Parameters> {
    let mut result = Parameters::default();
    for index in 0..reader.count(12)? {
        let (name, size) = (string(reader)?, reader.i32()?);
        let mut fields = read_fields(reader)?;
        if version >= STRUCTS {
            for _ in 0..reader.count(20)? {
                let name = string(reader)?;
                let (offset, count, size) = (reader.i32()?, reader.i32()?, reader.i32()?);
                fields.push(Field { name, count, offset, size, fields: read_fields(reader)?, ..Default::default() });
            }
        }
        let buffer = Buffer { name, size, fields };
        if index == 0 { result.globals = buffer } else { result.buffers.push(buffer) }
    }
    for _ in 0..reader.count(16)? {
        let name = string(reader)?;
        let (kind, slot, extra) = (reader.i32()?, reader.i32()?, reader.i32()?);
        match kind {
            0 => {
                let (mut dimension, mut sampler) = (extra as u8, extra >> 8);
                let mut is_multisampled = false;
                if version >= TEXTURE_FLAGS {
                    let flags = reader.u32()?;
                    (is_multisampled, dimension, sampler) = (flags & 1 != 0, (flags >> 1) as u8, extra);
                } else if version >= STRUCTS {
                    is_multisampled = reader.u32()? == 1;
                }
                if version < TEXTURE_FLAGS && sampler & 0xFF_FFFF == 0xFF_FFFF {
                    sampler = -1;
                }
                result.textures.push(Texture { name, slot, sampler, dimension, is_multisampled });
            }
            1 => result.buffer_slots.push((name, slot)),
            2 => result.structured.push((name, slot)),
            3 => result.writable.push((name, slot)),
            4 => result.samplers.push((extra as u32, slot)),
            _ => return Err(Error::new(format!("parameter of the unknown kind {kind}"))),
        }
    }
    Ok(result)
}

/// The meaning of a channel of a mesh in HLSL
pub fn semantic(channel: u32, version: UnityVersion) -> Option<String> {
    // Before Unity 2018, there were fewer channels in another order.
    let channel = if version.at_least(2018, 0) {
        channel
    } else {
        match channel {
            0 | 1 => channel,
            2 => 3,
            3..=6 => channel + 1,
            7 => 2,
            _ => return None,
        }
    };
    Some(match channel {
        0 => "POSITION".to_owned(),
        1 => "NORMAL".to_owned(),
        2 => "TANGENT".to_owned(),
        3 => "COLOR".to_owned(),
        4..=11 => format!("TEXCOORD{}", channel - 4),
        12 => "BLENDWEIGHTS".to_owned(),
        13 => "BLENDINDICES".to_owned(),
        _ => return None,
    })
}

/// The name of a sampler from its settings. Unity makes such samplers from their names.
pub fn sampler_name(settings: u32) -> String {
    let filter = ["Point", "Linear", "Trilinear", "Trilinear"][(settings & 3) as usize];
    let [u, v, w] = [2, 4, 6].map(|shift| ["Repeat", "Clamp", "Mirror", "MirrorOnce"][(settings >> shift & 3) as usize]);
    let wrap = if u == v && v == w { u.to_owned() } else { format!("{u}U_{v}V_{w}W") };
    format!("sampler_{filter}{wrap}{}", if settings & 0x100 != 0 { "Compare" } else { "" })
}
