//! Reads programs for Direct3D 11.
//!
//! A program is a container with the descriptions of its inputs and outputs, and the code. The code works with registers of
//! four components without a type, so all of them are floating point numbers at first. `retype` finds better types later.

use ripper_io::{Error, Result, UnityVersion};

use crate::blob::{self, Field, Parameters, Program};
use crate::ir::*;
use crate::vulkan::{clean_name, input_name, split_index};

/// The kinds of operands
mod operand {
    pub const TEMP: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const OUTPUT: u32 = 2;
    pub const INDEXABLE_TEMP: u32 = 3;
    pub const IMMEDIATE: u32 = 4;
    pub const SAMPLER: u32 = 6;
    pub const RESOURCE: u32 = 7;
    pub const CONSTANT_BUFFER: u32 = 8;
    pub const CONSTANT_TABLE: u32 = 9;
    pub const PRIMITIVE_ID: u32 = 11;
    pub const DEPTH: u32 = 12;
    pub const NULL: u32 = 13;
    pub const COVERAGE_OUTPUT: u32 = 15;
    pub const WRITABLE: u32 = 30;
    pub const COVERAGE_INPUT: u32 = 35;
    pub const DEPTH_GREATER: u32 = 38;
    pub const DEPTH_LESS: u32 = 39;
}

const ALL: [u8; 4] = [0, 1, 2, 3];

#[derive(Clone, Debug)]
enum Selection {
    None,
    /// The components which are written
    Mask(Vec<u8>),
    /// The component which is read for each one of the instruction
    Swizzle([u8; 4]),
}

#[derive(Clone, Debug)]
struct Index {
    number: u32,
    /// A register whose value is added
    relative: Option<Box<Operand>>,
}

#[derive(Clone, Debug)]
struct Operand {
    kind: u32,
    selection: Selection,
    indices: Vec<Index>,
    numbers: Vec<u32>,
    is_negative: bool,
    is_absolute: bool,
}

impl Operand {
    fn register(&self) -> u32 {
        self.indices.first().map_or(0, |i| i.number)
    }

    fn mask(&self) -> Vec<u8> {
        match &self.selection {
            Selection::Mask(components) => components.clone(),
            Selection::Swizzle(components) => components.to_vec(),
            Selection::None => vec![0],
        }
    }
}

#[derive(Debug)]
struct Instruction {
    code: u32,
    token: u32,
    operands: Vec<Operand>,
    /// The offset in texels for samples
    offset: [i32; 3],
    /// The rest of a declaration
    rest: Vec<u32>,
}

/// An input or output from the description of the program
#[derive(Clone, Debug)]
struct Element {
    semantic: String,
    base: Base,
    register: u32,
    first: u8,
    size: u8,
    variable: Option<VarId>,
}

/// A constant buffer, whose values are added when they are used
struct Constants<'a> {
    slot: u32,
    name: String,
    fields: Vec<&'a Field>,
    members: Vec<(i32, VarId)>,
}

struct Lifter<'a> {
    function: Function,
    parameters: &'a Parameters,
    version: UnityVersion,
    is_fragment: bool,
    instructions: std::iter::Peekable<std::vec::IntoIter<Instruction>>,
    inputs: Vec<Element>,
    outputs: Vec<Element>,
    temps: Vec<VarId>,
    arrays: Vec<(u32, VarId)>,
    table: Option<VarId>,
    constants: Vec<Constants<'a>>,
    textures: Vec<(u32, VarId)>,
    samplers: Vec<(u32, VarId)>,
    buffers: Vec<(u32, bool, VarId, u32)>,
    special: Vec<(u32, VarId)>,
    depth: usize,
}

/// Reads a vertex and a fragment program with their parameters.
pub fn read(vertex: (&Program, &Parameters), fragment: (&Program, &Parameters), version: UnityVersion) -> Result<(Function, Function)> {
    let read = |(program, parameters): (&Program, &Parameters), is_fragment, name: &str| {
        lift(&program.data, parameters, version, is_fragment).map_err(|e| Error::new(format!("{name} program: {e}")))
    };
    Ok((read(vertex, false, "vertex")?, read(fragment, true, "fragment")?))
}

