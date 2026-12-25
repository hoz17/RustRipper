//! The tables which tell where a program goes on after an exception. The native code for `try` statements is found with them,
//! because no instruction jumps to the code of `catch` and `finally`.

use ripper_io::{Error, Result, bail};

use crate::binary::Binary;

/// Where the tables of a program are
#[derive(Clone, Copy, Debug)]
pub enum UnwindTables {
    /// The address of `.eh_frame_hdr`
    Elf(u64),
    /// The addresses of `__unwind_info` and `__eh_frame`, to which the numbers are relative
    MachO { info: u64, base: u64, frames: Option<u64> },
}

/// Instructions which go on at the same place after an exception
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallSite {
    pub start: u64,
    pub end: u64,
    /// Zero if the exception leaves the function
    pub landing_pad: u64,
    pub kind: PadKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadKind {
    /// Code which runs for all exceptions, and then continues with the next function
    Cleanup,
    /// A `catch` for one type
    Catch,
    CatchAll,
    Other,
}

const OMIT: u8 = 0xff;

struct Reader<'a> {
    binary: &'a Binary,
    address: u64,
}

impl Reader<'_> {
    fn number(&mut self, size: usize) -> Result<u64> {
        let bytes = self.binary.bytes(self.address, size)?;
        let mut all = [0; 8];
        all[..size].copy_from_slice(bytes);
        self.address += size as u64;
        Ok(u64::from_le_bytes(all))
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.number(1)? as u8)
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(self.number(4)? as u32)
    }

    fn unsigned(&mut self) -> Result<u64> {
        let (mut result, mut shift) = (0, 0);
        loop {
            let byte = self.u8()?;
            if shift < 64 {
                result |= u64::from(byte & 0x7f) << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
    }

    fn signed(&mut self) -> Result<i64> {
        let (mut result, mut shift) = (0i64, 0);
        loop {
            let byte = self.u8()?;
            if shift < 64 {
                result |= i64::from(byte & 0x7f) << shift;
            }
            shift += 7;
            if byte & 0x80 == 0 {
                return Ok(if byte & 0x40 != 0 && shift < 64 { result | -1 << shift } else { result });
            }
        }
    }

    /// A pointer in one of the formats of these tables
    fn pointer(&mut self, format: u8) -> Result<u64> {
        let start = self.address;
        let value = match format & 0xf {
            0 | 4 | 0xc => self.number(8)?,
            1 => self.unsigned()?,
            2 => self.number(2)?,
            3 => self.number(4)?,
            9 => self.signed()? as u64,
            0xa => self.number(2)? as i16 as u64,
            0xb => self.number(4)? as i32 as u64,
            _ => bail!("an unknown format of a pointer"),
        };
        Ok(match format & 0x70 {
            _ if value == 0 => 0,
            0 => value,
            0x10 => start.wrapping_add(value),
            _ => bail!("an unknown base of a pointer"),
        })
    }

    /// The length of an entry
    fn length(&mut self) -> Result<u64> {
        match self.u32()? {
            u32::MAX => self.number(8),
            length => Ok(length.into()),
        }
    }
}

impl Binary {
    /// Where the exceptions of a function go. `None` if the tables do not have the function, or if they cannot be read.
    pub fn call_sites(&self, function: u64) -> Option<Vec<CallSite>> {
        match self.find_handlers(function).ok()?? {
            0 => Some(Vec::new()),
            address => self.read_call_sites(address, function).ok(),
        }
    }

    fn reader(&self, address: u64) -> Reader<'_> {
        Reader { binary: self, address }
    }

    /// The address of the data for the handlers of a function, or zero if it has none
    fn find_handlers(&self, function: u64) -> Result<Option<u64>> {
        match self.unwind {
            None => Ok(None),
            Some(UnwindTables::Elf(header)) => self.find_in_elf(header, function),
            Some(UnwindTables::MachO { info, base, frames }) => self.find_in_mach_o(info, base, frames, function),
        }
    }

    fn find_in_elf(&self, header: u64, function: u64) -> Result<Option<u64>> {
        const SORTED: u8 = 0x3b;
        let mut reader = self.reader(header);
        let (version, frames, count, table) = (reader.u8()?, reader.u8()?, reader.u8()?, reader.u8()?);
        if version != 1 || table != SORTED || count == OMIT {
            return Ok(None);
        }
        reader.pointer(frames)?;
        let count = reader.pointer(count)?;
        let table = reader.address;
        let entry = |index: u64| -> Result<(u64, u64)> {
            let mut reader = self.reader(table + index * 8);
            let mut next = || reader.u32().map(|n| header.wrapping_add(n as i32 as u64));
            Ok((next()?, next()?))
        };
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = low + (high - low) / 2;
            let (start, frame) = entry(middle)?;
            if start == function {
                return self.read_frame(frame, function);
            } else if start < function {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        Ok(None)
    }

    /// Reads the description of the stack of a function, which has the address of the data for its handlers.
    fn read_frame(&self, address: u64, function: u64) -> Result<Option<u64>> {
        let mut frame = self.reader(address);
        if frame.length()? == 0 {
            return Ok(None);
        }
        let place = frame.address;
        let common = u64::from(frame.u32()?);
        if common == 0 {
            return Ok(None);
        }
        let mut common = self.reader(place.wrapping_sub(common));
        if common.length()? == 0 || common.u32()? != 0 {
            return Ok(None);
        }
        let version = common.u8()?;
        let names = self.text(common.address).ok_or_else(|| Error::new("a text"))?.to_owned();
        common.address += names.len() as u64 + 1;
        let Some(names) = names.strip_prefix('z') else { return Ok(names.is_empty().then_some(0)) };
        common.unsigned()?;
        common.signed()?;
        if version == 1 {
            common.u8()?;
        } else {
            common.unsigned()?;
        }
        common.unsigned()?;
        let (mut pointers, mut handlers) = (0, OMIT);
        for name in names.chars() {
            match name {
                'R' => pointers = common.u8()?,
                'L' => handlers = common.u8()?,
                'P' => {
                    let format = common.u8()?;
                    common.pointer(format & 0x7f)?;
                }
                'S' | 'B' => {}
                _ => return Ok(None),
            }
        }
        if frame.pointer(pointers)? != function {
            return Ok(None);
        }
        frame.pointer(pointers & 0xf)?;
        frame.unsigned()?;
        match handlers {
            OMIT => Ok(Some(0)),
            _ if handlers & 0x80 != 0 => Ok(None),
            format => frame.pointer(format).map(Some),
        }
    }

    fn find_in_mach_o(&self, info: u64, base: u64, frames: Option<u64>, function: u64) -> Result<Option<u64>> {
        const MODE: u32 = 0x0f00_0000;
        const MODE_FRAME: u32 = 0x0300_0000;
        let at = |address: u64| self.u32(address);
        let Some(offset) = function.checked_sub(base).and_then(|o| u32::try_from(o).ok()) else { return Ok(None) };
        if at(info)? != 1 {
            return Ok(None);
        }
        // The last entry which does not start after a number
        let find = |table: u64, count: u64, size: u64, mask: u32, value: u32| -> Result<Option<u64>> {
            let (mut low, mut high) = (0, count);
            while low < high {
                let middle = low + (high - low) / 2;
                if at(table + middle * size)? & mask <= value { low = middle + 1 } else { high = middle }
            }
            Ok(low.checked_sub(1))
        };
        let (pages, count) = (info + u64::from(at(info + 20)?), u64::from(at(info + 24)?));
        let Some(page) = find(pages, count, 12, u32::MAX, offset)?.filter(|p| p + 1 < count) else { return Ok(None) };
        let page = pages + page * 12;
        let (first, end) = (u64::from(at(page + 8)?), u64::from(at(page + 20)?));
        if let Some(found) = find(info + first, end.saturating_sub(first) / 8, 8, u32::MAX, offset)? {
            let entry = info + first + found * 8;
            if at(entry)? == offset {
                return Ok(Some(base + u64::from(at(entry + 4)?)));
            }
        }
        let start = at(page)?;
        let page = match at(page + 4)? {
            0 => return Ok(Some(0)),
            page => info + u64::from(page),
        };
        let half = |address: u64| self.u32(address).map(|n| u64::from(n & 0xffff));
        let (entries, count) = (page + half(page + 4)?, half(page + 6)?);
        let mode = match at(page)? {
            2 => match find(entries, count, 8, u32::MAX, offset)? {
                Some(index) => at(entries + index * 8 + 4)?,
                None => return Ok(None),
            },
            3 => {
                let Some(index) = find(entries, count, 4, 0x00ff_ffff, offset.wrapping_sub(start))? else { return Ok(None) };
                let mode = u64::from(at(entries + index * 4)? >> 24);
                let common = u64::from(at(info + 8)?);
                match mode.checked_sub(common) {
                    None => at(info + u64::from(at(info + 4)?) + mode * 4)?,
                    Some(own) => at(page + half(page + 8)? + own * 4)?,
                }
            }
            _ => return Ok(None),
        };
        if mode & MODE != MODE_FRAME {
            return Ok(Some(0));
        }
        match frames {
            Some(frames) => self.read_frame(frames + u64::from(mode & 0x00ff_ffff), function),
            None => Ok(None),
        }
    }

    fn read_call_sites(&self, address: u64, function: u64) -> Result<Vec<CallSite>> {
        let mut reader = self.reader(address);
        let format = reader.u8()?;
        let base = if format == OMIT { function } else { reader.pointer(format)? };
        let type_format = reader.u8()?;
        let types = if type_format == OMIT {
            None
        } else {
            let distance = reader.unsigned()?;
            Some(reader.address.wrapping_add(distance))
        };
        let format = reader.u8()?;
        let length = reader.unsigned()?;
        let end = reader.address + length;
        let mut result = Vec::new();
        while reader.address < end {
            let (start, count, pad) = (reader.pointer(format)?, reader.pointer(format)?, reader.pointer(format)?);
            let kind = match reader.unsigned()? {
                0 => PadKind::Cleanup,
                _ if pad == 0 => PadKind::Cleanup,
                action => self.action(end + action - 1, types, type_format)?,
            };
            let start = base.wrapping_add(start);
            let landing_pad = if pad == 0 { 0 } else { base.wrapping_add(pad) };
            result.push(CallSite { start, end: start + count, landing_pad, kind });
        }
        if reader.address != end {
            bail!("a damaged table of handlers");
        }
        result.sort_by_key(|s| s.start);
        Ok(result)
    }

    /// What a landing pad does. All exceptions of C# have the same type for the native code.
    fn action(&self, address: u64, types: Option<u64>, format: u8) -> Result<PadKind> {
        let mut reader = self.reader(address);
        let filter = reader.signed()?;
        let place = reader.address;
        let next = reader.signed()?;
        let Some(types) = types.filter(|_| filter > 0) else { return Ok(PadKind::Other) };
        if next != 0 {
            // Code for all other exceptions can follow.
            let mut cleanup = self.reader(place.wrapping_add(next as u64));
            if cleanup.signed()? != 0 || cleanup.signed()? != 0 {
                return Ok(PadKind::Other);
            }
        }
        let size = match format & 0xf {
            0 | 4 | 0xc => 8,
            2 | 0xa => 2,
            3 | 0xb => 4,
            _ => return Ok(PadKind::Other),
        };
        let entry = self.reader(types.wrapping_sub(filter as u64 * size)).pointer(format & 0x7f)?;
        Ok(if entry == 0 { PadKind::CatchAll } else { PadKind::Catch })
    }
}
