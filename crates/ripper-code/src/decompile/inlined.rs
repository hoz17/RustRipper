//! Puts calls back for methods of other classes whose code the compiler has put into the methods that call them.
//!
//! Such code uses members which are not accessible. The code of the accessible methods which use the same member is compared with it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Decompiler;
use super::access::{is_accessible, is_type_accessible};
use super::flow::{assignment, variable_assignment};
use super::machines::evaluate_with;
use super::stack::{End, Graph, HandlerKind, Node, NodeId, call_value};
use super::types::{Context, negate};
use crate::arm64::cleanup::{is_removable, join_ends, remove_unused};
use crate::arm64::program::Program;
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// Longer methods are not put into others.
const MAX_EVENTS: usize = 80;
/// How many calls are put back at most in a method
const MAX_CALLS: usize = 200;
const MAX_DEPTH: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Member {
    Field(TypeId, u32),
    Method(MethodId),
}

/// The code of a method which can be in others
pub struct Body {
    method: Arc<MethodRef>,
    graph: Graph,
    first_parameter: VarId,
    parameter_types: Vec<Type>,
    /// The values of variables which have only one
    values: HashMap<VarId, Expr>,
    events: usize,
    members: HashSet<Member>,
}

/// The methods of a class and the classes in it
pub type Bodies = Vec<Body>;

/// A statement of a node, or its end
type Position = (NodeId, usize);

/// The values of variables which are only assigned once and whose values have no effects
fn single_values(context: &Context, graph: &Graph) -> HashMap<VarId, Expr> {
    let usages = graph.usages(context.variables.len());
    let statements = graph.nodes.iter().flat_map(|n| &n.statements);
    let is_single = |variable: VarId| {
        let usage = &usages[variable as usize];
        usage.writes == 1 && !usage.has_address
    };
    statements
        .filter_map(variable_assignment)
        .filter(|(v, e)| is_single(*v) && is_removable(context, e))
        .map(|(v, e)| (v, e.clone()))
        .collect()
}

/// Removes the statements which never run, so that variables only have the values which matter.
fn clear_unreachable(graph: &mut Graph) {
    let is_reachable = graph.is_reachable();
    for (node, _) in graph.nodes.iter_mut().zip(is_reachable).filter(|(_, r)| !r) {
        node.statements.clear();
        node.end = End::Return(None);
    }
}

fn members_of(code: &Code, graph: &Graph, action: &mut dyn FnMut(Member, &Type)) {
    let mut look = |value: &Expr| {
        value.visit(&mut |part| match part {
            Expr::Field(_, field) => field.id.iter().for_each(|id| action(Member::Field(id.0, id.1), &field.owner)),
            Expr::Call(_, method, _) | Expr::Property(_, method, _) | Expr::New(method, ..) | Expr::Delegate(_, _, method) => {
                method.id.iter().for_each(|id| action(Member::Method(*id), &method.owner));
                if let (Expr::New(_, _, members), Some(owner)) = (part, code.definition(&method.owner)) {
                    for member in members {
                        let Initializer::Member(name, _) = member else { continue };
                        let index = code.get(owner).fields.iter().position(|f| f.name == *name);
                        index.into_iter().for_each(|index| action(Member::Field(owner, index as u32), &method.owner));
                    }
                }
            }
            _ => {}
        });
    };
    for node in &graph.nodes {
        node.statements.iter().for_each(|s| s.expressions(&mut look));
        node.end.expression().into_iter().for_each(&mut look);
    }
}

fn is_member_accessible(context: &Context, member: Member) -> bool {
    let (owner, flags) = match member {
        Member::Field(owner, index) => match context.code.get(owner).fields.get(index as usize) {
            Some(field) => (owner, field.flags),
            None => return true,
        },
        Member::Method(id) => (id.owner, context.code.get(id.owner).methods[id.index as usize].flags),
    };
    is_accessible(context, owner, flags) && is_type_accessible(context, owner)
}

impl Decompiler {
    fn inline_bodies(&self, program: &Program, of: TypeId, arguments: &[Type]) -> Arc<Bodies> {
        let key = (of, arguments.to_vec());
        if let Some(known) = program.bodies.read().ok().and_then(|a| a.get(&key).cloned()) {
            return known;
        }
        let mut types = vec![of];
        let mut next = 0;
        while let Some(&current) = types.get(next) {
            next += 1;
            types.extend(self.code.get(current).nested.iter().copied());
        }
        types.retain(|t| self.code.get(*t).generic_parameters.len() == arguments.len());
        let ids = types.into_iter().flat_map(|owner| {
            let count = self.code.get(owner).methods.len() as u32;
            (0..count).map(move |index| MethodId { owner, index })
        });
        let mut result: Bodies = ids.filter_map(|id| self.inline_body(program, id, arguments)).collect();
        // The longest one is the best.
        result.sort_by_key(|b| std::cmp::Reverse(b.events));
        let result = Arc::new(result);
        if let Ok(mut all) = program.bodies.write() {
            all.insert(key, result.clone());
        }
        result
    }

    fn inline_body(&self, program: &Program, id: MethodId, arguments: &[Type]) -> Option<Body> {
        let definition = self.definition(id);
        if definition.flags & 7 < 3 || &*definition.name == ".cctor" {
            return None;
        }
        let method = definition_ref(&self.code, program.class_type(id.owner, arguments), id, Vec::new());
        let parameters = method.parameters.len();
        let mut context = Context { code: &self.code, owner: method.owner.clone(), variables: Vec::new(), parameters };
        let read = self.read_graph(&mut context, &method);
        let (mut graph, first_parameter) = read.ok()?;
        self.inline_arguments(&context, &mut graph);
        let mut has_gaps = !graph.notes.is_empty();
        let mut look = |value: &Expr| value.visit(&mut |part| has_gaps |= matches!(part, Expr::Unknown(..)));
        for node in &graph.nodes {
            node.statements.iter().for_each(|s| s.expressions(&mut look));
            node.end.expression().into_iter().for_each(&mut look);
        }
        let values = single_values(&context, &graph);
        for node in &mut graph.nodes {
            node.statements.retain(|s| variable_assignment(s).is_none_or(|(v, _)| values.get(&v) != Some(&Expr::This)));
        }
        graph.expressions_mut(&mut |value| {
            value.transform(&mut |part| {
                if matches!(part, Expr::Variable(variable) if values.get(variable) == Some(&Expr::This)) {
                    *part = Expr::This;
                }
            });
        });
        let usages = graph.usages(context.variables.len());
        let own = first_parameter..first_parameter + parameters as VarId;
        if has_gaps || own.clone().any(|p| usages[p as usize].writes > 0) {
            return None;
        }
        let is_event = |s: &&Stmt| variable_assignment(s).is_none_or(|(v, _)| !values.contains_key(&v));
        let events = graph.nodes.iter().map(|n| n.statements.iter().filter(is_event).count()).sum();
        let mut members = HashSet::new();
        members_of(&self.code, &graph, &mut |member, _| {
            members.insert(member);
        });
        let parameter_types = method.parameters.clone();
        let body = Body { method: Arc::new(method), graph, first_parameter, parameter_types, values, events, members };
        (events <= MAX_EVENTS).then_some(body)
    }

