//! Reads .NET assemblies as described in ECMA-335.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use rayon::prelude::*;
use ripper_io::{Bytes, Error, Reader, Result, bail};

use crate::model::*;
use crate::proxies::Proxies;

/// The numbers of tables
pub mod table {
    pub const MODULE: usize = 0x00;
    pub const TYPE_REF: usize = 0x01;
    pub const TYPE_DEF: usize = 0x02;
    pub const FIELD: usize = 0x04;
    pub const METHOD: usize = 0x06;
    pub const PARAM: usize = 0x08;
    pub const INTERFACE_IMPL: usize = 0x09;
    pub const MEMBER_REF: usize = 0x0a;
    pub const CONSTANT: usize = 0x0b;
    pub const CUSTOM_ATTRIBUTE: usize = 0x0c;
    pub const FIELD_LAYOUT: usize = 0x10;
    pub const STAND_ALONE_SIG: usize = 0x11;
    pub const EVENT_MAP: usize = 0x12;
    pub const EVENT: usize = 0x14;
    pub const PROPERTY_MAP: usize = 0x15;
    pub const PROPERTY: usize = 0x17;
    pub const METHOD_SEMANTICS: usize = 0x18;
    pub const METHOD_IMPL: usize = 0x19;
    pub const MODULE_REF: usize = 0x1a;
    pub const TYPE_SPEC: usize = 0x1b;
    pub const IMPL_MAP: usize = 0x1c;
    pub const FIELD_RVA: usize = 0x1d;
    pub const ASSEMBLY: usize = 0x20;
    pub const ASSEMBLY_REF: usize = 0x23;
    pub const FILE: usize = 0x26;
    pub const EXPORTED_TYPE: usize = 0x27;
    pub const MANIFEST_RESOURCE: usize = 0x28;
    pub const NESTED_CLASS: usize = 0x29;
    pub const GENERIC_PARAM: usize = 0x2a;
    pub const METHOD_SPEC: usize = 0x2b;
    pub const GENERIC_CONSTRAINT: usize = 0x2c;
}
use table::*;

pub(crate) const TABLE_COUNT: usize = 0x2d;
pub(crate) const NONE: usize = 0xff;

#[derive(Clone, Copy)]
pub(crate) enum Column {
    U16,
    U32,
    Text,
    Guid,
    Blob,
    Row(usize),
    Coded(&'static Coded),
}

/// A number which refers to a row of one of several tables. The lowest bits say which table it is.
pub(crate) struct Coded {
    pub bits: u32,
    pub tables: &'static [usize],
}

const TYPE_DEF_OR_REF: Coded = Coded { bits: 2, tables: &[TYPE_DEF, TYPE_REF, TYPE_SPEC] };
const HAS_CONSTANT: Coded = Coded { bits: 2, tables: &[FIELD, PARAM, PROPERTY] };
const HAS_ATTRIBUTE: Coded = Coded {
    bits: 5,
    tables: &[
        METHOD,
        FIELD,
        TYPE_REF,
        TYPE_DEF,
        PARAM,
        INTERFACE_IMPL,
        MEMBER_REF,
        MODULE,
        0x0e,
        PROPERTY,
        EVENT,
        STAND_ALONE_SIG,
        MODULE_REF,
        TYPE_SPEC,
        ASSEMBLY,
        ASSEMBLY_REF,
        FILE,
        EXPORTED_TYPE,
        MANIFEST_RESOURCE,
        GENERIC_PARAM,
        GENERIC_CONSTRAINT,
        METHOD_SPEC,
    ],
};
const HAS_MARSHAL: Coded = Coded { bits: 1, tables: &[FIELD, PARAM] };
const HAS_SECURITY: Coded = Coded { bits: 2, tables: &[TYPE_DEF, METHOD, ASSEMBLY] };
const MEMBER_PARENT: Coded = Coded { bits: 3, tables: &[TYPE_DEF, TYPE_REF, MODULE_REF, METHOD, TYPE_SPEC] };
const HAS_SEMANTICS: Coded = Coded { bits: 1, tables: &[EVENT, PROPERTY] };
const METHOD_DEF_OR_REF: Coded = Coded { bits: 1, tables: &[METHOD, MEMBER_REF] };
const MEMBER_FORWARDED: Coded = Coded { bits: 1, tables: &[FIELD, METHOD] };
const IMPLEMENTATION: Coded = Coded { bits: 2, tables: &[FILE, ASSEMBLY_REF, EXPORTED_TYPE] };
const ATTRIBUTE_TYPE: Coded = Coded { bits: 3, tables: &[NONE, NONE, METHOD, MEMBER_REF, NONE] };
const RESOLUTION_SCOPE: Coded = Coded { bits: 2, tables: &[MODULE, MODULE_REF, ASSEMBLY_REF, TYPE_REF] };
const TYPE_OR_METHOD: Coded = Coded { bits: 1, tables: &[TYPE_DEF, METHOD] };

pub(crate) fn columns(table: usize) -> &'static [Column] {
    use Column::*;
    match table {
        MODULE => &[U16, Text, Guid, Guid, Guid],
        TYPE_REF => &[Coded(&RESOLUTION_SCOPE), Text, Text],
        TYPE_DEF => &[U32, Text, Text, Coded(&TYPE_DEF_OR_REF), Row(FIELD), Row(METHOD)],
        0x03 => &[Row(FIELD)],
        FIELD => &[U16, Text, Blob],
        0x05 => &[Row(METHOD)],
        METHOD => &[U32, U16, U16, Text, Blob, Row(PARAM)],
        0x07 => &[Row(PARAM)],
        PARAM => &[U16, U16, Text],
        INTERFACE_IMPL => &[Row(TYPE_DEF), Coded(&TYPE_DEF_OR_REF)],
        MEMBER_REF => &[Coded(&MEMBER_PARENT), Text, Blob],
        CONSTANT => &[U16, Coded(&HAS_CONSTANT), Blob],
        CUSTOM_ATTRIBUTE => &[Coded(&HAS_ATTRIBUTE), Coded(&ATTRIBUTE_TYPE), Blob],
        0x0d => &[Coded(&HAS_MARSHAL), Blob],
        0x0e => &[U16, Coded(&HAS_SECURITY), Blob],
        0x0f => &[U16, U32, Row(TYPE_DEF)],
        FIELD_LAYOUT => &[U32, Row(FIELD)],
        STAND_ALONE_SIG => &[Blob],
        EVENT_MAP => &[Row(TYPE_DEF), Row(EVENT)],
        0x13 => &[Row(EVENT)],
        EVENT => &[U16, Text, Coded(&TYPE_DEF_OR_REF)],
        PROPERTY_MAP => &[Row(TYPE_DEF), Row(PROPERTY)],
        0x16 => &[Row(PROPERTY)],
        PROPERTY => &[U16, Text, Blob],
        METHOD_SEMANTICS => &[U16, Row(METHOD), Coded(&HAS_SEMANTICS)],
        METHOD_IMPL => &[Row(TYPE_DEF), Coded(&METHOD_DEF_OR_REF), Coded(&METHOD_DEF_OR_REF)],
        MODULE_REF => &[Text],
        TYPE_SPEC => &[Blob],
        IMPL_MAP => &[U16, Coded(&MEMBER_FORWARDED), Text, Row(MODULE_REF)],
        FIELD_RVA => &[U32, Row(FIELD)],
        0x1e => &[U32, U32],
        0x1f => &[U32],
        ASSEMBLY => &[U32, U16, U16, U16, U16, U32, Blob, Text, Text],
        0x21 => &[U32],
        0x22 => &[U32, U32, U32],
        ASSEMBLY_REF => &[U16, U16, U16, U16, U32, Blob, Text, Text, Blob],
        0x24 => &[U32, Row(ASSEMBLY_REF)],
        0x25 => &[U32, U32, U32, Row(ASSEMBLY_REF)],
        FILE => &[U32, Text, Blob],
        EXPORTED_TYPE => &[U32, U32, Text, Text, Coded(&IMPLEMENTATION)],
        MANIFEST_RESOURCE => &[U32, U32, Text, Coded(&IMPLEMENTATION)],
        NESTED_CLASS => &[Row(TYPE_DEF), Row(TYPE_DEF)],
        GENERIC_PARAM => &[U16, U16, Coded(&TYPE_OR_METHOD), Text],
        METHOD_SPEC => &[Coded(&METHOD_DEF_OR_REF), Blob],
        GENERIC_CONSTRAINT => &[Row(GENERIC_PARAM), Coded(&TYPE_DEF_OR_REF)],
        _ => &[],
    }
}

