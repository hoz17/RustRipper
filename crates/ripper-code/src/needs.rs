//! Finds out which members need another access modifier than in the game.
//!
//! Compilers move the code of short methods into other methods. If the moved code uses private members and the call of
//! the short method cannot be restored, the project only compiles if these members are `internal`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use crate::ast::*;
use crate::decompile::access::{is_accessible, is_type_accessible};
use crate::decompile::tree::visit_block;
use crate::decompile::types::Context;
use crate::model::*;
use crate::source::is_generated;

const PRIVATE_PROTECTED: u16 = 2;
const INTERNAL: u16 = 3;
const PROTECTED: u16 = 4;
const PROTECTED_INTERNAL: u16 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Member {
    Type(TypeId),
    /// A type of the compiler whose use could not be replaced by the code for which it was made
    Generated(TypeId),
    Field(TypeId, u32),
    Method(MethodId),
    /// A `readonly` field which other methods write to
    Written(TypeId, u32),
    /// A `readonly` structure with such a field
    Changed(TypeId),
    /// A property without `set` which other methods write to, by its field
    Setter(TypeId, u32),
}

/// The members which have to be more accessible than in the game
pub struct Needs<'a> {
    code: &'a Code,
    /// Whether the source code of an assembly is a part of the project
    is_written: &'a dyn Fn(u32) -> bool,
    /// Whether the code is that of a constructor, and whether that of a static one
    constructor: Option<bool>,
    /// Whether a method of the type is used which is added now
    uses_method: bool,
    /// Whether the member which is added now belongs to an object of another class
    is_foreign: bool,
    found: HashSet<Member>,
    /// Assemblies whose internal members are used by others
    friends: BTreeSet<(u32, u32)>,
}

/// The type around all others which contain a type. Its file contains them all.
pub fn outermost(code: &Code, mut of: TypeId) -> TypeId {
    while let Some(around) = code.get(of).declaring {
        of = around;
    }
    of
}

/// The access modifier which other types in the assembly need
pub fn widen(access: u16) -> u16 {
    match access {
        PRIVATE_PROTECTED | PROTECTED => PROTECTED_INTERNAL,
        0 | 1 => INTERNAL,
        other => other,
    }
}

/// Whether an object has another class than the code around it, which has access to the protected members of its own class only
fn is_foreign(context: &Context, target: &Expr, owner: TypeId) -> bool {
    if matches!(target, Expr::This | Expr::Base | Expr::Receiver) {
        return false;
    }
    let code = context.code;
    let of = context.type_of(target);
    let Some(of) = code.definition(context.value_of_reference(&of)) else { return false };
    let mut around = code.definition(&context.owner);
    while let Some(own) = around {
        if own == owner {
            return false;
        }
        let mut current = Some(of);
        while let Some(next) = current {
            if next == own {
                return false;
            }
            current = code.get(next).parent.as_ref().and_then(|p| code.definition(p));
        }
        around = code.get(own).declaring;
    }
    true
}

impl<'a> Needs<'a> {
    pub fn new(code: &'a Code, is_written: &'a dyn Fn(u32) -> bool) -> Self {
        Self { code, is_written, constructor: None, uses_method: false, is_foreign: false, found: HashSet::new(), friends: BTreeSet::new() }
    }

    /// Looks for members which the code of a type cannot use yet.
    pub fn add(&mut self, owner: TypeId, bodies: &TypeBodies) {
        let methods = &self.code.get(owner).methods;
        let constructor = |index: &u32| match &*methods[*index as usize].name {
            ".ctor" => Some(false),
            ".cctor" => Some(true),
            _ => None,
        };
        let own = bodies.methods.iter().map(|(index, body)| (constructor(index), body));
        for (constructor, body) in own.chain(bodies.fields.values().map(|body| (None, body))) {
            self.constructor = constructor;
            let context = Context { code: self.code, owner: Type::Class(owner), variables: body.variables.clone(), parameters: 0 };
            // Variables which are not used anymore can still have a type of the compiler.
            let mut used = HashSet::new();
            visit_block(&body.block, &mut |value| {
                if let Expr::Variable(variable) = value {
                    used.insert(*variable as usize);
                }
            });
            for (index, variable) in body.variables.iter().enumerate() {
                if used.contains(&index) || !classes(self.code, &variable.var_type).iter().any(|id| is_generated(self.code.get(*id))) {
                    self.add_type(&context, &variable.var_type);
                }
            }
            let mut look = |value: &Expr| self.add_expression(&context, value);
            visit_block(&body.block, &mut look);
            if let Some(call) = &body.constructor_call {
                call.arguments.iter().for_each(|a| a.visit(&mut look));
            }
        }
    }

