//! Native code uses the private fields of other classes, because the compiler puts small methods into the code of their callers.

use std::collections::HashMap;
use std::sync::Arc;

use super::Decompiler;
use super::flow::variable_assignment;
use super::rules::derives;
use super::stack::{End, Graph};
use super::tree::transform_block;
use super::types::Context;
use crate::arm64::program::{Program, Target};
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// Longer functions do more than to read a field.
const MAX_INSTRUCTIONS: usize = 80;
/// How many instructions methods can have which are not accessors
const MAX_OTHER_INSTRUCTIONS: usize = 24;

/// The methods of a type which only read or write a field, by the number of the field
#[derive(Default)]
pub struct Accessors {
    getters: HashMap<u32, MethodId>,
    setters: HashMap<u32, MethodId>,
}

/// Whether code can use a member with these flags of a type
pub fn is_accessible(context: &Context, owner: TypeId, flags: u16) -> bool {
    let code = context.code;
    let Some(own) = code.definition(&context.owner) else { return false };
    let mut around = Some(own);
    while let Some(current) = around {
        if current == owner {
            return true;
        }
        around = code.get(current).declaring;
    }
    let is_same_assembly = || {
        let (own, owner) = (code.get(own).assembly, code.get(owner).assembly);
        own == owner || code.is_friend(owner, own)
    };
    let is_derived = || {
        let mut around = Some(own);
        while let Some(current) = around {
            if derives(context, &Type::Class(current), &Type::Class(owner)) || has_parent(code, current, owner) {
                return true;
            }
            around = code.get(current).declaring;
        }
        false
    };
    match flags & 7 {
        2 => is_same_assembly() && is_derived(),
        3 => is_same_assembly(),
        4 => is_derived(),
        5 => is_same_assembly() || is_derived(),
        6 => true,
        _ => false,
    }
}

/// Whether a class can be named in the code of another one
pub fn is_type_accessible(context: &Context, of: TypeId) -> bool {
    let definition = context.code.get(of);
    let Some(declaring) = definition.declaring else {
        let own = context.code.definition(&context.owner);
        return definition.flags & 7 == 1
            || own
                .map(|own| context.code.get(own).assembly)
                .is_some_and(|own| own == definition.assembly || context.code.is_friend(definition.assembly, own));
    };
    // The numbers for the visibility of classes in others are one more than those of members.
    let flags = match definition.flags & 7 {
        2 => 6,
        other => (other as u16).saturating_sub(2),
    };
    is_accessible(context, declaring, flags) && is_type_accessible(context, declaring)
}

fn has_parent(code: &Code, mut of: TypeId, parent: TypeId) -> bool {
    for _ in 0..64 {
        let Some(next) = code.get(of).parent.as_ref().and_then(|p| code.definition(p)) else { return false };
        if next == parent {
            return true;
        }
        of = next;
    }
    false
}

/// The only effect of a method: the value which it returns, or the field which it changes and the new value
fn only_effect(graph: &Graph) -> Option<(Option<(Expr, Expr)>, Option<Expr>)> {
    let mut values: HashMap<VarId, Expr> = HashMap::new();
    let mut change = None;
    let mut node = graph.nodes.first()?;
    let known = |value: &Expr, values: &HashMap<VarId, Expr>| {
        let mut value = value.clone();
        value.transform(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(known) = values.get(variable)
            {
                *part = known.clone();
            }
        });
        value
    };
    for _ in 0..16 {
        for statement in &node.statements {
            if let Some((variable, value)) = variable_assignment(statement) {
                let value = known(value, &values);
                values.insert(variable, value);
                continue;
            }
            match statement {
                Stmt::Expr(Expr::Assign(None, target, value)) if change.is_none() => {
                    change = Some((known(target, &values), known(value, &values)));
                }
                _ => return None,
            }
        }
        match &node.end {
            End::Jump(next) => node = &graph.nodes[*next],
            End::Return(value) => return Some((change, value.as_ref().map(|v| known(v, &values)))),
            _ => return None,
        }
    }
    None
}