/// A table and the number of a row in it, starting with 1. 0 means nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token {
    pub table: usize,
    pub row: u32,
}

impl Token {
    /// A token as it is in the code of methods
    pub fn new(number: u32) -> Self {
        Self { table: (number >> 24) as usize, row: number & 0xff_ffff }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Table {
    /// Where the rows are in the file
    pub start: usize,
    pub count: u32,
    pub row_size: usize,
    /// The offset and size of each column
    pub columns: Vec<(usize, usize)>,
}

/// Where the parts of the metadata are in a file
#[derive(Default)]
pub(crate) struct Streams {
    pub strings: Range<usize>,
    pub user_strings: Range<usize>,
    pub blobs: Range<usize>,
    pub tables: Option<Range<usize>>,
    /// Which numbers for places in the texts, identifiers and blobs have four bytes
    pub are_wide: [bool; 3],
}

impl Streams {
    pub fn add(&mut self, name: &str, range: Range<usize>) {
        match name {
            "#~" | "#-" => self.tables = Some(range),
            "#Strings" => self.strings = range,
            "#US" => self.user_strings = range,
            "#Blob" => self.blobs = range,
            _ => {}
        }
    }
}

/// How many bytes the columns of a table have
pub(crate) fn column_sizes(table: usize, counts: &[u32; 64], are_wide: [bool; 3]) -> impl Iterator<Item = usize> {
    columns(table).iter().map(move |column| {
        let is_wide = match column {
            Column::U16 => false,
            Column::U32 => true,
            Column::Text => are_wide[0],
            Column::Guid => are_wide[1],
            Column::Blob => are_wide[2],
            Column::Row(other) => counts[*other] > 0xffff,
            Column::Coded(coded) => {
                let largest = coded.tables.iter().filter(|&&t| t != NONE).map(|&t| counts[t]).max().unwrap_or(0);
                largest >= 1 << (16 - coded.bits)
            }
        };
        if is_wide { 4 } else { 2 }
    })
}

/// One assembly
pub struct Module {
    pub name: String,
    pub data: Bytes,
    /// The address, the offset in the file and the size of each section
    sections: Vec<(u32, u32, u32)>,
    pub(crate) tables: Vec<Table>,
    pub(crate) streams: Streams,
    /// The number of its first type in the code of the game
    pub first_type: TypeId,
    pub type_refs: Vec<Type>,
}

impl Module {
    pub fn read(data: Bytes) -> Result<Self> {
        let mut reader = Reader::little(&data);
        reader.seek(0x3c)?;
        let start = reader.u32()? as usize;
        reader.seek(start)?;
        if reader.bytes(4)? != b"PE\0\0" {
            bail!("this is not an assembly");
        }
        reader.seek(start + 6)?;
        let section_count = reader.u16()?;
        reader.seek(start + 20)?;
        let optional_size = usize::from(reader.u16()?);
        let optional = start + 24;
        reader.seek(optional)?;
        let directories = optional + if reader.u16()? == 0x20b { 112 } else { 96 };
        let mut sections = Vec::new();
        for i in 0..usize::from(section_count) {
            reader.seek(optional + optional_size + i * 40 + 8)?;
            let (size, address, file_size, offset) = (reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?);
            sections.push((address, offset, file_size.max(size)));
        }
        reader.seek(directories + 14 * 8)?;
        let header = reader.u32()?;
        let mut module = Module::new(data.clone(), sections);
        let Some(header) = module.offset(header).filter(|_| header != 0) else { bail!("the program has no .NET code") };
        reader.seek(header + 8)?;
        let metadata = reader.u32()?;
        let root = module.offset(metadata).ok_or_else(|| Error::new("the metadata is missing"))?;
        reader.seek(root)?;
        if reader.u32()? != 0x424a_5342 {
            bail!("the metadata is encrypted or damaged");
        }
        reader.seek(root + 12)?;
        let length = reader.u32()? as usize;
        reader.seek(root + 16 + length + 2)?;
        let stream_count = reader.u16()?;
        for _ in 0..stream_count {
            let (offset, size) = (root + reader.u32()? as usize, reader.u32()? as usize);
            let name = reader.string_zero()?;
            reader.align(4)?;
            module.streams.add(&name, offset.min(data.len())..offset.saturating_add(size).min(data.len()));
        }
        let tables = module.streams.tables.as_ref().ok_or_else(|| Error::new("the metadata has no tables"))?;
        reader.seek(tables.start + 6)?;
        let sizes = reader.u8()?;
        module.streams.are_wide = [sizes & 1 != 0, sizes & 2 != 0, sizes & 4 != 0];
        reader.u8()?;
        let valid = reader.u64()?;
        reader.u64()?;
        let mut counts = [0u32; 64];
        for (i, count) in counts.iter_mut().enumerate() {
            if valid >> i & 1 != 0 {
                *count = reader.u32()?;
            }
        }
        // Damaged or optimized files can have this additional number.
        if sizes & 0x40 != 0 {
            reader.u32()?;
        }
        module.set_tables(&counts, reader.position())?;
        module.find_name();
        Ok(module)
    }

    /// A module without content
    pub(crate) fn new(data: Bytes, sections: Vec<(u32, u32, u32)>) -> Self {
        let (streams, tables, type_refs) = Default::default();
        Self { name: String::new(), data, sections, tables, streams, first_type: 0, type_refs }
    }

    /// Finds the rows of all tables, which begin at a place in the file.
    pub(crate) fn set_tables(&mut self, counts: &[u32; 64], mut position: usize) -> Result<()> {
        self.tables.clear();
        for (number, &count) in counts.iter().enumerate().take(TABLE_COUNT) {
            let mut table = Table { start: position, count, ..Default::default() };
            for size in column_sizes(number, counts, self.streams.are_wide) {
                table.columns.push((table.row_size, size));
                table.row_size += size;
            }
            position = position.saturating_add(table.row_size.saturating_mul(count as usize));
            self.tables.push(table);
        }
        if position > self.data.len() {
            bail!("the tables of the metadata are damaged");
        }
        Ok(())
    }

    pub(crate) fn find_name(&mut self) {
        let name = self.text(ASSEMBLY, 1, 7);
        self.name = if name.is_empty() { self.text(MODULE, 1, 1).trim_end_matches(".dll").to_owned() } else { name.to_owned() };
    }

    /// The place in the file of an address
    pub fn offset(&self, address: u32) -> Option<usize> {
        let section = self.sections.iter().find(|s| (s.0..s.0.saturating_add(s.2)).contains(&address))?;
        Some((address - section.0 + section.1) as usize)
    }

    pub fn count(&self, table: usize) -> u32 {
        self.tables.get(table).map_or(0, |t| t.count)
    }

    /// The number in a cell of a table. Rows start with 1.
    pub fn cell(&self, table: usize, row: u32, column: usize) -> u32 {
        let Some(content) = self.tables.get(table) else { return 0 };
        let Some(&(offset, size)) = content.columns.get(column) else { return 0 };
        if row == 0 || row > content.count {
            return 0;
        }
        let at = content.start + (row as usize - 1) * content.row_size + offset;
        let bytes = &self.data[at..at + size];
        if size == 2 {
            u16::from_le_bytes([bytes[0], bytes[1]]).into()
        } else {
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
        }
    }

    pub fn text(&self, table: usize, row: u32, column: usize) -> &str {
        let data = self.data[self.streams.strings.clone()].get(self.cell(table, row, column) as usize..).unwrap_or_default();
        let end = data.iter().position(|&b| b == 0).unwrap_or(0);
        std::str::from_utf8(&data[..end]).unwrap_or_default()
    }

    fn name(&self, table: usize, row: u32, column: usize) -> Arc<str> {
        self.text(table, row, column).into()
    }

    pub fn blob(&self, table: usize, row: u32, column: usize) -> &[u8] {
        let data = self.data[self.streams.blobs.clone()].get(self.cell(table, row, column) as usize..).unwrap_or_default();
        let mut reader = Reader::little(data);
        let Ok(length) = compressed(&mut reader) else { return &[] };
        reader.bytes(length as usize).unwrap_or_default()
    }

    pub fn token(&self, table: usize, row: u32, column: usize) -> Token {
        let value = self.cell(table, row, column);
        match columns(table).get(column) {
            Some(Column::Coded(coded)) => decode(coded, value),
            Some(Column::Row(other)) => Token { table: *other, row: value },
            _ => Token { table: NONE, row: 0 },
        }
    }

    /// A text in the code of a method
    pub fn user_string(&self, offset: u32) -> String {
        let data = self.data[self.streams.user_strings.clone()].get(offset as usize..).unwrap_or_default();
        let mut reader = Reader::little(data);
        let bytes = compressed(&mut reader).and_then(|length| reader.bytes(length as usize)).unwrap_or_default();
        String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|&b| u16::from_le_bytes(b)).collect::<Vec<_>>())
    }