    fn add_expression(&mut self, context: &Context, value: &Expr) {
        match value {
            Expr::Field(target, field) => {
                self.add_type(context, &field.owner);
                if let Some((owner, index)) = field.id {
                    self.is_foreign = target.as_deref().is_some_and(|t| is_foreign(context, t, owner));
                    self.add_field(context, owner, index);
                    self.is_foreign = false;
                }
            }
            Expr::Call(_, method, _) | Expr::Property(_, method, _) | Expr::New(method, ..) | Expr::Delegate(_, _, method) => {
                self.uses_method = true;
                self.add_type(context, &method.owner);
                self.uses_method = false;
                method.arguments.iter().for_each(|a| self.add_type(context, a));
                if let Some(id) = method.id {
                    if let Expr::Call(Some(target), ..) | Expr::Property(Some(target), ..) | Expr::Delegate(_, Some(target), _) = value {
                        self.is_foreign = is_foreign(context, target, id.owner);
                    }
                    self.add_method(context, id);
                }
                self.is_foreign = false;
                if let Expr::Call(_, _, arguments) | Expr::New(_, arguments, _) = value {
                    self.add_changed_arguments(context, method, arguments);
                }
                if let (Expr::New(_, _, members), Some(owner)) = (value, self.code.definition(&method.owner)) {
                    for member in members {
                        let Initializer::Member(name, _) = member else { continue };
                        if let Some(index) = self.code.get(owner).fields.iter().position(|f| *property_of(&f.name) == **name) {
                            self.add_field(context, owner, index as u32);
                            self.add_written(context, owner, index as u32, false);
                        }
                    }
                }
            }
            Expr::Assign(_, target, _) | Expr::Increment(_, _, target) => self.add_change(context, target),
            Expr::Cast(of, _) | Expr::As(_, of) | Expr::Is(_, of, _) | Expr::Default(of) | Expr::Enum(of, _) | Expr::NewArray(of, ..) => {
                self.add_type(context, of);
            }
            _ => {}
        }
    }

    /// Methods can change what they get with `ref` or `out`.
    fn add_changed_arguments(&mut self, context: &Context, method: &MethodRef, arguments: &[Expr]) {
        let definition = method.id.and_then(|id| self.code.get(id.owner).methods.get(id.index as usize));
        for (index, argument) in arguments.iter().enumerate() {
            let flags = definition.and_then(|d| d.parameters.get(index)).map_or(0, |p| p.flags);
            if let Expr::AddressOf(target) = argument
                && matches!(method.parameters.get(index), Some(Type::Reference(_)))
                && ReferenceKind::new(flags) != ReferenceKind::In
            {
                self.add_change(context, target);
            }
        }
    }

    /// Code writes to a place.
    fn add_change(&mut self, context: &Context, target: &Expr) {
        let Expr::Field(object, field) = target else { return };
        let Some((owner, index)) = field.id else { return };
        let is_own = context.code.definition(&context.owner) == Some(owner)
            && match self.constructor {
                Some(true) => object.is_none(),
                Some(false) => object.as_deref() == Some(&Expr::This),
                None => false,
            };
        self.add_written(context, owner, index, is_own);
        // Changing a part of a structure changes the structure.
        if let Some(object) = object
            && self.code.is_value_type(&field.owner)
        {
            self.add_change(context, object);
        }
    }

    fn add_written(&mut self, context: &Context, owner: TypeId, index: u32, is_own: bool) {
        let definition = self.code.get(owner);
        let Some(field) = definition.fields.get(index as usize) else { return };
        if !(self.is_written)(definition.assembly) {
            return;
        }
        let property = definition.properties.iter().find(|p| field.name.contains('<') && *p.name == *property_of(&field.name));
        if let Some(setter) = property.and_then(|p| p.setter) {
            self.add_method(context, MethodId { owner, index: setter });
        } else if field.flags & field_flags::READ_ONLY != 0 && !is_own {
            self.add_friend(context, definition.assembly);
            self.found.insert(if property.is_some() { Member::Setter(owner, index) } else { Member::Written(owner, index) });
            if definition.kind == Kind::Struct {
                self.found.insert(Member::Changed(owner));
            }
        }
    }

    fn add_field(&mut self, context: &Context, owner: TypeId, index: u32) {
        let definition = self.code.get(owner);
        let Some(field) = definition.fields.get(index as usize) else { return };
        // The fields of properties and events have no name in C#.
        if field.name.contains('<')
            && let Some(property) = definition.properties.iter().find(|p| *p.name == *property_of(&field.name))
            && let Some(getter) = property.getter
        {
            self.add_method(context, MethodId { owner, index: getter });
        }
        if !field.name.contains('<') && self.add_member(context, Member::Field(owner, index), owner, field.flags) {
            self.widen_types(&field.field_type);
        }
    }