impl Decompiler {
    fn accessors(&self, program: &Program, of: TypeId) -> Arc<Accessors> {
        if let Some(known) = program.accessors.read().ok().and_then(|a| a.get(&of).cloned()) {
            return known;
        }
        let mut result = Accessors::default();
        for (index, method) in self.code.get(of).methods.iter().enumerate() {
            let is_getter = method.parameters.is_empty() && method.return_type != Type::VOID;
            let is_setter = method.parameters.len() == 1 && method.name.starts_with("set_");
            let is_named = !method.name.contains(['.', '<']) && method.generic_parameters.is_empty();
            if is_named && (is_getter || is_setter) {
                self.add_accessor(program, MethodId { owner: of, index: index as u32 }, method, &mut result);
            }
        }
        let result = Arc::new(result);
        if let Ok(mut known) = program.accessors.write() {
            known.insert(of, result.clone());
        }
        result
    }

    fn add_accessor(&self, program: &Program, id: MethodId, definition: &Method, result: &mut Accessors) -> Option<()> {
        let (method, address) = match program.address(id) {
            Some(address) => (program.target_method(Target::Method(id)), address),
            None => {
                let &(number, address) = program.compiled(id).first()?;
                (program.target_method(Target::Spec(number)), address)
            }
        };
        let is_accessor = definition.name.starts_with("get_") || definition.name.starts_with("set_");
        if program.function(address).len() > if is_accessor { MAX_INSTRUCTIONS } else { MAX_OTHER_INSTRUCTIONS } {
            return None;
        }
        let parameters = method.parameters.len();
        let mut context = Context { code: &self.code, owner: method.owner.clone(), variables: Vec::new(), parameters };
        let first = self.add_parameters(&mut context, id, &method);
        let lifted = self.lift_at(program, &mut context, &method, first, address).ok().filter(|l| l.gaps.is_empty())?;
        let (change, value) = only_effect(&lifted.graph)?;
        let is_own = |object: &Option<Box<Expr>>| object.as_deref().is_none_or(|o| *o == Expr::This);
        let visibility = |id: &MethodId| self.code.get(id.owner).methods[id.index as usize].flags & 7;
        let (list, field) = match (&change, &value) {
            (None, Some(Expr::Field(object, field))) if is_own(object) && object.is_none() == method.is_static => {
                (&mut result.getters, field)
            }
            (Some((Expr::Field(object, field), Expr::Variable(new))), None)
                if *new == first && is_own(object) && object.is_none() == method.is_static =>
            {
                (&mut result.setters, field)
            }
            _ => return None,
        };
        let number = field.id.filter(|(owner, _)| *owner == id.owner)?.1;
        // Properties are better than other methods.
        let rank = |id: &MethodId| {
            let name = &self.code.get(id.owner).methods[id.index as usize].name;
            (visibility(id), name.starts_with("get_") || name.starts_with("set_"))
        };
        if list.get(&number).is_none_or(|known| rank(known) < rank(&id)) {
            list.insert(number, id);
        }
        Some(())
    }

    /// Uses properties instead of the fields which are not accessible.
    pub(super) fn use_properties(&self, context: &Context, block: &mut Block) {
        let super::Source::Arm64(program) = &self.source else { return };
        let mut fields: HashMap<MethodId, Arc<FieldRef>> = HashMap::new();
        transform_block(block, &mut |value| self.use_property(program, context, value, &mut fields));
    }