    /// All texts in the code of methods
    pub fn user_strings(&self) -> Vec<String> {
        let data = &self.data[self.streams.user_strings.clone()];
        let mut texts = Vec::new();
        // The first byte is an empty text.
        let mut offset = 1;
        while let Some(rest) = data.get(offset..).filter(|rest| !rest.is_empty()) {
            let mut reader = Reader::little(rest);
            let Ok(length) = compressed(&mut reader) else { break };
            texts.push(self.user_string(offset as u32));
            offset += reader.position() + length as usize;
        }
        texts
    }

    /// The rows of another table which belong to a row, when each row only says where they start
    fn list(&self, table: usize, row: u32, column: usize, target: usize) -> Range<u32> {
        let start = self.cell(table, row, column).max(1);
        let end = if row < self.count(table) { self.cell(table, row + 1, column) } else { self.count(target) + 1 };
        start..end.clamp(start, self.count(target) + 1)
    }

    /// The type which a token means
    pub fn type_of(&self, token: Token) -> Type {
        match token.table {
            _ if token.row == 0 => Type::OBJECT,
            TYPE_DEF => {
                let (namespace, name) = (self.text(TYPE_DEF, token.row, 2), self.text(TYPE_DEF, token.row, 1));
                match Primitive::from_name(name).filter(|_| namespace == "System") {
                    Some(primitive) => Type::Primitive(primitive),
                    None => Type::Class(self.first_type + token.row - 1),
                }
            }
            TYPE_REF => self.type_refs.get(token.row as usize - 1).cloned().unwrap_or(Type::OBJECT),
            TYPE_SPEC => self.signature(self.blob(TYPE_SPEC, token.row, 0)).read_type().unwrap_or(Type::OBJECT),
            _ => Type::OBJECT,
        }
    }

