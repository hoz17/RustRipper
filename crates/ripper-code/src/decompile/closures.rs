//! Lambda expressions and local functions, whose code is in other methods, and the variables which they share with a method

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Decompiler;
use super::flow::variable_assignment;
use super::machines::original_name;
use super::stack::is_pure;
use super::tree::*;
use super::types::Context;
use crate::ast::*;
use crate::model::*;

/// Whether the variables of a method are in objects of this type
pub fn is_closure(code: &Code, of: &Type) -> bool {
    let of = if let Type::Reference(inner) | Type::Pointer(inner) = of { inner } else { of };
    let Some(id) = code.definition(of) else { return false };
    let name = &*code.get(id).name;
    name.starts_with("<>c__DisplayClass") || name.starts_with('<') && name.contains("__AnonStorey")
}

/// Whether a shared variable is the object of the method
fn is_this(name: &str) -> bool {
    matches!(name, "<>4__this" | "$this" | "<>f__this")
}

pub fn is_local_function(name: &str) -> bool {
    name.starts_with('<') && name.contains(">g__")
}

fn is_lambda(code: &Code, method: &MethodRef) -> bool {
    let is_generated_owner = || code.name_of(&method.owner).is_some_and(|(_, name)| name.starts_with("<>c"));
    method.id.is_some() && method.name.starts_with('<') && !is_local_function(&method.name) || method.id.is_some() && is_generated_owner()
}

/// The name in the code of a local function such as `<Update>g__Move|3_0`
pub fn local_name(name: &str) -> &str {
    name.split_once(">g__").map_or(name, |(_, rest)| rest.split_once('|').map_or(rest, |(name, _)| name))
}

pub struct Closures<'a, 'b> {
    pub decompiler: &'a Decompiler,
    pub context: &'b mut Context<'a>,
    /// The type which contains the method
    pub owner: Type,
    functions: Vec<(MethodId, Arc<LocalFunction>)>,
    names: HashSet<String>,
    depth: usize,
}

/// Turns `object = new Object { a = x, b = y }` into `object.a = x; object.b = y`, so that the values stay when the object
/// is replaced by variables.
fn separate_values(context: &Context, block: &mut Block) {
    let code = context.code;
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index < list.len() {
            let position = index;
            index += 1;
            let Some((variable, Expr::New(method, _, members))) = variable_assignment(&list[position]) else { continue };
            let of = context.variable_type(variable);
            if members.is_empty() || !is_closure(code, &of) {
                continue;
            }
            let owner = method.owner.clone();
            let Some(id) = code.definition(&owner) else { continue };
            let assign = |member: &Initializer| {
                let Initializer::Member(name, value) = member else { return None };
                let fields = &code.get(id).fields;
                let number = fields.iter().position(|f| f.name == *name)?;
                let field = FieldRef {
                    owner: owner.clone(),
                    name: name.clone(),
                    id: Some((id, number as u32)),
                    field_type: fields[number].field_type.substitute(owner.arguments(), &[]),
                    is_static: false,
                };
                let target = Expr::Field(Some(Box::new(Expr::Variable(variable))), Arc::new(field));
                Some(Stmt::Expr(Expr::Assign(None, Box::new(target), Box::new(value.clone()))))
            };
            let Some(values) = members.iter().map(assign).collect::<Option<Vec<_>>>() else { continue };
            // The new values must not need the old object.
            if values.iter().any(|v| matches!(v, Stmt::Expr(Expr::Assign(_, _, value)) if count_in_expression(value, variable) > 0)) {
                continue;
            }
            if let Stmt::Expr(Expr::Assign(_, _, value)) = &mut list[position]
                && let Expr::New(_, _, members) = &mut **value
            {
                members.clear();
            }
            index += values.len();
            list.splice(position + 1..position + 1, values);
        }
    });
}

/// Local functions share variables in a structure, of which a method has only one. Compilers keep copies of it at several places
/// in the stack, which would become different variables.
fn join_copies(context: &Context, block: &mut Block) {
    let code = context.code;
    let mut first: Vec<(Type, VarId)> = Vec::new();
    let mut copies: HashMap<VarId, VarId> = HashMap::new();
    let usages = count_variables(block, context.variables.len());
    for (variable, _) in usages.iter().enumerate().filter(|(_, count)| **count > 0) {
        let variable = variable as VarId;
        let of = context.variable_type(variable);
        if context.is_parameter(variable) || !code.is_value_type(&of) || !is_closure(code, &of) {
            continue;
        }
        match first.iter().find(|(known, _)| *known == of) {
            Some((_, original)) => drop(copies.insert(variable, *original)),
            None => first.push((of, variable)),
        }
    }
    if copies.is_empty() {
        return;
    }
    transform_block(block, &mut |part| {
        if let Expr::Variable(variable) = part
            && let Some(original) = copies.get(variable)
        {
            *variable = *original;
        }
    });
    let is_same = |s: &Stmt| variable_assignment(s).is_some_and(|(v, value)| *value == Expr::Variable(v));
    transform_lists(block, &mut |list| list.retain(|s| !is_same(s)));
}