    /// `Matrix4x4.TRS` only calls `Internal_TRS`, but its own code goes on directly to the function of the engine.
    fn use_forwarder(&self, context: &Context, graph: &mut Graph, member: Member) -> bool {
        let Member::Method(id) = member else { return false };
        let hidden = self.definition(id);
        let Some(name) = hidden.name.strip_prefix("Internal_") else { return false };
        let plain = |of: &Type| if let Type::Reference(inner) = of { (**inner).clone() } else { of.clone() };
        let methods = &self.code.get(id.owner).methods;
        let index = methods.iter().position(|m| {
            &*m.name == name
                && m.flags & method_flags::STATIC == hidden.flags & method_flags::STATIC
                && m.return_type == hidden.return_type
                && m.parameters.len() == hidden.parameters.len()
                && m.parameters.iter().zip(&hidden.parameters).all(|(a, b)| a.parameter_type == plain(&b.parameter_type))
                && is_accessible(context, id.owner, m.flags)
        });
        let Some(index) = index else { return false };
        let other = MethodId { owner: id.owner, index: index as u32 };
        graph.expressions_mut(&mut |value| {
            value.transform(&mut |part| {
                if let Expr::Call(_, method, arguments) = part
                    && method.id == Some(id)
                {
                    *method = Arc::new(definition_ref(&self.code, method.owner.clone(), other, Vec::new()));
                    for argument in arguments {
                        if let Expr::AddressOf(inner) = argument {
                            *argument = (**inner).clone();
                        }
                    }
                }
            });
        });
        true
    }

    /// Uses the values of variables which are only there because a method gets a reference to its argument.
    fn inline_arguments(&self, context: &Context, graph: &mut Graph) {
        let mut places = vec![0u32; context.variables.len()];
        let mut count = |value: &Expr| {
            value.visit(&mut |part| {
                if let Expr::Variable(variable) = part {
                    places[*variable as usize] += 1;
                }
            });
        };
        for node in &graph.nodes {
            node.statements.iter().for_each(|s| s.expressions(&mut count));
            node.end.expression().into_iter().for_each(&mut count);
        }
        for node in &mut graph.nodes {
            for index in 1..node.statements.len() {
                let mut wanted: Vec<VarId> = Vec::new();
                node.statements[index].expressions(&mut |value| {
                    value.visit(&mut |part| {
                        let (Expr::Call(_, method, arguments) | Expr::New(method, arguments, _)) = part else { return };
                        let Some(id) = method.id else { return };
                        for (parameter, argument) in self.definition(id).parameters.iter().zip(arguments) {
                            if let Expr::AddressOf(inner) = argument
                                && let Expr::Variable(variable) = **inner
                                && ReferenceKind::new(parameter.flags) == ReferenceKind::In
                            {
                                wanted.push(variable);
                            }
                        }
                    });
                });
                // The values come directly before the call.
                let mut before = index;
                while before > 0 && !wanted.is_empty() {
                    before -= 1;
                    let Some((variable, value)) = variable_assignment(&node.statements[before]) else { break };
                    if !is_removable(context, value) {
                        break;
                    }
                    // The assignment and the argument
                    if !wanted.contains(&variable) || places[variable as usize] != 2 {
                        continue;
                    }
                    let value = value.clone();
                    node.statements[index].expressions_mut(&mut |part| {
                        part.transform(&mut |part| {
                            if matches!(part, Expr::AddressOf(inner) if **inner == Expr::Variable(variable)) {
                                *part = value.clone();
                            }
                        });
                    });
                    node.statements[before] = Stmt::Comment(String::new());
                }
            }
            node.statements.retain(|s| !matches!(s, Stmt::Comment(text) if text.is_empty()));
        }
    }

    /// `new A(a.b)` and `new A { b = a.b }` are copies of `a`, if `b` is its only field.
    fn remove_copies(&self, context: &Context, graph: &mut Graph) {
        let values = single_values(context, graph);
        graph.expressions_mut(&mut |value| {
            value.transform(&mut |part| {
                let Expr::New(method, arguments, members) = part else { return };
                let copied = match (&arguments[..], &members[..]) {
                    ([copied], []) | ([], [Initializer::Member(_, copied)]) => copied,
                    _ => return,
                };
                let copied = match copied {
                    Expr::Variable(variable) => values.get(variable).unwrap_or(copied),
                    copied => copied,
                };
                let Expr::Field(Some(object), field) = copied else { return };
                if field.owner != method.owner || !self.code.is_value_type(&field.owner) || context.type_of(object) != field.owner {
                    return;
                }
                let Some((owner, _)) = field.id else { return };
                let fields = &self.code.get(owner).fields;
                let is_known = method.parameters.is_empty() || method.parameters[0] == field.field_type;
                if is_known && fields.iter().filter(|f| f.flags & field_flags::STATIC == 0).count() == 1 {
                    *part = (**object).clone();
                }
            });
        });
    }

    /// Puts the calls back in the code of a method.
    pub(super) fn restore_calls(&self, context: &mut Context, graph: &mut Graph, own: Option<MethodId>) {
        let super::Source::Arm64(program) = &self.source else { return };
        let own_events: usize = graph.nodes.iter().map(|n| n.statements.len()).sum();
        // The code of a method also looks like a call of itself. Two methods with the same code must not call each other.
        let is_own = |body: &Body| {
            body.method
                .id
                .zip(own)
                .is_some_and(|(id, own)| id == own || id.owner == own.owner && id.index > own.index && body.events * 4 >= own_events * 3)
        };
        let mut failed: HashSet<(Member, Vec<Type>)> = HashSet::new();
        self.inline_arguments(context, graph);
        for _ in 0..MAX_CALLS {
            clear_unreachable(graph);
            remove_unused(context, graph);
            join_ends(graph);
            use_outer_this(graph);
            self.remove_copies(context, graph);
            let mut anchor = None;
            members_of(&self.code, graph, &mut |member, owner| {
                if anchor.is_none() && !is_member_accessible(context, member) {
                    anchor = Some((member, owner.arguments().to_vec())).filter(|a| !failed.contains(a));
                }
            });
            let Some((anchor, arguments)) = anchor else { return };
            let (Member::Field(mut around, _) | Member::Method(MethodId { owner: mut around, .. })) = anchor;
            while let Some(declaring) = self.code.get(around).declaring {
                around = declaring;
            }
            let bodies = self.inline_bodies(program, around, &arguments);
            let candidates = bodies.iter().filter(|b| b.members.contains(&anchor));
            let mut is_found = false;
            for body in candidates {
                let id = body.method.id.map(Member::Method);
                if id.is_none_or(|id| !is_member_accessible(context, id)) || is_own(body) {
                    continue;
                }
                // Each call has to replace a use of the member.
                let count = |graph: &Graph| {
                    let mut result = 0;
                    members_of(&self.code, graph, &mut |member, _| result += usize::from(member == anchor));
                    result
                };
                let mut old = count(graph);
                while old > 0 {
                    let mut new = graph.clone();
                    if !restore_call(context, &mut new, body, &bodies) {
                        break;
                    }
                    clear_unreachable(&mut new);
                    remove_unused(context, &mut new);
                    let left = count(&new);
                    if left >= old {
                        break;
                    }
                    old = left;
                    *graph = new;
                    is_found = true;
                }
            }
            is_found = is_found || self.use_forwarder(context, graph, anchor);
            if is_found {
                failed.clear();
            }
            if !is_found {
                failed.insert((anchor, arguments));
            }
        }
    }
}

