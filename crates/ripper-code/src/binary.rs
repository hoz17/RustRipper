//! The memory of a native program as it is after loading: ELF, PE and Mach-O files.

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use crate::unwind::UnwindTables;
use ripper_io::{Bytes, Error, Reader, Result, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Machine {
    X86,
    X64,
    Arm,
    Arm64,
}

/// A part of the memory with the same permissions.
pub struct Segment {
    pub address: u64,
    pub data: Bytes,
    pub is_code: bool,
}

impl Segment {
    pub fn range(&self) -> Range<u64> {
        self.address..self.address + self.data.len() as u64
    }
}

/// A native program. All addresses are those which it has in the memory.
pub struct Binary {
    pub machine: Machine,
    /// Sorted by address
    pub segments: Vec<Segment>,
    /// The addresses of functions which other programs can use
    pub exports: HashMap<String, u64>,
    /// The names of functions of other programs, by the address where a pointer to the function is
    pub imports: BTreeMap<u64, String>,
    /// The tables for exceptions
    pub unwind: Option<UnwindTables>,
}

impl Binary {
    pub fn read(file: Bytes) -> Result<Self> {
        let mut result = match file.get(..4) {
            Some(b"\x7fELF") => read_elf(&file)?,
            Some([b'M', b'Z', ..]) => read_pe(&file)?,
            Some([0xcf | 0xce, 0xfa, 0xed, 0xfe]) => read_mach_o(&file)?,
            Some([0xca, 0xfe, 0xba, 0xbe]) => return Self::read(find_arm64_part(&file)?),
            _ => bail!("this is not a program which can be read"),
        };
        result.segments.retain(|s| !s.data.is_empty());
        result.segments.sort_by_key(|s| s.address);
        Ok(result)
    }

    pub fn pointer_size(&self) -> u64 {
        if matches!(self.machine, Machine::X86 | Machine::Arm) { 4 } else { 8 }
    }

    /// The part of the memory with an address.
    pub fn segment(&self, address: u64) -> Option<&Segment> {
        let index = self.segments.partition_point(|s| s.address <= address);
        self.segments.get(index.checked_sub(1)?).filter(|s| s.range().contains(&address))
    }

    /// The memory from an address to the end of the segment.
    pub fn memory(&self, address: u64) -> Option<&[u8]> {
        let segment = self.segment(address)?;
        Some(&segment.data[(address - segment.address) as usize..])
    }

    pub fn bytes(&self, address: u64, count: usize) -> Result<&[u8]> {
        self.memory(address).and_then(|m| m.get(..count)).ok_or_else(|| Error::new(format!("there is nothing at address {address:#x}")))
    }

    pub fn u32(&self, address: u64) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(address, 4)?.try_into().unwrap_or_default()))
    }

    pub fn u64(&self, address: u64) -> Result<u64> {
        Ok(u64::from_le_bytes(self.bytes(address, 8)?.try_into().unwrap_or_default()))
    }

    /// Reads a number with the size of a pointer.
    pub fn word(&self, address: u64) -> Result<u64> {
        if self.pointer_size() == 4 { self.u32(address).map(u64::from) } else { self.u64(address) }
    }

    /// Several pointers or numbers of the size of a pointer.
    pub fn words(&self, address: u64, count: usize) -> Result<Vec<u64>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let size = self.pointer_size() as usize;
        let length = count.checked_mul(size).ok_or_else(|| Error::new("a table is too long"))?;
        Ok(self.bytes(address, length)?.chunks_exact(size).map(to_word).collect())
    }

    /// The text which starts at an address and ends with a zero.
    pub fn text(&self, address: u64) -> Option<&str> {
        let memory = self.memory(address)?;
        let end = memory.iter().position(|&b| b == 0)?;
        std::str::from_utf8(&memory[..end]).ok()
    }

    pub fn is_code(&self, address: u64) -> bool {
        self.segment(address).is_some_and(|s| s.is_code)
    }

    /// All words which are not in code, with their addresses.
    pub fn data_words(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        let size = self.pointer_size();
        self.segments.iter().filter(|s| !s.is_code).flat_map(move |s| {
            let start = s.address.next_multiple_of(size) - s.address;
            let data = s.data.get(start as usize..).unwrap_or_default();
            data.chunks_exact(size as usize).enumerate().map(move |(i, word)| (s.address + start + i as u64 * size, to_word(word)))
        })
    }
}