fn word(data: &[u8], at: usize) -> Result<u32> {
    let bytes = at.checked_add(4).and_then(|end| data.get(at..end)).ok_or_else(|| Error::new("the program is cut off"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn unsupported(what: impl std::fmt::Display) -> Error {
    Error::new(format!("{what} is not supported"))
}

fn lift(data: &[u8], parameters: &Parameters, version: UnityVersion, is_fragment: bool) -> Result<Function> {
    // Unity writes a few numbers before the container.
    let start = data.windows(4).take(64).position(|w| w == b"DXBC").ok_or_else(|| Error::new("there is no code"))?;
    let data = &data[start..];
    let (mut inputs, mut outputs, mut code) = (Vec::new(), Vec::new(), None);
    for chunk in 0..word(data, 28)?.min(64) as usize {
        let at = word(data, 32 + chunk * 4)? as usize;
        let size = word(data, at.saturating_add(4))? as usize;
        let content = data.get(at + 8..).and_then(|d| d.get(..size)).ok_or_else(|| Error::new("the program is cut off"))?;
        match &data[at..at + 4] {
            b"ISGN" => inputs = read_signature(content, 24)?,
            b"ISG1" => inputs = read_signature(content, 32)?,
            b"OSGN" => outputs = read_signature(content, 24)?,
            b"OSG1" => outputs = read_signature(content, 32)?,
            b"SHDR" | b"SHEX" => code = Some(content),
            b"DXIL" => return Err(unsupported("code of the newer compiler DXC")),
            _ => {}
        }
    }
    let code = code.ok_or_else(|| Error::new("there is no code"))?;
    let words: Vec<u32> = code.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let kind = words.first().map_or(99, |w| w >> 16);
    if kind != u32::from(!is_fragment) {
        return Err(Error::new(format!("the code is for another kind of program ({kind})")));
    }
    let mut lifter = Lifter {
        function: Function::default(),
        parameters,
        version,
        is_fragment,
        instructions: Vec::new().into_iter().peekable(),
        inputs,
        outputs,
        temps: Vec::new(),
        arrays: Vec::new(),
        table: None,
        constants: Vec::new(),
        textures: Vec::new(),
        samplers: Vec::new(),
        buffers: Vec::new(),
        special: Vec::new(),
        depth: 0,
    };
    for index in 0..lifter.outputs.len() {
        lifter.varying(index, false);
    }
    let instructions = lifter.decode(words.get(2..).unwrap_or_default())?;
    lifter.instructions = instructions.into_iter().peekable();
    let (body, _) = lifter.block(&[])?;
    let mut function = lifter.function;
    function.body = body;
    for mut constants in lifter.constants {
        constants.members.sort_unstable();
        let name = if constants.name.contains("Globals") { String::new() } else { clean_name(&constants.name) };
        function.groups.push(Group { name, members: constants.members });
    }
    Ok(function)
}

fn read_signature(data: &[u8], size: usize) -> Result<Vec<Element>> {
    // The newer form has the number of a stream before the other values.
    let skipped = if size == 32 { 4 } else { 0 };
    let mut result = Vec::new();
    for index in 0..word(data, 0)?.min(256) as usize {
        let at = 8 + index * size + skipped;
        let name = data.get(word(data, at)? as usize..).unwrap_or_default();
        let name: String = name.iter().take_while(|&&b| b != 0).map(|&b| (b as char).to_ascii_uppercase()).collect();
        let (number, kind, register) = (word(data, at + 4)?, word(data, at + 12)?, word(data, at + 16)?);
        let mask = word(data, at + 20)? as u8 & 15;
        if mask == 0 {
            continue;
        }
        let semantic = match name.as_str() {
            "SV_TARGET" => format!("SV_Target{number}"),
            "SV_DEPTH" => "SV_Depth".to_owned(),
            "SV_VERTEXID" => "SV_VertexID".to_owned(),
            "SV_INSTANCEID" => "SV_InstanceID".to_owned(),
            "SV_ISFRONTFACE" => "SV_IsFrontFace".to_owned(),
            "SV_PRIMITIVEID" => "SV_PrimitiveID".to_owned(),
            "SV_SAMPLEINDEX" => "SV_SampleIndex".to_owned(),
            "SV_RENDERTARGETARRAYINDEX" => "SV_RenderTargetArrayIndex".to_owned(),
            "SV_CLIPDISTANCE" => format!("SV_ClipDistance{number}"),
            "SV_CULLDISTANCE" => format!("SV_CullDistance{number}"),
            _ if number > 0 || name == "TEXCOORD" => format!("{name}{number}"),
            _ => name,
        };
        let base = match (semantic.as_str(), kind) {
            ("SV_IsFrontFace", _) => Base::Bool,
            (_, 1) => Base::UInt,
            (_, 2) => Base::Int,
            _ => Base::Float,
        };
        let first = mask.trailing_zeros() as u8;
        result.push(Element { semantic, base, register, first, size: 8 - mask.leading_zeros() as u8 - first, variable: None });
    }
    Ok(result)
}

/// Reads the words of one instruction.
struct Words<'a> {
    words: &'a [u32],
    at: usize,
}

impl Words<'_> {
    fn next(&mut self) -> Result<u32> {
        let word = self.words.get(self.at).copied().ok_or_else(|| Error::new("an instruction is cut off"))?;
        self.at += 1;
        Ok(word)
    }

    fn operand(&mut self, depth: usize) -> Result<Operand> {
        if depth > 4 {
            return Err(Error::new("an operand is too deep"));
        }
        let token = self.next()?;
        let kind = token >> 12 & 0xFF;
        let count = match token & 3 {
            0 => 0,
            1 => 1,
            2 => 4,
            _ => return Err(unsupported("an operand with many components")),
        };
        let bits = token >> 4 & 0xFF;
        let selection = match (count, token >> 2 & 3) {
            (4, 0) => Selection::Mask(ALL.into_iter().filter(|c| bits >> c & 1 != 0).collect()),
            (4, 1) => Selection::Swizzle(ALL.map(|c| (bits >> (c * 2) & 3) as u8)),
            (4, 2) => Selection::Swizzle([(bits & 3) as u8; 4]),
            (4, _) => return Err(unsupported("the selection of components")),
            _ => Selection::None,
        };
        let (mut is_negative, mut is_absolute) = (false, false);
        let mut extended = token >> 31 != 0;
        while extended {
            let more = self.next()?;
            if more & 63 == 1 {
                is_negative = more >> 6 & 1 != 0;
                is_absolute = more >> 7 & 1 != 0;
            }
            extended = more >> 31 != 0;
        }
        let mut numbers = Vec::new();
        if kind == operand::IMMEDIATE {
            for _ in 0..count {
                numbers.push(self.next()?);
            }
        }
        let mut indices = Vec::new();
        for dimension in 0..token >> 20 & 3 {
            let form = token >> (22 + dimension * 3) & 7;
            let number = match form {
                0 | 3 => self.next()?,
                2 => 0,
                _ => return Err(unsupported("an index with 64 bits")),
            };
            let relative = if form >= 2 { Some(Box::new(self.operand(depth + 1)?)) } else { None };
            indices.push(Index { number, relative });
        }
        Ok(Operand { kind, selection, indices, numbers, is_negative, is_absolute })
    }
}

fn is_declaration(code: u32) -> bool {
    matches!(code, 88..=106 | 143..=162)
}

impl<'a> Lifter<'a> {
    /// Splits the code into instructions, and reads the declarations.
    fn decode(&mut self, words: &[u32]) -> Result<Vec<Instruction>> {
        let mut result = Vec::new();
        let mut at = 0;
        while at < words.len() {
            let token = words[at];
            let code = token & 0x7FF;
            let length = if code == 53 { words.get(at + 1).copied().unwrap_or_default() } else { token >> 24 & 0x7F } as usize;
            let content = words.get(at..at + length.max(1)).ok_or_else(|| Error::new("an instruction is cut off"))?;
            at += content.len();
            if code == 53 {
                // Other data, such as comments, does not change the program.
                if token >> 11 == 3 {
                    self.read_table(content.get(2..).unwrap_or_default());
                }
                continue;
            }
            let mut reader = Words { words: content, at: 1 };
            let mut offset = [0; 3];
            let mut extended = token >> 31 != 0;
            while extended {
                let more = reader.next()?;
                if more & 63 == 1 {
                    offset = [9, 13, 17].map(|bit| ((more >> bit & 15) as i32) << 28 >> 28);
                }
                extended = more >> 31 != 0;
            }
            let mut instruction = Instruction { code, token, operands: Vec::new(), offset, rest: Vec::new() };
            // These have only numbers.
            let has_operands = !matches!(code, 104..=106);
            while reader.at < content.len() {
                if !has_operands || is_declaration(code) && !instruction.operands.is_empty() {
                    instruction.rest.push(reader.next()?);
                } else {
                    instruction.operands.push(reader.operand(0)?);
                }
            }
            if is_declaration(code) {
                self.declare(&instruction)?;
            } else {
                result.push(instruction);
            }
        }
        Ok(result)
    }

    fn read_table(&mut self, words: &[u32]) {
        let rows = words.chunks_exact(4).map(|row| Expr::new(Kind::Number(row.to_vec()), Type::floats(4)));
        let table: Vec<Expr> = rows.collect();
        let ty = Type::Array(Box::new(Type::floats(4)), table.len() as u32);
        let mut variable = Variable::new("table", ty, Storage::Local);
        variable.table = table;
        self.table = Some(self.function.add(variable));
    }

    fn declare(&mut self, i: &Instruction) -> Result<()> {
        let first = i.operands.first();
        let register = first.map_or(0, Operand::register);
        match i.code {
            // Textures
            88 => {
                let kind = texture_type(i.token >> 11 & 31, i.rest.first().copied().unwrap_or_default(), false)?;
                let name = self.texture_name(register);
                self.add_texture(register, name, kind);
            }
            89 => self.declare_constants(register),
            90 => self.declare_sampler(register, i.token >> 11 & 15 == 1),
            // Inputs of a fragment program with the way in which they change between the corners
            98..=100 => {
                let modifiers = match i.token >> 11 & 15 {
                    1 => "nointerpolation",
                    3 => "centroid",
                    4 => "noperspective",
                    6 => "sample",
                    _ => "",
                };
                let mask = first.map(Operand::mask).unwrap_or_default();
                for index in 0..self.inputs.len() {
                    let element = &self.inputs[index];
                    if element.register == register && mask.iter().any(|&c| c >= element.first && c < element.first + element.size) {
                        let id = self.varying(index, true);
                        // The parameters for special values have none.
                        if !matches!(self.function.variables[id].ty.base(), Some(Base::Bool)) && !modifiers.is_empty() {
                            self.function.variables[id].modifiers = modifiers;
                        }
                    }
                }
            }
            104 => {
                for number in 0..i.rest.first().copied().unwrap_or_default().min(4096) {
                    let id = self.function.add(Variable::new(format!("r{number}"), Type::floats(4), Storage::Local));
                    self.temps.push(id);
                }
            }
            105 => {
                let [number, count, _] = i.rest[..] else { return Err(Error::new("a declaration is cut off")) };
                let ty = Type::Array(Box::new(Type::floats(4)), count);
                self.arrays.push((number, self.function.add(Variable::new(format!("x{number}"), ty, Storage::Local))));
            }
            106 if i.token >> 13 & 1 != 0 => self.function.attributes.push("[earlydepthstencil]".to_owned()),
            156 => {
                let kind = texture_type(i.token >> 11 & 31, i.rest.first().copied().unwrap_or_default(), true)?;
                let name = self.writable_name(register);
                let id = self.function.add(Variable::new(name, Type::Texture(kind), Storage::Global));
                self.buffers.push((register, true, id, 0));
            }
            158 | 162 => {
                let stride = i.rest.first().copied().unwrap_or_default();
                self.declare_structured(register, stride, i.code == 158)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn texture_name(&self, register: u32) -> String {
        let known = self.parameters.textures.iter().find(|t| t.slot as u32 == register);
        known.map_or_else(|| format!("_Texture{register}"), |t| clean_name(&t.name))
    }

    fn writable_name(&self, register: u32) -> String {
        let known = self.parameters.writable.iter().find(|t| t.1 as u32 == register);
        known.map_or_else(|| format!("_Writable{register}"), |t| clean_name(&t.0))
    }

    fn add_texture(&mut self, register: u32, name: String, kind: TextureType) {
        let id = self.function.add(Variable::new(name, Type::Texture(kind), Storage::Global));
        self.textures.push((register, id));
    }

    fn declare_sampler(&mut self, register: u32, compares: bool) {
        let owner = self.parameters.textures.iter().find(|t| t.sampler >= 0 && t.sampler as u32 == register);
        let own = self.parameters.samplers.iter().find(|s| s.1 as u32 == register);
        let name = match (own, owner) {
            (Some(own), _) => blob::sampler_name(own.0),
            (None, Some(texture)) => format!("sampler{}", clean_name(&texture.name)),
            (None, None) => format!("sampler_{register}"),
        };
        let id = self.function.add(Variable::new(name, Type::Sampler(compares), Storage::Global));
        self.samplers.push((register, id));
    }

    fn declare_constants(&mut self, slot: u32) {
        let parameters = self.parameters;
        let name = parameters.buffer_slots.iter().find(|b| b.1 as u32 == slot).map(|b| b.0.clone());
        let name = name.unwrap_or_else(|| format!("Buffer{slot}"));
        let fields = parameters.buffers.iter().filter(|b| b.name == name).flat_map(|b| &b.fields).filter(|f| !f.name.is_empty()).collect();
        self.constants.push(Constants { slot, name, fields, members: Vec::new() });
    }

    /// The names of the values in a structured buffer are not known.
    fn declare_structured(&mut self, register: u32, stride: u32, is_writable: bool) -> Result<()> {
        let known = self.parameters.structured.iter().find(|b| b.1 as u32 == register && !is_writable);
        let name = if is_writable {
            self.writable_name(register)
        } else {
            known.map_or_else(|| format!("_Buffer{register}"), |b| clean_name(&b.0))
        };
        if stride == 0 || stride % 4 != 0 || stride > 2048 {
            return Err(unsupported("a structure of this size"));
        }
        let element = if stride <= 16 {
            Type::floats((stride / 4) as u8)
        } else {
            let sizes = (0..stride.div_ceil(16)).map(|n| ((stride - n * 16) / 4).min(4) as u8);
            let fields = sizes.enumerate().map(|(n, size)| (format!("value{n}"), Type::floats(size))).collect();
            self.function.structures.push(Structure { name: format!("{name}_Type"), fields });
            Type::Struct(self.function.structures.len() - 1)
        };
        let id = self.function.add(Variable::new(name, Type::Buffer(Box::new(element), is_writable), Storage::Global));
        self.buffers.push((register, is_writable, id, stride));
        Ok(())
    }

    /// The variable for an input or output
    fn varying(&mut self, index: usize, is_input: bool) -> VarId {
        let element = if is_input { &self.inputs[index] } else { &self.outputs[index] };
        if let Some(id) = element.variable {
            return id;
        }
        let semantic = element.semantic.clone();
        let name = match semantic.as_str() {
            "SV_POSITION" => "position".to_owned(),
            "SV_Target0" => "color".to_owned(),
            "SV_Depth" => "depth".to_owned(),
            "SV_VertexID" => "vertexID".to_owned(),
            "SV_InstanceID" => "instanceID".to_owned(),
            "SV_IsFrontFace" => "isFrontFace".to_owned(),
            "SV_PrimitiveID" => "primitiveID".to_owned(),
            "SV_SampleIndex" => "sampleIndex".to_owned(),
            other => match other.strip_prefix("SV_") {
                Some(rest) if rest.starts_with("Target") => rest.replacen("Target", "color", 1),
                Some(rest) => rest[..1].to_lowercase() + &rest[1..],
                None if is_input && !self.is_fragment => input_name(other),
                None => clean_name(&other.to_lowercase()),
            },
        };
        let ty = Type::Vector(element.base, if element.base == Base::Bool { 1 } else { element.size });
        let mut variable = Variable::new(name, ty, if is_input { Storage::Input } else { Storage::Output });
        variable.semantic = semantic;
        let id = self.function.add(variable);
        if is_input { &mut self.inputs[index] } else { &mut self.outputs[index] }.variable = Some(id);
        id
    }

    /// An input or output which has an operand of its own
    fn special(&mut self, kind: u32) -> Result<Expr> {
        if let Some(known) = self.special.iter().find(|s| s.0 == kind) {
            return Ok(self.function.var(known.1));
        }
        let (name, semantic, ty, storage) = match kind {
            operand::DEPTH => ("depth", "SV_Depth", Type::FLOAT, Storage::Output),
            operand::DEPTH_GREATER => ("depth", "SV_DepthGreaterEqual", Type::FLOAT, Storage::Output),
            operand::DEPTH_LESS => ("depth", "SV_DepthLessEqual", Type::FLOAT, Storage::Output),
            operand::COVERAGE_OUTPUT => ("coverage", "SV_Coverage", Type::Vector(Base::UInt, 1), Storage::Output),
            operand::COVERAGE_INPUT => ("coverageIn", "SV_Coverage", Type::Vector(Base::UInt, 1), Storage::Input),
            operand::PRIMITIVE_ID => ("primitiveID", "SV_PrimitiveID", Type::Vector(Base::UInt, 1), Storage::Input),
            other => return Err(unsupported(format!("an operand of the kind {other}"))),
        };
        // The depth is in the description too, but without a register.
        let known = self.function.variables.iter().position(|v| v.storage == storage && v.semantic.eq_ignore_ascii_case(semantic));
        let id = known.unwrap_or_else(|| {
            let mut variable = Variable::new(name, ty, storage);
            variable.semantic = semantic.to_owned();
            self.function.add(variable)
        });
        self.special.push((kind, id));
        Ok(self.function.var(id))
    }

    /// Some components of an operand, for the given components of the instruction
    fn source(&mut self, operand: &Operand, components: &[u8], base: Base) -> Result<Expr> {
        let selected: Vec<u8> = match &operand.selection {
            Selection::None => vec![0; components.len()],
            Selection::Mask(_) => components.to_vec(),
            Selection::Swizzle(swizzle) => components.iter().map(|&c| swizzle[c as usize & 3]).collect(),
        };
        let mut value = self.raw(operand, &selected)?.with_bits_of(base);
        if operand.is_absolute {
            let ty = value.ty.clone();
            value = Expr::call("abs", vec![value], ty);
        }
        if operand.is_negative {
            value = if base == Base::UInt {
                Expr::unary(Unary::Negate, value.with_bits_of(Base::Int)).with_bits_of(base)
            } else {
                Expr::unary(Unary::Negate, value)
            };
        }
        Ok(value)
    }

    fn raw(&mut self, operand: &Operand, components: &[u8]) -> Result<Expr> {
        let register = operand.register();
        match operand.kind {
            operand::TEMP => {
                let id = *self.temps.get(register as usize).ok_or_else(|| Error::new("unknown register"))?;
                Ok(self.function.var(id).swizzled(components))
            }
            operand::IMMEDIATE => {
                let numbers = components.iter().map(|&c| operand.numbers.get(c as usize).or(operand.numbers.first()).copied().unwrap_or(0));
                Ok(Expr::new(Kind::Number(numbers.collect()), Type::floats(components.len() as u8)))
            }
            operand::INPUT => {
                if operand.indices.len() != 1 || operand.indices[0].relative.is_some() {
                    return Err(unsupported("an input with a computed number"));
                }
                self.varyings(register, components, true)
            }
            operand::OUTPUT => self.varyings(register, components, false),
            operand::INDEXABLE_TEMP | operand::CONSTANT_TABLE => {
                let index = operand.indices.last().ok_or_else(|| Error::new("an index is missing"))?;
                let index = self.index(index)?;
                let id = if operand.kind == operand::CONSTANT_TABLE {
                    self.table
                } else {
                    self.arrays.iter().find(|a| a.0 == register).map(|a| a.1)
                };
                let id = id.ok_or_else(|| Error::new("unknown register"))?;
                Ok(self.function.var(id).index(index).swizzled(components))
            }
            operand::CONSTANT_BUFFER => {
                let [_, index] = &operand.indices[..] else { return Err(unsupported("an array of constant buffers")) };
                self.constant(register, index, components)
            }
            other => Ok(self.special(other)?.swizzled(&vec![0; components.len()])),
        }
    }

    fn index(&mut self, index: &Index) -> Result<Expr> {
        let number = Expr::int(index.number as i32);
        let Some(relative) = &index.relative else { return Ok(number) };
        let value = self.source(relative, &[0], Base::Int)?;
        Ok(if index.number == 0 { value } else { Expr::binary(Binary::Add, value, number) })
    }

    /// Components of a register for inputs or outputs. More than one input can be in a register.
    fn varyings(&mut self, register: u32, components: &[u8], is_input: bool) -> Result<Expr> {
        let mut parts = Vec::new();
        for &component in components {
            let elements = if is_input { &self.inputs } else { &self.outputs };
            let found = elements.iter().position(|e| e.register == register && component >= e.first && component < e.first + e.size);
            // The compiler sometimes copies components which do not exist.
            let Some(index) = found else {
                parts.push(Expr::number(0.0));
                continue;
            };
            let first = elements[index].first;
            let id = self.varying(index, is_input);
            let value = self.function.var(id);
            parts.push(if value.base() == Base::Bool { truth(value) } else { value.swizzled(&[component - first]) });
        }
        let base = parts[0].base();
        let is_same = parts.iter().all(|p| p.base() == base);
        let base = if is_same { base } else { Base::Float };
        Ok(Expr::construct(parts.into_iter().map(|p| p.with_bits_of(base)).collect(), base))
    }

    /// Components of a register of a constant buffer
    fn constant(&mut self, slot: u32, index: &Index, components: &[u8]) -> Result<Expr> {
        let buffer = self.constants.iter().position(|c| c.slot == slot).ok_or_else(|| Error::new("unknown constant buffer"))?;
        let relative = match &index.relative {
            Some(relative) => Some(self.source(relative, &[0], Base::Int)?),
            None => None,
        };
        let mut parts = Vec::new();
        for &component in components {
            let offset = (index.number * 16 + u32::from(component) * 4) as i32;
            let field = self.constants[buffer].fields.iter().copied().find(|f| offset >= f.offset && offset < f.offset + extent(f));
            let (start, ty, name) = match field {
                Some(field) => (field.offset, None, clean_name(&field.name)),
                // The values which the program uses should be known. This keeps the others apart.
                None => {
                    (offset & !15, Some(Type::floats(4)), format!("{}_unnamed{}", clean_name(&self.constants[buffer].name), offset & !15))
                }
            };
            let known = self.constants[buffer].members.iter().find(|m| m.0 == start).map(|m| m.1);
            let id = match known {
                Some(id) => id,
                None => {
                    let ty = match (ty, field) {
                        (Some(ty), _) => ty,
                        (None, Some(field)) => self.field_type(field),
                        (None, None) => Type::floats(4),
                    };
                    let is_taken = self.function.variables.iter().any(|v| v.name == name);
                    let name = if is_taken { format!("{name}_{start}") } else { name };
                    let id = self.function.add(Variable::new(name, ty, Storage::Global));
                    self.constants[buffer].members.push((start, id));
                    id
                }
            };
            let value = self.function.var(id);
            parts.push(match field {
                Some(field) => self.part(value, field, offset - field.offset, relative.as_ref(), true)?,
                None if relative.is_some() => return Err(Error::new("an unknown array in a constant buffer")),
                None => value.swizzled(&[component]),
            });
        }
        let base = parts[0].base();
        let is_same = parts.iter().all(|p| p.base() == base);
        let base = if is_same { base } else { Base::Float };
        Ok(Expr::construct(parts.into_iter().map(|p| p.with_bits_of(base)).collect(), base))
    }

    /// The number at an offset in a field. A computed index selects elements of arrays or columns of matrices.
    fn part(&mut self, value: Expr, field: &Field, offset: i32, relative: Option<&Expr>, is_whole: bool) -> Result<Expr> {
        let size = element_size(field);
        let (registers, column) = (size / 16, offset % 16 / 4);
        if is_whole && field.count > 0 {
            let Some(relative) = relative else {
                return self.part(value.index(Expr::int(offset / size)), field, offset % size, None, false);
            };
            let number = Expr::int(offset / 16);
            let sum = |value: &Expr| {
                if offset < 16 { value.clone() } else { Expr::binary(Binary::Add, value.clone(), number.clone()) }
            };
            if registers <= 1 {
                return self.part(value.index(sum(relative)), field, offset % 16, None, false);
            }
            if field.is_matrix {
                let (matrix, index) = split_index(sum(relative), registers as u32);
                return Ok(value.index(matrix).index(index).swizzled(&[column as u8]));
            }
            // Structures: the index is a multiple of their size.
            let element = Expr::binary(Binary::Divide, relative.clone(), Expr::int(registers));
            let element = if offset < size { element } else { Expr::binary(Binary::Add, element, Expr::int(offset / size)) };
            return self.part(value.index(element), field, offset % size, None, false);
        }
        if !field.fields.is_empty() {
            let found = field.fields.iter().position(|f| offset >= f.offset && offset < f.offset + extent(f));
            let index = found.ok_or_else(|| Error::new("an unknown value in a structure"))?;
            let inner = &field.fields[index];
            let value = self.function.field(value, index);
            return self.part(value, inner, offset - inner.offset, relative, true);
        }
        if field.is_matrix {
            let index = match relative {
                Some(relative) if offset < 16 => relative.clone(),
                Some(relative) => Expr::binary(Binary::Add, relative.clone(), Expr::int(offset / 16)),
                None => Expr::int(offset / 16),
            };
            return Ok(value.index(index).swizzled(&[column as u8]));
        }
        if relative.is_some() {
            return Err(Error::new("a computed index into a single value"));
        }
        Ok(value.swizzled(&[(offset / 4) as u8]))
    }

    fn field_type(&mut self, field: &Field) -> Type {
        let ty = if !field.fields.is_empty() {
            let fields = field.fields.iter().map(|f| (clean_name(&f.name), self.field_type(f))).collect();
            self.function.structures.push(Structure { name: format!("{}_Type", clean_name(&field.name)), fields });
            Type::Struct(self.function.structures.len() - 1)
        } else if field.is_matrix {
            Type::Matrix { rows: field.rows.clamp(1, 4) as u8, columns: field.columns.clamp(1, 4) as u8 }
        } else {
            let base = match field.kind {
                1 | 4 => Base::Int,
                2 | 5 => Base::UInt,
                _ => Base::Float,
            };
            Type::Vector(base, field.columns.clamp(1, 4) as u8)
        };
        if field.count > 0 { Type::Array(Box::new(ty), field.count as u32) } else { ty }
    }

    /// Writes the components which the mask of the operand has.
    fn write(&mut self, operand: &Operand, value: Expr, body: &mut Vec<Stmt>) -> Result<()> {
        let mask = operand.mask();
        match operand.kind {
            operand::NULL => {}
            operand::TEMP => {
                let id = *self.temps.get(operand.register() as usize).ok_or_else(|| Error::new("unknown register"))?;
                body.push(Stmt::Assign(self.function.var(id).swizzled(&mask), value.with_bits_of(Base::Float)));
            }
            operand::INDEXABLE_TEMP => {
                let target = self.raw(operand, &mask)?;
                body.push(Stmt::Assign(target, value.with_bits_of(Base::Float)));
            }
            operand::OUTPUT => {
                for index in 0..self.outputs.len() {
                    let element = self.outputs[index].clone();
                    if element.register != operand.register() {
                        continue;
                    }
                    let end = element.first + element.size;
                    let written: Vec<usize> = (0..mask.len()).filter(|&n| mask[n] >= element.first && mask[n] < end).collect();
                    if written.is_empty() {
                        continue;
                    }
                    let id = self.varying(index, false);
                    let places: Vec<u8> = written.iter().map(|&n| mask[n] - element.first).collect();
                    let parts: Vec<u8> = written.iter().map(|&n| n as u8).collect();
                    let value = value.clone().swizzled(&parts).with_bits_of(element.base);
                    body.push(Stmt::Assign(self.function.var(id).swizzled(&places), value));
                }
            }
            other => {
                let target = self.special(other)?;
                let base = target.base();
                body.push(Stmt::Assign(target, value.with_bits_of(base)));
            }
        }
        Ok(())
    }

    /// Reads statements until one of the instructions, which is returned.
    fn block(&mut self, ends: &[u32]) -> Result<(Vec<Stmt>, Option<Instruction>)> {
        self.depth += 1;
        if self.depth > 100 {
            return Err(Error::new("the program is too deep"));
        }
        let mut body = Vec::new();
        while let Some(i) = self.instructions.next() {
            if ends.contains(&i.code) {
                self.depth -= 1;
                return Ok((body, Some(i)));
            }
            self.statement(&i, &mut body)?;
        }
        self.depth -= 1;
        if ends.is_empty() { Ok((body, None)) } else { Err(Error::new("a part of the program has no end")) }
    }

    fn condition(&mut self, i: &Instruction) -> Result<Expr> {
        let operand = i.operands.first().ok_or_else(|| Error::new("a condition is missing"))?;
        let value = self.source(operand, &[0], Base::Int)?;
        let op = if i.token >> 18 & 1 != 0 { Binary::NotEqual } else { Binary::Equal };
        Ok(Expr::binary(op, value, Expr::int(0)))
    }

    fn statement(&mut self, i: &Instruction, body: &mut Vec<Stmt>) -> Result<()> {
        match i.code {
            // nop, and the marks between the parts of other kinds of programs
            58 => {}
            2 => body.push(Stmt::Break),
            7 => body.push(Stmt::Continue),
            62 => body.push(Stmt::Return),
            3 | 8 | 13 | 63 => {
                let statement = match i.code {
                    3 => Stmt::Break,
                    8 => Stmt::Continue,
                    13 => Stmt::Discard,
                    _ => Stmt::Return,
                };
                let condition = self.condition(i)?;
                body.push(Stmt::If(condition, vec![statement], Vec::new()));
            }
            31 => {
                let condition = self.condition(i)?;
                let (yes, end) = self.block(&[18, 21])?;
                let no = if end.is_some_and(|e| e.code == 18) { self.block(&[21])?.0 } else { Vec::new() };
                body.push(Stmt::If(condition, yes, no));
            }
            48 => {
                let (inner, _) = self.block(&[22])?;
                body.push(Stmt::Loop(inner));
            }
            76 => {
                let statement = self.switch(i)?;
                body.push(statement);
            }
            _ => self.compute(i, body)?,
        }
        Ok(())
    }

    fn switch(&mut self, i: &Instruction) -> Result<Stmt> {
        let operand = i.operands.first().ok_or_else(|| Error::new("a value is missing"))?;
        let value = self.source(operand, &[0], Base::Int)?;
        let mut cases = Vec::new();
        let mut numbers: Vec<Option<u32>> = Vec::new();
        let (nothing, mut next) = self.block(&[6, 10, 23])?;
        if !nothing.is_empty() {
            return Err(Error::new("statements before the first case"));
        }
        while let Some(label) = next.take().filter(|n| n.code != 23) {
            let number = label.operands.first().and_then(|o| o.numbers.first()).copied();
            numbers.push(if label.code == 6 { number } else { None });
            let (mut inner, end) = self.block(&[6, 10, 23])?;
            let is_last = end.as_ref().is_none_or(|e| e.code == 23);
            next = end;
            if inner.is_empty() && !is_last {
                continue;
            }
            match inner.last() {
                Some(Stmt::Break | Stmt::Return | Stmt::Discard | Stmt::Continue) => {}
                _ if is_last => inner.push(Stmt::Break),
                _ => return Err(unsupported("a case which goes on with the next one")),
            }
            cases.push((std::mem::take(&mut numbers), inner));
        }
        Ok(Stmt::Switch(value, cases))
    }

    fn local(&mut self, ty: Type) -> Expr {
        let name = format!("t{}", self.function.variables.len());
        let id = self.function.add(Variable::new(name, ty, Storage::Local));
        self.function.var(id)
    }

    /// Writes two results. The second one must not see the first one.
    fn write_both(&mut self, i: &Instruction, first: Expr, second: Expr, body: &mut Vec<Stmt>) -> Result<()> {
        let kept = self.local(first.ty.clone());
        body.push(Stmt::Assign(kept.clone(), first));
        self.write(&i.operands[1], second, body)?;
        self.write(&i.operands[0], kept, body)
    }

    /// The other instructions compute something from their operands.
    fn compute(&mut self, i: &Instruction, body: &mut Vec<Stmt>) -> Result<()> {
        use Base::{Float, Int, UInt};
        let operands = &i.operands;
        // How many results and values the instruction has
        let results = if matches!(i.code, 38 | 77 | 78 | 81 | 132 | 133 | 142) { 2 } else { 1 };
        if operands.len() < results + 1 {
            return Err(unsupported(format!("the instruction {}", i.code)));
        }
        let mask = if matches!(operands[0].kind, operand::NULL) { operands[results - 1].mask() } else { operands[0].mask() };
        let size = mask.len() as u8;
        let ty = |base| Type::Vector(base, size);
        let mut get = |n: usize, base: Base| -> Result<Expr> {
            let operand = operands.get(results + n).ok_or_else(|| Error::new("a value is missing"))?;
            self.source(operand, &mask, base)
        };
        let number = |value: u32, base: Base| Expr::splat(value, base, size);
        let function = |name: &'static str, a: Expr| Expr::call(name, vec![a], ty(Float));
        let mut result = match i.code {
            0 => Expr::binary(Binary::Add, get(0, Float)?, get(1, Float)?),
            1 => Expr::binary(Binary::BitAnd, get(0, Int)?, get(1, Int)?),
            11 | 122 | 123 => function(["ddx", "ddx_coarse", "ddx_fine"][i.code.saturating_sub(121) as usize], get(0, Float)?),
            12 | 124 | 125 => function(["ddy", "ddy_coarse", "ddy_fine"][i.code.saturating_sub(123) as usize], get(0, Float)?),
            14 => Expr::binary(Binary::Divide, get(0, Float)?, get(1, Float)?),
            15..=17 => {
                let all = &ALL[..i.code as usize - 13];
                let (a, b) = (self.source(&operands[1], all, Float)?, self.source(&operands[2], all, Float)?);
                Expr::call("dot", vec![a, b], Type::FLOAT).widened(size)
            }
            24 => truth(Expr::binary(Binary::Equal, get(0, Float)?, get(1, Float)?)),
            25 => function("exp2", get(0, Float)?),
            26 => function("frac", get(0, Float)?),
            27 => get(0, Float)?.converted(Int),
            28 => get(0, Float)?.converted(UInt),
            29 => truth(Expr::binary(Binary::GreaterEqual, get(0, Float)?, get(1, Float)?)),
            30 => Expr::binary(Binary::Add, get(0, Int)?, get(1, Int)?),
            32 => truth(Expr::binary(Binary::Equal, get(0, Int)?, get(1, Int)?)),
            33 => truth(Expr::binary(Binary::GreaterEqual, get(0, Int)?, get(1, Int)?)),
            34 => truth(Expr::binary(Binary::Less, get(0, Int)?, get(1, Int)?)),
            35 => Expr::binary(Binary::Add, Expr::binary(Binary::Multiply, get(0, Int)?, get(1, Int)?), get(2, Int)?),
            36 | 37 => Expr::call(if i.code == 36 { "max" } else { "min" }, vec![get(0, Int)?, get(1, Int)?], ty(Int)),
            38 | 81 => {
                if operands[0].kind != operand::NULL {
                    return Err(unsupported("a product with 64 bits"));
                }
                let base = if i.code == 38 { Int } else { UInt };
                let product = Expr::binary(Binary::Multiply, get(0, base)?, get(1, base)?);
                return self.write(&operands[1], product, body);
            }
            39 => truth(Expr::binary(Binary::NotEqual, get(0, Int)?, get(1, Int)?)),
            40 => Expr::unary(Unary::Negate, get(0, Int)?),
            41 => Expr::binary(Binary::ShiftLeft, get(0, Int)?, get(1, Int)?),
            42 => Expr::binary(Binary::ShiftRight, get(0, Int)?, get(1, Int)?),
            43 => get(0, Int)?.converted(Float),
            47 => function("log2", get(0, Float)?),
            49 => truth(Expr::binary(Binary::Less, get(0, Float)?, get(1, Float)?)),
            50 => Expr::binary(Binary::Add, Expr::binary(Binary::Multiply, get(0, Float)?, get(1, Float)?), get(2, Float)?),
            51 | 52 => Expr::call(if i.code == 52 { "max" } else { "min" }, vec![get(0, Float)?, get(1, Float)?], ty(Float)),
            54 => get(0, Float)?,
            55 => {
                let condition = Expr::binary(Binary::NotEqual, get(0, Int)?, number(0, Int));
                Expr::select(condition, get(1, Float)?, get(2, Float)?)
            }
            56 => Expr::binary(Binary::Multiply, get(0, Float)?, get(1, Float)?),
            57 => truth(Expr::binary(Binary::NotEqual, get(0, Float)?, get(1, Float)?)),
            59 => Expr::unary(Unary::Invert, get(0, Int)?),
            60 => Expr::binary(Binary::BitOr, get(0, Int)?, get(1, Int)?),
            64 => function("round", get(0, Float)?),
            65 => function("floor", get(0, Float)?),
            66 => function("ceil", get(0, Float)?),
            67 => function("trunc", get(0, Float)?),
            68 => function("rsqrt", get(0, Float)?),
            75 => function("sqrt", get(0, Float)?),
            77 => {
                let masks = [operands[0].mask(), operands[1].mask()];
                let mut one = |name, mask: &[u8]| -> Result<Expr> {
                    let value = self.source(&operands[2], mask, Float)?;
                    Ok(Expr::call(name, vec![value], Type::floats(mask.len() as u8)))
                };
                let (sine, cosine) = (one("sin", &masks[0])?, one("cos", &masks[1])?);
                return self.write_both(i, saturated(i, sine), saturated(i, cosine), body);
            }
            78 => {
                let masks = [operands[0].mask(), operands[1].mask()];
                let mut one = |op, mask: &[u8]| -> Result<Expr> {
                    Ok(Expr::binary(op, self.source(&operands[2], mask, UInt)?, self.source(&operands[3], mask, UInt)?))
                };
                let (quotient, rest) = (one(Binary::Divide, &masks[0])?, one(Binary::Remainder, &masks[1])?);
                return self.write_both(i, quotient, rest, body);
            }
            79 => truth(Expr::binary(Binary::Less, get(0, UInt)?, get(1, UInt)?)),
            80 => truth(Expr::binary(Binary::GreaterEqual, get(0, UInt)?, get(1, UInt)?)),
            82 => Expr::binary(Binary::Add, Expr::binary(Binary::Multiply, get(0, UInt)?, get(1, UInt)?), get(2, UInt)?),
            83 | 84 => Expr::call(if i.code == 83 { "max" } else { "min" }, vec![get(0, UInt)?, get(1, UInt)?], ty(UInt)),
            85 => Expr::binary(Binary::ShiftRight, get(0, UInt)?, get(1, UInt)?),
            86 => get(0, UInt)?.converted(Float),
            87 => Expr::binary(Binary::BitXor, get(0, Int)?, get(1, Int)?),
            129 => Expr::binary(Binary::Divide, number(1.0f32.to_bits(), Float), get(0, Float)?),
            130 => Expr::call("f32tof16", vec![get(0, Float)?], ty(UInt)),
            131 => Expr::call("f16tof32", vec![get(0, UInt)?], ty(Float)),
            134 => Expr::call("countbits", vec![get(0, UInt)?], ty(UInt)),
            // These count from the highest bit, but the function of HLSL counts from the lowest one.
            135 => Expr::binary(Binary::Subtract, number(31, UInt), Expr::call("firstbithigh", vec![get(0, UInt)?], ty(UInt))),
            136 => Expr::call("firstbitlow", vec![get(0, UInt)?], ty(UInt)),
            137 => Expr::binary(Binary::Subtract, number(31, Int), Expr::call("firstbithigh", vec![get(0, Int)?], ty(Int))),
            138 | 139 => {
                let base = if i.code == 138 { UInt } else { Int };
                let (width, start, value) = (get(0, base)?, get(1, base)?, get(2, base)?);
                if i.code == 138 {
                    Expr::binary(Binary::BitAnd, Expr::binary(Binary::ShiftRight, value, start), ones(width))
                } else {
                    // The bits go to the upper end and back, so the highest one becomes the sign.
                    let above = Expr::binary(Binary::Subtract, number(32, base), width);
                    let left = Expr::binary(Binary::Subtract, above.clone(), start);
                    Expr::binary(Binary::ShiftRight, Expr::binary(Binary::ShiftLeft, value, left), above)
                }
            }
            140 => {
                let (width, start, value, other) = (get(0, UInt)?, get(1, UInt)?, get(2, UInt)?, get(3, UInt)?);
                let bits = Expr::binary(Binary::ShiftLeft, ones(width), start.clone());
                let value = Expr::binary(Binary::BitAnd, Expr::binary(Binary::ShiftLeft, value, start), bits.clone());
                Expr::binary(Binary::BitOr, value, Expr::binary(Binary::BitAnd, other, Expr::unary(Unary::Invert, bits)))
            }
            141 => Expr::call("reversebits", vec![get(0, UInt)?], ty(UInt)),
            142 => {
                let condition = Expr::binary(Binary::NotEqual, get(0, Int)?, number(0, Int));
                let (a, b) = (get(1, Float)?, get(2, Float)?);
                return self.write_both(i, Expr::select(condition.clone(), b.clone(), a.clone()), Expr::select(condition, a, b), body);
            }
            45 | 46 | 61 | 69..=74 | 108 | 109 | 126..=128 | 163 => self.sample(i)?.swizzled(&mask),
            167 => self.read_structured(i, &mask)?,
            other => return Err(unsupported(format!("the instruction {other}"))),
        };
        result = saturated(i, result);
        self.write(&operands[0], result, body)
    }

    /// Reads a texture. The result has four components, which are already in the order of the operand.
    fn sample(&mut self, i: &Instruction) -> Result<Expr> {
        let operands = &i.operands;
        // `resinfo` has the level before the texture, and some gathers have an offset before it.
        let at = if i.code >= 127 && i.code <= 128 { 3 } else { 2 };
        let resource = operands.get(at).ok_or_else(|| Error::new("a texture is missing"))?;
        let register = resource.register();
        let id = if resource.kind == operand::WRITABLE {
            self.buffers.iter().find(|b| b.0 == register && b.1).map(|b| b.2)
        } else {
            self.textures.iter().find(|t| t.0 == register).map(|t| t.1)
        };
        let texture = self.function.var(id.ok_or_else(|| Error::new("unknown texture"))?);
        let Type::Texture(kind) = texture.ty else { return Err(Error::new("a sample of something that is no texture")) };
        let swizzle = match &resource.selection {
            Selection::Swizzle(swizzle) => *swizzle,
            _ => ALL,
        };
        let ty = Type::Vector(kind.base, 4);
        let method = |name, arguments, ty| Expr::new(Kind::Method(Box::new(texture.clone()), name, arguments), ty);
        if i.code == 61 {
            let level = self.source(&operands[1], &[0], Base::UInt)?;
            let size = method("size", vec![level], Type::Vector(Base::UInt, 4)).swizzled(&swizzle);
            return Ok(match i.token >> 11 & 3 {
                2 => size,
                0 => size.converted(Base::Float),
                _ => Expr::binary(Binary::Divide, Expr::splat(1.0f32.to_bits(), Base::Float, 4), size.converted(Base::Float)),
            });
        }
        let count = kind.coordinates();
        let shape = count - u8::from(kind.is_array);
        let offset = &i.offset[..shape.min(3) as usize];
        let offset = offset
            .iter()
            .any(|o| *o != 0)
            .then(|| Expr::new(Kind::Number(offset.iter().map(|o| *o as u32).collect()), Type::Vector(Base::Int, shape)));
        if matches!(i.code, 45 | 46 | 163) {
            let mut place = vec![self.source(&operands[1], &ALL[..count as usize], Base::Int)?];
            let mut arguments = Vec::new();
            if kind.is_multisampled {
                let sample = operands.get(3).ok_or_else(|| Error::new("the number of a sample is missing"))?;
                arguments.push(self.source(sample, &[0], Base::Int)?);
            } else if kind.shape != Shape::Buffer && !kind.is_writable {
                place.push(self.source(&operands[1], &[3], Base::Int)?);
            }
            arguments.insert(0, Expr::construct(place, Base::Int));
            arguments.extend(offset);
            return Ok(method("Load", arguments, ty).swizzled(&swizzle));
        }
        let sampler_operand = operands.get(at + 1).ok_or_else(|| Error::new("a sampler is missing"))?;
        let sampler = self.samplers.iter().find(|s| s.0 == sampler_operand.register() && sampler_operand.kind == operand::SAMPLER);
        let sampler = self.function.var(sampler.ok_or_else(|| Error::new("unknown sampler"))?.1);
        // Without the number of the layer for the level of detail
        let used = if i.code == 108 { shape } else { count };
        let mut arguments = vec![sampler, self.source(&operands[1], &ALL[..used as usize], Base::Float)?];
        let mut more = |arguments: &mut Vec<Expr>, n: usize, size: u8| -> Result<()> {
            let operand = operands.get(at + 2 + n).ok_or_else(|| Error::new("a value of a sample is missing"))?;
            arguments.push(self.source(operand, &ALL[..size as usize], Base::Float)?);
            Ok(())
        };
        let name = match i.code {
            69 => "Sample",
            70 | 71 | 126 | 128 => {
                more(&mut arguments, 0, 1)?;
                match i.code {
                    70 => "SampleCmp",
                    71 => "SampleCmpLevelZero",
                    _ => "GatherCmp",
                }
            }
            72 | 74 => {
                more(&mut arguments, 0, 1)?;
                if i.code == 72 { "SampleLevel" } else { "SampleBias" }
            }
            73 => {
                more(&mut arguments, 0, shape)?;
                more(&mut arguments, 1, shape)?;
                "SampleGrad"
            }
            108 => {
                // The first component is the level which is used, the second one the level without limits.
                let level = |name| method(name, arguments.clone(), Type::FLOAT);
                let both = [level("CalculateLevelOfDetail"), level("CalculateLevelOfDetailUnclamped")];
                let zero = Expr::number(0.0);
                let parts = swizzle.iter().map(|&c| both.get(c as usize).unwrap_or(&zero).clone()).collect();
                return Ok(Expr::new(Kind::Construct(parts), Type::floats(4)));
            }
            _ => {
                let component = match &sampler_operand.selection {
                    Selection::Swizzle(swizzle) => swizzle[0],
                    _ => 0,
                };
                ["GatherRed", "GatherGreen", "GatherBlue", "GatherAlpha"][component as usize & 3]
            }
        };
        if at == 3 {
            arguments.push(self.source(&operands[2], &ALL[..2], Base::Int)?);
        } else if kind.shape != Shape::Cube {
            arguments.extend(offset);
        }
        // Comparisons give one number.
        if matches!(i.code, 70 | 71) {
            return Ok(method(name, arguments, Type::FLOAT).widened(4));
        }
        Ok(method(name, arguments, ty).swizzled(&swizzle))
    }

    fn read_structured(&mut self, i: &Instruction, mask: &[u8]) -> Result<Expr> {
        let [_, index, offset, buffer] = &i.operands[..] else { return Err(Error::new("a value is missing")) };
        let is_writable = buffer.kind == operand::WRITABLE;
        let known = self.buffers.iter().find(|b| b.0 == buffer.register() && b.1 == is_writable).copied();
        let (.., id, stride) = known.ok_or_else(|| Error::new("unknown buffer"))?;
        let index = self.source(index, &[0], Base::Int)?;
        let &[offset, ..] = &offset.numbers[..] else { return Err(unsupported("a computed place in a structure")) };
        let element = self.function.var(id).index(index);
        let Selection::Swizzle(swizzle) = buffer.selection else { return Err(unsupported("the selection of components")) };
        let mut parts = Vec::new();
        for &component in mask {
            let place = offset / 4 + u32::from(swizzle[component as usize & 3]);
            if place * 4 >= stride {
                return Err(Error::new("a place outside of a structure"));
            }
            let part = if stride <= 16 { element.clone() } else { self.function.field(element.clone(), place as usize / 4) };
            parts.push(part.swizzled(&[(place % 4) as u8]));
        }
        Ok(Expr::construct(parts, Base::Float))
    }
}

/// The program uses a number with all bits for true.
fn truth(condition: Expr) -> Expr {
    let size = condition.size();
    Expr::select(condition, Expr::splat(u32::MAX, Base::Int, size), Expr::splat(0, Base::Int, size))
}

fn saturated(i: &Instruction, value: Expr) -> Expr {
    if i.token >> 13 & 1 == 0 || value.base() != Base::Float {
        return value;
    }
    let ty = value.ty.clone();
    Expr::call("saturate", vec![value], ty)
}

/// A number whose lowest bits are set
fn ones(width: Expr) -> Expr {
    if let Kind::Number(bits) = &width.kind {
        let bits = bits.iter().map(|b| (1u32 << (b & 31)).wrapping_sub(1)).collect();
        return Expr::new(Kind::Number(bits), width.ty);
    }
    let one = Expr::splat(1, width.base(), width.size());
    Expr::binary(Binary::Subtract, Expr::binary(Binary::ShiftLeft, one.clone(), width), one)
}

/// The number of bytes from one element of an array to the next one
fn element_size(field: &Field) -> i32 {
    if !field.fields.is_empty() {
        field.size.max(16)
    } else if field.is_matrix {
        field.columns.clamp(1, 4) * 16
    } else {
        16
    }
}

/// The number of bytes which a field needs
fn extent(field: &Field) -> i32 {
    let is_vector = field.fields.is_empty() && !field.is_matrix;
    let last = if is_vector { field.columns.clamp(1, 4) * 4 } else { element_size(field) };
    // The next field can begin in the rest of the last element.
    (field.count.max(1) - 1).saturating_mul(element_size(field)).saturating_add(last)
}

fn texture_type(dimension: u32, returned: u32, is_writable: bool) -> Result<TextureType> {
    let (shape, is_array, is_multisampled) = match dimension {
        1 => (Shape::Buffer, false, false),
        2 => (Shape::Line, false, false),
        3 => (Shape::Plane, false, false),
        4 => (Shape::Plane, false, true),
        5 => (Shape::Volume, false, false),
        6 => (Shape::Cube, false, false),
        7 => (Shape::Line, true, false),
        8 => (Shape::Plane, true, false),
        9 => (Shape::Plane, true, true),
        10 => (Shape::Cube, true, false),
        other => return Err(unsupported(format!("a texture of the kind {other}"))),
    };
    let base = match returned & 15 {
        3 => Base::Int,
        4 => Base::UInt,
        _ => Base::Float,
    };
    Ok(TextureType { shape, is_array, is_multisampled, is_writable, base })
}