/// What the variables of a method are in the code of another one
#[derive(Clone, Default)]
struct Match {
    this: Option<Expr>,
    /// The only field of the object, if the object itself does not exist
    this_field: Option<(Arc<str>, Expr)>,
    parameters: Vec<Option<Expr>>,
    variables: HashMap<VarId, VarId>,
    seen: HashMap<Position, Position>,
    exits: Vec<(Option<Expr>, Position)>,
    /// Variables whose values are calculated between the statements
    skipped: Vec<VarId>,
    /// Conditions which the other code does not test, and the results which they must have had
    assumed: Vec<(Expr, bool)>,
}

struct Matcher<'a, 'c> {
    context: &'a Context<'c>,
    body: &'a Body,
    graph: &'a Graph,
    values: &'a HashMap<VarId, Expr>,
    /// Other assignments which can also come earlier
    movable: &'a HashMap<VarId, Expr>,
}

/// Replaces variables by their values.
fn resolve(value: &Expr, values: &HashMap<VarId, Expr>) -> Expr {
    let mut result = value.clone();
    for _ in 0..MAX_DEPTH {
        let mut has_changed = false;
        result.transform(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(known) = values.get(variable)
            {
                *part = known.clone();
                has_changed = true;
            }
        });
        if !has_changed {
            break;
        }
    }
    result
}

/// The next statement with an effect, or the end of a node
fn next_event(graph: &Graph, values: &HashMap<VarId, Expr>, start: Position) -> Position {
    steps(graph, values, start).last().map_or(start, |s| s.0)
}

/// The positions up to the next statement with an effect, and the variables which get their values on the way to each
fn steps(graph: &Graph, values: &HashMap<VarId, Expr>, start: Position) -> Vec<(Position, Option<VarId>)> {
    let (mut node, mut index) = start;
    let mut result = vec![(start, None)];
    for _ in 0..=graph.nodes.len() {
        while let Some(statement) = graph.nodes[node].statements.get(index) {
            let Some((variable, _)) = variable_assignment(statement).filter(|(v, _)| values.contains_key(v)) else { return result };
            index += 1;
            result.push(((node, index), Some(variable)));
        }
        let End::Jump(next) = graph.nodes[node].end else { break };
        (node, index) = (next, 0);
        result.push(((node, index), None));
    }
    result
}

fn is_constant(value: &Expr) -> bool {
    let mut result = true;
    value.visit(&mut |part| {
        result &= match part {
            Expr::Constant(_) | Expr::Enum(..) | Expr::Default(_) | Expr::Unary(..) | Expr::Binary(..) | Expr::Cast(..) => true,
            Expr::Property(Some(target), method, _) => matches!(**target, Expr::Default(_)) && &*method.name == "get_CanBeCanceled",
            _ => false,
        };
    });
    result
}

impl Matcher<'_, '_> {
    fn parameter(&self, variable: VarId) -> Option<usize> {
        let index = variable.checked_sub(self.body.first_parameter)? as usize;
        (index < self.body.parameter_types.len()).then_some(index)
    }

    /// The variable to which a value belongs, without copies
    fn variable_of(&self, value: &Expr) -> Option<VarId> {
        let Expr::Variable(mut variable) = *value else { return None };
        while let Some(Expr::Variable(next)) = self.values.get(&variable) {
            variable = *next;
        }
        Some(variable)
    }

    fn is_same(&self, a: &Expr, b: &Expr) -> bool {
        a == b || resolve(a, self.values) == resolve(b, self.values)
    }

    fn fits(&self, of: &Type, value: &Expr) -> bool {
        let actual = self.context.type_of(value);
        let is_value = |t: &Type| self.context.code.is_value_type(t);
        *value == Expr::NULL || !(is_value(of) || is_value(&actual)) || *of == actual || matches!(value, Expr::Constant(_) | Expr::Enum(..))
    }

    fn bind(&self, known: &mut Match, variable: VarId, other: VarId) -> bool {
        match known.variables.get(&variable) {
            Some(old) => *old == other,
            None if known.variables.values().any(|v| *v == other) => false,
            None => {
                known.variables.insert(variable, other);
                true
            }
        }
    }

    /// Whether an expression of the method is the same as one in the other code
    fn unify(&self, known: &mut Match, own: &Expr, other: &Expr) -> bool {
        match own {
            Expr::Variable(variable) => {
                if let Some(index) = self.parameter(*variable) {
                    if let Some(old) = &known.parameters[index] {
                        return self.is_same(old, other);
                    }
                    if !self.fits(&self.body.parameter_types[index], other) {
                        return false;
                    }
                    known.parameters[index] = Some(other.clone());
                    return true;
                }
                if let Some(old) = known.variables.get(variable) {
                    return self.variable_of(other) == Some(*old);
                }
                if let Some(value) = self.body.values.get(variable) {
                    return self.unify(known, value, other);
                }
                self.variable_of(other).is_some_and(|other| self.bind(known, *variable, other))
            }
            Expr::This => match &known.this {
                Some(old) => self.is_same(old, other),
                None if known.this_field.is_some() || !self.fits(&self.body.method.owner, other) => false,
                None => {
                    known.this = Some(other.clone());
                    true
                }
            },
            _ => {
                if let Expr::Variable(variable) = other
                    && let Some(value) = self.values.get(variable)
                {
                    return self.unify(known, own, value);
                }
                let before = known.clone();
                if self.unify_parts(known, own, other) {
                    return true;
                }
                *known = before;
                if let Some(result) = self.unify_factor(known, own, other) {
                    return result;
                }
                // An object which only exists as its field
                if let Expr::Field(Some(object), field) = own
                    && **object == Expr::This
                    && known.this.is_none()
                    && self.context.code.is_value_type(&self.body.method.owner)
                    && self.context.type_of(other) == field.field_type
                {
                    return match &known.this_field {
                        Some((name, old)) => *name == field.name && self.is_same(old, other),
                        None => {
                            known.this_field = Some((field.name.clone(), other.clone()));
                            true
                        }
                    };
                }
                false
            }
        }
    }