    fn use_property(&self, program: &Program, context: &Context, value: &mut Expr, fields: &mut HashMap<MethodId, Arc<FieldRef>>) {
        match value {
            Expr::Field(object, field) => {
                let Some((owner, index)) = field.id else { return };
                let definition = &self.code.get(owner).fields[index as usize];
                if let (None, Type::Generic(generic)) = (&object, &field.owner)
                    && &*field.name == "Value"
                    && &*self.code.get(owner).name == "EmptyArray`1"
                    && !is_type_accessible(context, owner)
                {
                    if let Some(method) = self.empty_array(generic.1.clone()) {
                        *value = Expr::Call(None, Arc::new(method), Vec::new());
                    }
                    return;
                }
                if is_accessible(context, owner, definition.flags) || field.name.contains('<') {
                    return;
                }
                let Some(&getter) = self.accessors(program, owner).getters.get(&index) else { return };
                let method = &self.code.get(owner).methods[getter.index as usize];
                if !is_accessible(context, owner, method.flags) {
                    return;
                }
                fields.insert(getter, field.clone());
                let method = Arc::new(definition_ref(&self.code, field.owner.clone(), getter, Vec::new()));
                *value = match method.name.starts_with("get_") {
                    true => Expr::Property(object.take(), method, Vec::new()),
                    false => Expr::Call(object.take(), method, Vec::new()),
                };
            }
            Expr::New(method, arguments, members) => {
                if arguments.is_empty()
                    && (self.use_constructor(method, members, arguments)
                        || self.restore_constructor(program, context, method, members, arguments))
                {
                    return;
                }
                let Some(owner) = self.code.definition(&method.owner) else { return };
                for member in members {
                    let Initializer::Member(name, _) = member else { continue };
                    let definition = self.code.get(owner);
                    let Some(index) = definition.fields.iter().position(|f| f.name == *name) else { continue };
                    if is_accessible(context, owner, definition.fields[index].flags) {
                        continue;
                    }
                    let Some(&setter) = self.accessors(program, owner).setters.get(&(index as u32)) else { continue };
                    let setter = &self.code.get(setter.owner).methods[setter.index as usize];
                    if let Some(property) = setter.name.strip_prefix("set_")
                        && is_accessible(context, owner, setter.flags)
                    {
                        *name = property.into();
                    }
                }
            }
            Expr::Assign(op, target, _) => {
                let is_simple = op.is_none();
                self.use_setter(program, context, target, is_simple, fields);
            }
            Expr::Increment(_, _, target) => self.use_setter(program, context, target, false, fields),
            Expr::AddressOf(target) => restore(target, fields),
            // The items of a list
            Expr::Element(array, indices) if indices.len() == 1 => {
                if let Some((list, of)) = list_of_items(array)
                    && let Some(method) = self.member(&of, "get_Item")
                {
                    *value = Expr::Property(Some(Box::new(list)), Arc::new(method), std::mem::take(indices));
                }
            }
            Expr::Length(array) => {
                if let Some((list, of)) = list_of_items(array)
                    && let Some(method) = self.member(&of, "get_Capacity")
                {
                    *value = Expr::Property(Some(Box::new(list)), Arc::new(method), Vec::new());
                }
            }
            _ => {}
        }
    }

    /// `new Bounds { m_Center = a, m_Extents = b }` as `new Bounds(a, b * 2f)`, because these fields are hidden
    fn use_constructor(&self, method: &mut Arc<MethodRef>, members: &mut Vec<Initializer>, arguments: &mut Vec<Expr>) -> bool {
        let fields: (&str, &str) = match self.code.name_of(&method.owner) {
            Some(("UnityEngine", "Bounds")) => ("m_Center", "m_Extents"),
            Some(("UnityEngine", "Plane")) => ("m_Normal", "m_Distance"),
            Some(("UnityEngine", "Ray")) => ("m_Origin", "m_Direction"),
            _ => return false,
        };
        let value = |place: usize, name: &str| match members.get(place) {
            Some(Initializer::Member(member, value)) if **member == *name => Some(value.clone()),
            _ => None,
        };
        let (Some(first), Some(mut second), 2) = (value(0, fields.0), value(1, fields.1), members.len()) else { return false };
        let Some(owner) = self.code.definition(&method.owner) else { return false };
        let constructor = self.code.get(owner).methods.iter().position(|m| &*m.name == ".ctor" && m.parameters.len() == 2);
        let Some(index) = constructor else { return false };
        let new = definition_ref(&self.code, method.owner.clone(), MethodId { owner, index: index as u32 }, Vec::new());
        if fields.1 == "m_Extents" {
            second = Expr::Binary(BinaryOp::Multiply, Box::new(second), Box::new(Expr::Constant(Constant::F32(2.0))));
        }
        *method = Arc::new(new);
        *arguments = vec![first, second];
        members.clear();
        true
    }