    /// All methods which must have the same modifier as a virtual method. Nothing if some of them cannot be changed.
    fn overrides(&self, id: MethodId) -> Option<Vec<MethodId>> {
        let code = self.code;
        let definition = code.get(id.owner);
        let method = &definition.methods[id.index as usize];
        let find = |of: TypeId| {
            let is_same = |m: &Method| {
                m.name == method.name
                    && m.flags & method_flags::VIRTUAL != 0
                    && m.parameters.len() == method.parameters.len()
                    && m.parameters.iter().zip(&method.parameters).all(|(a, b)| a.parameter_type == b.parameter_type)
            };
            code.get(of).methods.iter().position(is_same).map(|index| MethodId { owner: of, index: index as u32 })
        };
        let parent = |of: TypeId| code.get(of).parent.as_ref().and_then(|p| code.definition(p));
        let mut root = id.owner;
        let mut current = parent(root);
        while let Some(of) = current {
            if find(of).is_some() {
                root = of;
            }
            current = parent(of);
        }
        let mut result = Vec::new();
        for of in 0..code.types.len() as TypeId {
            let mut current = Some(of);
            while let Some(next) = current.filter(|c| *c != root) {
                current = parent(next);
            }
            if current == Some(root)
                && let Some(found) = find(of)
            {
                if code.get(of).assembly != definition.assembly {
                    return None;
                }
                result.push(found);
            }
        }
        Some(result)
    }

    fn add_method(&mut self, context: &Context, id: MethodId) {
        let Some(method) = self.code.get(id.owner).methods.get(id.index as usize) else { return };
        let is_named = !method.name.contains(['<', '|', '.']);
        if method.flags & method_flags::VIRTUAL != 0 && is_named {
            // Methods which replace others must have the same modifier as these.
            if !self.found.contains(&Member::Method(id)) && self.add_member(context, Member::Method(id), id.owner, method.flags) {
                match self.overrides(id) {
                    Some(all) => self.found.extend(all.into_iter().map(Member::Method)),
                    None => drop(self.found.remove(&Member::Method(id))),
                }
            }
            return;
        }
        let is_fixed = method.flags & method_flags::VIRTUAL != 0 || method.name.contains(['<', '|']) || &*method.name == ".cctor";
        if !is_fixed && self.add_member(context, Member::Method(id), id.owner, method.flags) {
            self.widen_types(&method.return_type);
            method.parameters.iter().for_each(|p| self.widen_types(&p.parameter_type));
        }
    }

    /// Adds a member if it is not accessible. The result says if it is new.
    fn add_member(&mut self, context: &Context, member: Member, owner: TypeId, flags: u16) -> bool {
        let assembly = self.code.get(owner).assembly;
        // Protected members are only accessible in objects of the own class.
        let is_protected = matches!(u32::from(flags & 7), 2 | 4) || u32::from(flags & 7) == 5 && !self.is_same_assembly(context, assembly);
        if !(self.is_written)(assembly) || is_accessible(context, owner, flags) && !(self.is_foreign && is_protected) {
            return false;
        }
        self.add_friend(context, assembly);
        // Internal members of another assembly do not need another modifier.
        widen(flags & 7) != flags & 7 && self.found.insert(member)
    }

    fn is_same_assembly(&self, context: &Context, assembly: u32) -> bool {
        context.code.definition(&context.owner).is_some_and(|id| self.code.get(id).assembly == assembly)
    }

    fn add_friend(&mut self, context: &Context, assembly: u32) {
        let own = context.code.definition(&context.owner).map(|id| context.code.get(id).assembly);
        self.friends.extend(own.filter(|own| *own != assembly).map(|own| (assembly, own)));
    }

    fn add_type(&mut self, context: &Context, of: &Type) {
        for id in classes(self.code, of) {
            self.add_generated(id);
            if self.code.get(id).name.starts_with('<') {
                continue;
            }
            let assembly = self.code.get(id).assembly;
            if (self.is_written)(assembly) && !is_type_accessible(context, id) {
                self.add_friend(context, assembly);
                self.widen_type(id);
            }
        }
    }