    fn unify_all(&self, known: &mut Match, own: &[Expr], other: &[Expr]) -> bool {
        own.len() == other.len() && own.iter().zip(other).all(|(a, b)| self.unify(known, a, b))
    }

    /// The compiler calculates products with constants. `Euler(0, x, 0)` has the arguments `0` and `x * 0.0174f` instead of products.
    fn unify_factor(&self, known: &mut Match, own: &Expr, other: &Expr) -> Option<bool> {
        let Expr::Binary(BinaryOp::Multiply, value, factor) = own else { return None };
        let (Expr::Variable(variable), Expr::Constant(Constant::F32(factor))) = (&**value, &**factor) else { return None };
        self.parameter(*variable)?;
        let argument = match other {
            Expr::Constant(Constant::F32(number)) => Expr::Constant(Constant::F32(quotient(*number, *factor))),
            other if self.context.type_of(other) == Type::Primitive(Primitive::F32) => {
                let inverse = Expr::Constant(Constant::F32(factor.recip()));
                Expr::Binary(BinaryOp::Multiply, Box::new(other.clone()), Box::new(inverse))
            }
            _ => return None,
        };
        Some(self.unify(known, value, &argument))
    }

    fn unify_option(&self, known: &mut Match, own: Option<&Expr>, other: Option<&Expr>) -> bool {
        match (own, other) {
            (Some(a), Some(b)) => self.unify(known, a, b),
            (None, None) => true,
            _ => false,
        }
    }

    fn unify_parts(&self, known: &mut Match, own: &Expr, other: &Expr) -> bool {
        use Expr::*;
        match (own, other) {
            // `Service<A>.Value` is not `Service<B>.Value`, so the type arguments must be the same too.
            (Field(a, f), Field(b, g)) => {
                f.id == g.id && f.name == g.name && f.owner == g.owner && self.unify_option(known, a.as_deref(), b.as_deref())
            }
            (Property(a, f, x) | Call(a, f, x), Property(b, g, y) | Call(b, g, y)) => {
                f.id == g.id
                    && f.name == g.name
                    && f.owner == g.owner
                    && f.arguments == g.arguments
                    && self.unify_option(known, a.as_deref(), b.as_deref())
                    && self.unify_all(known, x, y)
            }
            (Invoke(a, _, x), Invoke(b, _, y)) | (Element(a, x), Element(b, y)) => self.unify(known, a, b) && self.unify_all(known, x, y),
            (New(f, x, i), New(g, y, j)) => {
                f.id == g.id
                    && f.owner == g.owner
                    && self.unify_all(known, x, y)
                    && i.len() == j.len()
                    && i.iter().zip(j).all(|(a, b)| match (a, b) {
                        (Initializer::Member(m, a), Initializer::Member(n, b)) => m == n && self.unify(known, a, b),
                        _ => false,
                    })
            }
            (NewArray(t, x, None), NewArray(u, y, None)) => t == u && self.unify_all(known, x, y),
            (Length(a), Length(b)) | (Unary(_, a), Unary(_, b)) if std::mem::discriminant(own) == std::mem::discriminant(other) => {
                let is_same = match (own, other) {
                    (Unary(o, _), Unary(p, _)) => o == p,
                    _ => true,
                };
                is_same && self.unify(known, a, b)
            }
            (Binary(o, a, b), Binary(p, c, d)) if o == p => {
                let before = known.clone();
                if self.unify(known, a, c) && self.unify(known, b, d) {
                    return true;
                }
                *known = before;
                let is_symmetric = matches!(o, BinaryOp::Add | BinaryOp::Multiply | BinaryOp::Equal | BinaryOp::NotEqual);
                is_symmetric && self.unify(known, a, d) && self.unify(known, b, c)
            }
            (Assign(o, a, b), Assign(p, c, d)) => o == p && self.unify(known, a, c) && self.unify(known, b, d),
            (Cast(t, a), Cast(u, b)) | (As(a, t), As(b, u)) | (Is(a, t, None), Is(b, u, None)) | (Dereference(a, t), Dereference(b, u)) => {
                std::mem::discriminant(own) == std::mem::discriminant(other) && t == u && self.unify(known, a, b)
            }
            (Conditional(a, b, c), Conditional(d, e, f)) => self.unify(known, a, d) && self.unify(known, b, e) && self.unify(known, c, f),
            (AddressOf(a), AddressOf(b)) => self.unify(known, a, b),
            (Delegate(t, a, f), Delegate(u, b, g)) => t == u && f.id == g.id && self.unify_option(known, a.as_deref(), b.as_deref()),
            (a, b) => a == b,
        }
    }

    /// Whether one side clears the only field of the object, and the other one the whole object, whose value was in a variable
    fn is_cleared(&self, known: &mut Match, own: &Expr, other: &Expr) -> bool {
        let (Expr::Assign(None, target, zero), Expr::Assign(None, object, value)) = (own, other) else { return false };
        let owner = &self.body.method.owner;
        let is_zero = matches!(&**zero, Expr::Default(_)) || **zero == Expr::NULL;
        let Some(Expr::Variable(copy)) = known.this else { return false };
        if !is_zero
            || !matches!(&**value, Expr::Default(of) if of == owner)
            || !matches!(&**target, Expr::Field(Some(this), _) if **this == Expr::This)
        {
            return false;
        }
        let fields = self.context.code.definition(owner).map(|id| &self.context.code.get(id).fields);
        let has_one = fields.is_some_and(|f| f.iter().filter(|f| f.flags & field_flags::STATIC == 0).count() == 1);
        let mut statements = self.graph.nodes.iter().flat_map(|n| &n.statements).filter_map(variable_assignment);
        let is_copy = has_one && statements.any(|(variable, value)| variable == copy && *value == **object);
        if is_copy {
            known.this = Some((**object).clone());
        }
        is_copy
    }

    fn unify_statements(&self, known: &mut Match, own: &Stmt, other: &Stmt) -> bool {
        match (variable_assignment(own), variable_assignment(other)) {
            (Some((a, x)), Some((b, y))) => self.unify(known, x, y) && self.bind(known, a, b),
            // The result is not used.
            (Some((_, x)), None) => matches!(other, Stmt::Expr(y) if self.unify(known, x, y)),
            _ => match (own, other) {
                (Stmt::Expr(x), Stmt::Expr(y)) => self.unify(known, x, y) || self.is_cleared(known, x, y),
                _ => false,
            },
        }
    }

