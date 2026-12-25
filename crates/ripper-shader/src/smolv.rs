//! Decodes SMOL-V, a compact form of SPIR-V in which Unity stores the programs for Vulkan.
//!
//! The format is by Aras Pranckevičius (<https://github.com/aras-p/smol-v>).

use ripper_io::{Error, Reader, Result};

use crate::spirv::op;

const MAGIC: u32 = 0x534D_4F4C;
const HEADER_SIZE: usize = 24;
/// The instruction which stands for a `VectorShuffle` whose components are in one byte
const COMPACT_SHUFFLE: u32 = 13;
/// The number of instructions which the first and the second version of the format know
const KNOWN: [usize; 2] = [331, 367];

/// How the words of each instruction are stored: bit 0 is set if it has a result, bit 1 if it has a type, and bit 2 if the
/// last words have a variable length. The other bits are the number of words which are relative to the result.
#[rustfmt::skip]
const LAYOUTS: [u8; 367] = [
    0, 3, 0, 4, 0, 0, 0, 0, 4, 3, 0, 1, 7, 23, 4, 4, 4, 4, 3, 5, 5, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 4, 3, 3, 3, 3, 75, 7, 3, 3,
    3, 3, 3, 75, 3, 3, 7, 3, 0, 75, 3, 7, 3, 15, 20, 0, 0, 7, 3, 3, 3, 3, 3, 4,
    4, 1, 0, 0, 3, 15, 23, 23, 75, 15, 23, 11, 3, 3, 3, 23, 23, 31, 31, 23, 23, 31, 31, 23,
    31, 31, 23, 28, 11, 11, 11, 19, 11, 19, 11, 11, 3, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11,
    11, 11, 11, 15, 11, 3, 11, 11, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19,
    19, 19, 19, 19, 19, 19, 19, 19, 19, 3, 11, 11, 11, 11, 11, 11, 11, 19, 19, 19, 19, 19, 19, 19,
    11, 27, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19,
    3, 3, 19, 19, 19, 19, 19, 19, 11, 35, 27, 27, 11, 11, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 0, 0, 0, 0, 3, 3, 24, 16, 3, 3, 0, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 20, 12, 1, 8, 28, 0, 0, 0, 0, 0, 0, 0, 3, 3, 0, 3, 3, 3,
    3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 0, 0, 3, 3, 3, 3, 3, 0,
    0, 3, 3, 3, 3, 3, 3, 3, 3, 0, 0, 3, 3, 0, 0, 3, 3, 23, 23, 31, 31, 23, 23, 31,
    31, 23, 31, 31, 11, 0, 3, 0, 3, 3, 3, 3, 3, 3, 3, 3, 7, 20, 3, 4, 4, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15,
];

pub fn is_smolv(data: &[u8]) -> bool {
    data.get(..4) == Some(&MAGIC.to_le_bytes())
}

/// The words of the SPIR-V module
pub fn decode(data: &[u8]) -> Result<Vec<u32>> {
    if !is_smolv(data) || data.len() < HEADER_SIZE {
        return Err(Error::new("no SMOL-V data"));
    }
    let version = data[7] as usize;
    if version >= KNOWN.len() {
        return Err(Error::new(format!("SMOL-V version {version} is not known")));
    }
    // An early form of the first version did not have a number of its own.
    decode_version(data, version, false).or_else(|error| if version == 0 { decode_version(data, 0, true) } else { Err(error) })
}