fn to_word(bytes: &[u8]) -> u64 {
    match bytes.len() {
        4 => u32::from_le_bytes(bytes.try_into().unwrap_or_default()).into(),
        _ => u64::from_le_bytes(bytes.try_into().unwrap_or_default()),
    }
}

/// Memory which is changed while a program is loaded.
struct Image {
    parts: Vec<(u64, Vec<u8>, bool)>,
}

impl Image {
    fn find(&self, address: u64, count: usize) -> Option<(usize, usize)> {
        let index = self.parts.iter().position(|(start, data, _)| (*start..*start + data.len() as u64).contains(&address))?;
        let offset = (address - self.parts[index].0) as usize;
        (offset + count <= self.parts[index].1.len()).then_some((index, offset))
    }

    fn get(&self, address: u64, size: usize) -> Option<u64> {
        let (index, offset) = self.find(address, size)?;
        Some(to_word(&self.parts[index].1[offset..offset + size]))
    }

    fn set(&mut self, address: u64, size: usize, value: u64) {
        if let Some((index, offset)) = self.find(address, size) {
            self.parts[index].1[offset..offset + size].copy_from_slice(&value.to_le_bytes()[..size]);
        }
    }

    fn slice(&self, address: u64, count: usize) -> &[u8] {
        self.find(address, count).map_or(&[], |(index, offset)| &self.parts[index].1[offset..offset + count])
    }

    fn text(&self, address: u64) -> String {
        let Some((index, offset)) = self.find(address, 1) else { return String::new() };
        let data = &self.parts[index].1[offset..];
        let end = data.iter().position(|&b| b == 0).unwrap_or(0);
        String::from_utf8_lossy(&data[..end]).into_owned()
    }

    fn into_segments(self) -> Vec<Segment> {
        self.parts.into_iter().map(|(address, data, is_code)| Segment { address, data: data.into(), is_code }).collect()
    }
}

fn copy(file: &Bytes, offset: u64, file_size: u64, size: u64) -> Result<Vec<u8>> {
    let end = offset.checked_add(file_size).filter(|&e| e <= file.len() as u64);
    let Some(end) = end else { bail!("a part of the program is missing") };
    // Damaged files could ask for all memory.
    if size > file.len() as u64 * 4 + (256 << 20) {
        bail!("a part of the program is too large");
    }
    let mut data = Vec::with_capacity(size.max(file_size) as usize);
    data.extend_from_slice(&file[offset as usize..end as usize]);
    data.resize(size.max(file_size) as usize, 0);
    Ok(data)
}

/// How many entries a table with a size can have, limited by the size of the file.
fn entries(size: u64, entry: u64, file: &Bytes) -> u64 {
    size.min(file.len() as u64) / entry
}