    fn walk(&self, known: &mut Match, own: Position, other: Position) -> bool {
        let own = next_event(&self.body.graph, &self.body.values, own);
        let node = &self.body.graph.nodes[own.0];
        let start = other;
        let way = steps(self.graph, self.values, start);
        let other = way.last().map_or(start, |s| s.0);
        if let Some(old) = known.seen.get(&own) {
            known.skipped.extend(way.iter().filter_map(|s| s.1));
            return *old == other;
        }
        if own.1 == node.statements.len()
            && let End::Return(value) = &node.end
        {
            known.exits.push((value.clone(), start));
            return true;
        }
        known.skipped.extend(way.iter().filter_map(|s| s.1));
        known.seen.insert(own, other);
        let target = &self.graph.nodes[other.0];
        if let Some(statement) = node.statements.get(own.1) {
            let before = known.clone();
            if target.statements.get(other.1).is_some_and(|s| self.unify_statements(known, statement, s)) {
                return self.walk(known, (own.0, own.1 + 1), (other.0, other.1 + 1));
            }
            *known = before;
        }
        // Something else that can also come before the call
        if let Some((variable, _)) = target.statements.get(other.1).and_then(variable_assignment)
            && self.movable.contains_key(&variable)
        {
            known.seen.remove(&own);
            known.skipped.push(variable);
            return self.walk(known, own, (other.0, other.1 + 1));
        }
        if own.1 < node.statements.len() {
            return false;
        }
        let is_end = other.1 == target.statements.len();
        match (&node.end, &target.end) {
            (End::Branch(condition, a, b), end) => {
                let before = known.clone();
                if is_end && let End::Branch(tested, x, y) = end {
                    if self.unify(known, condition, tested) && self.walk(known, (*a, 0), (*x, 0)) && self.walk(known, (*b, 0), (*y, 0)) {
                        return true;
                    }
                    *known = before.clone();
                    let opposite = negate(tested.clone());
                    if self.unify(known, condition, &opposite) && self.walk(known, (*a, 0), (*y, 0)) && self.walk(known, (*b, 0), (*x, 0)) {
                        return true;
                    }
                    *known = before.clone();
                }
                // The code which is there tells the value of an argument: `if (updateIndex) { … }`
                if let Some((index, is_opposite)) = self.open_flag(known, condition) {
                    let ways = [(*a, !is_opposite), (*b, is_opposite)].map(|(next, value)| {
                        let mut way = before.clone();
                        way.parameters[index] = Some(Expr::Constant(Constant::Bool(value)));
                        self.walk(&mut way, (next, 0), other).then_some(way)
                    });
                    // The call replaces as much code as possible.
                    let best = ways.into_iter().flatten().max_by_key(|way| way.seen.len());
                    return best.is_some_and(|way| {
                        *known = way;
                        true
                    });
                }
                // The condition was already known.
                if !self.translate(known, condition, true).is_some_and(|c| is_constant(&resolve(&c, self.values))) {
                    return false;
                }
                for (next, result) in [(*b, false), (*a, true)] {
                    known.assumed.push((condition.clone(), result));
                    if self.walk(known, (next, 0), other) {
                        return true;
                    }
                    *known = before.clone();
                }
                false
            }
            (End::Throw(a), End::Throw(b)) if is_end => self.unify_option(known, a.as_ref(), b.as_ref()),
            (End::Switch(a, cases, x), End::Switch(b, others, y)) if is_end => {
                self.unify(known, a, b)
                    && cases.len() == others.len()
                    && cases.iter().zip(others).all(|(c, d)| c.0 == d.0 && self.walk(known, (c.1, 0), (d.1, 0)))
                    && self.walk(known, (*x, 0), (*y, 0))
            }
            (End::Try(a, handlers), End::Try(b, others)) if is_end => {
                let is_same = handlers.len() == others.len()
                    && handlers.iter().zip(others).all(|(h, o)| match (&h.kind, &o.kind) {
                        (HandlerKind::Catch(t, v), HandlerKind::Catch(u, w)) => t == u && self.bind(known, *v, *w),
                        (HandlerKind::Finally, HandlerKind::Finally) | (HandlerKind::Fault, HandlerKind::Fault) => true,
                        _ => false,
                    });
                is_same
                    && self.walk(known, (*a, 0), (*b, 0))
                    && handlers.iter().zip(others).all(|(h, o)| self.walk(known, (h.start, 0), (o.start, 0)))
            }
            (End::EndFinally, End::EndFinally) => is_end,
            _ => false,
        }
    }

    /// The parameter which is a condition itself, if nothing is known about it yet, and whether the condition is the opposite of it
    fn open_flag(&self, known: &Match, condition: &Expr) -> Option<(usize, bool)> {
        let (value, is_opposite) = match condition {
            Expr::Unary(UnaryOp::Not, inner) => (&**inner, true),
            value => (value, false),
        };
        let Expr::Variable(variable) = resolve(value, &self.body.values) else { return None };
        let index = self.parameter(variable)?;
        let is_open = known.parameters[index].is_none() && self.body.parameter_types[index] == Type::Primitive(Primitive::Bool);
        is_open.then_some((index, is_opposite))
    }

    /// An expression of the method with the variables of the other code
    fn translate(&self, known: &Match, value: &Expr, with_default: bool) -> Option<Expr> {
        let mut result = resolve(value, &self.body.values);
        let mut is_known = true;
        result.transform(&mut |part| match part {
            Expr::Variable(variable) => {
                let new = match self.parameter(*variable) {
                    Some(index) => known.parameters[index].clone().or_else(|| with_default.then(|| self.default_argument(index))),
                    None => known.variables.get(variable).map(|v| Expr::Variable(*v)),
                };
                match new {
                    Some(new) => *part = new,
                    None => is_known = false,
                }
            }
            Expr::This => match &known.this {
                Some(this) => *part = this.clone(),
                None => is_known = false,
            },
            _ => {}
        });
        is_known.then_some(result)
    }

    fn default_argument(&self, index: usize) -> Expr {
        let of = &self.body.parameter_types[index];
        let id = self.body.method.id;
        let definition = id.map(|id| &self.context.code.get(id.owner).methods[id.index as usize]);
        match definition.and_then(|d| d.parameters.get(index)).and_then(|p| p.default.clone()) {
            Some(value) if !self.context.code.is_value_type(of) || matches!(of, Type::Primitive(_)) => Expr::Constant(value),
            _ => Expr::Default(of.clone()),
        }
    }

