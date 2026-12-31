//! Reads compiled Lua files.

use std::rc::Rc;

use ripper_io::{Reader, Result, bail};

use crate::op::{self, Op, Version};

/// How all compiled files begin
pub const SIGNATURE: &[u8] = b"\x1bLua";

/// Functions can be in each other. The compiler of Lua has a similar limit.
const MAX_DEPTH: usize = 200;

/// A compiled file
#[derive(Debug)]
pub struct Chunk {
    pub version: Version,
    pub main: Function,
    /// How many things are in the file which the compiler would not write. Only counted for Lua 5.4.
    pub strange: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Constant {
    Nil,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    String(Rc<[u8]>),
}

/// A variable of a function, and the instructions in which it exists
#[derive(Clone, Debug, PartialEq)]
pub struct Variable {
    pub name: Rc<str>,
    pub start: u32,
    pub end: u32,
}

/// A variable of the function around, which a function uses
#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    /// The name, if the file still has it
    pub name: Option<Rc<str>>,
    /// Whether it is a register of the function around. Otherwise, that function has captured it too.
    pub is_register: bool,
    pub index: u8,
}

#[derive(Debug, Default)]
pub struct Function {
    pub parameters: u8,
    pub is_vararg: bool,
    pub code: Vec<Op>,
    pub constants: Vec<Constant>,
    pub functions: Vec<Function>,
    pub captured: Vec<Captured>,
    /// Is empty if the names were removed from the file.
    pub variables: Vec<Variable>,
    pub first_line: u32,
}

impl Function {
    /// Whether the function or a function in it still has the names of variables. They can be removed from a file.
    pub fn has_names(&self) -> bool {
        !self.variables.is_empty() || self.captured.iter().any(|c| c.name.is_some()) || self.functions.iter().any(Self::has_names)
    }
}

/// The sizes of numbers in a file. They depend on the computer for which it was made.
struct Layout {
    version: Version,
    int: u8,
    size: u8,
    integer: u8,
    number: u8,
    /// Whether numbers are integers, which some small devices use
    has_integers_only: bool,
}

impl Layout {
    /// The size of everything before the first function. It includes the number of variables of the main function.
    fn header_size(&self) -> usize {
        // The last two are an integer and a number with known values.
        let numbers = usize::from(self.integer) + usize::from(self.number);
        match self.version {
            Version::V51 => 12,
            Version::V52 => 18,
            Version::V53 => 18 + numbers,
            Version::V54 => 16 + numbers,
        }
    }
}

struct Source<'a> {
    reader: Reader<'a>,
    layout: Layout,
    strange: usize,
}

/// Reads a compiled file. Data after its end is an error, because then the file was not understood correctly.
pub fn read(data: &[u8]) -> Result<Chunk> {
    let layout = read_header(data)?;
    let version = layout.version;
    let mut reader = Reader::new(data, version < Version::V53 && data.get(6) == Some(&0));
    reader.seek(layout.header_size())?;
    let mut source = Source { reader, layout, strange: 0 };
    let main = source.function(0)?;
    if !source.reader.is_empty() {
        bail!("the file has {} bytes too many", source.reader.remaining());
    }
    Ok(Chunk { version, main, strange: source.strange })
}

fn read_header(data: &[u8]) -> Result<Layout> {
    if !data.starts_with(SIGNATURE) || data.len() < 12 {
        bail!("the file is not a compiled Lua file");
    }
    let (version, sizes) = match data[4] {
        0x51 => (Version::V51, [data[7], data[8], data[9], data[10]]),
        0x52 => (Version::V52, [data[7], data[8], data[9], data[10]]),
        0x53 if data.len() > 17 => (Version::V53, [data[12], data[13], data[14], data[16]]),
        0x54 if data.len() > 15 => (Version::V54, [4, 8, data[12], data[14]]),
        other => bail!("version {}.{} of Lua is not supported", other >> 4, other & 15),
    };
    if data[5] != 0 {
        bail!("the file has an own format of the game");
    }
    let [int, size, instruction, number] = sizes;
    let integer = match version {
        Version::V53 => data[15],
        Version::V54 => data[13],
        _ => 8,
    };
    if instruction != 4 || !matches!(int, 4 | 8) || !matches!(size, 4 | 8) || !matches!(number, 4 | 8) || !matches!(integer, 4 | 8) {
        bail!("the numbers in the file have unusual sizes");
    }
    let has_integers_only = version < Version::V53 && data[11] != 0;
    let layout = Layout { version, int, size, integer, number, has_integers_only };
    if data.len() < layout.header_size() {
        bail!("the file is too short");
    }
    Ok(layout)
}