fn read_elf(file: &Bytes) -> Result<Binary> {
    let is_64 = file.get(4) == Some(&2);
    if file.get(5) != Some(&1) {
        bail!("big endian programs are not supported");
    }
    let size = if is_64 { 8 } else { 4 };
    let mut reader = Reader::little(file);
    let word = |reader: &mut Reader| if is_64 { reader.u64() } else { reader.u32().map(u64::from) };
    reader.seek(18)?;
    let machine = match reader.u16()? {
        3 => Machine::X86,
        40 => Machine::Arm,
        62 => Machine::X64,
        183 => Machine::Arm64,
        other => bail!("programs for the processor {other} are not supported"),
    };
    reader.seek(if is_64 { 32 } else { 28 })?;
    let headers = word(&mut reader)?;
    reader.seek(if is_64 { 54 } else { 42 })?;
    let (header_size, header_count) = (reader.u16()?, reader.u16()?);
    let mut image = Image { parts: Vec::new() };
    let (mut dynamic, mut unwind) = (None, None);
    for i in 0..u64::from(header_count) {
        reader.seek((headers + i * u64::from(header_size)) as usize)?;
        let kind = reader.u32()?;
        let mut flags = if is_64 { reader.u32()? } else { 0 };
        let offset = word(&mut reader)?;
        let address = word(&mut reader)?;
        word(&mut reader)?;
        let file_size = word(&mut reader)?;
        let memory_size = word(&mut reader)?;
        if !is_64 {
            flags = reader.u32()?;
        }
        match kind {
            1 => image.parts.push((address, copy(file, offset, file_size, memory_size)?, flags & 1 != 0)),
            2 => dynamic = Some((address, memory_size)),
            0x6474_e550 if is_64 => unwind = Some(UnwindTables::Elf(address)),
            _ => {}
        }
    }
    let mut table = HashMap::new();
    if let Some((address, length)) = dynamic {
        for i in 0..entries(length, size * 2, file) {
            let at = address + i * size * 2;
            let (Some(tag), Some(value)) = (image.get(at, size as usize), image.get(at + size, size as usize)) else { break };
            if tag == 0 {
                break;
            }
            table.insert(tag, value);
        }
    }
    let mut elf = Elf { image, table, is_64, machine, imports: BTreeMap::new() };
    elf.relocate(file);
    let exports = elf.exports(file);
    Ok(Binary { machine, segments: elf.image.into_segments(), exports, imports: elf.imports, unwind })
}

struct Elf {
    image: Image,
    table: HashMap<u64, u64>,
    is_64: bool,
    machine: Machine,
    imports: BTreeMap<u64, String>,
}

impl Elf {
    fn size(&self) -> u64 {
        if self.is_64 { 8 } else { 4 }
    }

    fn entry(&self, tag: u64) -> u64 {
        self.table.get(&tag).copied().unwrap_or(0)
    }

    /// The address and name of a symbol
    fn symbol(&self, index: u64) -> Option<(u64, String)> {
        let (symbols, names) = (*self.table.get(&6)?, *self.table.get(&5)?);
        let at = symbols + index * if self.is_64 { 24 } else { 16 };
        let name = self.image.get(at, 4)?;
        let value = if self.is_64 { self.image.get(at + 8, 8)? } else { self.image.get(at + 4, 4)? };
        Some((value, self.image.text(names + name)))
    }

    /// The count of symbols, from the newer table for finding them by name. It has the last symbol at the end of the longest list.
    fn count_by_hash(&self) -> Option<u64> {
        let table = *self.table.get(&0x6fff_fef5)?;
        let word = |index: u64| self.image.get(table + index * 4, 4);
        let (buckets, first, filters) = (word(0)?, word(1)?, word(2)?);
        let start = 4 + filters * self.size() / 4;
        let mut last = (0..buckets).filter_map(|b| word(start + b)).max()?;
        if last < first {
            return Some(first);
        }
        while word(start + buckets + last - first)? & 1 == 0 {
            last += 1;
        }
        Some(last + 1)
    }

    fn exports(&self, file: &Bytes) -> HashMap<String, u64> {
        // Without a table for finding them, the names mostly follow directly after the symbols.
        let (symbols, names) = (self.entry(6), self.entry(5));
        let entry = if self.is_64 { 24 } else { 16 };
        let count = match self.table.get(&4) {
            Some(&hash) => self.image.get(hash + 4, 4).unwrap_or(0),
            None => self.count_by_hash().unwrap_or(names.saturating_sub(symbols) / entry),
        };
        let count = count.min(entries(u64::MAX, entry, file));
        (0..count).filter_map(|i| self.symbol(i)).filter(|(value, name)| *value != 0 && !name.is_empty()).map(|(v, n)| (n, v)).collect()
    }