    /// The call with everything that is known
    fn call(&self, known: &Match, bodies: &Bodies) -> Option<Expr> {
        let method = &self.body.method;
        let target = if method.is_static {
            None
        } else {
            Some(Box::new(match (&known.this, &known.this_field) {
                (Some(this), _) => this.clone(),
                (None, Some((name, value))) => self.owner_of(name, value, bodies)?,
                _ => return None,
            }))
        };
        let arguments = known.parameters.iter().enumerate().map(|(i, p)| p.clone().unwrap_or_else(|| self.default_argument(i))).collect();
        Some(call_value(self.context.code, target, method, arguments))
    }

    /// The call which makes a structure from its only field
    fn owner_of(&self, name: &str, value: &Expr, bodies: &Bodies) -> Option<Expr> {
        let owner = &self.body.method.owner;
        let id = self.context.code.definition(owner)?;
        const STATIC: u16 = 0x10;
        if self.context.code.get(id).fields.iter().filter(|f| f.flags & STATIC == 0).count() != 1 {
            return None;
        }
        let maker = bodies.iter().find(|b| {
            let returned = b
                .graph
                .nodes
                .iter()
                .find_map(|n| if let End::Return(Some(value)) = &n.end { Some(resolve(value, &b.values)) } else { None });
            let is_made = matches!(&returned, Some(Expr::New(_, _, members))
                if matches!(&members[..], [Initializer::Member(member, Expr::This)] if **member == *name));
            is_made && b.method.result == *owner && b.parameter_types.is_empty() && !b.method.is_static
        })?;
        Some(Expr::Call(Some(Box::new(value.clone())), maker.method.clone(), Vec::new()))
    }
}

/// Puts one call back. Returns whether that was possible.
fn restore_call(context: &mut Context, graph: &mut Graph, body: &Body, bodies: &Bodies) -> bool {
    let values = single_values(context, graph);
    let new = Match { parameters: vec![None; body.parameter_types.len()], ..Match::default() };
    if body.events == 0 && body.graph.nodes.iter().filter(|n| matches!(n.end, End::Return(_))).count() == 1 {
        return restore_expression(context, graph, body, bodies, &values, &new);
    }
    let movable = movable_values(graph, &values);
    let first = next_event(&body.graph, &body.values, (0, 0));
    let is_reachable = graph.is_reachable();
    for node in (0..graph.nodes.len()).filter(|n| is_reachable[*n]) {
        for index in 0..=graph.nodes[node].statements.len() {
            if next_event(graph, &values, (node, index)) != (node, index) {
                continue;
            }
            let mut known = new.clone();
            let matcher = Matcher { context, body, graph, values: &values, movable: &movable };
            if !matcher.walk(&mut known, first, (node, index)) {
                continue;
            }
            let change = matcher.change(&known, bodies);
            let Some(change) = change else { continue };
            if let Some(result) = apply(context, graph, &values, &movable, (node, index), change) {
                *graph = result;
                return true;
            }
        }
    }
    false
}

/// What comes instead of the code of a method
struct Change {
    call: Expr,
    result: Outcome,
    /// Where the code goes on
    exit: Position,
    /// Variables whose values were calculated in the removed code
    skipped: Vec<VarId>,
}

enum Outcome {
    Nothing,
    /// The variable or expression for the result
    Value(Expr),
    /// The code goes on here if the result is false.
    Test(Position),
}

impl Matcher<'_, '_> {
    /// The first place to which all ways lead. The variables which get their values before it are added to a list.
    fn meet(&self, starts: &[Position], skipped: &mut Vec<VarId>) -> Option<Position> {
        let ways: Vec<Vec<(Position, Option<VarId>)>> = starts.iter().map(|s| steps(self.graph, self.values, *s)).collect();
        let common = ways.first()?.iter().map(|s| s.0).find(|p| ways.iter().all(|w| w.iter().any(|s| s.0 == *p)));
        let Some(place) = common else {
            // Several ends of the method without a result are the same.
            let is_end = |way: &Vec<(Position, Option<VarId>)>| {
                way.last().is_some_and(|((node, index), _)| {
                    let node = &self.graph.nodes[*node];
                    *index == node.statements.len() && matches!(node.end, End::Return(None))
                })
            };
            if !ways.iter().all(is_end) {
                return None;
            }
            skipped.extend(ways.iter().flatten().filter_map(|s| s.1));
            return Some(ways.first()?.last()?.0);
        };
        for way in &ways {
            let count = way.iter().position(|s| s.0 == place)?;
            skipped.extend(way[..=count].iter().filter_map(|s| s.1));
        }
        Some(place)
    }

    /// Whether the conditions which are not tested have the results that were assumed. All arguments which can be found are known now.
    fn is_possible(&self, known: &Match) -> bool {
        known.assumed.iter().all(|(condition, result)| {
            let Some(value) = self.translate(known, condition, true) else { return false };
            let mut value = resolve(&value, self.values);
            value.transform(&mut |part| {
                let is_empty = match part {
                    Expr::Constant(Constant::Null) => true,
                    Expr::Default(of) => {
                        matches!(of, Type::Primitive(_))
                            || !self.context.code.is_value_type(of) && !matches!(of, Type::TypeParameter(_) | Type::MethodParameter(_))
                    }
                    // `default(CancellationToken).CanBeCanceled`
                    Expr::Property(Some(target), ..) => matches!(**target, Expr::Default(_)),
                    _ => false,
                };
                if is_empty {
                    *part = Expr::int(0);
                }
            });
            match evaluate_with(&value, &|_| None) {
                Some(value) => (value != 0) == *result,
                // A result which is not known must not decide about an argument that is not known either.
                None => self.translate(known, condition, false).is_some(),
            }
        })
    }

    fn change(&self, known: &Match, bodies: &Bodies) -> Option<Change> {
        if !self.is_possible(known) {
            return None;
        }
        let call = self.call(known, bodies)?;
        let is_void = self.body.method.result == Type::VOID;
        let (first, _) = known.exits.first()?;
        let starts: Vec<Position> = known.exits.iter().map(|e| e.1).collect();
        let mut skipped = known.skipped.clone();
        if let Some(exit) = self.meet(&starts, &mut skipped) {
            if is_void {
                return Some(Change { call, result: Outcome::Nothing, exit, skipped });
            }
            if known.exits.iter().all(|e| e.0 == *first)
                && let Some(value) = self.translate(known, first.as_ref()?, false)
            {
                return Some(Change { call, result: Outcome::Value(value), exit, skipped });
            }
        }
        if is_void {
            return None;
        }
        self.tested(known).or_else(|| self.assigned(known)).map(|(result, exit, skipped)| Change { call, result, exit, skipped })
    }