    fn add_generated(&mut self, id: TypeId) {
        let definition = self.code.get(id);
        // Tables of numbers belong to `<PrivateImplementationDetails>`, but C# has no way to write them.
        let is_usable = definition.declaring.is_some_and(|d| !self.code.get(d).name.starts_with("<PrivateImpl"))
            || definition.declaring.is_none() && definition.name.starts_with("<PrivateImpl") && self.uses_method;
        if is_usable && is_generated(definition) && !definition.name.ends_with("e__FixedBuffer") && (self.is_written)(definition.assembly) {
            self.found.insert(Member::Generated(id));
        }
    }

    /// The types in the declaration of a member must be as accessible as itself.
    fn widen_types(&mut self, of: &Type) {
        classes(self.code, of).into_iter().for_each(|id| self.widen_type(id));
    }

    fn widen_type(&mut self, id: TypeId) {
        let definition = self.code.get(id);
        if !(self.is_written)(definition.assembly) || definition.name.contains('<') {
            return;
        }
        let Some(declaring) = definition.declaring else { return };
        let access = nested_access(definition);
        if widen(access) != access && self.found.insert(Member::Type(id)) {
            definition.parent.iter().for_each(|p| self.widen_types(p));
        }
        self.widen_type(declaring);
    }
}

/// The name of the property to which a field belongs, or that of the field
fn property_of(name: &str) -> &str {
    name.strip_prefix('<').and_then(|n| n.strip_suffix(">k__BackingField")).unwrap_or(name)
}

/// The modifier of a class in another one, with the numbers for members
pub fn nested_access(definition: &TypeDef) -> u16 {
    match definition.flags & type_flags::VISIBILITY {
        type_flags::NESTED_PUBLIC => 6,
        type_flags::NESTED_FAMILY => PROTECTED,
        type_flags::NESTED_FAMILY_AND_ASSEMBLY => PRIVATE_PROTECTED,
        type_flags::NESTED_FAMILY_OR_ASSEMBLY => PROTECTED_INTERNAL,
        type_flags::NESTED_PRIVATE => 1,
        _ => INTERNAL,
    }
}

/// All classes in a type
fn classes(code: &Code, of: &Type) -> Vec<TypeId> {
    match of {
        Type::Class(id) => vec![*id],
        Type::Generic(generic) => {
            let arguments = generic.1.iter().flat_map(|a| classes(code, a));
            classes(code, &generic.0).into_iter().chain(arguments).collect()
        }
        Type::Array(inner) | Type::Matrix(inner, _) | Type::Pointer(inner) | Type::Reference(inner) => classes(code, inner),
        _ => Vec::new(),
    }
}

/// What is known about the needs of the files which were written until now
#[derive(Default)]
pub struct AllNeeds {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The members of each file
    members: HashMap<TypeId, HashSet<Member>>,
    /// How many members of a file were known when it was written
    written: HashMap<TypeId, usize>,
    friends: BTreeSet<(u32, u32)>,
}

impl AllNeeds {
    pub fn add(&self, needs: Needs) {
        let Ok(mut state) = self.state.lock() else { return };
        for member in needs.found {
            let owner = match member {
                Member::Type(id) | Member::Changed(id) | Member::Generated(id) => id,
                Member::Field(id, _) | Member::Written(id, _) | Member::Setter(id, _) => id,
                Member::Method(id) => id.owner,
            };
            state.members.entry(outermost(needs.code, owner)).or_default().insert(member);
        }
        state.friends.extend(needs.friends);
    }

    /// The members with another modifier in the file of a type, which is written now.
    pub fn start(&self, file: TypeId) -> HashSet<Member> {
        let Ok(mut state) = self.state.lock() else { return HashSet::new() };
        let members = state.members.get(&file).cloned().unwrap_or_default();
        state.written.insert(file, members.len());
        members
    }

    /// Types of the compiler which need their own file
    pub fn new_files(&self, code: &Code) -> Vec<TypeId> {
        let Ok(state) = self.state.lock() else { return Vec::new() };
        let is_new = |id: &TypeId| code.get(*id).declaring.is_none() && !state.written.contains_key(id);
        let members = state.members.values().flatten();
        members.filter_map(|m| if let Member::Generated(id) = m { Some(*id) } else { None }).filter(is_new).collect()
    }

    /// The files which are not right anymore
    pub fn outdated(&self) -> Vec<TypeId> {
        let Ok(state) = self.state.lock() else { return Vec::new() };
        let count = |file| state.members.get(file).map_or(0, HashSet::len);
        state.written.iter().filter(|(file, known)| count(file) > **known).map(|(file, _)| *file).collect()
    }

    pub fn friends(&self) -> BTreeSet<(u32, u32)> {
        self.state.lock().map(|s| s.friends.clone()).unwrap_or_default()
    }
}
