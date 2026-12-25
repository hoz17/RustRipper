//! Reads the programs for Vulkan, which are SPIR-V modules.
//!
//! Unity makes them with HLSLcc and glslang from the compiled programs for Direct3D. The control flow is structured, so that
//! each condition and loop says where it ends.

use std::collections::HashMap;

use ripper_io::{Error, Result, UnityVersion};

use crate::blob::{self, Field, Parameters, Program};
use crate::ir::*;
use crate::spirv::{Instruction, instructions, op, stage};

const VERTEX: u32 = 0;
const FRAGMENT: u32 = 4;

mod decoration {
    pub const BUFFER_BLOCK: u32 = 3;
    pub const BUILT_IN: u32 = 11;
    pub const FLAT: u32 = 14;
    pub const CENTROID: u32 = 16;
    pub const NON_WRITABLE: u32 = 24;
    pub const LOCATION: u32 = 30;
    pub const COMPONENT: u32 = 31;
    pub const INDEX: u32 = 32;
    pub const BINDING: u32 = 33;
    pub const DESCRIPTOR_SET: u32 = 34;
    pub const OFFSET: u32 = 35;
}

mod storage {
    pub const UNIFORM_CONSTANT: u32 = 0;
    pub const INPUT: u32 = 1;
    pub const UNIFORM: u32 = 2;
    pub const OUTPUT: u32 = 3;
    pub const PUSH_CONSTANT: u32 = 9;
    pub const STORAGE_BUFFER: u32 = 12;
}

#[derive(Clone, Debug)]
enum SpirvType {
    Void,
    /// A type which exists in the same way in the common form
    Plain(Type),
    Array(u32, u32),
    Struct(Vec<u32>),
    Pointer(u32, u32),
    SampledImage(u32),
    Function,
}

/// What a number in the module stands for
#[derive(Clone, Debug)]
enum Known {
    /// A value, or the place of one for pointers
    Value(Expr),
    /// The members of a constant buffer
    Members(Vec<VarId>),
    /// A structure of outputs or inputs with a special meaning, by the number of its type
    BuiltIns(u32, u32),
    /// A buffer whose only member is an array
    Buffer(Expr),
    /// A texture with its sampler
    Sampled(Expr, Expr),
}

/// Where the code is in a loop or switch
#[derive(Clone, Copy, Default)]
struct Around {
    /// Where the present part ends
    stop: u32,
    /// The start of the loop, to which the end of each round goes
    header: u32,
    after_loop: u32,
    next_round: u32,
    after_switch: u32,
}

struct Lifter<'a> {
    function: Function,
    types: HashMap<u32, SpirvType>,
    decorations: HashMap<u32, Vec<(u32, u32)>>,
    member_decorations: HashMap<(u32, u32), Vec<(u32, u32)>>,
    known: HashMap<u32, Known>,
    /// The structures which were already converted
    structures: HashMap<u32, usize>,
    /// The instructions of each block, by its label
    blocks: HashMap<u32, Vec<Instruction>>,
    /// The first block and the parameters of each function
    functions: HashMap<u32, (u32, Vec<u32>)>,
    built_ins: HashMap<u32, VarId>,
    parameters: &'a Parameters,
    program: &'a Program,
    version: UnityVersion,
    model: u32,
    /// The variable for the result of a function which is called
    result: Option<VarId>,
    depth: usize,
}

/// Reads the vertex and the fragment program.
pub fn read(program: &Program, parameters: &Parameters, version: UnityVersion) -> Result<(Function, Function)> {
    let read = |number: usize, name: &str| {
        let data = stage(&program.data, number).ok_or_else(|| Error::new(format!("there is no {name} program")))?;
        lift(&instructions(data)?, program, parameters, version).map_err(|e| e.within(format!("{name} program")))
    };
    Ok((read(0, "vertex")?, read(1, "fragment")?))
}

fn lift(module: &[Instruction], program: &Program, parameters: &Parameters, version: UnityVersion) -> Result<Function> {
    let entry = module.iter().find(|i| i.code == op::ENTRY_POINT).ok_or_else(|| Error::new("no start"))?;
    let (model, start) = (entry.words[0], entry.words[1]);
    let mut lifter = Lifter {
        function: Function::default(),
        types: HashMap::new(),
        decorations: HashMap::new(),
        member_decorations: HashMap::new(),
        known: HashMap::new(),
        structures: HashMap::new(),
        blocks: HashMap::new(),
        functions: HashMap::new(),
        built_ins: HashMap::new(),
        parameters,
        program,
        version,
        model,
        result: None,
        depth: 0,
    };
    lifter.read_module(module)?;
    let &(first, _) = lifter.functions.get(&start).ok_or_else(|| Error::new("no code"))?;
    let mut body = Vec::new();
    lifter.region(first, Around::default(), &mut body)?;
    if model == VERTEX {
        remove_flip(&mut body, lifter.built_ins.get(&0).copied());
    }
    while body.last() == Some(&Stmt::Return) {
        body.pop();
    }
    lifter.function.body = body;
    Ok(lifter.function)
}

/// The vertical direction is different in Vulkan, so that Unity turns the position around at the end.
fn remove_flip(body: &mut Vec<Stmt>, position: Option<VarId>) {
    let Some(position) = position else { return };
    let Some(at) = body.iter().rposition(|s| {
        matches!(s, Stmt::Assign(Expr { kind: Kind::Swizzle(object, components), .. }, _)
            if object.kind == Kind::Var(position) && components[..] == [1])
    }) else {
        return;
    };
    // The value is `-position.y`, through variables which are written once.
    let mut wanted = match &body[at] {
        Stmt::Assign(_, value) => value.clone(),
        _ => return,
    };
    let mut is_negated = false;
    for statement in body[..at].iter().rev() {
        if let Kind::Unary(Unary::Negate, inner) = &wanted.kind {
            (is_negated, wanted) = (!is_negated, (**inner).clone());
        }
        if let (Stmt::Assign(target, value), Kind::Var(_)) = (statement, &wanted.kind)
            && *target == wanted
        {
            wanted = value.clone();
        }
    }
    if is_negated && matches!(&wanted.kind, Kind::Swizzle(object, c) if object.kind == Kind::Var(position) && c[..] == [1]) {
        body.remove(at);
    }
}

fn find(decorations: Option<&Vec<(u32, u32)>>, wanted: u32) -> Option<u32> {
    decorations?.iter().find(|d| d.0 == wanted).map(|d| d.1)
}