impl<'a, 'b> Closures<'a, 'b> {
    pub fn new(decompiler: &'a Decompiler, context: &'b mut Context<'a>) -> Self {
        let owner = context.owner.clone();
        Self { decompiler, context, owner, functions: Vec::new(), names: HashSet::new(), depth: 0 }
    }

    /// Puts all lambda expressions and local functions into the code of a method.
    pub fn run(mut self, block: &mut Block) {
        join_copies(self.context, block);
        self.expand(block);
        for (_, function) in std::mem::take(&mut self.functions) {
            block.push(Stmt::LocalFunction(function));
        }
        separate_values(self.context, block);
        self.remove_objects(block);
        self.remove_unused_objects(block);
    }

    /// Objects which are only copied to themselves are what is left of a condition around their creation.
    fn remove_unused_objects(&self, block: &mut Block) {
        let is_object = |v: VarId| is_closure(self.context.code, &self.context.variable_type(v));
        let mut own: HashMap<VarId, u32> = HashMap::new();
        transform_lists(block, &mut |list| {
            for (variable, value) in list.iter().filter_map(variable_assignment).filter(|(v, value)| is_object(*v) && is_pure(value)) {
                *own.entry(variable).or_default() += 1 + count_in_expression(value, variable);
            }
        });
        if own.is_empty() {
            return;
        }
        let totals = count_variables(block, self.context.variables.len());
        own.retain(|variable, count| totals[*variable as usize] == *count);
        transform_lists(block, &mut |list| {
            list.retain(|s| !variable_assignment(s).is_some_and(|(v, _)| own.contains_key(&v)));
        });
    }

    fn expand(&mut self, block: &mut Block) {
        if self.depth > 20 {
            return;
        }
        self.depth += 1;
        transform_block(block, &mut |value| match value {
            Expr::Delegate(delegate, target, method) if is_local_function(&method.name) && method.id.is_some() => {
                let target = target.as_ref().map(|t| (**t).clone());
                if let Some(method) = self.local_function(method, target, &mut Vec::new()) {
                    *value = Expr::Delegate(delegate.clone(), None, method);
                }
            }
            Expr::Delegate(delegate, target, method) if is_lambda(self.context.code, method) => {
                let target = target.as_ref().map_or(Expr::This, |t| (**t).clone());
                if let Some(lambda) = self.lambda(delegate, target, method) {
                    *value = Expr::Lambda(Arc::new(lambda));
                }
            }
            Expr::Call(target, method, arguments) if is_local_function(&method.name) && method.id.is_some() => {
                let target = target.as_ref().map(|t| (**t).clone());
                if let Some(method) = self.local_function(method, target, arguments) {
                    *value = Expr::Call(None, method, std::mem::take(arguments));
                }
            }
            _ => {}
        });
        self.depth -= 1;
    }

    /// Reads the code of another method, in which the object is known.
    fn read(&mut self, method: &MethodRef, target: &Expr) -> Option<(VarId, Block, bool)> {
        let owner = std::mem::replace(&mut self.context.owner, method.owner.clone());
        let result = self.decompiler.read_block(self.context, method);
        self.context.owner = owner;
        let mut result = result.ok()?;
        if *target != Expr::This {
            transform_block(&mut result.block, &mut |part| {
                if *part == Expr::This {
                    *part = target.clone();
                }
            });
        }
        Some((result.first_parameter, result.block, result.is_async))
    }

    fn lambda(&mut self, delegate: &Type, target: Expr, method: &MethodRef) -> Option<Lambda> {
        let is_simple = matches!(target, Expr::This | Expr::Variable(_) | Expr::Field(..));
        if !is_simple {
            return None;
        }
        let (first, mut block, is_async) = self.read(method, &target)?;
        self.expand(&mut block);
        let parameters = (0..method.parameters.len() as VarId).map(|i| first + i).collect();
        Some(Lambda { delegate: delegate.clone(), parameters, block, is_async })
    }

