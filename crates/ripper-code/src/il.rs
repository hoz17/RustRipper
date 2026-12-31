//! The code of methods as instructions for the virtual machine of .NET.

use std::collections::HashMap;
use std::sync::Arc;

use ripper_io::{Error, Reader, Result, bail};

use crate::ast::{BinaryOp, FieldRef, MethodId, MethodRef, UnaryOp};
use crate::dotnet::{DotNet, MethodSignature, Module, Token, table};
use crate::model::*;

/// Reads the code of methods.
pub trait IlSource: Send + Sync {
    /// The instructions of a method, or nothing if it has no body.
    fn read(&self, method: MethodId) -> Result<Option<IlBody>>;
    /// The data with which a field starts, for the values of arrays
    fn field_data(&self, field: &FieldRef) -> Option<Vec<u8>>;
}

/// Reads the code of .NET assemblies.
pub struct DotNetCode {
    pub code: Arc<Code>,
    pub dotnet: DotNet,
}

impl IlSource for DotNetCode {
    fn read(&self, method: MethodId) -> Result<Option<IlBody>> {
        self.dotnet.read_body(&self.code, method)
    }

    fn field_data(&self, field: &FieldRef) -> Option<Vec<u8>> {
        self.dotnet.field_data(&self.code, field.id?)
    }
}

/// The instructions of a method with its variables and exception handlers.
#[derive(Clone, Debug, Default)]
pub struct IlBody {
    pub instructions: Vec<Instruction>,
    pub locals: Vec<Type>,
    pub regions: Vec<Region>,
}

/// An instruction and its position, which jumps refer to.
#[derive(Clone, Debug)]
pub struct Instruction {
    pub offset: u32,
    pub op: Op,
}