    pub fn signature<'a>(&'a self, data: &'a [u8]) -> Signature<'a> {
        Signature { module: self, reader: Reader::little(data), is_volatile: false }
    }
}

pub(crate) fn decode(coded: &Coded, value: u32) -> Token {
    let table = coded.tables.get((value & ((1 << coded.bits) - 1)) as usize).copied().unwrap_or(NONE);
    Token { table, row: value >> coded.bits }
}

/// Reads a number with one, two or four bytes.
pub(crate) fn compressed(reader: &mut Reader) -> Result<u32> {
    let first = u32::from(reader.u8()?);
    Ok(if first & 0x80 == 0 {
        first
    } else if first & 0x40 == 0 {
        (first & 0x3f) << 8 | u32::from(reader.u8()?)
    } else {
        let rest = reader.bytes(3)?;
        (first & 0x1f) << 24 | u32::from(rest[0]) << 16 | u32::from(rest[1]) << 8 | u32::from(rest[2])
    })
}

/// Reads the types in signatures, which are stored as compressed bytes.
pub struct Signature<'a> {
    module: &'a Module,
    reader: Reader<'a>,
    is_volatile: bool,
}

/// The parameters and the result of a method
#[derive(Clone, Debug, PartialEq)]
pub struct MethodSignature {
    pub has_this: bool,
    pub generic_count: u32,
    pub result: Type,
    pub parameters: Vec<Type>,
}

impl Signature<'_> {
    pub fn read_type(&mut self) -> Result<Type> {
        let kind = self.reader.u8()?;
        Ok(match kind {
            0x0f => Type::Pointer(Arc::new(self.read_type()?)),
            0x10 => Type::Reference(Arc::new(self.read_type()?)),
            0x11 | 0x12 => {
                let token = decode(&TYPE_DEF_OR_REF, compressed(&mut self.reader)?);
                self.module.type_of(token)
            }
            0x13 => Type::TypeParameter(compressed(&mut self.reader)? as u16),
            0x1e => Type::MethodParameter(compressed(&mut self.reader)? as u16),
            0x14 => {
                let element = self.read_type()?;
                let rank = compressed(&mut self.reader)?;
                for _ in 0..2 {
                    for _ in 0..compressed(&mut self.reader)? {
                        compressed(&mut self.reader)?;
                    }
                }
                Type::Matrix(Arc::new(element), rank as u8)
            }
            0x15 => {
                let definition = self.read_type()?;
                let count = compressed(&mut self.reader)?;
                Type::Generic(Arc::new((definition, (0..count).map(|_| self.read_type()).collect::<Result<_>>()?)))
            }
            0x1b => {
                self.read_method()?;
                Type::FunctionPointer
            }
            0x1d => Type::Array(Arc::new(self.read_type()?)),
            0x1f | 0x20 => {
                let token = decode(&TYPE_DEF_OR_REF, compressed(&mut self.reader)?);
                let name = match token.table {
                    TYPE_REF => self.module.text(TYPE_REF, token.row, 1),
                    TYPE_DEF => self.module.text(TYPE_DEF, token.row, 1),
                    _ => "",
                };
                self.is_volatile |= name == "IsVolatile";
                self.read_type()?
            }
            0x41 | 0x45 => self.read_type()?,
            _ => match Primitive::from_element_type(kind) {
                Some(primitive) => Type::Primitive(primitive),
                None => bail!("the kind {kind:#x} of types is not known"),
            },
        })
    }

    pub fn read_method(&mut self) -> Result<MethodSignature> {
        let kind = self.reader.u8()?;
        let generic_count = if kind & 0x10 != 0 { compressed(&mut self.reader)? } else { 0 };
        let count = compressed(&mut self.reader)?;
        let result = self.read_type()?;
        let parameters = (0..count).map(|_| self.read_type()).collect::<Result<_>>()?;
        Ok(MethodSignature { has_this: kind & 0x20 != 0, generic_count, result, parameters })
    }

    /// The types after a first byte with the kind of the signature and their number: local variables or type arguments
    pub fn read_list(&mut self) -> Result<Vec<Type>> {
        self.reader.u8()?;
        (0..compressed(&mut self.reader)?).map(|_| self.read_type()).collect()
    }
}

/// The assemblies of a game
pub struct DotNet {
    pub modules: Vec<Module>,
    /// Methods in between callers and the real methods
    proxies: Proxies,
}

impl DotNet {
    /// Reads assemblies. Files which are not assemblies are left out.
    pub fn read(files: &[(String, Bytes)]) -> Self {
        Self::new(files.par_iter().filter_map(|(_, data)| Module::read(data.clone()).ok()).collect())
    }

    /// If there are several assemblies with a name, the first one is used.
    pub fn new(mut modules: Vec<Module>) -> Self {
        modules.sort_by(|a, b| a.name.cmp(&b.name));
        modules.dedup_by(|a, b| a.name == b.name);
        Self { modules, proxies: Proxies::default() }
    }

    /// All types of the assemblies in the form which is also used for IL2CPP.
    pub fn to_code(&mut self) -> Code {
        let mut code = Code::default();
        self.add_to(&mut code);
        code
    }

