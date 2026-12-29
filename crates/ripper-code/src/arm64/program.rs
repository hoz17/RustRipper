//! What the tables of IL2CPP say about addresses in the program: the methods, the types, the texts and the places of fields.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use rayon::prelude::*;

use super::decoder::{Instruction, Op, Place, Reg, decode_all};
use super::helpers::Helpers;
use crate::ast::{FieldRef, MethodId, MethodRef};
use crate::il::definition_ref;
use crate::il2cpp::Il2Cpp;
use crate::metadata::Format;
use crate::model::*;

/// Methods which are longer are not read. Those which read files or build a level can have more than 4000.
const MAX_INSTRUCTIONS: usize = 16_384;

/// Places in the description of a class at runtime
pub mod class {
    pub const ELEMENT: i64 = 0x40;
    pub const STATIC_FIELDS: i64 = 0xb8;
    pub const GENERIC_DATA: i64 = 0xc0;
    /// Whether the static constructor was finished. It moved with version 29 of the metadata.
    pub const IS_READY: [i64; 2] = [0xe0, 0xe4];
}

/// The size of the header of objects
pub const HEADER: u32 = 16;

/// A method of a generic type or a generic method with its type arguments
#[derive(Clone, Debug)]
pub struct Spec {
    pub id: MethodId,
    pub of_type: Arc<Vec<Type>>,
    pub of_method: Arc<Vec<Type>>,
}

/// A method at an address: one without type arguments, or one from the list of [`Spec`]s
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Method(MethodId),
    Spec(u32),
}

/// What a value from the tables of the program stands for
#[derive(Clone, Debug, PartialEq)]
pub enum Usage {
    /// The description of a class
    Class(Type),
    /// The description of a type, for example for `typeof`
    Type(Type),
    Method(Arc<MethodRef>),
    Field(Arc<FieldRef>),
    Text(Arc<str>),
}

/// The program of a game with what is known about its addresses. All methods share it.
pub struct Program {
    pub code: Arc<Code>,
    pub il2cpp: Il2Cpp,
    specs: Vec<Spec>,
    targets: HashMap<u64, Vec<Target>>,
    /// The starts of all known functions, sorted
    starts: Vec<u64>,
    /// The code of the generic methods with their type arguments
    compiled: HashMap<MethodId, Vec<(u32, u64)>>,
    /// The data for generic code of a type or method, by the module and token: the first entry and the count
    generic_data: HashMap<(u32, u32), (u32, u32)>,
    /// The place of the table of virtual methods in a class
    pub vtable: i64,
    pub helpers: Helpers,
    pub(super) layouts: RwLock<HashMap<Type, Option<Arc<super::layout::Layout>>>>,
    pub accessors: RwLock<HashMap<TypeId, Arc<crate::decompile::Accessors>>>,
    pub constructors: RwLock<HashMap<TypeId, Arc<Vec<crate::decompile::Template>>>>,
    /// The methods whose code can be in others, by the outermost class
    pub bodies: RwLock<HashMap<(TypeId, Vec<Type>), Arc<crate::decompile::Bodies>>>,
    /// Whether functions use the values which registers have at their start
    pub(super) read_arguments: RwLock<HashMap<(u64, Reg), bool>>,
    /// The functions for exceptions which are in the program itself
    unwinding: HashMap<u64, String>,
}

impl Program {
    /// The program of a game, if its instructions can be read
    pub fn new(code: Arc<Code>, il2cpp: Il2Cpp) -> Option<Self> {
        if !Self::is_supported(&il2cpp) {
            return None;
        }
        let mut result = Self {
            read_arguments: RwLock::default(),
            unwinding: HashMap::new(),
            specs: Vec::new(),
            targets: HashMap::new(),
            starts: Vec::new(),
            compiled: HashMap::new(),
            generic_data: HashMap::new(),
            vtable: 0x138,
            helpers: Helpers::default(),
            layouts: RwLock::default(),
            accessors: RwLock::default(),
            constructors: RwLock::default(),
            bodies: RwLock::default(),
            code,
            il2cpp,
        };
        let is_unwinding = |name: &str| ["__cxa_", "_Unwind_", "_ZSt9terminate"].iter().any(|s| name.starts_with(s));
        let exports = result.il2cpp.binary.exports.iter().filter(|(name, _)| is_unwinding(name));
        result.unwinding = exports.map(|(name, address)| (*address, name.clone())).collect();
        result.read_methods();
        result.read_specs();
        result.read_generic_data();
        result.starts = result.targets.keys().copied().collect();
        result.starts.extend(result.read_other_functions());
        result.starts.par_sort_unstable();
        result.starts.dedup();
        result.helpers = super::helpers::find(&result);
        Some(result)
    }