impl Lifter<'_> {
    fn decoration(&self, id: u32, wanted: u32) -> Option<u32> {
        find(self.decorations.get(&id), wanted)
    }

    fn spirv_type(&self, id: u32) -> Result<&SpirvType> {
        self.types.get(&id).ok_or_else(|| Error::new(format!("type {id} is not known")))
    }

    fn read_module(&mut self, module: &[Instruction]) -> Result<()> {
        let (mut function, mut label) = (0, 0);
        let mut globals = Vec::new();
        for i in module {
            let words = &i.words;
            match i.code {
                op::DECORATE => {
                    let value = words.get(2).copied().unwrap_or_default();
                    self.decorations.entry(words[0]).or_default().push((words[1], value));
                }
                op::MEMBER_DECORATE => {
                    let value = words.get(3).copied().unwrap_or_default();
                    self.member_decorations.entry((words[0], words[1])).or_default().push((words[2], value));
                }
                op::EXECUTION_MODE if words[1] == 9 => self.function.attributes.push("[earlydepthstencil]".to_owned()),
                op::TYPE_VOID..=op::TYPE_POINTER | 33 => self.read_type(i)?,
                op::CONSTANT_TRUE..=op::SPEC_CONSTANT_COMPOSITE | op::UNDEF if function == 0 => self.read_constant(i)?,
                op::VARIABLE if function == 0 => globals.push(i),
                op::FUNCTION => {
                    function = i.result;
                    label = 0;
                }
                op::FUNCTION_END => function = 0,
                op::FUNCTION_PARAMETER => self.functions.entry(function).or_default().1.push(i.result),
                op::LABEL => {
                    label = i.result;
                    let known = self.functions.entry(function).or_default();
                    if known.0 == 0 {
                        known.0 = label;
                    }
                    self.blocks.insert(label, Vec::new());
                }
                _ if label != 0 && function != 0 => {
                    self.blocks.entry(label).or_default().push(i.clone());
                }
                _ => {}
            }
        }
        globals.into_iter().try_for_each(|i| self.read_global(i))
    }

    fn read_type(&mut self, i: &Instruction) -> Result<()> {
        let words = &i.words;
        let ty = match i.code {
            op::TYPE_VOID => SpirvType::Void,
            op::TYPE_BOOL => SpirvType::Plain(Type::BOOL),
            op::TYPE_INT => SpirvType::Plain(Type::Vector(if words[1] != 0 { Base::Int } else { Base::UInt }, 1)),
            op::TYPE_FLOAT => SpirvType::Plain(Type::FLOAT),
            op::TYPE_VECTOR => {
                let base = self.plain(words[0])?.base().unwrap_or(Base::Float);
                SpirvType::Plain(Type::Vector(base, words[1] as u8))
            }
            op::TYPE_MATRIX => {
                let rows = self.plain(words[0])?.size();
                SpirvType::Plain(Type::Matrix { rows, columns: words[1] as u8 })
            }
            op::TYPE_IMAGE => {
                let shape = match words[1] {
                    0 => Shape::Line,
                    1 => Shape::Plane,
                    2 => Shape::Volume,
                    3 => Shape::Cube,
                    // A rectangle is a texture whose places are pixels.
                    4 => Shape::Plane,
                    5 => Shape::Buffer,
                    6 => return Err(Error::new("the former content of the target cannot be read in HLSL")),
                    other => return Err(Error::new(format!("images of the kind {other} are not supported"))),
                };
                let base = self.plain(words[0])?.base().unwrap_or(Base::Float);
                let (is_array, is_multisampled, is_writable) = (words[3] == 1, words[4] == 1, words[5] == 2);
                SpirvType::Plain(Type::Texture(TextureType { shape, is_array, is_multisampled, is_writable, base }))
            }
            op::TYPE_SAMPLER => SpirvType::Plain(Type::Sampler(false)),
            op::TYPE_SAMPLED_IMAGE => SpirvType::SampledImage(words[0]),
            op::TYPE_ARRAY => {
                let count = match self.known.get(&words[1]) {
                    Some(Known::Value(Expr { kind: Kind::Number(bits), .. })) => bits[0],
                    _ => return Err(Error::new("array without a known length")),
                };
                SpirvType::Array(words[0], count)
            }
            op::TYPE_RUNTIME_ARRAY => SpirvType::Array(words[0], 0),
            op::TYPE_STRUCT => SpirvType::Struct(words.clone()),
            op::TYPE_POINTER => SpirvType::Pointer(words[0], words[1]),
            33 => SpirvType::Function,
            other => return Err(Error::new(format!("type {other} is not supported"))),
        };
        self.types.insert(i.result, ty);
        Ok(())
    }

    fn plain(&self, id: u32) -> Result<Type> {
        match self.spirv_type(id)? {
            SpirvType::Plain(ty) => Ok(ty.clone()),
            other => Err(Error::new(format!("{other:?} is no simple type"))),
        }
    }

    /// The common form of a type. The fields are the names for structures, if they are known.
    fn convert(&mut self, id: u32, fields: &[Field]) -> Result<Type> {
        Ok(match self.spirv_type(id)?.clone() {
            SpirvType::Plain(ty) => ty,
            SpirvType::Array(element, count) => Type::Array(Box::new(self.convert(element, fields)?), count),
            SpirvType::Struct(members) => {
                if let Some(&known) = self.structures.get(&id) {
                    return Ok(Type::Struct(known));
                }
                let mut structure = Structure { name: format!("Struct{id}"), fields: Vec::new() };
                for (member, ty) in members.into_iter().enumerate() {
                    let offset = find(self.member_decorations.get(&(id, member as u32)), decoration::OFFSET).unwrap_or_default();
                    let field = fields.iter().find(|f| f.offset == offset as i32);
                    let name = field.map_or_else(|| format!("field{member}"), |f| clean_name(&f.name));
                    let ty = self.member_type(ty, field)?;
                    structure.fields.push((name, ty));
                }
                self.function.structures.push(structure);
                self.structures.insert(id, self.function.structures.len() - 1);
                Type::Struct(self.function.structures.len() - 1)
            }
            other => return Err(Error::new(format!("{other:?} cannot be used in a variable"))),
        })
    }

    /// The type of a value in a buffer. Matrices are stored as arrays of their columns.
    fn member_type(&mut self, ty: u32, field: Option<&Field>) -> Result<Type> {
        if let (Some(field), SpirvType::Array(element, count)) = (field, self.spirv_type(ty)?.clone())
            && field.is_matrix
        {
            let rows = self.plain(element)?.size();
            let matrices = field.count.max(1) as u32;
            let matrix = Type::Matrix { rows, columns: (count / matrices).clamp(1, 4) as u8 };
            return Ok(if field.count > 0 { Type::Array(Box::new(matrix), matrices) } else { matrix });
        }
        self.convert(ty, field.map_or(&[], |f| &f.fields))
    }

    fn read_constant(&mut self, i: &Instruction) -> Result<()> {
        let bits = match i.code {
            op::CONSTANT_TRUE | op::SPEC_CONSTANT_TRUE => vec![1],
            op::CONSTANT_FALSE | op::SPEC_CONSTANT_FALSE => vec![0],
            op::CONSTANT | op::SPEC_CONSTANT => i.words.clone(),
            op::CONSTANT_COMPOSITE | op::SPEC_CONSTANT_COMPOSITE => {
                if !matches!(self.spirv_type(i.type_id)?, SpirvType::Plain(Type::Vector(..))) {
                    return self.read_table(i);
                }
                let mut bits = Vec::new();
                for part in &i.words {
                    match self.known.get(part) {
                        Some(Known::Value(Expr { kind: Kind::Number(part), .. })) => bits.extend(part),
                        _ => return Err(Error::new("constant with an unknown part")),
                    }
                }
                bits
            }
            op::CONSTANT_NULL | op::UNDEF => match self.spirv_type(i.type_id)? {
                SpirvType::Plain(Type::Vector(_, size)) => vec![0; *size as usize],
                _ => return Ok(()),
            },
            other => return Err(Error::new(format!("constant {other} is not supported"))),
        };
        let ty = self.plain(i.type_id)?;
        self.known.insert(i.result, Known::Value(Expr::new(Kind::Number(bits), ty)));
        Ok(())
    }

    /// An array of constants becomes a variable which is never written.
    fn read_table(&mut self, i: &Instruction) -> Result<()> {
        let ty = self.convert(i.type_id, &[])?;
        let mut elements = Vec::new();
        for part in &i.words {
            elements.push(self.value(*part)?);
        }
        let mut variable = Variable::new(format!("table{}", i.result), ty, Storage::Local);
        variable.table = elements;
        let id = self.function.add(variable);
        self.known.insert(i.result, Known::Value(self.function.var(id)));
        Ok(())
    }

    fn slot(&self, id: u32) -> i32 {
        let [set, binding] = [decoration::DESCRIPTOR_SET, decoration::BINDING].map(|d| self.decoration(id, d).unwrap_or_default());
        (set << 16 | binding) as i32
    }

    fn read_global(&mut self, i: &Instruction) -> Result<()> {
        let SpirvType::Pointer(class, target) = *self.spirv_type(i.type_id)? else {
            return Err(Error::new("variable without a pointer"));
        };
        let id = i.result;
        let known = match class {
            storage::UNIFORM_CONSTANT => self.read_texture(id, target)?,
            storage::UNIFORM | storage::PUSH_CONSTANT | storage::STORAGE_BUFFER => {
                if class == storage::STORAGE_BUFFER || self.decoration(target, decoration::BUFFER_BLOCK).is_some() {
                    self.read_buffer(id, target)?
                } else {
                    self.read_group(id, target, class == storage::PUSH_CONSTANT)?
                }
            }
            storage::INPUT | storage::OUTPUT => {
                if matches!(self.spirv_type(target)?, SpirvType::Struct(_)) {
                    Known::BuiltIns(target, class)
                } else if let Some(meaning) = self.decoration(id, decoration::BUILT_IN) {
                    Known::Value(self.built_in(meaning, class, target)?)
                } else {
                    Known::Value(self.read_varying(id, class, target)?)
                }
            }
            _ => {
                let ty = self.convert(target, &[])?;
                Known::Value(self.local(ty))
            }
        };
        self.known.insert(id, known);
        Ok(())
    }

    fn local(&mut self, ty: Type) -> Expr {
        let name = format!("t{}", self.function.variables.len());
        let id = self.function.add(Variable::new(name, ty, Storage::Local));
        self.function.var(id)
    }

    fn read_texture(&mut self, id: u32, target: u32) -> Result<Known> {
        let slot = self.slot(id);
        let texture = self.parameters.textures.iter().find(|t| t.slot & 0xFF_FFFF == slot);
        let name = texture.map(|t| clean_name(&t.name));
        let writable = self.parameters.writable.iter().find(|t| t.1 & 0xFF_FFFF == slot).map(|t| clean_name(&t.0));
        Ok(match self.spirv_type(target)?.clone() {
            SpirvType::SampledImage(image) => {
                let name = name.unwrap_or_else(|| format!("_Texture{slot}"));
                let ty = self.plain(image)?;
                let sampler = self.global(format!("sampler{name}"), Type::Sampler(false));
                Known::Sampled(self.global(name, ty), sampler)
            }
            SpirvType::Plain(ty @ Type::Texture(_)) => {
                let name = name.or(writable).unwrap_or_else(|| format!("_Texture{slot}"));
                Known::Value(self.global(name, ty))
            }
            SpirvType::Plain(ty @ Type::Sampler(_)) => {
                let owner = self.parameters.textures.iter().find(|t| t.sampler >= 0 && t.sampler & 0xFF_FFFF == slot);
                let own = self.parameters.samplers.iter().find(|s| s.1 & 0xFF_FFFF == slot);
                let name = match (owner, own) {
                    (Some(texture), _) => format!("sampler{}", clean_name(&texture.name)),
                    (None, Some(own)) => blob::sampler_name(own.0),
                    (None, None) => format!("sampler_{slot}"),
                };
                Known::Value(self.global(name, ty))
            }
            other => return Err(Error::new(format!("{other:?} is not supported as a resource"))),
        })
    }

    fn global(&mut self, name: String, ty: Type) -> Expr {
        let id = self.function.add(Variable::new(name, ty, Storage::Global));
        self.function.var(id)
    }

    fn read_buffer(&mut self, id: u32, target: u32) -> Result<Known> {
        let slot = self.slot(id);
        let all = self.parameters.structured.iter().chain(&self.parameters.writable);
        let name = all.into_iter().find(|b| b.1 & 0xFF_FFFF == slot).map(|b| clean_name(&b.0));
        let name = name.unwrap_or_else(|| format!("_Buffer{slot}"));
        let SpirvType::Struct(members) = self.spirv_type(target)?.clone() else {
            return Err(Error::new("buffer without a structure"));
        };
        let Some(SpirvType::Array(element, _)) = members.first().and_then(|m| self.types.get(m)).cloned() else {
            return Err(Error::new("buffer without an array"));
        };
        let element = self.convert(element, &[])?;
        let is_writable = find(self.member_decorations.get(&(target, 0)), decoration::NON_WRITABLE).is_none()
            && self.decoration(id, decoration::NON_WRITABLE).is_none();
        Ok(Known::Buffer(self.global(name, Type::Buffer(Box::new(element), is_writable))))
    }

    /// The values of a constant buffer
    fn read_group(&mut self, id: u32, target: u32, is_push: bool) -> Result<Known> {
        let SpirvType::Struct(members) = self.spirv_type(target)?.clone() else {
            return Err(Error::new("constant buffer without a structure"));
        };
        let slot = self.slot(id);
        let name = self.parameters.buffer_slots.iter().find(|b| b.1 & 0xFF_FFFF == slot).map(|b| b.0.clone());
        let name = name.unwrap_or_else(|| if is_push { "PushConstants".to_owned() } else { format!("Buffer{slot}") });
        let parameters = self.parameters;
        let fields: Vec<&Field> = parameters.buffers.iter().filter(|b| b.name == name).flat_map(|b| &b.fields).collect();
        let is_global = name.contains("Globals");
        let mut group = Group { name: if is_global { String::new() } else { clean_name(&name) }, members: Vec::new() };
        for (member, ty) in members.into_iter().enumerate() {
            let offset = find(self.member_decorations.get(&(target, member as u32)), decoration::OFFSET).unwrap_or_default() as i32;
            let field = fields.iter().copied().find(|f| f.offset == offset && !f.name.is_empty());
            let ty = self.member_type(ty, field)?;
            let mut name = field.map_or_else(|| format!("{}_unnamed{offset}", clean_name(&name)), |f| clean_name(&f.name));
            if self.function.variables.iter().any(|v| v.name == name) {
                name = format!("{name}_{offset}");
            }
            if let Type::Struct(structure) = innermost(&ty) {
                self.function.structures[*structure].name = format!("{name}_Type");
            }
            group.members.push((offset, self.function.add(Variable::new(name, ty, Storage::Global))));
        }
        let ids = group.members.iter().map(|m| m.1).collect();
        self.function.groups.push(group);
        Ok(Known::Members(ids))
    }

    fn read_varying(&mut self, id: u32, class: u32, target: u32) -> Result<Expr> {
        let location = self.decoration(id, decoration::LOCATION).unwrap_or_default();
        let ty = self.convert(target, &[])?;
        let is_input = class == storage::INPUT;
        let (name, semantic) = match (self.model, is_input) {
            (VERTEX, true) => {
                let channel = self.program.channels.iter().find(|c| c.1 == location + 13);
                let semantic = channel.and_then(|c| blob::semantic(c.0, self.version)).unwrap_or_else(|| format!("ATTRIBUTE{location}"));
                (input_name(&semantic), semantic)
            }
            (FRAGMENT, false) => {
                let target = location + self.decoration(id, decoration::INDEX).unwrap_or_default();
                (if target == 0 { "color".to_owned() } else { format!("color{target}") }, format!("SV_Target{target}"))
            }
            _ => {
                let place = match self.decoration(id, decoration::COMPONENT) {
                    None | Some(0) => location,
                    Some(component) => 20 + location * 4 + component,
                };
                (format!("texcoord{place}"), format!("TEXCOORD{place}"))
            }
        };
        let mut variable = Variable::new(name, ty, if is_input { Storage::Input } else { Storage::Output });
        variable.semantic = semantic;
        if !(self.model == VERTEX && is_input) {
            if self.decoration(id, decoration::FLAT).is_some() {
                variable.modifiers = "nointerpolation";
            } else if self.decoration(id, decoration::CENTROID).is_some() {
                variable.modifiers = "centroid";
            }
        }
        let id = self.function.add(variable);
        Ok(self.function.var(id))
    }

    /// An input or output with a special meaning
    fn built_in(&mut self, meaning: u32, class: u32, target: u32) -> Result<Expr> {
        let is_input = class == storage::INPUT;
        if let Some(&known) = self.built_ins.get(&meaning) {
            return Ok(self.function.var(known));
        }
        let (name, semantic, ty) = match meaning {
            0 | 15 => ("position", "SV_POSITION", Type::floats(4)),
            1 => ("pointSize", "PSIZE", Type::FLOAT),
            3 => ("clipDistance", "SV_ClipDistance", self.convert(target, &[])?),
            7 => ("primitiveID", "SV_PrimitiveID", Type::Vector(Base::UInt, 1)),
            9 => ("layer", "SV_RenderTargetArrayIndex", Type::Vector(Base::UInt, 1)),
            17 => ("isFrontFace", "SV_IsFrontFace", Type::BOOL),
            18 => ("sampleIndex", "SV_SampleIndex", Type::Vector(Base::UInt, 1)),
            22 => ("depth", "SV_Depth", Type::FLOAT),
            42 => ("vertexID", "SV_VertexID", Type::Vector(Base::UInt, 1)),
            43 => ("instanceID", "SV_InstanceID", Type::Vector(Base::UInt, 1)),
            4440 => ("eyeIndex", "SV_RenderTargetArrayIndex", Type::Vector(Base::UInt, 1)),
            other => return Err(Error::new(format!("the special value {other} is not supported"))),
        };
        let mut variable = Variable::new(name, ty, if is_input { Storage::Input } else { Storage::Output });
        variable.semantic = semantic.to_owned();
        let id = self.function.add(variable);
        self.built_ins.insert(meaning, id);
        Ok(self.function.var(id))
    }

    fn known(&mut self, id: u32) -> Result<Known> {
        self.known.get(&id).cloned().ok_or_else(|| Error::new(format!("value {id} is not known")))
    }

    fn value(&mut self, id: u32) -> Result<Expr> {
        match self.known(id)? {
            Known::Value(value) | Known::Buffer(value) => Ok(value),
            Known::Sampled(texture, _) => Ok(texture),
            other => Err(Error::new(format!("{other:?} is no value"))),
        }
    }

    /// The place to which a pointer with indices leads
    fn place(&mut self, base: u32, indices: &[u32]) -> Result<Expr> {
        let mut rest = indices.iter();
        let mut next = |lifter: &mut Self| match rest.next() {
            Some(&index) => lifter.value(index).map(Some),
            None => Ok(None),
        };
        let number = |index: &Expr| match &index.kind {
            Kind::Number(bits) => Ok(bits[0]),
            _ => Err(Error::new("field with a computed number")),
        };
        let mut place = match self.known(base)? {
            Known::Value(value) => value,
            Known::Members(members) => {
                let first = next(self)?.ok_or_else(|| Error::new("constant buffer used as a value"))?;
                let id = *members.get(number(&first)? as usize).ok_or_else(|| Error::new("unknown member of a constant buffer"))?;
                self.function.var(id)
            }
            Known::BuiltIns(ty, class) => {
                let first = next(self)?.ok_or_else(|| Error::new("structure of outputs used as a value"))?;
                let member = number(&first)?;
                let meaning = find(self.member_decorations.get(&(ty, member)), decoration::BUILT_IN);
                let target = match self.spirv_type(ty)? {
                    SpirvType::Struct(members) => members.get(member as usize).copied().unwrap_or_default(),
                    _ => 0,
                };
                self.built_in(meaning.ok_or_else(|| Error::new("output without a meaning"))?, class, target)?
            }
            Known::Buffer(buffer) => {
                next(self)?;
                buffer
            }
            Known::Sampled(..) => return Err(Error::new("texture used as a place")),
        };
        while let Some(index) = next(self)? {
            place = match &place.ty {
                Type::Struct(_) => self.function.field(place, number(&index)? as usize),
                // In the program, an array of matrices is an array of their columns.
                Type::Array(element, _) if matches!(**element, Type::Matrix { .. }) => {
                    let columns = if let Type::Matrix { columns, .. } = **element { columns as u32 } else { 4 };
                    let (matrix, column) = split_index(index, columns);
                    place.index(matrix).index(column)
                }
                _ => place.index(index),
            };
        }
        Ok(place)
    }

    /// Gives a value a variable of its own. Later steps put it where it is used.
    fn define(&mut self, id: u32, value: Expr, body: &mut Vec<Stmt>) {
        if let Some(Known::Value(variable)) = self.known.get(&id) {
            // The variable was needed before, for a value which comes from the round before.
            body.push(Stmt::Assign(variable.clone(), value));
            return;
        }
        if matches!(value.kind, Kind::Number(_)) || !matches!(value.ty, Type::Vector(..)) {
            self.known.insert(id, Known::Value(value));
            return;
        }
        let variable = self.local(value.ty.clone());
        body.push(Stmt::Assign(variable.clone(), value));
        self.known.insert(id, Known::Value(variable));
    }

    /// Sets the values of a block which depend on where the program comes from.
    fn set_choices(&mut self, from: u32, to: u32, body: &mut Vec<Stmt>) -> Result<()> {
        for i in self.blocks.get(&to).cloned().unwrap_or_default() {
            if i.code != op::PHI {
                break;
            }
            let variable = match self.known.get(&i.result) {
                Some(Known::Value(variable)) => variable.clone(),
                _ => {
                    let ty = self.plain(i.type_id)?;
                    let variable = self.local(ty);
                    self.known.insert(i.result, Known::Value(variable.clone()));
                    variable
                }
            };
            if let Some(pair) = i.words.chunks_exact(2).find(|pair| pair[1] == from) {
                if !self.known.contains_key(&pair[0]) {
                    let value = self.local(variable.ty.clone());
                    self.known.insert(pair[0], Known::Value(value));
                }
                let value = self.value(pair[0])?;
                body.push(Stmt::Assign(variable, value));
            }
        }
        Ok(())
    }

    /// Goes from one block to another: to the end of the present part, out of a loop, or on.
    fn go(&mut self, from: u32, to: u32, around: Around, body: &mut Vec<Stmt>) -> Result<()> {
        self.set_choices(from, to, body)?;
        if to == around.stop || to == around.header {
            return Ok(());
        }
        if to == around.after_loop || to == around.after_switch {
            body.push(Stmt::Break);
            return Ok(());
        }
        if to == around.next_round {
            // What is done after each round stands before each jump to the next one.
            self.region(to, Around { stop: 0, next_round: 0, ..around }, body)?;
            body.push(Stmt::Continue);
            return Ok(());
        }
        self.region(to, around, body)
    }

    /// Reads blocks up to the end of the present part.
    fn region(&mut self, start: u32, around: Around, body: &mut Vec<Stmt>) -> Result<()> {
        self.depth += 1;
        if self.depth > 200 {
            return Err(Error::new("the program is too deep"));
        }
        let result = self.region_inner(start, around, body);
        self.depth -= 1;
        result
    }

    fn region_inner(&mut self, start: u32, around: Around, body: &mut Vec<Stmt>) -> Result<()> {
        let mut label = start;
        loop {
            let block = self.blocks.get(&label).cloned().ok_or_else(|| Error::new("unknown block"))?;
            let mut merge = None;
            let mut next = None;
            for i in &block {
                match i.code {
                    op::PHI => {}
                    op::SELECTION_MERGE => merge = Some(i.words[0]),
                    op::LOOP_MERGE => {
                        // The rest of this block is the start of each round.
                        let (after, next_round) = (i.words[0], i.words[1]);
                        let mut inner = Vec::new();
                        let rest: Vec<_> = block.iter().skip_while(|b| b.code != op::LOOP_MERGE).skip(1).cloned().collect();
                        let is_first = block.iter().take_while(|b| b.code != op::LOOP_MERGE).all(|b| b.code == op::PHI);
                        if !is_first {
                            return Err(Error::new("loop with statements before its start"));
                        }
                        self.blocks.insert(label, rest);
                        let around = Around { stop: 0, header: label, after_loop: after, next_round, after_switch: 0 };
                        self.region(label, around, &mut inner)?;
                        while inner.last() == Some(&Stmt::Continue) {
                            inner.pop();
                        }
                        body.push(Stmt::Loop(inner));
                        next = Some(after);
                        break;
                    }
                    op::BRANCH => {
                        let to = i.words[0];
                        let is_jump = [around.stop, around.header, around.after_loop, around.next_round, around.after_switch].contains(&to);
                        if is_jump {
                            return self.go(label, to, around, body);
                        }
                        self.set_choices(label, to, body)?;
                        next = Some(to);
                    }
                    op::BRANCH_CONDITIONAL => {
                        let condition = self.value(i.words[0])?;
                        let inner = Around { stop: merge.unwrap_or(around.stop), ..around };
                        let (mut yes, mut no) = (Vec::new(), Vec::new());
                        self.go(label, i.words[1], inner, &mut yes)?;
                        self.go(label, i.words[2], inner, &mut no)?;
                        body.push(Stmt::If(condition, yes, no));
                        match merge {
                            Some(merge) if merge == around.stop => return Ok(()),
                            Some(merge) => next = Some(merge),
                            None => return Ok(()),
                        }
                    }
                    op::SWITCH => {
                        let after = merge.ok_or_else(|| Error::new("switch without an end"))?;
                        self.read_switch(i, label, after, around, body)?;
                        next = Some(after);
                    }
                    op::RETURN => {
                        // The end of a function which is called is the end of its statements.
                        body.push(Stmt::Return);
                        return Ok(());
                    }
                    op::RETURN_VALUE => {
                        let value = self.value(i.words[0])?;
                        let id = self.result.ok_or_else(|| Error::new("result without a function"))?;
                        body.push(Stmt::Assign(self.function.var(id), value));
                        return Ok(());
                    }
                    op::KILL | 4416 => {
                        body.push(Stmt::Discard);
                        return Ok(());
                    }
                    op::UNREACHABLE => return Ok(()),
                    _ => self.instruction(i, body)?,
                }
            }
            match next {
                Some(next) if next == around.stop => return Ok(()),
                Some(next) => label = next,
                None => return Ok(()),
            }
        }
    }

    fn read_switch(&mut self, i: &Instruction, label: u32, after: u32, around: Around, body: &mut Vec<Stmt>) -> Result<()> {
        let value = self.value(i.words[0])?;
        let mut cases: Vec<(u32, Vec<Option<u32>>)> = Vec::new();
        for pair in i.words[2..].chunks_exact(2) {
            match cases.iter_mut().find(|c| c.0 == pair[1]) {
                Some(case) => case.1.push(Some(pair[0])),
                None => cases.push((pair[1], vec![Some(pair[0])])),
            }
        }
        match cases.iter_mut().find(|c| c.0 == i.words[1]) {
            Some(case) => case.1.push(None),
            None if i.words[1] == after => {}
            None => cases.push((i.words[1], vec![None])),
        }
        let mut result = Vec::new();
        for (target, numbers) in cases {
            let mut inner = Vec::new();
            // A `break` in a switch ends the switch, not the loop around it.
            self.go(label, target, Around { stop: after, after_switch: after, after_loop: 0, ..around }, &mut inner)?;
            if !matches!(inner.last(), Some(Stmt::Break | Stmt::Continue | Stmt::Return | Stmt::Discard)) {
                inner.push(Stmt::Break);
            }
            result.push((numbers, inner));
        }
        body.push(Stmt::Switch(value, result));
        Ok(())
    }

    /// Puts the statements of a function where it is called.
    fn call(&mut self, i: &Instruction, body: &mut Vec<Stmt>) -> Result<()> {
        let (start, parameters) = self.functions.get(&i.words[0]).cloned().ok_or_else(|| Error::new("unknown function"))?;
        for (parameter, argument) in parameters.into_iter().zip(&i.words[1..]) {
            let argument = self.known(*argument)?;
            self.known.insert(parameter, argument);
        }
        let before = self.result;
        let returns = !matches!(self.spirv_type(i.type_id)?, SpirvType::Void);
        let result = if returns {
            let ty = self.convert(i.type_id, &[])?;
            Some(self.local(ty))
        } else {
            None
        };
        self.result = result.as_ref().and_then(|r| if let Kind::Var(id) = r.kind { Some(id) } else { None });
        // The variables of the function get other numbers at each call.
        let known = self.known.clone();
        let blocks = self.blocks.clone();
        let mut inner = Vec::new();
        self.region(start, Around::default(), &mut inner)?;
        (self.known, self.blocks) = (known, blocks);
        self.result = before;
        if inner.last() == Some(&Stmt::Return) {
            inner.pop();
        }
        let mut leaves = false;
        for_each_statement(&inner, &mut |s| leaves |= matches!(s, Stmt::Return));
        let is_simple = !returns || matches!(inner.last(), Some(Stmt::Assign(target, _)) if Some(target) == result.as_ref());
        if leaves || !is_simple {
            return Err(Error::new("function with several ends"));
        }
        body.extend(inner);
        if let Some(result) = result {
            self.known.insert(i.result, Known::Value(result));
        }
        Ok(())
    }

    fn instruction(&mut self, i: &Instruction, body: &mut Vec<Stmt>) -> Result<()> {
        let words = &i.words;
        let value = match i.code {
            // Names, lines and hints have no meaning here.
            0 | 5..=8 | 317 | 5380 => {
                if i.code == 5380 {
                    body.push(Stmt::Discard);
                }
                return Ok(());
            }
            op::VARIABLE => {
                let SpirvType::Pointer(_, target) = *self.spirv_type(i.type_id)? else {
                    return Err(Error::new("variable without a pointer"));
                };
                let ty = self.convert(target, &[])?;
                let variable = self.local(ty);
                if let Some(&start) = words.get(1) {
                    let start = self.value(start)?;
                    body.push(Stmt::Assign(variable.clone(), start));
                }
                self.known.insert(i.result, Known::Value(variable));
                return Ok(());
            }
            op::UNDEF => {
                if matches!(self.spirv_type(i.type_id)?, SpirvType::Plain(_)) {
                    self.read_constant(i)?;
                }
                return Ok(());
            }
            op::LOAD => match self.known(words[0])? {
                known @ (Known::Sampled(..) | Known::Buffer(_)) => {
                    self.known.insert(i.result, known);
                    return Ok(());
                }
                _ => {
                    let place = self.place(words[0], &[])?;
                    // The last component is the other way around in Direct3D.
                    if self.model == FRAGMENT && Some(&place) == self.built_ins.get(&15).map(|&id| self.function.var(id)).as_ref() {
                        let last = Expr::binary(Binary::Divide, Expr::number(1.0), place.component(3));
                        Expr::construct(vec![place.swizzled(&[0, 1, 2]), last], Base::Float)
                    } else {
                        place
                    }
                }
            },
            op::STORE => {
                let (target, value) = (self.place(words[0], &[])?, self.value(words[1])?);
                let value = value.with_bits_of(target.base());
                body.push(Stmt::Assign(target, value));
                return Ok(());
            }
            op::ACCESS_CHAIN | op::IN_BOUNDS_ACCESS_CHAIN => {
                let place = self.place(words[0], &words[1..])?;
                let known = if matches!(place.ty, Type::Buffer(..)) { Known::Buffer(place) } else { Known::Value(place) };
                self.known.insert(i.result, known);
                return Ok(());
            }
            op::FUNCTION_CALL => return self.call(i, body),
            op::SAMPLED_IMAGE => {
                let (texture, sampler) = (self.value(words[0])?, self.value(words[1])?);
                self.known.insert(i.result, Known::Sampled(texture, sampler));
                return Ok(());
            }
            op::IMAGE => {
                let texture = self.value(words[0])?;
                self.known.insert(i.result, Known::Value(texture));
                return Ok(());
            }
            op::IMAGE_WRITE => {
                let (texture, place, value) = (self.value(words[0])?, self.value(words[1])?, self.value(words[2])?);
                let target = Expr::new(Kind::Index(Box::new(texture), Box::new(place)), value.ty.clone());
                body.push(Stmt::Assign(target, value));
                return Ok(());
            }
            op::COMPOSITE_INSERT => {
                let ty = self.plain(i.type_id)?;
                let (part, whole) = (self.value(words[0])?, self.value(words[1])?);
                let mut components: Vec<Expr> = (0..ty.size()).map(|c| whole.component(c)).collect();
                components[words[2] as usize] = part;
                Expr::construct(components, whole.base())
            }
            op::EXT_INST => self.extended(i)?,
            op::IMAGE_SAMPLE_IMPLICIT_LOD..=op::IMAGE_READ => self.sample(i)?,
            _ => self.compute(i)?,
        };
        self.define(i.result, value, body);
        Ok(())
    }

    fn sample(&mut self, i: &Instruction) -> Result<Expr> {
        let words = &i.words;
        let (texture, sampler) = match self.known(words[0])? {
            Known::Sampled(texture, sampler) => (texture, Some(sampler)),
            _ => (self.value(words[0])?, None),
        };
        let Type::Texture(kind) = texture.ty else { return Err(Error::new("sample of something that is no texture")) };
        let ty = self.plain(i.type_id)?;
        let mut coordinates = self.value(words[1])?;
        let wanted = kind.coordinates();
        if coordinates.size() > wanted {
            coordinates = coordinates.swizzled(&(0..wanted).collect::<Vec<_>>());
        }
        let has_reference =
            matches!(i.code, op::IMAGE_SAMPLE_DREF_IMPLICIT_LOD | op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD | op::IMAGE_DREF_GATHER);
        let extra = match i.code {
            _ if has_reference => Some(self.value(words[2])?),
            op::IMAGE_GATHER => Some(self.value(words[2])?),
            _ => None,
        };
        // The optional values come in the order of the bits of the mask.
        let mut rest = words[if extra.is_some() { 3 } else { 2 }..].iter();
        let mask = rest.next().copied().unwrap_or_default();
        let mut options: HashMap<u32, Vec<Expr>> = HashMap::new();
        for bit in [1, 2, 4, 8, 16, 64] {
            if mask & bit != 0 {
                for _ in 0..if bit == 4 { 2 } else { 1 } {
                    let id = *rest.next().ok_or_else(|| Error::new("sample without its values"))?;
                    let value = self.value(id)?;
                    options.entry(bit).or_default().push(value);
                }
            }
        }
        let mut take = |bit: u32| options.remove(&bit).unwrap_or_default();
        let (bias, level, gradients, offset) = (take(1), take(2), take(4), take(8).into_iter().chain(take(16)));
        let offset: Vec<Expr> = offset.collect();
        let sample = take(64);
        let mut arguments = Vec::new();
        let name = if matches!(i.code, op::IMAGE_FETCH | op::IMAGE_READ) {
            let mut place = vec![coordinates.with_bits_of(Base::Int)];
            if sample.is_empty() && kind.shape != Shape::Buffer && !kind.is_writable {
                place.push(level.into_iter().next().unwrap_or(Expr::int(0)).with_bits_of(Base::Int));
            }
            arguments.push(Expr::construct(place, Base::Int));
            arguments.extend(sample);
            "Load"
        } else {
            let mut sampler = sampler.ok_or_else(|| Error::new("sample without a sampler"))?;
            if has_reference {
                sampler.ty = Type::Sampler(true);
                if let Kind::Var(id) = sampler.kind {
                    self.function.variables[id].ty = Type::Sampler(true);
                }
            }
            arguments.extend([sampler, coordinates]);
            let is_zero = level.first().is_some_and(|l| matches!(&l.kind, Kind::Number(bits) if bits[0] == 0));
            match i.code {
                op::IMAGE_GATHER => ["GatherRed", "GatherGreen", "GatherBlue", "GatherAlpha"][match extra.as_ref().map(|e| &e.kind) {
                    Some(Kind::Number(bits)) => bits[0] as usize & 3,
                    _ => 0,
                }],
                _ if has_reference => {
                    arguments.extend(extra);
                    match i.code {
                        op::IMAGE_DREF_GATHER => "GatherCmp",
                        op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD if is_zero => "SampleCmpLevelZero",
                        op::IMAGE_SAMPLE_DREF_EXPLICIT_LOD => return Err(Error::new("comparison with a level")),
                        _ => "SampleCmp",
                    }
                }
                _ if !level.is_empty() => {
                    arguments.extend(level);
                    "SampleLevel"
                }
                _ if !gradients.is_empty() => {
                    arguments.extend(gradients);
                    "SampleGrad"
                }
                _ if !bias.is_empty() => {
                    arguments.extend(bias);
                    "SampleBias"
                }
                _ => "Sample",
            }
        };
        arguments.extend(offset);
        let result =
            Expr::new(Kind::Method(Box::new(texture), name, arguments), Type::Vector(kind.base, if ty.size() == 1 { 1 } else { 4 }));
        Ok(result)
    }

    /// The functions of the library for GLSL
    fn extended(&mut self, i: &Instruction) -> Result<Expr> {
        let ty = self.plain(i.type_id)?;
        let mut arguments = i.words[2..].iter().map(|&a| self.value(a)).collect::<Result<Vec<_>>>()?;
        let name = match i.words[1] {
            1 | 2 => "round",
            3 => "trunc",
            4 | 5 => "abs",
            6 | 7 => "sign",
            8 => "floor",
            9 => "ceil",
            10 => "frac",
            11 => "radians",
            12 => "degrees",
            13 => "sin",
            14 => "cos",
            15 => "tan",
            16 => "asin",
            17 => "acos",
            18 => "atan",
            19 => "sinh",
            20 => "cosh",
            21 => "tanh",
            25 => "atan2",
            26 => "pow",
            27 => "exp",
            28 => "log",
            29 => "exp2",
            30 => "log2",
            31 => "sqrt",
            32 => "rsqrt",
            33 => "determinant",
            37..=39 | 79 => "min",
            40..=42 | 80 => "max",
            43..=45 | 81 => "clamp",
            46 => "lerp",
            48 => "step",
            49 => "smoothstep",
            50 => "mad",
            58 => {
                let [low, high] = [0, 1].map(|c| Expr::call("f32tof16", vec![arguments[0].component(c)], Type::Vector(Base::UInt, 1)));
                let high = Expr::binary(Binary::ShiftLeft, high, Expr::splat(16, Base::UInt, 1));
                return Ok(Expr::binary(Binary::BitOr, low, high));
            }
            62 => {
                let value = arguments.remove(0);
                let high = Expr::binary(Binary::ShiftRight, value.clone(), Expr::splat(16, Base::UInt, 1));
                let both = Expr::construct(vec![value, high], Base::UInt);
                return Ok(Expr::call("f16tof32", vec![both], ty));
            }
            66 => "length",
            67 => "distance",
            68 => "cross",
            69 => "normalize",
            70 => "faceforward",
            71 => "reflect",
            72 => "refract",
            73 => "firstbitlow",
            74 | 75 => "firstbithigh",
            other => return Err(Error::new(format!("function {other} is not supported"))),
        };
        Ok(Expr::call(name, arguments, ty))
    }

    /// Instructions which only compute a value
    fn compute(&mut self, i: &Instruction) -> Result<Expr> {
        let ty = self.plain(i.type_id)?;
        let base = ty.base().unwrap_or(Base::Float);
        let words = &i.words;
        if i.code == op::COMPOSITE_CONSTRUCT {
            let parts = words.iter().map(|&w| self.value(w)).collect::<Result<Vec<_>>>()?;
            return Ok(Expr::construct(parts, base));
        }
        let a = self.value(words[0])?;
        let b = |lifter: &mut Self| lifter.value(words[1]);
        // The operands of calculations with whole numbers can have different signs.
        let binary = |lifter: &mut Self, sign: Binary, base: Base| -> Result<Expr> {
            Ok(Expr::binary(sign, a.clone().with_bits_of(base), lifter.value(words[1])?.with_bits_of(base)))
        };
        use Binary::*;
        Ok(match i.code {
            op::COPY_OBJECT | op::F_CONVERT => a,
            op::VECTOR_SHUFFLE => {
                let b = b(self)?;
                let first = a.size() as u32;
                let parts = words[2..]
                    .iter()
                    .map(|&c| if c < first { a.component(c as u8) } else { b.component((c.min(first + 3) - first) as u8) });
                Expr::construct(parts.collect(), base)
            }
            op::COMPOSITE_EXTRACT => {
                let mut value = a;
                for &index in &words[1..] {
                    value = if matches!(value.ty, Type::Struct(_)) {
                        self.function.field(value, index as usize)
                    } else {
                        value.index(Expr::int(index as i32))
                    };
                }
                value
            }
            op::VECTOR_EXTRACT_DYNAMIC => {
                let index = b(self)?;
                a.index(index)
            }
            op::CONVERT_F_TO_U | op::CONVERT_F_TO_S | op::CONVERT_S_TO_F | op::CONVERT_U_TO_F => a.converted(base),
            op::U_CONVERT | op::S_CONVERT | op::BITCAST => a.with_bits_of(base),
            op::S_NEGATE | op::F_NEGATE => Expr::unary(Unary::Negate, a.with_bits_of(base)),
            op::I_ADD | op::F_ADD => binary(self, Add, base)?,
            op::I_SUB | op::F_SUB => binary(self, Subtract, base)?,
            op::I_MUL | op::F_MUL | op::VECTOR_TIMES_SCALAR => binary(self, Multiply, base)?,
            op::U_DIV => binary(self, Divide, Base::UInt)?.with_bits_of(base),
            op::S_DIV => binary(self, Divide, Base::Int)?.with_bits_of(base),
            op::F_DIV => binary(self, Divide, base)?,
            op::U_MOD => binary(self, Remainder, Base::UInt)?.with_bits_of(base),
            op::S_REM | op::S_MOD => binary(self, Remainder, Base::Int)?.with_bits_of(base),
            op::F_REM => Expr::call("fmod", vec![a, b(self)?], ty),
            op::F_MOD => {
                // The result has the sign of the second number, other than for `fmod`.
                let b = b(self)?;
                let count = Expr::call("floor", vec![Expr::binary(Divide, a.clone(), b.clone())], ty);
                Expr::binary(Subtract, a, Expr::binary(Multiply, b, count))
            }
            op::VECTOR_TIMES_MATRIX => Expr::call("mul", vec![a, b(self)?], ty),
            op::MATRIX_TIMES_VECTOR => Expr::call("mul", vec![a, b(self)?], ty),
            op::DOT => Expr::call("dot", vec![a, b(self)?], ty),
            op::ANY => Expr::call("any", vec![a], ty),
            op::ALL => Expr::call("all", vec![a], ty),
            op::IS_NAN => Expr::call("isnan", vec![a], ty),
            op::IS_INF => Expr::call("isinf", vec![a], ty),
            op::LOGICAL_EQUAL => binary(self, Equal, Base::Bool)?,
            op::LOGICAL_NOT_EQUAL => binary(self, NotEqual, Base::Bool)?,
            op::LOGICAL_OR => binary(self, Or, Base::Bool)?,
            op::LOGICAL_AND => binary(self, And, Base::Bool)?,
            op::LOGICAL_NOT => Expr::unary(Unary::Not, a),
            op::SELECT => {
                let (yes, no) = (b(self)?, self.value(words[2])?);
                Expr::select(a, yes, no.with_bits_of(base))
            }
            op::I_EQUAL => {
                let base = a.base();
                binary(self, Equal, base)?
            }
            op::I_NOT_EQUAL => {
                let base = a.base();
                binary(self, NotEqual, base)?
            }
            op::U_GREATER_THAN => binary(self, Greater, Base::UInt)?,
            op::S_GREATER_THAN => binary(self, Greater, Base::Int)?,
            op::U_GREATER_THAN_EQUAL => binary(self, GreaterEqual, Base::UInt)?,
            op::S_GREATER_THAN_EQUAL => binary(self, GreaterEqual, Base::Int)?,
            op::U_LESS_THAN => binary(self, Less, Base::UInt)?,
            op::S_LESS_THAN => binary(self, Less, Base::Int)?,
            op::U_LESS_THAN_EQUAL => binary(self, LessEqual, Base::UInt)?,
            op::S_LESS_THAN_EQUAL => binary(self, LessEqual, Base::Int)?,
            op::F_ORD_EQUAL | op::F_UNORD_EQUAL => binary(self, Equal, Base::Float)?,
            op::F_ORD_NOT_EQUAL | op::F_UNORD_NOT_EQUAL => binary(self, NotEqual, Base::Float)?,
            op::F_ORD_LESS_THAN | op::F_UNORD_LESS_THAN => binary(self, Less, Base::Float)?,
            op::F_ORD_GREATER_THAN | op::F_UNORD_GREATER_THAN => binary(self, Greater, Base::Float)?,
            op::F_ORD_LESS_THAN_EQUAL | op::F_UNORD_LESS_THAN_EQUAL => binary(self, LessEqual, Base::Float)?,
            op::F_ORD_GREATER_THAN_EQUAL | op::F_UNORD_GREATER_THAN_EQUAL => binary(self, GreaterEqual, Base::Float)?,
            op::SHIFT_RIGHT_LOGICAL => binary(self, ShiftRight, Base::UInt)?.with_bits_of(base),
            op::SHIFT_RIGHT_ARITHMETIC => binary(self, ShiftRight, Base::Int)?.with_bits_of(base),
            op::SHIFT_LEFT_LOGICAL => binary(self, ShiftLeft, base)?,
            op::BITWISE_OR => binary(self, BitOr, base)?,
            op::BITWISE_XOR => binary(self, BitXor, base)?,
            op::BITWISE_AND => binary(self, BitAnd, base)?,
            op::NOT => Expr::unary(Unary::Invert, a.with_bits_of(base)),
            op::BIT_REVERSE => {
                Expr::call("reversebits", vec![a.with_bits_of(Base::UInt)], Type::Vector(Base::UInt, ty.size())).with_bits_of(base)
            }
            op::BIT_COUNT => {
                Expr::call("countbits", vec![a.with_bits_of(Base::UInt)], Type::Vector(Base::UInt, ty.size())).with_bits_of(base)
            }
            op::BIT_FIELD_INSERT | op::BIT_FIELD_S_EXTRACT | op::BIT_FIELD_U_EXTRACT => self.bit_field(i, a, base)?,
            op::DP_DX | op::DP_DX_COARSE => Expr::call("ddx", vec![a], ty),
            op::DP_DY | op::DP_DY_COARSE => Expr::call("ddy", vec![a], ty),
            op::DP_DX_FINE => Expr::call("ddx_fine", vec![a], ty),
            op::DP_DY_FINE => Expr::call("ddy_fine", vec![a], ty),
            op::FWIDTH | op::FWIDTH_FINE | op::FWIDTH_COARSE => Expr::call("fwidth", vec![a], ty),
            op::IMAGE_QUERY_SIZE_LOD | op::IMAGE_QUERY_SIZE | op::IMAGE_QUERY_LEVELS => {
                let level = if i.code == op::IMAGE_QUERY_SIZE_LOD { b(self)? } else { Expr::int(0) };
                let size = Expr::new(Kind::Method(Box::new(a), "size", vec![level.with_bits_of(Base::UInt)]), Type::Vector(Base::UInt, 4));
                let components: Vec<u8> = if i.code == op::IMAGE_QUERY_LEVELS { vec![3] } else { (0..ty.size()).collect() };
                size.swizzled(&components).with_bits_of(base)
            }
            other => return Err(Error::new(format!("instruction {other} is not supported"))),
        })
    }

    /// Reads or writes some of the bits of a number.
    fn bit_field(&mut self, i: &Instruction, a: Expr, base: Base) -> Result<Expr> {
        let is_insert = i.code == op::BIT_FIELD_INSERT;
        let start = if is_insert { 2 } else { 1 };
        let mut number = |id: u32| match self.value(id)?.kind {
            Kind::Number(bits) => Ok(bits[0]),
            _ => Err(Error::new("bits at a place which is computed")),
        };
        let (offset, count) = (number(i.words[start])?, number(i.words[start + 1])?);
        if offset + count > 32 || count == 0 {
            return Err(Error::new("bits outside of a number"));
        }
        let mask = if count == 32 { u32::MAX } else { (1 << count) - 1 };
        let size = a.size();
        let constant = |value: u32, base: Base| Expr::splat(value, base, size);
        let result = if is_insert {
            let new = Expr::binary(Binary::BitAnd, self.value(i.words[1])?.with_bits_of(Base::UInt), constant(mask, Base::UInt));
            let new = Expr::binary(Binary::ShiftLeft, new, constant(offset, Base::UInt));
            let old = Expr::binary(Binary::BitAnd, a.with_bits_of(Base::UInt), constant(!(mask << offset), Base::UInt));
            Expr::binary(Binary::BitOr, old, new)
        } else if i.code == op::BIT_FIELD_U_EXTRACT {
            let moved = Expr::binary(Binary::ShiftRight, a.with_bits_of(Base::UInt), constant(offset, Base::UInt));
            Expr::binary(Binary::BitAnd, moved, constant(mask, Base::UInt))
        } else {
            // The sign is kept when the bits are first moved to the upper end.
            let moved = Expr::binary(Binary::ShiftLeft, a.with_bits_of(Base::Int), constant(32 - offset - count, Base::Int));
            Expr::binary(Binary::ShiftRight, moved, constant(32 - count, Base::Int))
        };
        Ok(result.with_bits_of(base))
    }
}