    /// Adds all types of the assemblies to the code of a game, which can have other assemblies already.
    pub fn add_to(&mut self, code: &mut Code) {
        let (first_assembly, first_type) = (code.assemblies.len(), code.types.len());
        let mut next = first_type as TypeId;
        for module in &mut self.modules {
            module.first_type = next;
            next += module.count(TYPE_DEF);
        }
        for (number, module) in (first_assembly..).zip(&self.modules) {
            let types = module.first_type..module.first_type + module.count(TYPE_DEF);
            code.types.extend((1..=module.count(TYPE_DEF)).map(|row| TypeDef {
                assembly: number as u32,
                namespace: module.name(TYPE_DEF, row, 2),
                name: module.name(TYPE_DEF, row, 1),
                flags: module.cell(TYPE_DEF, row, 0),
                ..Default::default()
            }));
            for row in 1..=module.count(NESTED_CLASS) {
                let (nested, declaring) = (module.cell(NESTED_CLASS, row, 0), module.cell(NESTED_CLASS, row, 1));
                if nested > 0 && declaring > 0 && nested <= module.count(TYPE_DEF) && declaring <= module.count(TYPE_DEF) {
                    let (nested, declaring) = (module.first_type + nested - 1, module.first_type + declaring - 1);
                    code.types[nested as usize].declaring = Some(declaring);
                    code.types[declaring as usize].nested.push(nested);
                }
            }
            let references = (1..=module.count(ASSEMBLY_REF)).map(|row| module.text(ASSEMBLY_REF, row, 6).to_owned()).collect();
            code.assemblies.push(Assembly { name: module.name.clone(), types, attributes: Vec::new(), references, is_engine: false });
        }
        code.index_names();
        for module in &mut self.modules {
            module.type_refs = (1..=module.count(TYPE_REF)).map(|row| find_reference(module, code, row, 0)).collect();
        }
        let types: Vec<TypeDef> =
            self.modules.par_iter().flat_map_iter(|module| Builder::new(self, module, code).build().into_iter()).collect();
        for (old, new) in code.types[first_type..].iter_mut().zip(types) {
            *old = TypeDef { declaring: old.declaring, nested: std::mem::take(&mut old.nested), ..new };
        }
        for (number, module) in (first_assembly..).zip(&self.modules) {
            let attributes = Builder::new(self, module, code).attributes(Token { table: ASSEMBLY, row: 1 });
            code.assemblies[number].attributes = attributes;
        }
        // Some libraries of Unity are not written in C#, so their type parameters do not say what they need.
        crate::unmanaged::mark(code);
    }

    /// Finds the real methods behind hidden calls, so that the bodies of methods have them.
    pub fn undo_proxies(&mut self, code: &mut Code) {
        let (proxies, needless) = Proxies::find(self, code);
        self.proxies = proxies;
        code.needless.extend(needless);
    }

    pub(crate) fn proxies(&self) -> &Proxies {
        &self.proxies
    }

    /// The type of the values of an enumeration
    fn enum_type(&self, of: &Type) -> Option<Primitive> {
        let Type::Class(id) = of.definition() else { return None };
        let module = &self.modules[self.modules.partition_point(|m| m.first_type <= *id).checked_sub(1)?];
        for row in module.list(TYPE_DEF, id - module.first_type + 1, 4, FIELD) {
            if module.cell(FIELD, row, 0) as u16 & field_flags::STATIC == 0 {
                return match field_type(module, row) {
                    (Type::Primitive(primitive), _) => Some(primitive),
                    _ => None,
                };
            }
        }
        None
    }
}

fn find_reference(module: &Module, code: &Code, row: u32, depth: u32) -> Type {
    let (namespace, name) = (module.text(TYPE_REF, row, 2), module.text(TYPE_REF, row, 1));
    if let Some(primitive) = Primitive::from_name(name).filter(|_| namespace == "System") {
        return Type::Primitive(primitive);
    }
    let scope = module.token(TYPE_REF, row, 0);
    let missing = |assembly: &str, parent: Option<Type>| {
        // Whether it is a structure is only known from signatures. The most important ones have known names.
        let is_value = namespace == "System" && matches!(name, "Nullable`1" | "DateTime" | "TimeSpan" | "Decimal" | "Guid");
        Type::Missing(Arc::new(MissingType { assembly: assembly.into(), namespace: namespace.into(), name: name.into(), parent, is_value }))
    };
    if scope.table == TYPE_REF && depth < 20 {
        let parent = find_reference(module, code, scope.row, depth + 1);
        if let Type::Class(id) = parent {
            let nested = code.get(id).nested.iter().find(|&&n| &*code.get(n).name == name);
            if let Some(&nested) = nested {
                return Type::Class(nested);
            }
        }
        return missing("", Some(parent));
    }
    let assembly = match scope.table {
        ASSEMBLY_REF => module.text(ASSEMBLY_REF, scope.row, 6),
        _ => &module.name,
    };
    // Some assemblies only say that a type is in another assembly.
    match code.find(Some(assembly), namespace, name).or_else(|| code.find(None, namespace, name)) {
        Some(id) => Type::Class(id),
        None => missing(assembly, None),
    }
}

impl Module {
    /// The number of the type which contains a method or field. The column says where the members of each type begin.
    pub fn owner_of(&self, table: usize, column: usize, member: u32) -> u32 {
        debug_assert!(matches!(table, METHOD | FIELD));
        let (mut low, mut high) = (1, self.count(TYPE_DEF) + 1);
        while low + 1 < high {
            let middle = low.midpoint(high);
            if self.cell(TYPE_DEF, middle, column) <= member {
                low = middle;
            } else {
                high = middle;
            }
        }
        low
    }

    pub fn field_signature(&self, data: &[u8]) -> Type {
        let mut signature = self.signature(data);
        let _ = signature.reader.u8();
        signature.read_type().unwrap_or(Type::OBJECT)
    }
}

fn field_type(module: &Module, row: u32) -> (Type, bool) {
    let mut signature = module.signature(module.blob(FIELD, row, 2));
    let _ = signature.reader.u8();
    let result = signature.read_type().unwrap_or(Type::OBJECT);
    (result, signature.is_volatile)
}