    fn apply(&mut self, at: u64, kind: u64, symbol: u64, addend: Option<u64>) {
        let size = self.size() as usize;
        let (relative, absolute, pointers): (u64, u64, [u64; 2]) = match self.machine {
            Machine::Arm64 => (1027, 257, [1025, 1026]),
            Machine::Arm => (23, 2, [21, 22]),
            Machine::X64 | Machine::X86 => (8, 1, [6, 7]),
        };
        if kind == relative {
            // The place already has the value if the table does not.
            if let Some(addend) = addend {
                self.image.set(at, size, addend);
            }
        } else if kind == absolute || pointers.contains(&kind) {
            let Some((value, name)) = self.symbol(symbol) else { return };
            if value == 0 {
                self.imports.insert(at, name);
                return;
            }
            let addend = match addend {
                Some(addend) => addend,
                None if kind == absolute => self.image.get(at, size).unwrap_or(0),
                None => 0,
            };
            self.image.set(at, size, value.wrapping_add(addend));
        }
    }

    fn relocate(&mut self, file: &Bytes) {
        let size = self.size();
        let has_addend_in_plt = self.entry(20) == 7;
        let tables = [
            (self.entry(7), self.entry(8), true),
            (self.entry(17), self.entry(18), false),
            (self.entry(23), self.entry(2), has_addend_in_plt),
        ];
        for (address, length, has_addend) in tables {
            let entry = size * if has_addend { 3 } else { 2 };
            for i in 0..entries(length, entry, file) {
                let at = address + i * entry;
                let word = |n: u64| self.image.get(at + n * size, size as usize);
                let (Some(place), Some(info)) = (word(0), word(1)) else { break };
                let addend = if has_addend { word(2) } else { None };
                let (kind, symbol) = if self.is_64 { (info & 0xffff_ffff, info >> 32) } else { (info & 0xff, info >> 8) };
                self.apply(place, kind, symbol, addend);
            }
        }
        for (address, length, has_addend) in
            [(self.entry(0x6000_0011), self.entry(0x6000_0012), true), (self.entry(0x6000_000f), self.entry(0x6000_0010), false)]
        {
            let data = self.image.slice(address, length as usize).to_vec();
            if data.starts_with(b"APS2") {
                self.unpack(&data[4..], has_addend);
            }
        }
        // The third format, RELR, is only for relative addresses, and their places already have the value.
    }

    /// The packed format of Android
    fn unpack(&mut self, data: &[u8], has_addend: bool) {
        let mut position = 0;
        let mut next = || {
            let (mut value, mut shift) = (0i64, 0);
            while let Some(&byte) = data.get(position) {
                position += 1;
                value |= i64::from(byte & 0x7f) << shift;
                shift += 7;
                if byte & 0x80 == 0 {
                    if shift < 64 && byte & 0x40 != 0 {
                        value |= -1 << shift;
                    }
                    return Some(value);
                }
                if shift >= 64 {
                    return None;
                }
            }
            None
        };
        let mut read = || -> Option<Vec<(u64, u64, u64)>> {
            let mut result = Vec::new();
            let count = next()? as usize;
            let mut place = next()?;
            let mut addend = 0i64;
            while result.len() < count {
                let group_size = next()?;
                let flags = next()?;
                let is_grouped_by = |flag: i64| flags & flag != 0;
                let group_delta = if is_grouped_by(2) { Some(next()?) } else { None };
                let group_info = if is_grouped_by(1) { Some(next()?) } else { None };
                let has_group_addend = is_grouped_by(8);
                if has_group_addend && is_grouped_by(4) {
                    addend = addend.wrapping_add(next()?);
                } else if !has_group_addend {
                    addend = 0;
                }
                for _ in 0..group_size {
                    place = place.wrapping_add(match group_delta {
                        Some(delta) => delta,
                        None => next()?,
                    });
                    let info = match group_info {
                        Some(info) => info,
                        None => next()?,
                    };
                    if has_group_addend && !is_grouped_by(4) {
                        addend = addend.wrapping_add(next()?);
                    }
                    result.push((place as u64, info as u64, addend as u64));
                }
            }
            Some(result)
        };
        for (place, info, addend) in read().unwrap_or_default() {
            let (kind, symbol) = if self.is_64 { (info & 0xffff_ffff, info >> 32) } else { (info & 0xff, info >> 8) };
            self.apply(place, kind, symbol, has_addend.then_some(addend));
        }
    }
}