fn innermost(ty: &Type) -> &Type {
    if let Type::Array(element, _) | Type::Buffer(element, _) = ty { innermost(element) } else { ty }
}

/// The matrix and the column for an index into the columns of all matrices
pub fn split_index(index: Expr, columns: u32) -> (Expr, Expr) {
    if let Kind::Number(bits) = &index.kind {
        return (Expr::int((bits[0] / columns) as i32), Expr::int((bits[0] % columns) as i32));
    }
    let count = |base| Expr::splat(columns, base, 1);
    // Most often, the index is `matrix * 4 + column`.
    let (start, column) = match &index.kind {
        Kind::Binary(Binary::Add, start, column) if matches!(&column.kind, Kind::Number(bits) if bits[0] < columns) => {
            ((**start).clone(), (**column).clone())
        }
        _ => {
            let base = index.base();
            return (Expr::binary(Binary::Divide, index.clone(), count(base)), Expr::binary(Binary::Remainder, index, count(base)));
        }
    };
    let base = start.base();
    (Expr::binary(Binary::Divide, start, count(base)), column)
}

/// A name which can be used in HLSL
pub fn clean_name(name: &str) -> String {
    let mut result: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if result.starts_with(|c: char| c.is_ascii_digit()) {
        result.insert(0, '_');
    }
    result
}

/// The name of an input of a vertex program
pub fn input_name(semantic: &str) -> String {
    match semantic {
        "POSITION" => "vertex".to_owned(),
        "BLENDWEIGHTS" => "weights".to_owned(),
        "BLENDINDICES" => "bones".to_owned(),
        other => other.to_lowercase(),
    }
}