/// Code which is protected by a handler. All numbers are those of instructions, and the ends are not included.
#[derive(Clone, Debug)]
pub struct Region {
    pub kind: RegionKind,
    pub body: std::ops::Range<usize>,
    pub handler: std::ops::Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RegionKind {
    Catch(Type),
    /// The number of the first instruction of the filter
    Filter(usize),
    Finally,
    Fault,
}

/// Conditions of jumps and comparisons
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comparison {
    pub op: BinaryOp,
    /// The comparison is without signs, or true for numbers which cannot be compared.
    pub is_unsigned: bool,
}

#[derive(Clone, Debug)]
pub enum Op {
    Nop,
    Constant(Constant),
    LoadArgument(u16),
    LoadArgumentAddress(u16),
    StoreArgument(u16),
    LoadLocal(u16),
    LoadLocalAddress(u16),
    StoreLocal(u16),
    Duplicate,
    Pop,
    /// The type is the one of the object if it is a type parameter or a structure.
    Call(Arc<MethodRef>, bool, Option<Type>),
    CallIndirect(Arc<MethodSignature>),
    NewObject(Arc<MethodRef>),
    LoadField(Arc<FieldRef>),
    LoadFieldAddress(Arc<FieldRef>),
    StoreField(Arc<FieldRef>),
    /// The address of a method. For virtual methods, the object is on the stack.
    LoadFunction(Arc<MethodRef>, bool),
    LoadIndirect(Type),
    StoreIndirect(Type),
    InitObject(Type),
    NewArray(Type),
    LoadLength,
    LoadElement(Type),
    LoadElementAddress(Type),
    StoreElement(Type),
    /// Whether the operands have no sign
    Binary(BinaryOp, bool),
    Unary(UnaryOp),
    Compare(Comparison),
    /// Whether the number before has no sign
    Convert(Primitive, bool),
    Cast(Type),
    IsInstance(Type),
    Box(Type),
    /// The address of the value in an object
    Unbox(Type),
    UnboxAny(Type),
    TypeToken(Type),
    FieldToken(Arc<FieldRef>),
    MethodToken(Arc<MethodRef>),
    SizeOf(Type),
    StackAlloc,
    Branch(usize),
    /// Jumps if the value is true.
    BranchTrue(usize),
    BranchFalse(usize),
    BranchCompare(Comparison, usize),
    Switch(Vec<usize>),
    Return,
    Throw,
    Rethrow,
    Leave(usize),
    EndFinally,
    EndFilter,
    CopyBlock,
    InitBlock,
    /// Something that could not be found out: the reason, the number of values which it takes and the type of the result.
    Unknown(Arc<str>, u16, Type),
}

impl IlBody {
    /// Replaces the type parameters of the type and of the method.
    pub fn substitute(&mut self, of_type: &[Type], of_method: &[Type]) {
        let is_same = |list: &[Type], make: fn(u16) -> Type| list.iter().enumerate().all(|(i, t)| *t == make(i as u16));
        if is_same(of_type, Type::TypeParameter) && is_same(of_method, Type::MethodParameter) {
            return;
        }
        let change = |t: &mut Type| *t = t.substitute(of_type, of_method);
        self.locals.iter_mut().for_each(change);
        for region in &mut self.regions {
            if let RegionKind::Catch(of) = &mut region.kind {
                change(of);
            }
        }
        for instruction in &mut self.instructions {
            match &mut instruction.op {
                Op::Call(method, _, constrained) => {
                    change_method(method, &change);
                    constrained.iter_mut().for_each(change);
                }
                Op::NewObject(method) | Op::LoadFunction(method, _) | Op::MethodToken(method) => change_method(method, &change),
                Op::LoadField(field) | Op::LoadFieldAddress(field) | Op::StoreField(field) | Op::FieldToken(field) => {
                    let field = Arc::make_mut(field);
                    change(&mut field.owner);
                    change(&mut field.field_type);
                }
                Op::CallIndirect(signature) => {
                    let mut new = (**signature).clone();
                    new.parameters.iter_mut().for_each(change);
                    change(&mut new.result);
                    *signature = Arc::new(new);
                }
                Op::LoadIndirect(of)
                | Op::StoreIndirect(of)
                | Op::InitObject(of)
                | Op::NewArray(of)
                | Op::LoadElement(of)
                | Op::LoadElementAddress(of)
                | Op::StoreElement(of)
                | Op::Cast(of)
                | Op::IsInstance(of)
                | Op::Box(of)
                | Op::Unbox(of)
                | Op::UnboxAny(of)
                | Op::TypeToken(of)
                | Op::SizeOf(of)
                | Op::Unknown(_, _, of) => change(of),
                _ => {}
            }
        }
    }
}

fn change_method(method: &mut Arc<MethodRef>, change: &dyn Fn(&mut Type)) {
    let method = Arc::make_mut(method);
    change(&mut method.owner);
    method.arguments.iter_mut().for_each(change);
    method.parameters.iter_mut().for_each(change);
    change(&mut method.result);
}

impl Op {
    /// The instructions to which an instruction can jump.
    pub fn targets(&self) -> &[usize] {
        match self {
            Op::Branch(t) | Op::BranchTrue(t) | Op::BranchFalse(t) | Op::BranchCompare(_, t) | Op::Leave(t) => std::slice::from_ref(t),
            Op::Switch(targets) => targets,
            _ => &[],
        }
    }

    /// Whether the next instruction can follow.
    pub fn falls_through(&self) -> bool {
        !matches!(self, Op::Branch(_) | Op::Return | Op::Throw | Op::Rethrow | Op::Leave(_) | Op::EndFinally | Op::EndFilter)
    }
}

impl DotNet {
    fn module_of(&self, id: TypeId) -> &Module {
        &self.modules[self.modules.partition_point(|m| m.first_type <= id).saturating_sub(1)]
    }

    fn method_id(&self, module: &Module, row: u32) -> MethodId {
        let owner = module.owner_of(table::METHOD, 5, row);
        MethodId { owner: module.first_type + owner - 1, index: row - module.cell(table::TYPE_DEF, owner, 5) }
    }