struct Builder<'a> {
    dotnet: &'a DotNet,
    module: &'a Module,
    code: &'a Code,
    /// The rows of other tables which belong to a row
    attributes: HashMap<Token, Vec<u32>>,
    constants: HashMap<Token, u32>,
    generic_parameters: HashMap<Token, Vec<u32>>,
    constraints: HashMap<u32, Vec<u32>>,
    interfaces: HashMap<u32, Vec<u32>>,
    semantics: HashMap<Token, Vec<u32>>,
    implementations: HashMap<Token, Vec<u32>>,
    property_maps: HashMap<u32, u32>,
    event_maps: HashMap<u32, u32>,
    offsets: HashMap<u32, u32>,
    imports: HashMap<Token, u32>,
}

impl<'a> Builder<'a> {
    fn new(dotnet: &'a DotNet, module: &'a Module, code: &'a Code) -> Self {
        let by_token = |table: usize, column: usize| {
            let mut result: HashMap<Token, Vec<u32>> = HashMap::new();
            for row in 1..=module.count(table) {
                result.entry(module.token(table, row, column)).or_default().push(row);
            }
            result
        };
        let by_row = |table: usize| {
            let mut result: HashMap<u32, Vec<u32>> = HashMap::new();
            for row in 1..=module.count(table) {
                result.entry(module.cell(table, row, 0)).or_default().push(row);
            }
            result
        };
        let map = |table: usize| (1..=module.count(table)).map(|row| (module.cell(table, row, 0), row)).collect();
        Self {
            dotnet,
            module,
            code,
            attributes: by_token(CUSTOM_ATTRIBUTE, 0),
            constants: (1..=module.count(CONSTANT)).map(|row| (module.token(CONSTANT, row, 1), row)).collect(),
            generic_parameters: by_token(GENERIC_PARAM, 2),
            constraints: by_row(GENERIC_CONSTRAINT),
            interfaces: by_row(INTERFACE_IMPL),
            semantics: by_token(METHOD_SEMANTICS, 2),
            implementations: by_token(METHOD_IMPL, 1),
            property_maps: map(PROPERTY_MAP),
            event_maps: map(EVENT_MAP),
            offsets: (1..=module.count(FIELD_LAYOUT))
                .map(|row| (module.cell(FIELD_LAYOUT, row, 1), module.cell(FIELD_LAYOUT, row, 0)))
                .collect(),
            imports: (1..=module.count(IMPL_MAP)).map(|row| (module.token(IMPL_MAP, row, 1), row)).collect(),
        }
    }

    fn build(&self) -> Vec<TypeDef> {
        (1..=self.module.count(TYPE_DEF)).map(|row| self.build_type(row)).collect()
    }

    fn generic_parameters(&self, owner: Token) -> Vec<GenericParameter> {
        let mut rows = self.generic_parameters.get(&owner).cloned().unwrap_or_default();
        rows.sort_by_key(|&row| self.module.cell(GENERIC_PARAM, row, 0));
        rows.into_iter()
            .map(|row| GenericParameter {
                name: self.module.name(GENERIC_PARAM, row, 3),
                flags: self.module.cell(GENERIC_PARAM, row, 1) as u16,
                constraints: self
                    .constraints
                    .get(&row)
                    .into_iter()
                    .flatten()
                    .map(|&c| self.module.type_of(self.module.token(GENERIC_CONSTRAINT, c, 1)))
                    .collect(),
                attributes: self.attributes(Token { table: GENERIC_PARAM, row }),
            })
            .collect()
    }

    fn constant(&self, owner: Token) -> Option<Constant> {
        let row = *self.constants.get(&owner)?;
        let kind = self.module.cell(CONSTANT, row, 0) as u8;
        let data = self.module.blob(CONSTANT, row, 2);
        if kind == 0x0e {
            let units: Vec<u16> = data.as_chunks::<2>().0.iter().map(|&b| u16::from_le_bytes(b)).collect();
            return Some(Constant::String(String::from_utf16_lossy(&units)));
        }
        match Primitive::from_element_type(kind) {
            Some(primitive) => read_constant(&mut Reader::little(data), primitive).ok(),
            // A class can only be null.
            None => Some(Constant::Null),
        }
    }

    fn build_type(&self, row: u32) -> TypeDef {
        let module = self.module;
        let id = module.first_type + row - 1;
        let skeleton = &self.code.types[id as usize];
        let parent = module.token(TYPE_DEF, row, 3);
        let parent = (parent.row != 0).then(|| module.type_of(parent));
        let parent_name = parent.as_ref().and_then(|p| self.code.name_of(p)).unwrap_or_default();
        let kind = match parent_name {
            _ if skeleton.flags & type_flags::INTERFACE != 0 => Kind::Interface,
            ("System", "Enum") => Kind::Enum,
            ("System", "ValueType") if &*skeleton.name != "Enum" => Kind::Struct,
            ("System", "MulticastDelegate") => Kind::Delegate,
            _ => Kind::Class,
        };
        let methods = module.list(TYPE_DEF, row, 5, METHOD);
        let first_method = methods.start;
        let accessor = |owner: Token, kind: u32| {
            let rows = self.semantics.get(&owner).into_iter().flatten();
            let method =
                rows.filter(|&&r| module.cell(METHOD_SEMANTICS, r, 0) & kind != 0).map(|&r| module.cell(METHOD_SEMANTICS, r, 1)).next();
            method.and_then(|m| m.checked_sub(first_method))
        };
        let properties = self.property_maps.get(&row).map_or(0..0, |&map| module.list(PROPERTY_MAP, map, 1, PROPERTY));
        let events = self.event_maps.get(&row).map_or(0..0, |&map| module.list(EVENT_MAP, map, 1, EVENT));
        TypeDef {
            assembly: skeleton.assembly,
            namespace: skeleton.namespace.clone(),
            name: skeleton.name.clone(),
            flags: skeleton.flags,
            kind,
            parent,
            interfaces: self
                .interfaces
                .get(&row)
                .into_iter()
                .flatten()
                .map(|&i| module.type_of(module.token(INTERFACE_IMPL, i, 1)))
                .collect(),
            generic_parameters: self.generic_parameters(Token { table: TYPE_DEF, row }),
            declaring: None,
            nested: Vec::new(),
            fields: module
                .list(TYPE_DEF, row, 4, FIELD)
                .map(|field| {
                    let (field_type, is_volatile) = field_type(module, field);
                    let token = Token { table: FIELD, row: field };
                    Field {
                        name: module.name(FIELD, field, 1),
                        flags: module.cell(FIELD, field, 0) as u16,
                        field_type,
                        is_volatile,
                        constant: self.constant(token),
                        offset: self.offsets.get(&field).copied(),
                        attributes: self.attributes(token),
                    }
                })
                .collect(),
            methods: methods.map(|method| self.build_method(method)).collect(),
            properties: properties
                .map(|property| {
                    let token = Token { table: PROPERTY, row: property };
                    let property_type =
                        module.signature(module.blob(PROPERTY, property, 2)).read_method().map_or(Type::OBJECT, |s| s.result);
                    Property {
                        name: module.name(PROPERTY, property, 1),
                        property_type,
                        getter: accessor(token, 2),
                        setter: accessor(token, 1),
                        attributes: self.attributes(token),
                    }
                })
                .collect(),
            events: events
                .map(|event| {
                    let token = Token { table: EVENT, row: event };
                    Event {
                        name: module.name(EVENT, event, 1),
                        event_type: module.type_of(module.token(EVENT, event, 2)),
                        adder: accessor(token, 8),
                        remover: accessor(token, 0x10),
                        attributes: self.attributes(token),
                    }
                })
                .collect(),
            attributes: self.attributes(Token { table: TYPE_DEF, row }),
        }
    }