    /// The code goes on in different places for `true` and `false`.
    fn tested(&self, known: &Match) -> Option<(Outcome, Position, Vec<VarId>)> {
        if self.body.method.result != Type::Primitive(Primitive::Bool) {
            return None;
        }
        let mut places: [Vec<Position>; 2] = [Vec::new(), Vec::new()];
        let mut skipped = known.skipped.clone();
        for (value, start) in &known.exits {
            let value = value.as_ref()?;
            match resolve(value, &self.body.values) {
                Expr::Constant(Constant::Bool(value)) => places[usize::from(value)].push(*start),
                Expr::Constant(Constant::I32(value @ (0 | 1))) => places[value as usize].push(*start),
                _ => {
                    // The result is tested where it was calculated.
                    let place = self.meet(&[*start, next_event(self.graph, self.values, *start)], &mut skipped)?;
                    let node = &self.graph.nodes[place.0];
                    let End::Branch(tested, yes, no) = &node.end else { return None };
                    if place.1 != node.statements.len() {
                        return None;
                    }
                    let is_same = self.unify(&mut known.clone(), value, tested);
                    if !is_same && !self.unify(&mut known.clone(), value, &negate(tested.clone())) {
                        return None;
                    }
                    places[usize::from(is_same)].push((*yes, 0));
                    places[usize::from(!is_same)].push((*no, 0));
                }
            }
        }
        let [no, yes] = places;
        let (yes, no) = (self.meet(&yes, &mut skipped)?, self.meet(&no, &mut skipped)?);
        (yes != no).then_some((Outcome::Test(no), yes, skipped))
    }

    /// A variable gets the result at each end.
    fn assigned(&self, known: &Match) -> Option<(Outcome, Position, Vec<VarId>)> {
        let mut skipped = known.skipped.clone();
        let mut result = None;
        let mut starts = Vec::new();
        for (value, start) in &known.exits {
            // The result of a statement of the method
            if let Some(Expr::Variable(own)) = value
                && let Some(&variable) = known.variables.get(own)
            {
                if *result.get_or_insert(variable) != variable {
                    return None;
                }
                starts.push(*start);
                continue;
            }
            let place = self.meet(&[*start, next_event(self.graph, self.values, *start)], &mut skipped)?;
            let statement = self.graph.nodes[place.0].statements.get(place.1)?;
            let (variable, assigned) = variable_assignment(statement)?;
            if *result.get_or_insert(variable) != variable || !self.unify(&mut known.clone(), value.as_ref()?, assigned) {
                return None;
            }
            starts.push((place.0, place.1 + 1));
        }
        let exit = self.meet(&starts, &mut skipped)?;
        Some((Outcome::Value(Expr::Variable(result?)), exit, skipped))
    }
}

/// The simplest number whose product with a factor is a number
fn quotient(product: f32, factor: f32) -> f32 {
    let exact = product / factor;
    let simple = (0..=6).filter_map(|digits| format!("{exact:.digits$e}").parse::<f32>().ok());
    simple.into_iter().find(|value| value * factor == product).unwrap_or(exact)
}

/// Splits a node in front of a statement, unless that is its start.
fn split_at(graph: &mut Graph, (node, index): Position) -> NodeId {
    if index == 0 {
        return node;
    }
    let new = graph.nodes.len();
    let old = &mut graph.nodes[node];
    let statements = old.statements.split_off(index);
    let end = std::mem::replace(&mut old.end, End::Jump(new));
    let (offset, scope) = (old.offset, old.scope);
    graph.nodes.push(Node { statements, end, offset, scope });
    new
}

/// The variables which are read but have no value any more
fn missing(graph: &Graph, count: usize, is_known: &dyn Fn(VarId) -> bool) -> HashSet<VarId> {
    let is_reachable = graph.is_reachable();
    let mut has_value = vec![false; count];
    let mut read = HashSet::new();
    for (node, _) in graph.nodes.iter().zip(is_reachable).filter(|(_, r)| *r) {
        for statement in &node.statements {
            if let Some((variable, value)) = variable_assignment(statement) {
                has_value[variable as usize] = true;
                value.visit(&mut |part| {
                    if let Expr::Variable(v) = part {
                        read.insert(*v);
                    }
                });
                continue;
            }
            statement.expressions(&mut |e| {
                e.visit(&mut |part| match part {
                    Expr::AddressOf(inner) if matches!(**inner, Expr::Variable(_)) => {
                        if let Expr::Variable(v) = **inner {
                            has_value[v as usize] = true;
                        }
                    }
                    Expr::Variable(v) => {
                        read.insert(*v);
                    }
                    _ => {}
                });
            });
        }
        node.end.expression().into_iter().for_each(|e| {
            e.visit(&mut |part| {
                if let Expr::Variable(v) = part {
                    read.insert(*v);
                }
            });
        });
        if let End::Try(_, handlers) = &node.end {
            for handler in handlers {
                if let HandlerKind::Catch(_, v) | HandlerKind::Filter(_, v) = handler.kind {
                    has_value[v as usize] = true;
                }
            }
        }
    }
    read.retain(|v| !has_value[*v as usize] && !is_known(*v));
    read
}