    /// The method which a token means
    fn method_ref(&self, code: &Code, module: &Module, token: Token, arguments: Vec<Type>) -> Result<MethodRef> {
        match token.table {
            table::METHOD => {
                let id = self.method_id(module, token.row);
                Ok(definition_ref(code, own_type(code, id.owner), id, arguments))
            }
            table::MEMBER_REF => {
                let parent = module.token(table::MEMBER_REF, token.row, 0);
                let owner = match parent.table {
                    table::METHOD => Type::Class(self.method_id(module, parent.row).owner),
                    _ => module.type_of(parent),
                };
                let name: Arc<str> = module.text(table::MEMBER_REF, token.row, 1).into();
                let signature = module.signature(module.blob(table::MEMBER_REF, token.row, 2)).read_method()?;
                let id = find_method(code, &owner, &name, &signature);
                let replace = |t: &Type| t.substitute(owner.arguments(), &arguments);
                Ok(MethodRef {
                    parameters: signature.parameters.iter().map(replace).collect(),
                    result: replace(&signature.result),
                    is_static: !signature.has_this,
                    is_inferred: false,
                    owner,
                    name,
                    id,
                    arguments,
                })
            }
            table::METHOD_SPEC => {
                let method = module.token(table::METHOD_SPEC, token.row, 0);
                let arguments = module.signature(module.blob(table::METHOD_SPEC, token.row, 1)).read_list()?;
                if method.table == table::METHOD_SPEC {
                    bail!("the metadata is damaged");
                }
                self.method_ref(code, module, method, arguments)
            }
            other => bail!("the table {other:#x} has no methods"),
        }
    }

    fn field_ref(&self, code: &Code, module: &Module, token: Token) -> Result<FieldRef> {
        match token.table {
            table::FIELD => {
                let owner = module.owner_of(table::FIELD, 4, token.row);
                let id = module.first_type + owner - 1;
                let index = token.row - module.cell(table::TYPE_DEF, owner, 4);
                Ok(field_definition_ref(code, own_type(code, id), (id, index)))
            }
            table::MEMBER_REF => {
                let owner = module.type_of(module.token(table::MEMBER_REF, token.row, 0));
                let name = module.text(table::MEMBER_REF, token.row, 1);
                if let Some(id) = code.definition(&owner)
                    && let Some(index) = code.get(id).fields.iter().position(|f| *f.name == *name)
                {
                    return Ok(field_definition_ref(code, owner, (id, index as u32)));
                }
                let field_type = module.field_signature(module.blob(table::MEMBER_REF, token.row, 2));
                let field_type = field_type.substitute(owner.arguments(), &[]);
                Ok(FieldRef { owner, name: name.into(), id: None, field_type, is_static: false })
            }
            other => bail!("the table {other:#x} has no fields"),
        }
    }

    /// The data in the file for the first values of a field
    pub fn field_data(&self, code: &Code, (owner, index): (TypeId, u32)) -> Option<Vec<u8>> {
        let module = self.module_of(owner);
        let row = module.cell(table::TYPE_DEF, owner - module.first_type + 1, 4) + index;
        let place = (1..=module.count(table::FIELD_RVA)).find(|&r| module.cell(table::FIELD_RVA, r, 1) == row)?;
        let start = module.offset(module.cell(table::FIELD_RVA, place, 0))?;
        let field = &code.get(owner).fields[index as usize];
        // The size is a part of the name of the type.
        let name = code.name_of(&field.field_type).map_or("", |n| n.1);
        let size = name.rsplit_once('=').and_then(|(_, size)| size.split('_').next()?.parse().ok()).unwrap_or(8);
        module.data.get(start..start.checked_add(size)?).map(<[u8]>::to_vec)
    }