    pub fn is_supported(il2cpp: &Il2Cpp) -> bool {
        il2cpp.binary.machine == crate::binary::Machine::Arm64 && il2cpp.metadata.format >= Format(27, 0)
    }

    /// The method with a number in the metadata.
    pub fn method_id(&self, index: usize) -> Option<MethodId> {
        let owner = self.il2cpp.metadata.methods.get(index)?.declaring;
        let first = self.il2cpp.metadata.types.get(owner as usize)?.first_method;
        Some(MethodId { owner: owner as TypeId, index: (index as i32 - first) as u32 })
    }

    fn method_index(&self, id: MethodId) -> usize {
        self.il2cpp.metadata.types[id.owner as usize].first_method as usize + id.index as usize
    }

    /// Where the code of a method is
    pub fn address(&self, id: MethodId) -> Option<u64> {
        self.il2cpp.method_addresses.get(self.method_index(id)).copied().filter(|a| *a != 0)
    }

    /// The place of a method in the table of virtual methods
    pub fn slot(&self, id: MethodId) -> Option<u16> {
        self.il2cpp.metadata.methods.get(self.method_index(id)).map(|m| m.slot).filter(|s| *s != u16::MAX)
    }

    fn read_methods(&mut self) {
        for (index, &address) in self.il2cpp.method_addresses.iter().enumerate().filter(|(_, a)| **a != 0) {
            if let Some(id) = self.method_id(index) {
                self.targets.entry(address).or_default().push(Target::Method(id));
            }
        }
    }