fn apply(
    context: &mut Context,
    graph: &Graph,
    values: &HashMap<VarId, Expr>,
    movable: &HashMap<VarId, Expr>,
    start: Position,
    change: Change,
) -> Option<Graph> {
    let count = context.variables.len();
    let before = missing(graph, count, &|_| false);
    let mut result = graph.clone();
    let Change { call, result: outcome, exit, skipped } = change;
    // A call which replaces nothing was not there. The code would also go on in front of it again.
    if exit == start {
        return None;
    }
    // The end of the removed code can also be the end of a `try` statement.
    if !graph.is_within(graph.nodes[start.0].scope, graph.nodes[exit.0].scope) || (exit.0 == start.0 && exit.1 < start.1) {
        return None;
    }
    let next = split_at(&mut result, exit);
    let mut end = End::Jump(next);
    let mut new_variable = None;
    let mut old_value = None;
    let statement = match outcome {
        Outcome::Nothing => Stmt::Expr(call),
        Outcome::Value(Expr::Variable(variable)) => assignment(Expr::Variable(variable), call),
        Outcome::Value(value) => {
            let variable = count as VarId;
            new_variable = Some(match &call {
                Expr::Call(_, method, _) | Expr::Property(_, method, _) => method.result.clone(),
                _ => return None,
            });
            old_value = Some(resolve(&value, values));
            assignment(Expr::Variable(variable), call)
        }
        Outcome::Test(no) => {
            let no = split_at(&mut result, no);
            end = End::Branch(call, next, no);
            Stmt::Comment(String::new())
        }
    };
    let node = &mut result.nodes[start.0];
    node.statements.truncate(start.1);
    if !matches!(statement, Stmt::Comment(_)) {
        node.statements.push(statement);
    }
    node.end = end;
    let new = count as VarId;
    let count = count + usize::from(new_variable.is_some());
    if let Some(old) = &old_value {
        // The result is used where its parts were.
        let is_large = !matches!(old, Expr::Constant(_) | Expr::Default(_) | Expr::This);
        let is_reachable = result.is_reachable();
        for (index, node) in result.nodes.iter_mut().enumerate().filter(|(n, _)| is_reachable[*n]) {
            let skipped = if index == start.0 { start.1 + 1 } else { 0 };
            let mut replace = |value: &mut Expr| {
                value.transform(&mut |part| {
                    if is_large && std::mem::discriminant(part) == std::mem::discriminant(old) && resolve(part, values) == *old {
                        *part = Expr::Variable(new);
                    }
                });
            };
            node.statements.iter_mut().skip(skipped).for_each(|s| s.expressions_mut(&mut |e| replace(e)));
            if index != start.0 {
                node.end.expression_mut().into_iter().for_each(&mut replace);
            }
        }
    }
    // Values from the removed code which are still used
    let mut position = start.1 + 1;
    let mut needed: Vec<VarId> = Vec::new();
    for variable in skipped {
        if !needed.contains(&variable) && is_read(&result, variable) {
            needed.push(variable);
        }
    }
    let mut done: HashSet<VarId> = HashSet::new();
    for _ in 0..200 {
        // The values which others need come before them.
        let next = needed.pop().or_else(|| missing(&result, count, &|v| before.contains(&v)).into_iter().min());
        let Some(variable) = next else {
            if let Some(var_type) = new_variable {
                context.variables.push(Variable { name: String::new(), var_type, is_temporary: true, reference: ReferenceKind::Ref });
            }
            return Some(result);
        };
        if !done.insert(variable) {
            continue;
        }
        if let Some(value) = movable.get(&variable) {
            result.nodes[start.0].statements.insert(start.1, assignment(Expr::Variable(variable), value.clone()));
            position += 1;
            continue;
        }
        let value = values.get(&variable)?;
        let value = if old_value.as_ref().is_some_and(|old| resolve(value, values) == *old) { Expr::Variable(new) } else { value.clone() };
        let node = &mut result.nodes[start.0];
        position = position.min(node.statements.len());
        node.statements.insert(position, assignment(Expr::Variable(variable), value));
    }
    None
}

/// Uses the object of an async method directly if a variable always gets it.
fn use_outer_this(graph: &mut Graph) {
    let is_this = |value: &Expr| matches!(value, Expr::Field(Some(object), field) if **object == Expr::This && &*field.name == "<>4__this");
    let mut found: HashMap<VarId, Option<Expr>> = HashMap::new();
    for statement in graph.nodes.iter().flat_map(|n| &n.statements) {
        if let Some((variable, value)) = variable_assignment(statement) {
            let value = Some(value.clone()).filter(is_this);
            found.entry(variable).and_modify(|old| *old = old.take().filter(|_| value.is_some())).or_insert_with(|| value.clone());
        }
        statement.expressions(&mut |value| {
            value.visit(&mut |part| {
                if let Expr::AddressOf(inner) = part
                    && let Expr::Variable(variable) = **inner
                {
                    found.insert(variable, None);
                }
            });
        });
    }
    let found: HashMap<VarId, Expr> = found.into_iter().filter_map(|(variable, value)| Some((variable, value?))).collect();
    if found.is_empty() {
        return;
    }
    for node in &mut graph.nodes {
        node.statements.retain(|s| variable_assignment(s).is_none_or(|(v, _)| !found.contains_key(&v)));
    }
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if let Expr::Variable(variable) = part
                && let Some(value) = found.get(variable)
            {
                *part = value.clone();
            }
        });
    });
}

/// Variables which get a fixed value once and can be changed by reference
fn movable_values(graph: &Graph, values: &HashMap<VarId, Expr>) -> HashMap<VarId, Expr> {
    let mut found: HashMap<VarId, Option<Expr>> = HashMap::new();
    for (variable, value) in graph.nodes.iter().flat_map(|n| &n.statements).filter_map(variable_assignment) {
        let value = Some(value).filter(|v| matches!(v, Expr::Constant(_) | Expr::Default(_) | Expr::Enum(..))).cloned();
        found.entry(variable).and_modify(|old| *old = None).or_insert(value);
    }
    found.into_iter().filter_map(|(v, value)| Some((v, value?))).filter(|(v, _)| !values.contains_key(v)).collect()
}

/// Whether something that runs needs the value of a variable
fn is_read(graph: &Graph, variable: VarId) -> bool {
    let is_reachable = graph.is_reachable();
    let uses = |e: &Expr| super::stack::uses_variable(e, variable);
    graph.nodes.iter().zip(is_reachable).filter(|(_, r)| *r).any(|(node, _)| {
        let mut result = node.end.expression().is_some_and(uses);
        for statement in &node.statements {
            match variable_assignment(statement) {
                Some((_, value)) => result |= uses(value),
                None => statement.expressions(&mut |e| result |= uses(e)),
            }
        }
        result
    })
}

/// Puts the call of a method back which only calculates a value.
fn restore_expression(
    context: &Context,
    graph: &mut Graph,
    body: &Body,
    bodies: &Bodies,
    values: &HashMap<VarId, Expr>,
    new: &Match,
) -> bool {
    let returned = body.graph.nodes.iter().find_map(|n| if let End::Return(Some(value)) = &n.end { Some(value) } else { None });
    let Some(pattern) = returned.map(|value| resolve(value, &body.values)) else { return false };
    if matches!(pattern, Expr::Variable(_) | Expr::This | Expr::Constant(_) | Expr::Default(_)) {
        return false;
    }
    let source = graph.clone();
    let matcher = Matcher { context, body, graph: &source, values, movable: &HashMap::new() };
    let mut changed: Vec<(Expr, Expr)> = Vec::new();
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            // The result of a method cannot be changed.
            if let Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) = part {
                let mut target = &mut **target;
                loop {
                    if let Some((_, old)) = changed.iter().find(|(new, _)| *new == *target) {
                        *target = old.clone();
                    }
                    match target {
                        Expr::Field(Some(object), field) if context.code.is_value_type(&field.owner) => target = object,
                        _ => break,
                    }
                }
                return;
            }
            if matches!(part, Expr::Variable(_)) || std::mem::discriminant(part) != std::mem::discriminant(&pattern) {
                return;
            }
            let mut known = new.clone();
            if matcher.unify(&mut known, &pattern, part)
                && known.parameters.iter().all(Option::is_some)
                && let Some(call) = matcher.call(&known, bodies)
            {
                changed.push((call.clone(), std::mem::replace(part, call)));
            }
        });
    });
    !changed.is_empty()
}