impl Source<'_> {
    fn sized(&mut self, size: u8) -> Result<u64> {
        Ok(if size == 4 { u64::from(self.reader.u32()?) } else { self.reader.u64()? })
    }

    /// Numbers of Lua 5.4 have 7 bits in each byte, and the last byte has the highest bit.
    fn packed(&mut self) -> Result<u64> {
        let mut result = 0u64;
        loop {
            let byte = self.reader.u8()?;
            if result >> 57 != 0 {
                bail!("a number is too large");
            }
            result = result << 7 | u64::from(byte & 0x7F);
            if byte & 0x80 != 0 {
                return Ok(result);
            }
        }
    }

    fn int(&mut self) -> Result<u32> {
        let value = if self.layout.version == Version::V54 { self.packed()? } else { self.sized(self.layout.int)? };
        u32::try_from(value).ok().filter(|&v| v <= i32::MAX as u32).map_or_else(|| bail!("a number is too large"), Ok)
    }

    /// The number of elements which follow, which each have at least the given size
    fn count(&mut self, element: usize) -> Result<usize> {
        let count = self.int()? as usize;
        if count.saturating_mul(element) > self.reader.remaining() {
            bail!("a list is longer than the file");
        }
        Ok(count)
    }

    fn string(&mut self) -> Result<Option<Rc<[u8]>>> {
        let size = match self.layout.version {
            Version::V54 => self.packed()?,
            Version::V53 => match self.reader.u8()? {
                0xFF => self.sized(self.layout.size)?,
                size => u64::from(size),
            },
            _ => self.sized(self.layout.size)?,
        };
        // The size includes the zero at the end, which only old versions store.
        let Some(length) = size.checked_sub(1) else { return Ok(None) };
        let Some(length) = usize::try_from(length).ok().filter(|&l| l <= self.reader.remaining()) else {
            bail!("a text is longer than the file")
        };
        let bytes = self.reader.bytes(length)?;
        let is_text = |text: &str| !text.contains(|c: char| c.is_control() && !c.is_whitespace());
        self.strange += usize::from(!std::str::from_utf8(bytes).is_ok_and(is_text));
        let bytes = bytes.into();
        if self.layout.version < Version::V53 && self.reader.u8()? != 0 {
            bail!("a text has no end");
        }
        Ok(Some(bytes))
    }

    fn name(&mut self) -> Result<Rc<str>> {
        Ok(String::from_utf8_lossy(&self.string()?.unwrap_or_default()).into())
    }

    fn float(&mut self) -> Result<f64> {
        Ok(match (self.layout.number, self.layout.has_integers_only) {
            (4, false) => f64::from(self.reader.f32()?),
            (4, true) => f64::from(self.reader.i32()?),
            (_, true) => self.reader.i64()? as f64,
            _ => self.reader.f64()?,
        })
    }

    fn integer(&mut self) -> Result<i64> {
        Ok(if self.layout.integer == 4 { i64::from(self.reader.i32()?) } else { self.reader.i64()? })
    }

    fn constant(&mut self) -> Result<Constant> {
        let has_types = self.layout.version >= Version::V53;
        Ok(match (self.reader.u8()?, self.layout.version) {
            (0, _) => Constant::Nil,
            (1, Version::V54) => Constant::Boolean(false),
            (17, Version::V54) => Constant::Boolean(true),
            (1, _) => Constant::Boolean(self.reader.u8()? != 0),
            (3, Version::V54) => Constant::Integer(self.integer()?),
            (19, Version::V54) | (3, _) => Constant::Float(self.float()?),
            (19, Version::V53) => Constant::Integer(self.integer()?),
            (4, _) => Constant::String(self.string()?.unwrap_or_default()),
            (20, _) if has_types => Constant::String(self.string()?.unwrap_or_default()),
            (other, _) => bail!("the type {other} of a constant is unknown"),
        })
    }

    fn function(&mut self, depth: usize) -> Result<Function> {
        if depth > MAX_DEPTH {
            bail!("the functions are nested too deeply");
        }
        let version = self.layout.version;
        if version != Version::V52 {
            self.string()?;
        }
        let first_line = self.int()?;
        let last_line = self.int()?;
        let captured_count = if version == Version::V51 { self.reader.u8()? } else { 0 };
        let parameters = self.reader.u8()?;
        let is_vararg = self.reader.u8()?;
        self.strange += usize::from(version > Version::V51 && is_vararg > 1);
        let is_vararg = is_vararg & if version == Version::V51 { 2 } else { 0xFF } != 0;
        let registers = self.reader.u8()?;
        let count = self.count(4)?;
        let words = (0..count).map(|_| self.reader.u32()).collect::<Result<Vec<_>>>()?;
        let count = self.count(1)?;
        let constants = (0..count).map(|_| self.constant()).collect::<Result<Vec<_>>>()?;
        let mut captured = vec![Captured { name: None, is_register: true, index: 0 }; usize::from(captured_count)];
        let has_early_captured = version >= Version::V53;
        if has_early_captured {
            captured = self.captured()?;
        }
        let count = self.count(4)?;
        let mut functions = (0..count).map(|_| self.function(depth + 1)).collect::<Result<Vec<_>>>()?;
        if version == Version::V52 {
            captured = self.captured()?;
            self.string()?;
        }
        // The lines of the source code
        if version == Version::V54 {
            let count = self.count(1)?;
            let steps = self.reader.bytes(count)?;
            let lines = (0..self.count(2)?).map(|_| Ok((self.int()?, self.int()?))).collect::<Result<Vec<_>>>()?;
            self.strange += usize::from(last_line > 0 && !are_lines_inside(steps, &lines, first_line, last_line));
        } else {
            let count = self.count(usize::from(self.layout.int))?;
            self.reader.bytes(count * usize::from(self.layout.int))?;
        }
        let count = self.count(3)?;
        let variables =
            (0..count).map(|_| Ok(Variable { name: self.name()?, start: self.int()?, end: self.int()? })).collect::<Result<Vec<_>>>()?;
        for i in 0..self.count(1)? {
            let name = self.name()?;
            if let Some(captured) = captured.get_mut(i).filter(|_| !name.is_empty()) {
                captured.name = Some(name);
            }
        }
        let numbers: Vec<u8> = functions.iter().map(|f| f.captured.len() as u8).collect();
        if version == Version::V54 {
            let limits = op::Limits { registers, constants: constants.len(), captured: captured.len(), functions: functions.len() };
            self.strange += op::count_strange(&words, &limits);
            self.strange += variables.iter().filter(|v| v.start > v.end || v.end as usize > words.len()).count();
        }
        let (code, places) = op::read(version, &words, &numbers)?;
        for (function, places) in functions.iter_mut().zip(places) {
            for (captured, (is_register, index)) in function.captured.iter_mut().zip(places) {
                (captured.is_register, captured.index) = (is_register, index);
            }
        }
        Ok(Function { parameters, is_vararg, code, constants, functions, captured, variables, first_line })
    }

    fn captured(&mut self) -> Result<Vec<Captured>> {
        let count = self.count(2)?;
        (0..count)
            .map(|_| {
                let is_register = self.reader.u8()?;
                let result = Captured { name: None, is_register: is_register != 0, index: self.reader.u8()? };
                let kind = if self.layout.version == Version::V54 { self.reader.u8()? } else { 0 };
                self.strange += usize::from(is_register > 1 || kind > 3);
                Ok(result)
            })
            .collect()
    }
}

/// Whether all instructions are from the lines of their function. Each instruction has the step to its line from the line of
/// the one before, or the line itself is in a list if the step is too large.
fn are_lines_inside(steps: &[u8], lines: &[(u32, u32)], first: u32, last: u32) -> bool {
    let mut line = i64::from(first);
    let mut lines = lines.iter();
    steps.iter().all(|&step| {
        line = match step as i8 {
            i8::MIN => lines.next().map_or(-1, |&(_, line)| i64::from(line)),
            step => line + i64::from(step),
        };
        (i64::from(first)..=i64::from(last)).contains(&line)
    })
}
