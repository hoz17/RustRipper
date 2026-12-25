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

const PRIVATE_PROTECTED: u16 = 2;
const INTERNAL: u16 = 3;
const PROTECTED: u16 = 4;
const PROTECTED_INTERNAL: u16 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Member {
    Type(TypeId),
    Field(TypeId, u32),
    Method(MethodId),
}

/// The members which have to be more accessible than in the game
pub struct Needs<'a> {
    code: &'a Code,
    /// Whether the source code of an assembly is a part of the project
    is_written: &'a dyn Fn(u32) -> bool,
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

impl<'a> Needs<'a> {
    pub fn new(code: &'a Code, is_written: &'a dyn Fn(u32) -> bool) -> Self {
        Self { code, is_written, found: HashSet::new(), friends: BTreeSet::new() }
    }

    /// Looks for members which the code of a type cannot use yet.
    pub fn add(&mut self, owner: TypeId, bodies: &TypeBodies) {
        let context = Context { code: self.code, owner: Type::Class(owner), variables: Vec::new(), parameters: 0 };
        for body in bodies.methods.values().chain(bodies.fields.values()) {
            body.variables.iter().for_each(|v| self.add_type(&context, &v.var_type));
            let mut look = |value: &Expr| self.add_expression(&context, value);
            visit_block(&body.block, &mut look);
            if let Some(call) = &body.constructor_call {
                call.arguments.iter().for_each(|a| a.visit(&mut look));
            }
        }
    }

    fn add_expression(&mut self, context: &Context, value: &Expr) {
        match value {
            Expr::Field(_, field) => {
                self.add_type(context, &field.owner);
                if let Some((owner, index)) = field.id {
                    self.add_field(context, owner, index);
                }
            }
            Expr::Call(_, method, _) | Expr::Property(_, method, _) | Expr::New(method, ..) | Expr::Delegate(_, _, method) => {
                self.add_type(context, &method.owner);
                method.arguments.iter().for_each(|a| self.add_type(context, a));
                if let Some(id) = method.id {
                    self.add_method(context, id);
                }
                if let (Expr::New(_, _, members), Some(owner)) = (value, self.code.definition(&method.owner)) {
                    for member in members {
                        let Initializer::Member(name, _) = member else { continue };
                        if let Some(index) = self.code.get(owner).fields.iter().position(|f| f.name == *name) {
                            self.add_field(context, owner, index as u32);
                        }
                    }
                }
            }
            Expr::Cast(of, _) | Expr::As(_, of) | Expr::Is(_, of, _) | Expr::Default(of) | Expr::Enum(of, _) | Expr::NewArray(of, ..) => {
                self.add_type(context, of);
            }
            _ => {}
        }
    }

    fn add_field(&mut self, context: &Context, owner: TypeId, index: u32) {
        let Some(field) = self.code.get(owner).fields.get(index as usize) else { return };
        // The fields of properties and events have no name in C#.
        if !field.name.contains('<') && self.add_member(context, Member::Field(owner, index), owner, field.flags) {
            self.widen_types(&field.field_type);
        }
    }

    fn add_method(&mut self, context: &Context, id: MethodId) {
        let Some(method) = self.code.get(id.owner).methods.get(id.index as usize) else { return };
        // Methods which replace others must have the same modifier as these.
        let is_fixed = method.flags & method_flags::VIRTUAL != 0 || method.name.contains(['<', '|']) || &*method.name == ".cctor";
        if !is_fixed && self.add_member(context, Member::Method(id), id.owner, method.flags) {
            self.widen_types(&method.return_type);
            method.parameters.iter().for_each(|p| self.widen_types(&p.parameter_type));
        }
    }

    /// Adds a member if it is not accessible. The result says if it is new.
    fn add_member(&mut self, context: &Context, member: Member, owner: TypeId, flags: u16) -> bool {
        let assembly = self.code.get(owner).assembly;
        if !(self.is_written)(assembly) || is_accessible(context, owner, flags) {
            return false;
        }
        self.add_friend(context, assembly);
        // Internal members of another assembly do not need another modifier.
        widen(flags & 7) != flags & 7 && self.found.insert(member)
    }

    fn add_friend(&mut self, context: &Context, assembly: u32) {
        let own = context.code.definition(&context.owner).map(|id| context.code.get(id).assembly);
        self.friends.extend(own.filter(|own| *own != assembly).map(|own| (assembly, own)));
    }

    fn add_type(&mut self, context: &Context, of: &Type) {
        for id in classes(self.code, of) {
            let assembly = self.code.get(id).assembly;
            if (self.is_written)(assembly) && !is_type_accessible(context, id) {
                self.add_friend(context, assembly);
                self.widen_type(id);
            }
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
    let mut result: Vec<TypeId> = match of {
        Type::Class(id) => vec![*id],
        Type::Generic(generic) => {
            let arguments = generic.1.iter().flat_map(|a| classes(code, a));
            classes(code, &generic.0).into_iter().chain(arguments).collect()
        }
        Type::Array(inner) | Type::Matrix(inner, _) | Type::Pointer(inner) | Type::Reference(inner) => classes(code, inner),
        _ => Vec::new(),
    };
    result.retain(|id| !code.get(*id).name.starts_with('<'));
    result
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
                Member::Type(id) | Member::Field(id, _) => id,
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