fn read_pe(file: &Bytes) -> Result<Binary> {
    let mut reader = Reader::little(file);
    reader.seek(0x3c)?;
    let start = reader.u32()? as usize;
    reader.seek(start)?;
    if reader.bytes(4)? != b"PE\0\0" {
        bail!("this is not a program for Windows");
    }
    let machine = match reader.u16()? {
        0x14c => Machine::X86,
        0x8664 => Machine::X64,
        0x1c0 | 0x1c4 => Machine::Arm,
        0xaa64 => Machine::Arm64,
        other => bail!("programs for the processor {other:#x} are not supported"),
    };
    let section_count = reader.u16()?;
    reader.seek(start + 20)?;
    let optional_size = usize::from(reader.u16()?);
    let optional = start + 24;
    reader.seek(optional)?;
    let is_64 = reader.u16()? == 0x20b;
    reader.seek(optional + if is_64 { 24 } else { 28 })?;
    let base = if is_64 { reader.u64()? } else { reader.u32()?.into() };
    reader.seek(optional + if is_64 { 112 } else { 96 })?;
    let export_table = u64::from(reader.u32()?);
    reader.u32()?;
    let import_table = u64::from(reader.u32()?);
    let mut image = Image { parts: Vec::new() };
    for i in 0..usize::from(section_count) {
        reader.seek(optional + optional_size + i * 40 + 8)?;
        let (size, address, file_size, offset) = (reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?);
        reader.seek(optional + optional_size + i * 40 + 36)?;
        let flags = reader.u32()?;
        let file_size = if size == 0 { file_size } else { file_size.min(size) };
        image.parts.push((base + u64::from(address), copy(file, offset.into(), file_size.into(), size.into())?, flags & 0x2000_0000 != 0));
    }
    let number = |at: u64| image.get(at, 4).unwrap_or(0);
    let mut exports = HashMap::new();
    if export_table != 0 {
        let table = base + export_table;
        let (count, functions, names, ordinals) = (number(table + 24), number(table + 28), number(table + 32), number(table + 36));
        for i in 0..entries(count * 4, 4, file) {
            let name = image.text(base + number(base + names + i * 4));
            let ordinal = image.get(base + ordinals + i * 2, 2).unwrap_or(0) & 0xffff;
            exports.insert(name, base + number(base + functions + ordinal * 4));
        }
    }
    let mut imports = BTreeMap::new();
    let size = if is_64 { 8 } else { 4 };
    let mut at = base + import_table;
    while import_table != 0 && number(at + 12) != 0 && imports.len() < 100_000 {
        let names = if number(at) != 0 { number(at) } else { number(at + 16) };
        let pointers = base + number(at + 16);
        for i in 0.. {
            let entry = image.get(base + names + i * size, size as usize).unwrap_or(0);
            if entry == 0 {
                break;
            }
            // The highest bit means that the function has a number instead of a name.
            if entry >> (size * 8 - 1) == 0 {
                imports.insert(pointers + i * size, image.text(base + entry + 2));
            }
        }
        at += 20;
    }
    Ok(Binary { machine, segments: image.into_segments(), exports, imports, unwind: None })
}