    /// Adds a local function if it is not known yet. Returns the method without the parameters for the shared variables.
    fn local_function(&mut self, method: &MethodRef, target: Option<Expr>, arguments: &mut Vec<Expr>) -> Option<Arc<MethodRef>> {
        let code = self.context.code;
        let id = method.id?;
        let count = method.parameters.iter().rev().take_while(|p| matches!(p, Type::Reference(_)) && is_closure(code, p)).count();
        let shared = method.parameters.len() - count;
        let objects: Vec<Expr> = if arguments.len() == method.parameters.len() { arguments.split_off(shared) } else { Vec::new() };
        if !self.functions.iter().any(|(known, _)| *known == id) {
            let index = self.functions.len();
            let mut name = local_name(&method.name).to_owned();
            while !self.names.insert(name.clone()) {
                name.push('2');
            }
            let empty = LocalFunction {
                name,
                result: method.result.clone(),
                parameters: Vec::new(),
                block: Vec::new(),
                is_static: false,
                is_async: false,
            };
            // The function can call itself.
            self.functions.push((id, Arc::new(empty.clone())));
            let (first, mut block, is_async) = self.read(method, &target.unwrap_or(Expr::This))?;
            let objects: HashMap<VarId, Expr> = objects
                .into_iter()
                .enumerate()
                .map(|(i, object)| {
                    let object = if let Expr::AddressOf(inner) = object { *inner } else { object };
                    (first + (shared + i) as VarId, object)
                })
                .collect();
            transform_block(&mut block, &mut |part| match part {
                Expr::Dereference(inner, _) | Expr::AddressOf(inner) => {
                    if let Expr::Variable(variable) = **inner
                        && let Some(object) = objects.get(&variable)
                    {
                        *part = object.clone();
                    }
                }
                _ => {}
            });
            transform_block(&mut block, &mut |part| {
                if let Expr::Variable(variable) = part
                    && let Some(object) = objects.get(variable)
                {
                    *part = Expr::AddressOf(Box::new(object.clone()));
                }
            });
            self.expand(&mut block);
            let parameters = (0..shared as VarId).map(|i| first + i).collect();
            self.functions[index].1 = Arc::new(LocalFunction { parameters, block, is_async, ..empty });
        }
        let name = self.functions.iter().find(|(known, _)| *known == id).map(|(_, f)| f.name.clone())?;
        let mut method = method.clone();
        method.parameters.truncate(shared);
        method.name = name.into();
        method.owner = self.owner.clone();
        method.is_static = true;
        // The type arguments are those of the method around the function.
        method.arguments.clear();
        Some(Arc::new(method))
    }