    fn read_specs(&mut self) {
        let (binary, format) = (&self.il2cpp.binary, self.il2cpp.metadata.format);
        let tables = self.il2cpp.metadata_registration;
        // New versions have these tables in the metadata.
        if format >= Format(108, 0) {
            return;
        }
        let numbers = |address: u64, count: u64| -> Vec<i32> {
            let bytes = binary.bytes(address, count as usize * 4).unwrap_or_default();
            bytes.as_chunks::<4>().0.iter().map(|b| i32::from_le_bytes(*b)).collect()
        };
        let lists: Vec<Arc<Vec<Type>>> = binary
            .words(tables.generic_instances, tables.generic_instance_count as usize)
            .unwrap_or_default()
            .into_par_iter()
            .map(|address| Arc::new(self.il2cpp.instance(address, 0).unwrap_or_default()))
            .collect();
        let empty = Arc::new(Vec::new());
        let list = |number: i32| usize::try_from(number).ok().and_then(|i| lists.get(i)).unwrap_or(&empty).clone();
        let missing = MethodId { owner: 0, index: u32::MAX };
        self.specs = numbers(tables.method_specs, tables.method_spec_count * 3)
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[method, of_type, of_method]| Spec {
                id: usize::try_from(method).ok().and_then(|m| self.method_id(m)).unwrap_or(missing),
                of_type: list(of_type),
                of_method: list(of_method),
            })
            .collect();
        let registration = self.il2cpp.code_registration;
        let addresses = binary.words(registration.generic_methods, registration.generic_method_count as usize).unwrap_or_default();
        let width = if format != Format(27, 0) { 4 } else { 3 };
        let rows = numbers(tables.generic_methods, tables.generic_method_count * width);
        for row in rows.chunks_exact(width as usize) {
            let (Some(spec), Some(&address)) = (self.specs.get(row[0] as usize), addresses.get(row[1] as usize)) else { continue };
            if address == 0 || spec.id == missing {
                continue;
            }
            self.targets.entry(address).or_default().push(Target::Spec(row[0] as u32));
            self.compiled.entry(spec.id).or_default().push((row[0] as u32, address));
        }
    }

    /// Functions which are not methods, so that the end of the methods in front of them is known
    fn read_other_functions(&self) -> Vec<u64> {
        let registration = self.il2cpp.code_registration;
        self.il2cpp.binary.words(registration.invokers, registration.invoker_count as usize).unwrap_or_default()
    }

    fn read_generic_data(&mut self) {
        let binary = &self.il2cpp.binary;
        for (number, module) in self.il2cpp.modules.iter().enumerate() {
            let bytes = binary.bytes(module.rgctx_ranges, module.rgctx_range_count as usize * 12).unwrap_or_default();
            for row in bytes.as_chunks::<12>().0 {
                let word = |at: usize| u32::from_le_bytes([row[at], row[at + 1], row[at + 2], row[at + 3]]);
                self.generic_data.insert((number as u32, word(0)), (word(4), word(8)));
            }
        }
    }

    fn generic_entry(&self, owner: TypeId, token: u32, index: u32) -> Option<(i64, i32)> {
        let image = &self.il2cpp.metadata.images[self.code.get(owner).assembly as usize].name;
        let number = self.il2cpp.modules.iter().position(|m| m.name == *image)?;
        let &(first, count) = self.generic_data.get(&(number as u32, token))?;
        if index >= count {
            return None;
        }
        let (binary, table) = (&self.il2cpp.binary, self.il2cpp.modules[number].rgctxs);
        let row = u64::from(first + index);
        if self.il2cpp.metadata.format < Format(27, 20) {
            let address = table + row * 8;
            return Some((binary.u32(address).ok()?.into(), binary.u32(address + 4).ok()? as i32));
        }
        let address = table + row * 16;
        let kind = binary.u32(address).ok()?;
        Some((kind.into(), binary.u32(binary.u64(address + 8).ok()?).ok()? as i32))
    }

    /// An entry of the data for the generic code of a type or a method
    pub fn generic_value(&self, id: TypeId, method: Option<u32>, index: u32, of_type: &[Type], of_method: &[Type]) -> Option<Usage> {
        let metadata = &self.il2cpp.metadata;
        let token = match method {
            Some(method) => metadata.methods.get(self.method_index(MethodId { owner: id, index: method }))?.token,
            None => metadata.types.get(id as usize)?.token,
        };
        let (kind, number) = self.generic_entry(id, token, index)?;
        let of = || self.il2cpp.type_of(number).substitute(of_type, of_method);
        Some(match kind {
            1 => Usage::Type(of()),
            2 => Usage::Class(of()),
            3 => {
                let spec = self.specs.get(number as usize)?;
                let replace = |list: &[Type]| list.iter().map(|t| t.substitute(of_type, of_method)).collect::<Vec<_>>();
                Usage::Method(Arc::new(self.instance_method(spec.id, &replace(&spec.of_type), replace(&spec.of_method))))
            }
            4 => Usage::Class(Type::Array(Arc::new(of()))),
            _ => return None,
        })
    }

    /// The type with these type arguments. Primitive types are not used as classes.
    pub fn class_type(&self, id: TypeId, arguments: &[Type]) -> Type {
        let definition = self.code.get(id);
        if !arguments.is_empty() {
            return Type::Generic(Arc::new((Type::Class(id), arguments.to_vec())));
        }
        match Primitive::from_name(&definition.name).filter(|_| &*definition.namespace == "System" && definition.declaring.is_none()) {
            Some(primitive) => Type::Primitive(primitive),
            None => Type::Class(id),
        }
    }

    pub fn instance_method(&self, id: MethodId, of_type: &[Type], of_method: Vec<Type>) -> MethodRef {
        definition_ref(&self.code, self.class_type(id.owner, of_type), id, of_method)
    }

    pub fn spec(&self, number: u32) -> &Spec {
        &self.specs[number as usize]
    }

    pub fn target_id(&self, target: Target) -> MethodId {
        match target {
            Target::Method(id) => id,
            Target::Spec(number) => self.specs[number as usize].id,
        }
    }

    pub fn target_method(&self, target: Target) -> MethodRef {
        match target {
            Target::Method(id) => self.instance_method(id, &[], Vec::new()),
            Target::Spec(number) => {
                let spec = &self.specs[number as usize];
                self.instance_method(spec.id, &spec.of_type, spec.of_method.to_vec())
            }
        }
    }

    /// The methods with this code. Methods with the same instructions can have the same address.
    pub fn methods_at(&self, address: u64) -> &[Target] {
        self.targets.get(&address).map_or(&[], |t| t)
    }

    /// The code of a method for a type with these arguments, which can be the same for several types
    ///
    /// Type parameters stand for reference types, so that the own code of a generic method is that for all reference types.
    pub fn instance_address(&self, id: MethodId, of_type: &[Type], of_method: &[Type]) -> Option<u64> {
        let count = self.definition(id).generic_parameters.len();
        if of_type.is_empty() && count == 0 {
            return self.address(id);
        }
        let normal = |types: &[Type]| -> Vec<Type> { types.iter().map(|t| self.shared_type(t)).collect() };
        let of_method = if of_method.is_empty() { vec![Type::OBJECT; count] } else { of_method.to_vec() };
        let known = self.compiled(id).iter().map(|(number, address)| (self.spec(*number), *address));
        let exact = known.clone().find(|(spec, _)| **spec.of_type == *of_type && *spec.of_method == of_method);
        let wanted = (normal(of_type), normal(&of_method));
        exact.or_else(|| known.clone().find(|(s, _)| (normal(&s.of_type), normal(&s.of_method)) == wanted)).map(|(_, address)| address)
    }

    /// The code of a method itself, or that for reference types if it is generic
    pub fn own_address(&self, id: MethodId) -> Option<u64> {
        let count = self.code.get(id.owner).generic_parameters.len();
        let result = self.address(id).or_else(|| self.instance_address(id, &vec![Type::OBJECT; count], &[]));
        result.or_else(|| self.any_type_address(id))
    }

    /// The code of a generic method for all types, if it does not get or return values of them. These are only passed by reference.
    fn any_type_address(&self, id: MethodId) -> Option<u64> {
        let definition = self.definition(id);
        if definition.parameters.iter().any(|p| self.has_any_size(&p.parameter_type)) || self.has_any_size(&definition.return_type) {
            return None;
        }
        let is_any = |spec: &Spec| spec.of_type.iter().chain(spec.of_method.iter()).all(|t| self.is_any_type(t));
        self.compiled(id).iter().find(|(number, _)| is_any(self.spec(*number))).map(|(_, address)| *address)
    }

    /// Whether the size of a type depends on a type parameter
    pub fn has_any_size(&self, of: &Type) -> bool {
        matches!(of, Type::TypeParameter(_) | Type::MethodParameter(_))
            || matches!(of, Type::Generic(_)) && of.has_parameters() && self.code.is_value_type(of)
    }

    /// Whether a type argument stands for all types, also for structures of any size
    pub fn is_any_type(&self, of: &Type) -> bool {
        self.code.name_of(of).is_some_and(|name| name.1 == "__Il2CppFullySharedGenericType")
    }

    /// The type whose code is used for a type argument
    fn shared_type(&self, of: &Type) -> Type {
        if let Some(primitive) = self.code.enum_type(of) {
            return Type::Primitive(primitive);
        }
        match of {
            of if self.is_any_type(of) => of.clone(),
            of if !self.code.is_value_type(of) => Type::OBJECT,
            Type::Generic(generic) => Type::Generic(Arc::new((generic.0.clone(), generic.1.iter().map(|t| self.shared_type(t)).collect()))),
            of => of.clone(),
        }
    }

    /// The instances of a generic method which have code
    pub fn compiled(&self, id: MethodId) -> &[(u32, u64)] {
        self.compiled.get(&id).map_or(&[], |c| c)
    }

    pub fn definition(&self, id: MethodId) -> &Method {
        &self.code.get(id.owner).methods[id.index as usize]
    }

    /// Instructions at an address, no matter whether they belong to a function
    pub fn instructions(&self, address: u64, count: usize) -> Vec<Instruction> {
        let Some(memory) = self.il2cpp.binary.memory(address).filter(|_| self.il2cpp.binary.is_code(address)) else { return Vec::new() };
        decode_all(&memory[..memory.len().min(count * 4)], address)
    }

    /// The instruction at an address.
    pub fn op(&self, address: u64) -> Op {
        self.instructions(address, 1).first().map_or(Op::Unknown(0), |i| i.op)
    }

    /// The start of all methods
    pub fn addresses(&self) -> Vec<u64> {
        let mut result: Vec<u64> = self.targets.keys().copied().collect();
        result.sort_unstable();
        result
    }

    /// The code of a function up to the start of the next one
    pub fn function(&self, address: u64) -> Vec<Instruction> {
        let next = self.starts.partition_point(|&s| s <= address);
        let end = self.starts.get(next).copied().unwrap_or(u64::MAX);
        let count = ((end - address) / 4).min(MAX_INSTRUCTIONS as u64) as usize;
        let mut code = self.instructions(address, count);
        // The linker moves some instructions to another place because of errors in processors.
        let end = address + code.len() as u64 * 4;
        for instruction in &mut code {
            if let Op::Branch(target) = instruction.op
                && (target < address || target >= end)
                && let [Instruction { op: moved @ (Op::Load { .. } | Op::Store { .. }), .. }, Instruction { op: Op::Branch(back), .. }] =
                    self.instructions(target, 2)[..]
                && back == instruction.address + 4
            {
                instruction.op = moved;
            }
        }
        code
    }

    /// The name of a function of another library which is called through a table
    pub fn import(&self, address: u64) -> Option<&str> {
        if let Some(name) = self.unwinding.get(&address) {
            return Some(name);
        }
        let code = self.instructions(address, 4);
        let [a, b, c, d] = code.as_slice() else { return None };
        let Op::Address { d: 16, value: page } = a.op else { return None };
        let Op::Load { size: 8, d: target, second: None, base: 16, place: Place::Offset(offset), .. } = b.op else { return None };
        let is_jump = target == 17 && d.op == Op::BranchTo(17) || target == 16 && c.op == Op::BranchTo(16);
        if !is_jump {
            return None;
        }
        let binary = &self.il2cpp.binary;
        let place = page + offset as u64;
        let own = || self.unwinding.get(&binary.word(place).ok()?);
        binary.imports.get(&place).or_else(own).map(String::as_str)
    }

    /// The method for a name with which the engine finds its own functions, such as `UnityEngine.Object::Destroy(UnityEngine.Object)`
    pub fn internal_method(&self, name: u64) -> Option<MethodRef> {
        let text = self.il2cpp.binary.text(name)?;
        let (owner, method) = text.split_once("::")?;
        let (method, parameters) = method.split_once('(').map_or((method, None), |(name, rest)| (name, Some(rest.trim_end_matches(')'))));
        let mut names = owner.split(['/', '+']);
        let first = names.next()?;
        let (namespace, first) = first.rsplit_once('.').unwrap_or(("", first));
        let mut id = self.code.find(None, namespace, first)?;
        for name in names {
            id = self.code.get(id).nested.iter().copied().find(|n| &*self.code.get(*n).name == name)?;
        }
        let count = parameters.map(|p| if p.is_empty() { 0 } else { p.split(',').count() });
        let methods = &self.code.get(id).methods;
        let index = methods.iter().position(|m| &*m.name == method && count.is_none_or(|c| c == m.parameters.len()))?;
        Some(self.instance_method(MethodId { owner: id, index: index as u32 }, &[], Vec::new()))
    }

    /// The value at an address which never changes
    pub fn usage(&self, address: u64) -> Option<Usage> {
        let (binary, metadata) = (&self.il2cpp.binary, &self.il2cpp.metadata);
        let encoded = binary.u64(address).ok()?;
        if encoded & 1 == 0 || encoded >> 32 != 0 {
            return None;
        }
        let mut kind = encoded >> 29;
        if metadata.format > Format(106, 10) && kind > 1 {
            kind += 1;
        }
        let index = (encoded & 0x1fff_ffff) as usize >> 1;
        Some(match kind {
            1 => Usage::Class(self.il2cpp.types.get(index)?.clone()),
            2 => Usage::Type(self.il2cpp.types.get(index)?.clone()),
            3 => Usage::Method(Arc::new(self.target_method(Target::Method(self.method_id(index)?)))),
            4 => {
                let &(of, field) = metadata.field_references.get(index)?;
                let owner = self.il2cpp.type_of(of);
                let id = self.code.definition(&owner)?;
                Usage::Field(Arc::new(self.field(&owner, id, field as u32)?))
            }
            5 => Usage::Text(metadata.literal(index)?.into()),
            6 => {
                self.specs.get(index)?;
                Usage::Method(Arc::new(self.target_method(Target::Spec(index as u32))))
            }
            _ => return None,
        })
    }

    /// The value behind the pointer at an address
    pub fn usage_behind(&self, address: u64) -> Option<(u64, Usage)> {
        let place = self.il2cpp.binary.u64(address).ok()?;
        Some((place, self.usage(place)?))
    }

    pub fn field(&self, owner: &Type, id: TypeId, index: u32) -> Option<FieldRef> {
        let field = self.code.get(id).fields.get(index as usize)?;
        Some(FieldRef {
            owner: owner.clone(),
            name: field.name.clone(),
            id: Some((id, index)),
            field_type: field.field_type.substitute(owner.arguments(), &[]),
            is_static: field.flags & field_flags::STATIC != 0,
        })
    }

    /// The offset of a field in the table of the program
    pub fn field_offset(&self, id: TypeId, index: u32) -> Option<i32> {
        let binary = &self.il2cpp.binary;
        let table = binary.u64(self.il2cpp.metadata_registration.field_offsets + u64::from(id) * 8).ok().filter(|t| *t != 0)?;
        Some(binary.u32(table + u64::from(index) * 4).ok()? as i32)
    }

    /// The size of the objects of a class with their header
    pub fn object_size(&self, id: TypeId) -> Option<u32> {
        let binary = &self.il2cpp.binary;
        let sizes = binary.u64(self.il2cpp.metadata_registration.type_sizes + u64::from(id) * 8).ok().filter(|t| *t != 0)?;
        binary.u32(sizes).ok()
    }

    /// The data with which a field starts
    pub fn field_data(&self, field: &FieldRef) -> Option<Vec<u8>> {
        let metadata = &self.il2cpp.metadata;
        let (owner, index) = field.id?;
        let number = metadata.types.get(owner as usize)?.first_field + index as i32;
        let row = metadata.field_defaults.iter().find(|r| r.owner == number).filter(|r| r.data >= 0)?;
        let size = self.size_of(&field.field_type)? as usize;
        metadata.default_data(row.data).get(..size).map(<[u8]>::to_vec)
    }

    /// Whether the function only sets up a class: `if (class->is_ready) return; else init(class)`
    pub fn is_class_check(&self, address: u64) -> bool {
        let [a, b, c] = self.instructions(address, 3)[..] else { return false };
        let Op::Load { size: 4, d, second: None, base: 0, place: Place::Offset(at), .. } = a.op else { return false };
        class::IS_READY.contains(&at)
            && matches!(b.op, Op::BranchZero { d: tested, .. } if tested == d)
            && c.op == Op::Return
            && self.methods_at(address).is_empty()
    }

    /// Follows jumps to the place where the code really is.
    pub fn follow(&self, mut address: u64) -> u64 {
        for _ in 0..4 {
            match self.op(address) {
                Op::Branch(target) => address = target,
                _ => break,
            }
        }
        address
    }

    /// Whether a function only waits until other threads see all changes
    pub fn is_barrier(&self, mut address: u64) -> bool {
        const BARRIER: u32 = 0xd503_3bbf;
        for _ in 0..4 {
            if !self.methods_at(address).is_empty() {
                return false;
            }
            if self.il2cpp.binary.u32(address).is_ok_and(|w| w == BARRIER) {
                return self.op(address + 4) == Op::Return;
            }
            match self.op(address) {
                Op::Branch(target) => address = target,
                _ => return false,
            }
        }
        false
    }
}