fn decode_version(data: &[u8], version: usize, is_early: bool) -> Result<Vec<u32>> {
    let mut reader = Reader::little(data);
    reader.seek(4)?;
    let mut words = vec![crate::spirv::MAGIC, reader.u32()? & 0xFF_FFFF, reader.u32()?, reader.u32()?, reader.u32()?];
    let size = reader.u32()? as usize / 4;
    let (mut last_result, mut last_target) = (0u32, 0u32);
    while reader.remaining() > 0 {
        let first = variable(&mut reader)?;
        let stored = first >> 4 & 0xFFF0 | first & 0xF;
        let is_compact = stored == COMPACT_SHUFFLE;
        let code = if is_compact { op::VECTOR_SHUFFLE } else { swap(stored) };
        let length = ((first >> 20 << 4 | first >> 4 & 0xF) + shortest(code)) as usize;
        let layout = LAYOUTS[..KNOWN[version]].get(code as usize).copied().unwrap_or_default();
        let end = words.len() + length;
        if end > size {
            return Err(Error::new("SMOL-V instruction behind the end"));
        }
        words.push((length as u32) << 16 | code);
        if layout & 2 != 0 {
            words.push(variable(&mut reader)?);
        }
        if layout & 1 != 0 {
            last_result = last_result.wrapping_add(signed(variable(&mut reader)?));
            words.push(last_result);
        }
        if code == op::DECORATE || code == op::MEMBER_DECORATE {
            let change = variable(&mut reader)?;
            last_target = last_target.wrapping_add(if is_early { change } else { signed(change) });
            words.push(last_target);
        }
        if code == op::MEMBER_DECORATE && !is_early {
            read_members(&mut reader, &mut words, last_target, size)?;
            continue;
        }
        let is_signed = !is_early || matches!(code, 224 | 225 | 246 | 247 | 249 | 250 | 251);
        for _ in 0..layout >> 3 {
            if words.len() >= end {
                break;
            }
            let change = variable(&mut reader)?;
            words.push(last_result.wrapping_sub(if is_signed { signed(change) } else { change }));
        }
        if is_compact && length <= 9 {
            let components = reader.u8()? as u32;
            words.extend([6, 4, 2, 0].iter().take(length - 5).map(|shift| components >> shift & 3));
        }
        while words.len() < end {
            words.push(if layout & 4 != 0 { variable(&mut reader)? } else { reader.u32()? });
        }
        if words.len() != end {
            return Err(Error::new("SMOL-V instruction with a wrong length"));
        }
    }
    if words.len() == size { Ok(words) } else { Err(Error::new("SMOL-V data with a wrong length")) }
}

/// Several decorations of the members of one type are stored together.
fn read_members(reader: &mut Reader, words: &mut Vec<u32>, target: u32, size: usize) -> Result<()> {
    let (mut member, mut offset) = (0u32, 0u32);
    for index in 0..reader.u8()? {
        member = member.wrapping_add(variable(reader)?);
        let decoration = variable(reader)?;
        let count = match decoration {
            0 | 2..=5 => 0,
            29..=37 => 1,
            _ => variable(reader)? as usize,
        };
        if words.len() + count + 4 > size {
            return Err(Error::new("SMOL-V decoration behind the end"));
        }
        // The first instruction is already there, but only its length is from the data.
        if index != 0 {
            words.extend([(count as u32 + 4) << 16 | op::MEMBER_DECORATE, target]);
        }
        words.extend([member, decoration]);
        for _ in 0..count {
            let mut value = variable(reader)?;
            if decoration == 35 {
                offset = offset.wrapping_add(value);
                value = offset;
            }
            words.push(value);
        }
    }
    Ok(())
}

fn variable(reader: &mut Reader) -> Result<u32> {
    let (mut value, mut shift) = (0u32, 0);
    loop {
        let byte = reader.u8()?;
        if shift < 32 {
            value |= ((byte & 127) as u32) << shift;
        }
        shift += 7;
        if byte & 128 == 0 {
            return Ok(value);
        }
    }
}

fn signed(value: u32) -> u32 {
    if value & 1 != 0 { !(value >> 1) } else { value >> 1 }
}

/// Frequent instructions have the numbers of rare ones, so that they need fewer bytes.
fn swap(code: u32) -> u32 {
    const PAIRS: [(u32, u32); 13] =
        [(71, 0), (61, 1), (62, 2), (65, 3), (79, 4), (72, 7), (248, 8), (59, 9), (133, 10), (129, 11), (32, 14), (127, 15), (0, 0)];
    for (frequent, rare) in PAIRS {
        if code == frequent {
            return rare;
        }
        if code == rare {
            return frequent;
        }
    }
    code
}

/// The length which is stored as zero
fn shortest(code: u32) -> u32 {
    match code {
        op::VECTOR_SHUFFLE => 5,
        op::DECORATE => 3,
        op::LOAD | op::ACCESS_CHAIN => 4,
        _ => 1,
    }
}

/// Whether an instruction has the number of a type and the number of a result
pub fn has_type_and_result(code: u32) -> (bool, bool) {
    let layout = LAYOUTS.get(code as usize).copied().unwrap_or_default();
    (layout & 2 != 0, layout & 1 != 0)
}