    /// Turns the fields of objects which hold shared variables back into variables.
    fn remove_objects(&mut self, block: &mut Block) {
        let code = self.context.code;
        // Fields which hold the object of an outer block
        for _ in 0..20 {
            let mut names: HashMap<(VarId, Arc<str>), Expr> = HashMap::new();
            let is_object = |context: &Context, v: VarId| is_closure(code, &context.variable_type(v));
            transform_lists(block, &mut |list| {
                list.retain(|statement| {
                    let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return true };
                    match (&**target, &**value) {
                        (Expr::Field(Some(object), field), Expr::Variable(value))
                            if is_closure(code, &field.field_type) && is_object(self.context, *value) =>
                        {
                            let Expr::Variable(object) = **object else { return true };
                            names.insert((object, field.name.clone()), Expr::Variable(*value));
                            false
                        }
                        (Expr::Variable(copy), Expr::Variable(value))
                            if copy != value && is_object(self.context, *copy) && is_object(self.context, *value) =>
                        {
                            names.insert((*copy, "".into()), Expr::Variable(*value));
                            false
                        }
                        _ => true,
                    }
                });
            });
            if names.is_empty() {
                break;
            }
            transform_block(block, &mut |part| match part {
                Expr::Field(Some(object), field) => {
                    if let Expr::Variable(object) = **object
                        && let Some(value) = names.get(&(object, field.name.clone()))
                    {
                        *part = value.clone();
                    }
                }
                Expr::Variable(object) => {
                    if let Some(value) = names.get(&(*object, "".into())) {
                        *part = value.clone();
                    }
                }
                _ => {}
            });
        }
        let usages = count_variables(block, self.context.variables.len());
        // Parameters are copied into the object at the start of the method.
        let mut variables: HashMap<(VarId, Arc<str>), Expr> = HashMap::new();
        let is_object = |context: &Context, value: &Expr| match value {
            Expr::Variable(v) if is_closure(code, &context.variable_type(*v)) => Some(*v),
            _ => None,
        };
        transform_lists(block, &mut |list| {
            list.retain(|statement| {
                if let Some((variable, Expr::New(..) | Expr::Default(_) | Expr::Constant(Constant::Null))) = variable_assignment(statement)
                    && is_closure(code, &self.context.variable_type(variable))
                {
                    return false;
                }
                let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { return true };
                let Expr::Field(Some(object), field) = &**target else { return true };
                let Some(object) = is_object(self.context, object) else { return true };
                // It can only be the object of the method, also if the value comes from a copy.
                if is_this(&field.name) && is_pure(value) {
                    variables.insert((object, field.name.clone()), Expr::This);
                    return false;
                }
                match **value {
                    Expr::This => {
                        variables.insert((object, field.name.clone()), Expr::This);
                        false
                    }
                    Expr::Variable(parameter) if self.context.is_parameter(parameter) && usages[parameter as usize] == 1 => {
                        variables.entry((object, field.name.clone())).or_insert(Expr::Variable(parameter)) != &Expr::Variable(parameter)
                    }
                    _ => true,
                }
            });
        });
        transform_block(block, &mut |part| {
            let Expr::Field(Some(object), field) = part else { return };
            let Some(object) = is_object(self.context, object) else { return };
            let context = &mut *self.context;
            let value = variables.entry((object, field.name.clone())).or_insert_with(|| {
                if is_this(&field.name) {
                    return Expr::This;
                }
                let name = original_name(&field.name).to_owned();
                context.variables.push(Variable {
                    name,
                    var_type: field.field_type.clone(),
                    is_temporary: false,
                    reference: ReferenceKind::Ref,
                });
                Expr::Variable(context.variables.len() as VarId - 1)
            });
            *part = value.clone();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_values_of_shared_variables_stay() {
        let field = |name: &str| Field {
            name: name.into(),
            flags: 6,
            field_type: Type::STRING,
            is_volatile: false,
            constant: None,
            offset: None,
            attributes: Vec::new(),
        };
        let mut code = Code::default();
        code.types.push(TypeDef { name: "<>c__DisplayClass1_0".into(), fields: vec![field("a"), field("b")], ..Default::default() });
        let of = Type::Class(0);
        let variable = |var_type: &Type| Variable {
            name: String::new(),
            var_type: var_type.clone(),
            is_temporary: false,
            reference: ReferenceKind::Ref,
        };
        let context = Context { code: &code, owner: Type::OBJECT, variables: vec![variable(&of), variable(&Type::STRING)], parameters: 0 };
        let method = MethodRef {
            owner: of.clone(),
            name: ".ctor".into(),
            id: None,
            parameters: Vec::new(),
            result: Type::VOID,
            arguments: Vec::new(),
            is_static: false,
            is_inferred: false,
        };
        let new = |members| {
            let new = Expr::New(Arc::new(method.clone()), Vec::new(), members);
            Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(0)), Box::new(new)))
        };
        let member = |name: &str, value| Initializer::Member(name.into(), value);
        let mut block = vec![new(vec![member("a", Expr::Variable(1)), member("b", Expr::NULL)])];
        separate_values(&context, &mut block);
        assert_eq!(block.len(), 3);
        assert_eq!(block[0], new(Vec::new()));
        let is_assigned = |statement: &Stmt, name: &str, wanted: &Expr| {
            matches!(statement, Stmt::Expr(Expr::Assign(None, target, value))
                if **value == *wanted && matches!(&**target, Expr::Field(Some(_), field) if &*field.name == name))
        };
        assert!(is_assigned(&block[1], "a", &Expr::Variable(1)) && is_assigned(&block[2], "b", &Expr::NULL));
        // A value which needs the old object
        let old = vec![new(vec![member("a", Expr::Variable(0))])];
        let mut block = old.clone();
        separate_values(&context, &mut block);
        assert_eq!(block, old);
    }

    #[test]
    fn copies_of_shared_variables_are_joined() {
        let mut code = Code::default();
        for kind in [Kind::Struct, Kind::Class] {
            code.types.push(TypeDef { name: "<>c__DisplayClass1_0".into(), kind, ..Default::default() });
        }
        let variable =
            |of: TypeId| Variable { name: String::new(), var_type: Type::Class(of), is_temporary: false, reference: ReferenceKind::Ref };
        let variables = vec![variable(0), variable(0), variable(1), variable(1)];
        let context = Context { code: &code, owner: Type::OBJECT, variables, parameters: 0 };
        let assign = |to, from| Stmt::Expr(Expr::Assign(None, Box::new(Expr::Variable(to)), Box::new(Expr::Variable(from))));
        let mut block = vec![Stmt::Expr(Expr::Variable(0)), assign(1, 0), Stmt::Expr(Expr::Variable(1)), assign(3, 2)];
        join_copies(&context, &mut block);
        // Objects of a class can be different ones.
        assert_eq!(block, [Stmt::Expr(Expr::Variable(0)), Stmt::Expr(Expr::Variable(0)), assign(3, 2)]);
    }
}