fn find_arm64_part(file: &Bytes) -> Result<Bytes> {
    let mut reader = Reader::big(file);
    reader.seek(4)?;
    let count = reader.u32()?;
    let mut found = None;
    for _ in 0..count.min(32) {
        let processor = reader.u32()?;
        reader.u32()?;
        let (offset, size) = (reader.u32()? as usize, reader.u32()? as usize);
        reader.u32()?;
        if found.is_none() || processor == 0x0100_000c {
            found = Some(offset..offset.saturating_add(size));
        }
    }
    found.filter(|r| r.end <= file.len()).map(|r| file.slice(r)).ok_or_else(|| Error::new("the program has no parts"))
}

fn read_mach_o(file: &Bytes) -> Result<Binary> {
    let mut reader = Reader::little(file);
    if reader.u32()? != 0xfeed_facf {
        bail!("programs for old iPhones with 32 bits are not supported");
    }
    let machine = match reader.u32()? {
        0x0100_000c => Machine::Arm64,
        0x0100_0007 => Machine::X64,
        other => bail!("programs for the processor {other:#x} are not supported"),
    };
    reader.seek(16)?;
    let count = reader.u32()?;
    let mut position = 32;
    let mut image = Image { parts: Vec::new() };
    let (mut fixups, mut symbols, mut starts) = (None, None, None);
    let (mut unwind_info, mut frames, mut indirect, mut pointers) = (None, None, None, Vec::new());
    for _ in 0..count {
        reader.seek(position)?;
        let (command, size) = (reader.u32()?, reader.u32()?);
        match command {
            0x19 => {
                let name = reader.bytes(16)?.to_vec();
                let (address, memory_size, offset, file_size) = (reader.u64()?, reader.u64()?, reader.u64()?, reader.u64()?);
                let protection = reader.i32()?;
                reader.u32()?;
                let sections = reader.u32()?;
                reader.u32()?;
                for _ in 0..sections.min(256) {
                    let section = reader.bytes(16)?.to_vec();
                    reader.bytes(16)?;
                    let (address, size) = (reader.u64()?, reader.u64()?);
                    reader.bytes(16)?;
                    let (flags, first) = (reader.u32()?, reader.u32()?);
                    reader.bytes(8)?;
                    if section.starts_with(b"__unwind_info") {
                        unwind_info = Some(address);
                    } else if section.starts_with(b"__eh_frame") {
                        frames = Some(address);
                    } else if matches!(flags & 0xff, 6 | 7) {
                        pointers.push((address, size / 8, first));
                    }
                }
                if !name.starts_with(b"__PAGEZERO") {
                    image.parts.push((address, copy(file, offset, file_size, memory_size)?, protection & 4 != 0));
                }
            }
            0x2 => symbols = Some((reader.u32()? as usize, reader.u32()?, reader.u32()? as usize)),
            0x8000_0034 => fixups = Some(reader.u32()? as usize),
            0xb => {
                reader.bytes(48)?;
                indirect = Some((reader.u32()? as usize, reader.u32()?));
            }
            0x26 => starts = Some((reader.u32()?, reader.u32()?)),
            0 => bail!("the program is damaged"),
            _ => {}
        }
        position += size.max(8) as usize;
    }
    let _ = starts;
    let base = image.parts.iter().map(|p| p.0).min().unwrap_or(0);
    let mut imports = BTreeMap::new();
    if let Some(fixups) = fixups {
        follow_chains(file, fixups, base, &mut image, &mut imports)?;
    }
    // Older programs have a list of the symbols for all pointers.
    if let (Some((table, count, names)), Some((list, total))) = (symbols, indirect) {
        for (address, size, first) in pointers {
            for i in (0..size).take_while(|i| u64::from(first) + i < total.into()) {
                reader.seek(list + (first as usize + i as usize) * 4)?;
                let symbol = reader.u32()?;
                if symbol >= count {
                    continue;
                }
                reader.seek(table + symbol as usize * 16)?;
                let name = reader.u32()? as usize;
                reader.seek(names + name)?;
                let name = reader.string_zero()?;
                imports.entry(address + i * 8).or_insert_with(|| name.strip_prefix('_').unwrap_or(&name).to_owned());
            }
        }
    }
    let unwind = unwind_info.map(|info| UnwindTables::MachO { info, base, frames });
    let mut exports = HashMap::new();
    if let Some((table, count, names)) = symbols {
        for i in 0..count as usize {
            reader.seek(table + i * 16)?;
            let (name, kind) = (reader.u32()? as usize, reader.u8()?);
            reader.bytes(3)?;
            let value = reader.u64()?;
            // Only symbols in a section which are not for debugging
            if kind & 0xe0 == 0 && kind & 0xe == 0xe && value != 0 {
                reader.seek(names + name)?;
                let name = reader.string_zero()?;
                exports.insert(name.strip_prefix('_').unwrap_or(&name).to_owned(), value);
            }
        }
    }
    Ok(Binary { machine, segments: image.into_segments(), exports, imports, unwind })
}