    fn build_method(&self, row: u32) -> Method {
        let module = self.module;
        let signature = module.signature(module.blob(METHOD, row, 4)).read_method();
        let signature =
            signature.unwrap_or(MethodSignature { has_this: false, generic_count: 0, result: Type::VOID, parameters: Vec::new() });
        let mut parameters: Vec<Parameter> = signature
            .parameters
            .into_iter()
            .enumerate()
            .map(|(i, parameter_type)| Parameter {
                name: format!("p{i}").into(),
                flags: 0,
                parameter_type,
                default: None,
                attributes: Vec::new(),
            })
            .collect();
        let mut return_attributes = Vec::new();
        for param in module.list(METHOD, row, 5, PARAM) {
            let token = Token { table: PARAM, row: param };
            match module.cell(PARAM, param, 1) as usize {
                0 => return_attributes = self.attributes(token),
                number => {
                    if let Some(parameter) = parameters.get_mut(number - 1) {
                        parameter.flags = module.cell(PARAM, param, 0) as u16;
                        parameter.name = module.name(PARAM, param, 2);
                        parameter.default = self.constant(token);
                        parameter.attributes = self.attributes(token);
                    }
                }
            }
        }
        let token = Token { table: METHOD, row };
        let overrides = self.implementations.get(&token).into_iter().flatten().filter_map(|&implementation| {
            let declaration = module.token(METHOD_IMPL, implementation, 2);
            Some(match declaration.table {
                MEMBER_REF => (module.type_of(module.token(MEMBER_REF, declaration.row, 0)), module.name(MEMBER_REF, declaration.row, 1)),
                METHOD => {
                    let owner = module.owner_of(METHOD, 5, declaration.row);
                    (Type::Class(module.first_type + owner - 1), module.name(METHOD, declaration.row, 3))
                }
                _ => return None,
            })
        });
        let address = module.cell(METHOD, row, 0);
        let implementation = module.cell(METHOD, row, 1) as u16;
        // The lowest bits say whether it is code for .NET.
        let body = if address == 0 || implementation & 3 != 0 { None } else { module.offset(address) };
        Method {
            name: module.name(METHOD, row, 3),
            flags: module.cell(METHOD, row, 2) as u16,
            implementation,
            return_type: signature.result,
            parameters,
            generic_parameters: self.generic_parameters(token),
            attributes: self.attributes(token),
            return_attributes,
            overrides: overrides.collect(),
            import: self.imports.get(&token).map(|&row| {
                let library = module.cell(IMPL_MAP, row, 3);
                (module.name(MODULE_REF, library, 0), module.name(IMPL_MAP, row, 2))
            }),
            body: body.map_or(Body::None, |offset| Body::Managed(offset as u32)),
        }
    }

    fn attributes(&self, owner: Token) -> Vec<Attribute> {
        let module = self.module;
        let rows = self.attributes.get(&owner).into_iter().flatten();
        rows.map(|&row| {
            let constructor = module.token(CUSTOM_ATTRIBUTE, row, 1);
            let (attribute_type, signature) = match constructor.table {
                METHOD => {
                    let owner = module.owner_of(METHOD, 5, constructor.row);
                    (Type::Class(module.first_type + owner.max(1) - 1), module.blob(METHOD, constructor.row, 4))
                }
                _ => (module.type_of(module.token(MEMBER_REF, constructor.row, 0)), module.blob(MEMBER_REF, constructor.row, 2)),
            };
            let mut attribute = Attribute { attribute_type, arguments: Vec::new(), named: Vec::new(), is_complete: true };
            let result = module
                .signature(signature)
                .read_method()
                .and_then(|signature| self.read_attribute(module.blob(CUSTOM_ATTRIBUTE, row, 2), &signature.parameters, &mut attribute));
            attribute.is_complete = result.is_ok();
            attribute
        })
        .collect()
    }