    /// Reads the code of a method.
    pub fn read_body(&self, code: &Code, id: MethodId) -> Result<Option<IlBody>> {
        let Body::Managed(offset) = code.get(id.owner).methods[id.index as usize].body else { return Ok(None) };
        let module = self.module_of(id.owner);
        let mut reader = Reader::little(&module.data);
        reader.seek(offset as usize)?;
        let first = reader.u8()?;
        let (size, locals, has_sections) = if first & 3 == 2 {
            (usize::from(first >> 2), Vec::new(), false)
        } else {
            reader.seek(offset as usize)?;
            let flags = reader.u16()?;
            reader.u16()?;
            let size = reader.u32()? as usize;
            let locals = Token::new(reader.u32()?);
            reader.seek(offset as usize + usize::from(flags >> 12) * 4)?;
            let locals = if locals.row == 0 {
                Vec::new()
            } else {
                module.signature(module.blob(table::STAND_ALONE_SIG, locals.row, 0)).read_list()?
            };
            (size, locals, flags & 8 != 0)
        };
        let start = reader.position();
        let data = reader.bytes(size)?;
        let mut result = IlBody { locals, ..Default::default() };
        let mut numbers = HashMap::new();
        let mut parser = Parser { dotnet: self, code, module, reader: Reader::little(data), constrained: None };
        while parser.reader.remaining() > 0 {
            let offset = parser.reader.position();
            numbers.insert(offset, result.instructions.len());
            if let Some(op) = parser.read()? {
                result.instructions.push(Instruction { offset: offset as u32, op });
            }
        }
        numbers.insert(size, result.instructions.len());
        let find = |offset: usize| numbers.get(&offset).copied().ok_or_else(|| Error::new("a jump leads into an instruction"));
        for instruction in &mut result.instructions {
            match &mut instruction.op {
                Op::Branch(t) | Op::BranchTrue(t) | Op::BranchFalse(t) | Op::BranchCompare(_, t) | Op::Leave(t) => *t = find(*t)?,
                Op::Switch(targets) => targets.iter_mut().try_for_each(|t| find(*t).map(|n| *t = n))?,
                _ => {}
            }
        }
        if has_sections {
            reader.seek(start + size)?;
            reader.align(4)?;
            let kind = reader.u8()?;
            let is_large = kind & 0x40 != 0;
            let length = u32::from(reader.u8()?) | u32::from(reader.u16()?) << 8;
            let count = if is_large { (length - 4) / 24 } else { (length & 0xff).saturating_sub(4) / 12 };
            for _ in 0..count {
                let (kind, numbers) = if is_large {
                    (reader.u32()?, [reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?])
                } else {
                    let kind = reader.u16()?.into();
                    (kind, [reader.u16()?.into(), reader.u8()?.into(), reader.u16()?.into(), reader.u8()?.into()])
                };
                let extra = reader.u32()?;
                let [body, body_size, handler, handler_size] = numbers.map(|n| n as usize);
                result.regions.push(Region {
                    kind: match kind {
                        0 => RegionKind::Catch(module.type_of(Token::new(extra))),
                        1 => RegionKind::Filter(find(extra as usize)?),
                        2 => RegionKind::Finally,
                        _ => RegionKind::Fault,
                    },
                    body: find(body)?..find(body + body_size)?,
                    handler: find(handler)?..find(handler + handler_size)?,
                });
            }
        }
        self.proxies().restore(&mut result);
        Ok(Some(result))
    }
}

/// A type with its own type parameters as arguments
pub fn own_type(code: &Code, id: TypeId) -> Type {
    match code.get(id).generic_parameters.len() {
        0 => Type::Class(id),
        count => Type::Generic(Arc::new((Type::Class(id), (0..count).map(|i| Type::TypeParameter(i as u16)).collect()))),
    }
}

/// A reference to a method of a type with these arguments
pub fn definition_ref(code: &Code, owner: Type, id: MethodId, arguments: Vec<Type>) -> MethodRef {
    let method = &code.get(id.owner).methods[id.index as usize];
    let replace = |t: &Type| t.substitute(owner.arguments(), &arguments);
    MethodRef {
        name: method.name.clone(),
        id: Some(id),
        parameters: method.parameters.iter().map(|p| replace(&p.parameter_type)).collect(),
        result: replace(&method.return_type),
        is_static: method.flags & method_flags::STATIC != 0,
        is_inferred: false,
        owner,
        arguments,
    }
}

/// A reference to a field of a type in the game.
pub fn field_definition_ref(code: &Code, owner: Type, id: (TypeId, u32)) -> FieldRef {
    let field = &code.get(id.0).fields[id.1 as usize];
    FieldRef {
        name: field.name.clone(),
        id: Some(id),
        field_type: field.field_type.substitute(owner.arguments(), &[]),
        is_static: field.flags & field_flags::STATIC != 0,
        owner,
    }
}

/// Finds a method by its name and its types, which can contain type parameters.
fn find_method(code: &Code, owner: &Type, name: &str, signature: &MethodSignature) -> Option<MethodId> {
    let mut current = Some(owner.clone());
    // The method can be in a type from which the type is derived.
    for _ in 0..50 {
        let of = current?;
        let id = code.definition(&of)?;
        let is_similar = |method: &&(usize, &Method)| {
            code.is_called(MethodId { owner: id, index: method.0 as u32 }, name)
                && method.1.parameters.len() == signature.parameters.len()
                && method.1.generic_parameters.len() == signature.generic_count as usize
        };
        let candidates: Vec<(usize, &Method)> = code.get(id).methods.iter().enumerate().filter(|m| is_similar(&m)).collect();
        let is_same = |method: &Method| {
            method.parameters.iter().zip(&signature.parameters).all(|(a, b)| a.parameter_type == *b)
                && method.return_type == signature.result
        };
        let found = if let [only] = candidates[..] { Some(only) } else { candidates.iter().copied().find(|(_, m)| is_same(m)) };
        if let Some((index, _)) = found.or_else(|| candidates.first().copied()) {
            return Some(MethodId { owner: id, index: index as u32 });
        }
        current = code.parent(&of);
    }
    None
}

struct Parser<'a> {
    dotnet: &'a DotNet,
    code: &'a Code,
    module: &'a Module,
    reader: Reader<'a>,
    constrained: Option<Type>,
}