/// New programs have the places which depend on the address of the program in linked lists.
fn follow_chains(file: &Bytes, start: usize, base: u64, image: &mut Image, imports: &mut BTreeMap<u64, String>) -> Result<()> {
    let mut reader = Reader::little(file);
    reader.seek(start + 4)?;
    let (starts, imports_at, symbols, import_count, import_format) =
        (start + reader.u32()? as usize, start + reader.u32()? as usize, start + reader.u32()? as usize, reader.u32()?, reader.u32()?);
    let mut names = Vec::new();
    for i in 0..import_count as usize {
        let (entry, shift) = match import_format {
            1 => (4, 9),
            2 => (8, 9),
            _ => (16, 32),
        };
        reader.seek(imports_at + i * entry)?;
        let value = if import_format == 3 { reader.u64()? >> shift } else { u64::from(reader.u32()? >> shift) };
        reader.seek(symbols + value as usize)?;
        let name = reader.string_zero()?;
        names.push(name.strip_prefix('_').unwrap_or(&name).to_owned());
    }
    reader.seek(starts)?;
    let segment_count = reader.u32()?;
    for segment in 0..segment_count as usize {
        reader.seek(starts + 4 + segment * 4)?;
        let offset = reader.u32()? as usize;
        if offset == 0 {
            continue;
        }
        reader.seek(starts + offset + 4)?;
        let (page_size, format) = (u64::from(reader.u16()?), reader.u16()?);
        let segment_offset = reader.u64()?;
        reader.u32()?;
        let page_count = reader.u16()?;
        for page in 0..u64::from(page_count) {
            let first = reader.u16()?;
            if first == 0xffff {
                continue;
            }
            let mut at = base + segment_offset + page * page_size + u64::from(first);
            while let Some(value) = image.get(at, 8) {
                let (next, target, import) = match format {
                    // Formats for programs with signed pointers
                    1 | 9 | 12 | 7 | 10 => {
                        let is_bind = value >> 62 & 1 != 0;
                        let is_signed = value >> 63 != 0;
                        let ordinal = value & if format == 12 { 0xff_ffff } else { 0xffff };
                        let target = if is_signed { base + (value & 0xffff_ffff) } else { value & 0x7ff_ffff_ffff };
                        let target = if !is_signed && matches!(format, 9 | 12) { base + target } else { target };
                        ((value >> 51 & 0x7ff) * if format == 7 || format == 10 { 4 } else { 8 }, target, is_bind.then_some(ordinal))
                    }
                    2 | 6 => {
                        let is_bind = value >> 63 != 0;
                        let target = (value & 0xf_ffff_ffff) + if format == 6 { base } else { 0 };
                        ((value >> 51 & 0xfff) * 4, target, is_bind.then_some(value & 0xff_ffff))
                    }
                    other => bail!("the format {other} for addresses is not supported"),
                };
                match import {
                    Some(ordinal) => {
                        image.set(at, 8, 0);
                        imports.insert(at, names.get(ordinal as usize).cloned().unwrap_or_default());
                    }
                    None => image.set(at, 8, target),
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }
    Ok(())
}