    fn read_attribute(&self, data: &[u8], parameters: &[Type], result: &mut Attribute) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut reader = Reader::little(data);
        if reader.u16()? != 1 {
            bail!("an attribute is damaged");
        }
        for parameter in parameters {
            result.arguments.push(self.read_argument(&mut reader, parameter)?);
        }
        for _ in 0..reader.u16()? {
            // Whether it is a field or a property does not matter in the source code.
            reader.u8()?;
            let argument_type = self.read_argument_type(&mut reader)?;
            let name = read_text(&mut reader)?.unwrap_or_default();
            result.named.push((name.into(), self.read_argument(&mut reader, &argument_type)?));
        }
        Ok(())
    }

    fn read_argument_type(&self, reader: &mut Reader) -> Result<Type> {
        Ok(match reader.u8()? {
            0x1d => Type::Array(Arc::new(self.read_argument_type(reader)?)),
            // The type `Type` and boxed values
            0x50 => self.type_type(),
            0x51 => Type::OBJECT,
            0x55 => self.find_type(&read_text(reader)?.unwrap_or_default()),
            kind => match Primitive::from_element_type(kind) {
                Some(primitive) => Type::Primitive(primitive),
                None => bail!("the kind {kind:#x} of arguments is not known"),
            },
        })
    }

    fn type_type(&self) -> Type {
        match self.code.find(None, "System", "Type") {
            Some(id) => Type::Class(id),
            None => Type::Missing(Arc::new(MissingType {
                assembly: "mscorlib".into(),
                namespace: "System".into(),
                name: "Type".into(),
                parent: None,
                is_value: false,
            })),
        }
    }

    /// Finds a type by its complete name, which can be followed by the name of an assembly.
    fn find_type(&self, name: &str) -> Type {
        // `Name`2[[A, assembly],[B, assembly]], assembly`
        if let Some(start) = name.find("[[") {
            let mut depth = 0;
            let mut part = start + 2;
            let mut arguments = Vec::new();
            for (index, letter) in name.char_indices().skip_while(|(i, _)| *i < start) {
                match letter {
                    '[' => {
                        depth += 1;
                        if depth == 2 {
                            part = index + 1;
                        }
                    }
                    ']' => {
                        depth -= 1;
                        if depth == 1 && part <= index {
                            arguments.push(self.find_type(&name[part..index]));
                        }
                        if depth == 0 {
                            let of = self.find_type(&format!("{}{}", &name[..start], &name[index + 1..]));
                            return match of {
                                Type::Array(of) => Type::Array(Arc::new(Type::Generic(Arc::new(((*of).clone(), arguments))))),
                                of => Type::Generic(Arc::new((of, arguments))),
                            };
                        }
                    }
                    _ => {}
                }
            }
        }
        let bracket = name.rfind(']').unwrap_or(0);
        let end = name[bracket..].find(',').map_or(name.len(), |i| bracket + i);
        let (name, assembly) = (&name[..end], name[end..].trim_start_matches([',', ' ']).split(',').next().unwrap_or_default());
        let (name, is_array) = name.strip_suffix("[]").map_or((name, false), |n| (n, true));
        let (outer, _) = name.split_once('+').unwrap_or((name, ""));
        let split = outer.find('`').unwrap_or(outer.len());
        let split = outer[..split].rfind('.');
        let (namespace, short) = split.map_or(("", name), |i| (&name[..i], &name[i + 1..]));
        let found = if namespace == "System" { Primitive::from_name(short).map(Type::Primitive) } else { None };
        let assembly = if assembly.is_empty() { &self.module.name } else { assembly };
        let found = found.or_else(|| {
            self.code.find(Some(assembly), namespace, short).or_else(|| self.code.find(None, namespace, short)).map(Type::Class)
        });
        let found = found.unwrap_or_else(|| {
            Type::Missing(Arc::new(MissingType {
                assembly: assembly.into(),
                namespace: namespace.into(),
                name: short.replace('+', ".").into(),
                parent: None,
                is_value: false,
            }))
        });
        if is_array { Type::Array(Arc::new(found)) } else { found }
    }

    fn read_argument(&self, reader: &mut Reader, of: &Type) -> Result<Argument> {
        match of {
            Type::Primitive(Primitive::String) => Ok(Argument::Constant(read_text(reader)?.map_or(Constant::Null, Constant::String))),
            Type::Primitive(Primitive::Object) => {
                let actual = self.read_argument_type(reader)?;
                self.read_argument(reader, &actual)
            }
            Type::Primitive(primitive) => Ok(Argument::Constant(read_constant(reader, *primitive)?)),
            Type::Array(element) => {
                let count = reader.u32()?;
                if count == u32::MAX {
                    return Ok(Argument::Constant(Constant::Null));
                }
                let items = (0..count).map(|_| self.read_argument(reader, element)).collect::<Result<_>>()?;
                Ok(Argument::Array(Some((**element).clone()), items))
            }
            _ if self.code.is(of, "System", "Type") => {
                Ok(read_text(reader)?.map_or(Argument::Constant(Constant::Null), |name| Argument::Type(self.find_type(&name))))
            }
            _ => {
                let primitive = self.dotnet.enum_type(of).or_else(|| self.code.enum_type(of)).unwrap_or(Primitive::I32);
                Ok(Argument::Enum(of.clone(), read_constant(reader, primitive)?))
            }
        }
    }
}

fn read_text(reader: &mut Reader) -> Result<Option<String>> {
    if reader.data().get(reader.position()) == Some(&0xff) {
        reader.u8()?;
        return Ok(None);
    }
    let length = compressed(reader)?;
    Ok(Some(String::from_utf8_lossy(reader.bytes(length as usize)?).into_owned()))
}

pub fn read_constant(r: &mut Reader, primitive: Primitive) -> Result<Constant> {
    Ok(match primitive {
        Primitive::Bool => Constant::Bool(r.u8()? != 0),
        Primitive::Char => Constant::Char(r.u16()?),
        Primitive::I8 => Constant::I8(r.i8()?),
        Primitive::U8 => Constant::U8(r.u8()?),
        Primitive::I16 => Constant::I16(r.i16()?),
        Primitive::U16 => Constant::U16(r.u16()?),
        Primitive::I32 => Constant::I32(r.i32()?),
        Primitive::U32 => Constant::U32(r.u32()?),
        Primitive::I64 => Constant::I64(r.i64()?),
        Primitive::U64 => Constant::U64(r.u64()?),
        Primitive::F32 => Constant::F32(r.f32()?),
        Primitive::F64 => Constant::F64(r.f64()?),
        other => bail!("{other:?} is not the type of a constant"),
    })
}