impl Parser<'_> {
    fn token(&mut self) -> Result<Token> {
        Ok(Token::new(self.reader.u32()?))
    }

    fn type_token(&mut self) -> Result<Type> {
        let token = self.token()?;
        Ok(self.module.type_of(token))
    }

    fn method(&mut self) -> Result<Arc<MethodRef>> {
        let token = self.token()?;
        self.dotnet.method_ref(self.code, self.module, token, Vec::new()).map(Arc::new)
    }

    fn field(&mut self) -> Result<Arc<FieldRef>> {
        let token = self.token()?;
        self.dotnet.field_ref(self.code, self.module, token).map(Arc::new)
    }

    /// The offset to which a jump leads
    fn target(&mut self, is_short: bool) -> Result<usize> {
        let distance = if is_short { i32::from(self.reader.i8()?) } else { self.reader.i32()? };
        Ok((self.reader.position() as i64 + i64::from(distance)) as usize)
    }

    /// Reads an instruction. Hints for the virtual machine are left out.
    fn read(&mut self) -> Result<Option<Op>> {
        use Primitive::*;
        let int = |value: i32| Op::Constant(Constant::I32(value));
        let compare = |op, is_unsigned| Comparison { op, is_unsigned };
        let code = self.reader.u8()?;
        Ok(Some(match code {
            0x00 | 0x01 => Op::Nop,
            0x02..=0x05 => Op::LoadArgument((code - 0x02).into()),
            0x06..=0x09 => Op::LoadLocal((code - 0x06).into()),
            0x0a..=0x0d => Op::StoreLocal((code - 0x0a).into()),
            0x0e => Op::LoadArgument(self.reader.u8()?.into()),
            0x0f => Op::LoadArgumentAddress(self.reader.u8()?.into()),
            0x10 => Op::StoreArgument(self.reader.u8()?.into()),
            0x11 => Op::LoadLocal(self.reader.u8()?.into()),
            0x12 => Op::LoadLocalAddress(self.reader.u8()?.into()),
            0x13 => Op::StoreLocal(self.reader.u8()?.into()),
            0x14 => Op::Constant(Constant::Null),
            0x15..=0x1e => int(i32::from(code) - 0x16),
            0x1f => int(self.reader.i8()?.into()),
            0x20 => int(self.reader.i32()?),
            0x21 => Op::Constant(Constant::I64(self.reader.i64()?)),
            0x22 => Op::Constant(Constant::F32(self.reader.f32()?)),
            0x23 => Op::Constant(Constant::F64(self.reader.f64()?)),
            0x25 => Op::Duplicate,
            0x26 => Op::Pop,
            0x28 | 0x6f => Op::Call(self.method()?, code == 0x6f, self.constrained.take()),
            0x29 => {
                let token = self.token()?;
                let signature = self.module.signature(self.module.blob(table::STAND_ALONE_SIG, token.row, 0)).read_method()?;
                Op::CallIndirect(Arc::new(signature))
            }
            0x2a => Op::Return,
            0x2b | 0x38 => Op::Branch(self.target(code == 0x2b)?),
            0x2c | 0x39 => Op::BranchFalse(self.target(code == 0x2c)?),
            0x2d | 0x3a => Op::BranchTrue(self.target(code == 0x2d)?),
            0x2e..=0x37 | 0x3b..=0x44 => {
                let is_short = code < 0x38;
                let comparison = match if is_short { code - 0x2e } else { code - 0x3b } {
                    0 => compare(BinaryOp::Equal, false),
                    1 => compare(BinaryOp::GreaterOrEqual, false),
                    2 => compare(BinaryOp::Greater, false),
                    3 => compare(BinaryOp::LessOrEqual, false),
                    4 => compare(BinaryOp::Less, false),
                    5 => compare(BinaryOp::NotEqual, true),
                    6 => compare(BinaryOp::GreaterOrEqual, true),
                    7 => compare(BinaryOp::Greater, true),
                    8 => compare(BinaryOp::LessOrEqual, true),
                    _ => compare(BinaryOp::Less, true),
                };
                Op::BranchCompare(comparison, self.target(is_short)?)
            }
            0x45 => {
                let count = self.reader.count(4)?;
                let distances = (0..count).map(|_| self.reader.i32()).collect::<Result<Vec<_>>>()?;
                let end = self.reader.position() as i64;
                Op::Switch(distances.into_iter().map(|d| (end + i64::from(d)) as usize).collect())
            }
            0x46..=0x50 => {
                Op::LoadIndirect(Type::Primitive([I8, U8, I16, U16, I32, U32, I64, IntPtr, F32, F64, Object][usize::from(code - 0x46)]))
            }
            0x51..=0x57 => Op::StoreIndirect(Type::Primitive([Object, I8, I16, I32, I64, F32, F64][usize::from(code - 0x51)])),
            0x58 | 0xd6 => Op::Binary(BinaryOp::Add, false),
            0x59 | 0xda => Op::Binary(BinaryOp::Subtract, false),
            0x5a | 0xd8 => Op::Binary(BinaryOp::Multiply, false),
            0x5b => Op::Binary(BinaryOp::Divide, false),
            0x5c => Op::Binary(BinaryOp::Divide, true),
            0x5d => Op::Binary(BinaryOp::Remainder, false),
            0x5e => Op::Binary(BinaryOp::Remainder, true),
            0x5f => Op::Binary(BinaryOp::And, false),
            0x60 => Op::Binary(BinaryOp::Or, false),
            0x61 => Op::Binary(BinaryOp::Xor, false),
            0x62 => Op::Binary(BinaryOp::ShiftLeft, false),
            0x63 => Op::Binary(BinaryOp::ShiftRight, false),
            0x64 => Op::Binary(BinaryOp::ShiftRight, true),
            0x65 => Op::Unary(UnaryOp::Negate),
            0x66 => Op::Unary(UnaryOp::Complement),
            0x67..=0x6e => Op::Convert([I8, I16, I32, I64, F32, F64, U32, U64][usize::from(code - 0x67)], false),
            0x70 => {
                self.token()?;
                Op::CopyBlock
            }
            0x71 => Op::LoadIndirect(self.type_token()?),
            0x72 => {
                let token = self.reader.u32()?;
                Op::Constant(Constant::String(self.module.user_string(token & 0xff_ffff)))
            }
            0x73 => Op::NewObject(self.method()?),
            0x74 => Op::Cast(self.type_token()?),
            0x75 => Op::IsInstance(self.type_token()?),
            0x76 => Op::Convert(F64, true),
            0x79 => Op::Unbox(self.type_token()?),
            0x7a => Op::Throw,
            0x7b | 0x7e => Op::LoadField(self.field()?),
            0x7c | 0x7f => Op::LoadFieldAddress(self.field()?),
            0x7d | 0x80 => Op::StoreField(self.field()?),
            0x81 => Op::StoreIndirect(self.type_token()?),
            0x82..=0x8b => Op::Convert([I8, I16, I32, I64, U8, U16, U32, U64, IntPtr, UIntPtr][usize::from(code - 0x82)], true),
            0x8c => Op::Box(self.type_token()?),
            0x8d => Op::NewArray(self.type_token()?),
            0x8e => Op::LoadLength,
            0x8f => Op::LoadElementAddress(self.type_token()?),
            0x90..=0x9a => {
                Op::LoadElement(Type::Primitive([I8, U8, I16, U16, I32, U32, I64, IntPtr, F32, F64, Object][usize::from(code - 0x90)]))
            }
            0x9b..=0xa2 => Op::StoreElement(Type::Primitive([IntPtr, I8, I16, I32, I64, F32, F64, Object][usize::from(code - 0x9b)])),
            0xa3 => Op::LoadElement(self.type_token()?),
            0xa4 => Op::StoreElement(self.type_token()?),
            0xa5 => Op::UnboxAny(self.type_token()?),
            0xb3..=0xba => Op::Convert([I8, U8, I16, U16, I32, U32, I64, U64][usize::from(code - 0xb3)], false),
            0xd0 => {
                let token = self.token()?;
                let is_field = token.table == table::FIELD
                    || token.table == table::MEMBER_REF && self.module.blob(table::MEMBER_REF, token.row, 2).first() == Some(&6);
                match token.table {
                    _ if is_field => Op::FieldToken(Arc::new(self.dotnet.field_ref(self.code, self.module, token)?)),
                    table::METHOD | table::MEMBER_REF | table::METHOD_SPEC => {
                        Op::MethodToken(Arc::new(self.dotnet.method_ref(self.code, self.module, token, Vec::new())?))
                    }
                    _ => Op::TypeToken(self.module.type_of(token)),
                }
            }
            0xd1 => Op::Convert(U16, false),
            0xd2 => Op::Convert(U8, false),
            0xd3 | 0xd4 => Op::Convert(IntPtr, false),
            0xd5 => Op::Convert(UIntPtr, true),
            0xd7 => Op::Binary(BinaryOp::Add, true),
            0xd9 => Op::Binary(BinaryOp::Multiply, true),
            0xdb => Op::Binary(BinaryOp::Subtract, true),
            0xdc => Op::EndFinally,
            0xdd | 0xde => Op::Leave(self.target(code == 0xde)?),
            0xdf => Op::StoreIndirect(Type::Primitive(IntPtr)),
            0xe0 => Op::Convert(UIntPtr, false),
            0xfe => return self.read_long(),
            _ => bail!("the instruction {code:#x} is not known"),
        }))
    }

    /// Reads an instruction with two bytes.
    fn read_long(&mut self) -> Result<Option<Op>> {
        let compare = |op, is_unsigned| Op::Compare(Comparison { op, is_unsigned });
        let code = self.reader.u8()?;
        Ok(Some(match code {
            0x01 => compare(BinaryOp::Equal, false),
            0x02 => compare(BinaryOp::Greater, false),
            0x03 => compare(BinaryOp::Greater, true),
            0x04 => compare(BinaryOp::Less, false),
            0x05 => compare(BinaryOp::Less, true),
            0x06 | 0x07 => Op::LoadFunction(self.method()?, code == 0x07),
            0x09 => Op::LoadArgument(self.reader.u16()?),
            0x0a => Op::LoadArgumentAddress(self.reader.u16()?),
            0x0b => Op::StoreArgument(self.reader.u16()?),
            0x0c => Op::LoadLocal(self.reader.u16()?),
            0x0d => Op::LoadLocalAddress(self.reader.u16()?),
            0x0e => Op::StoreLocal(self.reader.u16()?),
            0x0f => Op::StackAlloc,
            0x11 => Op::EndFilter,
            // Alignment, `volatile`, tail calls and `readonly`
            0x12 | 0x19 => {
                self.reader.u8()?;
                return Ok(None);
            }
            0x13 | 0x14 | 0x1e => return Ok(None),
            0x15 => Op::InitObject(self.type_token()?),
            0x16 => {
                self.constrained = Some(self.type_token()?);
                return Ok(None);
            }
            0x17 => Op::CopyBlock,
            0x18 => Op::InitBlock,
            0x1a => Op::Rethrow,
            0x1c => Op::SizeOf(self.type_token()?),
            _ => bail!("the instruction 0xfe {code:#x} is not known"),
        }))
    }
}
