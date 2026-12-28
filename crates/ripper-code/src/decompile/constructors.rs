//! Restores calls of constructors.
//!
//! Most constructors only store their arguments, so the native compiler puts them into the code which creates the object:
//! `new T { a = x, b = 0 }`, often with fields which other code cannot use. The code of the constructor itself is still in
//! the program. It tells how the values belong to its parameters.

use std::collections::HashMap;
use std::sync::Arc;

use super::Decompiler;
use super::access::is_accessible;
use super::flow::variable_assignment;
use super::stack::{End, Graph, is_pure};
use super::types::Context;
use crate::arm64::program::{Program, Target};
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// Longer constructors do more than storing values.
const MAX_INSTRUCTIONS: usize = 96;

/// What a constructor does: the values of the fields, in which variables are the parameters
pub struct Template {
    method: u32,
    parameters: usize,
    fields: Vec<(u32, Expr)>,
}

/// The fields which a constructor changes. Nothing if it does something else.
fn stored(code: &Code, graph: &Graph, owner: TypeId) -> Option<Vec<(u32, Expr)>> {
    let mut values: HashMap<VarId, Expr> = HashMap::new();
    let mut result: Vec<(u32, Expr)> = Vec::new();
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
    for _ in 0..8 {
        for statement in &node.statements {
            if let Some((variable, value)) = variable_assignment(statement) {
                let value = known(value, &values);
                values.insert(variable, value);
                continue;
            }
            match statement {
                Stmt::Comment(_) => {}
                Stmt::Expr(Expr::Assign(None, target, value)) => match &**target {
                    Expr::This if matches!(**value, Expr::Default(_)) => result.clear(),
                    Expr::Field(Some(object), field) if **object == Expr::This => {
                        let (_, index) = field.id.filter(|(id, _)| *id == owner)?;
                        result.retain(|(i, _)| *i != index);
                        result.push((index, known(value, &values)));
                    }
                    _ => return None,
                },
                Stmt::Expr(Expr::Call(Some(_), method, arguments)) if &*method.name == ".ctor" && arguments.is_empty() => {
                    if !matches!(code.name_of(&method.owner), Some(("System", "Object" | "ValueType"))) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        match &node.end {
            End::Jump(next) => node = &graph.nodes[*next],
            End::Return(None) => return Some(result),
            _ => return None,
        }
    }
    None
}

fn without_casts(mut value: &Expr) -> &Expr {
    while let Expr::Cast(_, inner) = value {
        value = inner;
    }
    value
}

/// Whether a value is what the constructor stores for some arguments, which are found here.
fn fits(template: &Expr, value: &Expr, found: &mut [Option<Expr>]) -> bool {
    let template = without_casts(template);
    if let Expr::Variable(variable) = template {
        let Some(known) = found.get_mut(*variable as usize) else { return false };
        return match known {
            Some(known) => without_casts(known) == without_casts(value),
            None => {
                *known = Some(value.clone());
                true
            }
        };
    }
    let value = without_casts(value);
    if let (Some(a), Some(b)) = (template.as_int(), value.as_int()) {
        return a == b;
    }
    if is_empty(template) && is_empty(value) {
        return true;
    }
    let mut all = |a: &[Expr], b: &[Expr]| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| fits(a, b, found));
    let one = |value: &Option<Box<Expr>>| value.iter().map(|v| (**v).clone()).collect::<Vec<_>>();
    match (template, value) {
        (Expr::Constant(a), Expr::Constant(b)) => a == b,
        (Expr::Call(a, first, x), Expr::Call(b, second, y)) | (Expr::Property(a, first, x), Expr::Property(b, second, y)) => {
            first.id == second.id && first.name == second.name && all(&one(a), &one(b)) && all(x, y)
        }
        (Expr::Field(a, first), Expr::Field(b, second)) => first.id == second.id && all(&one(a), &one(b)),
        (Expr::Binary(first, a, b), Expr::Binary(second, c, d)) => first == second && fits(a, c, found) && fits(b, d, found),
        (Expr::Unary(first, a), Expr::Unary(second, b)) => first == second && fits(a, b, found),
        (Expr::New(first, a, x), Expr::New(second, b, y)) => first.id == second.id && x.is_empty() && y.is_empty() && all(a, b),
        _ => false,
    }
}

fn is_empty(value: &Expr) -> bool {
    match value {
        Expr::Constant(constant) => *constant == Constant::Null || constant.as_i64() == Some(0),
        Expr::Enum(_, number) => *number == 0,
        Expr::Default(_) => true,
        _ => false,
    }
}

impl Decompiler {
    fn constructors(&self, program: &Program, of: TypeId) -> Arc<Vec<Template>> {
        if let Some(known) = program.constructors.read().ok().and_then(|c| c.get(&of).cloned()) {
            return known;
        }
        let mut result = Vec::new();
        for (index, method) in self.code.get(of).methods.iter().enumerate() {
            if &*method.name == ".ctor"
                && !method.parameters.is_empty()
                && let Some(fields) = self.template(program, MethodId { owner: of, index: index as u32 })
            {
                result.push(Template { method: index as u32, parameters: method.parameters.len(), fields });
            }
        }
        // Those with fewer parameters say more about the values.
        result.sort_by_key(|t| t.parameters);
        let result = Arc::new(result);
        if let Ok(mut known) = program.constructors.write() {
            known.insert(of, result.clone());
        }
        result
    }

    fn template(&self, program: &Program, id: MethodId) -> Option<Vec<(u32, Expr)>> {
        let (method, address) = match program.address(id) {
            Some(address) => (program.target_method(Target::Method(id)), address),
            None => {
                let &(number, address) = program.compiled(id).first()?;
                (program.target_method(Target::Spec(number)), address)
            }
        };
        if program.function(address).len() > MAX_INSTRUCTIONS {
            return None;
        }
        let parameters = method.parameters.len();
        let mut context = Context { code: &self.code, owner: method.owner.clone(), variables: Vec::new(), parameters };
        let first = self.add_parameters(&mut context, id, &method);
        let lifted = self.lift_at(program, &mut context, &method, first, address).ok().filter(|l| l.gaps.is_empty())?;
        stored(&self.code, &lifted.graph, id.owner)
    }

    /// Finds the constructor which gives an object these values, and its arguments.
    fn find_constructor(
        &self,
        program: &Program,
        context: &Context,
        owner: &Type,
        values: &[(u32, Expr)],
    ) -> Option<(MethodRef, Vec<Expr>)> {
        let id = self.code.definition(owner)?;
        for template in self.constructors(program, id).iter() {
            let is_same = |index: &u32| values.iter().any(|(i, _)| i == index);
            // Fields without a value here are zero.
            let is_whole = template.fields.iter().all(|(index, value)| is_same(index) || is_empty(value))
                && values.iter().all(|(index, _)| template.fields.iter().any(|(i, _)| i == index));
            let method = &self.code.get(id).methods[template.method as usize];
            if !is_whole || !is_accessible(context, id, method.flags) {
                continue;
            }
            let mut found = vec![None; template.parameters];
            let is_fitting = values.iter().all(|(index, value)| {
                let stored = template.fields.iter().find(|(i, _)| i == index);
                stored.is_some_and(|(_, stored)| fits(stored, value, &mut found))
            });
            let Some(arguments) = is_fitting.then(|| found.into_iter().collect::<Option<Vec<Expr>>>()).flatten() else { continue };
            // The order of the values can only change if this has no effect.
            if arguments.iter().filter(|a| !is_pure(a)).count() > 1 && !self.is_in_order(template, values) {
                continue;
            }
            let method = definition_ref(&self.code, owner.clone(), MethodId { owner: id, index: template.method }, Vec::new());
            return Some((method, arguments));
        }
        None
    }

    /// Whether the fields get the parameters in their order
    fn is_in_order(&self, template: &Template, values: &[(u32, Expr)]) -> bool {
        let mut last = None;
        values.iter().all(|(index, _)| {
            let stored = template.fields.iter().find(|(i, _)| i == index).map(|(_, value)| without_casts(value));
            let Some(Expr::Variable(variable)) = stored else { return true };
            let is_later = last.is_none_or(|last| last < *variable);
            last = Some(*variable);
            is_later
        })
    }

    /// Finds the call of the constructor of the parent, whose code stands at the start of a constructor.
    pub(super) fn base_constructor(&self, context: &Context, block: &mut Block) -> Option<ConstructorCall> {
        let super::Source::Arm64(program) = &self.source else { return None };
        let own = self.code.definition(&context.owner)?;
        let parent = self.code.get(own).parent.clone().filter(|_| self.code.get(own).kind == Kind::Class)?;
        let id = self.code.definition(&parent)?;
        let has_simple = |m: &Method| &*m.name == ".ctor" && m.parameters.is_empty() && is_accessible(context, id, m.flags);
        if self.code.get(id).methods.iter().any(has_simple) {
            return None;
        }
        let mut values: Vec<(u32, Expr)> = Vec::new();
        let mut used = Vec::new();
        for (position, statement) in block.iter().enumerate() {
            let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { break };
            let Expr::Field(Some(object), field) = &**target else { break };
            let Some((owner, index)) = field.id.filter(|_| **object == Expr::This) else { break };
            if owner == id && values.iter().all(|(i, _)| *i != index) {
                values.push((index, (**value).clone()));
                used.push(position);
            }
        }
        // The values are needed before the first statement, where only the parameters are known.
        let is_early = |value: &Expr| {
            let mut result = true;
            value.visit(&mut |part| {
                result &= !matches!(part, Expr::This) && !matches!(part, Expr::Variable(v) if *v as usize >= context.parameters);
            });
            result
        };
        if !values.iter().all(|(_, value)| is_early(value)) {
            return None;
        }
        let (method, arguments) = self.find_constructor(program, context, &parent, &values)?;
        for position in used.into_iter().rev() {
            block.remove(position);
        }
        Some(ConstructorCall { is_base: true, method: Arc::new(method), arguments, position: 0 })
    }

    /// Turns `new T { a = x }` into `new T(x)` if other code cannot give this field a value.
    pub(super) fn restore_constructor(
        &self,
        program: &Program,
        context: &Context,
        method: &mut Arc<MethodRef>,
        members: &mut Vec<Initializer>,
        arguments: &mut Vec<Expr>,
    ) -> bool {
        let Some(owner) = self.code.definition(&method.owner).filter(|_| self.code.is_value_type(&method.owner)) else { return false };
        let definition = self.code.get(owner);
        let mut values = Vec::new();
        let mut is_needed = false;
        for member in members.iter() {
            let Initializer::Member(name, value) = member else { return false };
            let index = definition.fields.iter().position(|f| {
                f.flags & field_flags::STATIC == 0
                    && (f.name == *name || f.name.strip_prefix('<').and_then(|n| n.strip_suffix(">k__BackingField")) == Some(name))
            });
            let Some(index) = index else { return false };
            let field = &definition.fields[index];
            is_needed |= field.flags & field_flags::READ_ONLY != 0 || !is_accessible(context, owner, field.flags);
            values.push((index as u32, value.clone()));
        }
        if !is_needed || values.is_empty() {
            return false;
        }
        let Some((found, values)) = self.find_constructor(program, context, &method.owner, &values) else { return false };
        *method = Arc::new(found);
        *arguments = values;
        members.clear();
        true
    }
}