    /// The target of an assignment needs a setter.
    fn use_setter(
        &self,
        program: &Program,
        context: &Context,
        target: &mut Expr,
        is_simple: bool,
        fields: &HashMap<MethodId, Arc<FieldRef>>,
    ) {
        match target {
            Expr::Field(Some(object), field) => {
                // `a.b.c = d` changes a structure `a.b`, which a property only has a copy of.
                if self.code.is_value_type(&field.owner) {
                    restore(object, fields);
                    return;
                }
                let Some((owner, index)) = field.id else { return };
                let definition = &self.code.get(owner).fields[index as usize];
                if !is_simple || is_accessible(context, owner, definition.flags) {
                    return;
                }
                let Some(&setter) = self.accessors(program, owner).setters.get(&index) else { return };
                if is_accessible(context, owner, self.code.get(owner).methods[setter.index as usize].flags) {
                    let method = Arc::new(definition_ref(&self.code, field.owner.clone(), setter, Vec::new()));
                    *target = Expr::Property(Some(object.clone()), method, Vec::new());
                }
            }
            Expr::Property(object, method, arguments) if arguments.is_empty() => {
                let Some(field) = method.id.and_then(|id| fields.get(&id)) else { return };
                let Some((owner, index)) = field.id else { return };
                let setter = self.accessors(program, owner).setters.get(&index).copied();
                if let Some(setter) = setter.filter(|s| is_accessible(context, owner, self.code.get(owner).methods[s.index as usize].flags))
                {
                    let is_value = self.code.is_value_type(&field.owner);
                    if is_simple {
                        *method = Arc::new(definition_ref(&self.code, field.owner.clone(), setter, Vec::new()));
                    }
                    if let Some(object) = object.as_deref_mut().filter(|_| is_value) {
                        restore(object, fields);
                    }
                    return;
                }
                restore(target, fields);
            }
            Expr::Call(..) => restore(target, fields),
            _ => {}
        }
    }

    /// `Array.Empty<T>()`, which is often not in the game because it is only in the code of its callers
    fn empty_array(&self, arguments: Vec<Type>) -> Option<MethodRef> {
        let owner = Type::Class(self.code.find(None, "System", "Array")?);
        let result = Type::Array(Arc::new(arguments.first()?.clone()));
        let name = "Empty".into();
        Some(MethodRef { owner, name, id: None, arguments, parameters: Vec::new(), result, is_static: true, is_inferred: false })
    }

    /// The first method of a type with a name
    fn member(&self, of: &Type, name: &str) -> Option<MethodRef> {
        let owner = self.code.definition(of)?;
        let index = self.code.get(owner).methods.iter().position(|m| &*m.name == name)? as u32;
        Some(definition_ref(&self.code, of.clone(), MethodId { owner, index }, Vec::new()))
    }
}

/// Uses the field again, because a property cannot be used here.
fn restore(value: &mut Expr, fields: &HashMap<MethodId, Arc<FieldRef>>) {
    match value {
        Expr::Property(object, method, arguments) | Expr::Call(object, method, arguments) if arguments.is_empty() => {
            if let Some(field) = method.id.and_then(|id| fields.get(&id)) {
                if let Some(object) = object {
                    restore(object, fields);
                }
                // The type arguments of the field are those of this place.
                let mut field = (**field).clone();
                field.owner = method.owner.clone();
                field.field_type = method.result.clone();
                *value = Expr::Field(object.take(), Arc::new(field));
            }
        }
        Expr::Field(Some(object), _) => restore(object, fields),
        _ => {}
    }
}

/// The list whose private array this is
fn list_of_items(value: &Expr) -> Option<(Expr, Type)> {
    match value {
        Expr::Field(Some(list), field) if &*field.name == "_items" && is_list(&field.owner) => {
            Some(((**list).clone(), field.owner.clone()))
        }
        _ => None,
    }
}

fn is_list(of: &Type) -> bool {
    matches!(of, Type::Generic(generic) if generic.1.len() == 1)
}
