//! Turns the instructions of methods into C#.

use std::collections::HashMap;
use std::sync::Arc;

use ripper_io::{Error, Result};

use crate::arm64::decoder::Instruction;
use crate::arm64::lifter::{self, Lifted};
use crate::arm64::program::Program;
use crate::ast::*;
use crate::il::{IlSource, definition_ref, own_type};
use crate::model::*;
use crate::names::parameter_names;
use crate::source::BodySource;

pub(crate) mod access;
mod assigned;
mod casts;
mod closures;
mod conform;
mod constructors;
mod engine;
pub(crate) mod flow;
mod handlers;
mod inlined;
mod known;
mod library;
mod loops;
pub mod machines;
mod operators;
mod patterns;
mod pins;
mod polish;
mod rules;
mod split;
pub(crate) mod stack;
mod structure;
mod switches;
pub(crate) mod tree;
pub(crate) mod types;
mod variables;
mod whole;

use flow::{Simplifier, simplify_expression, variable_assignment};
use machines::Machine;
use stack::{End, Graph, Layout};
use types::Context;

pub use access::Accessors;
pub use constructors::Template;
pub use engine::{HELPER, HELPER_SOURCE};
pub use inlined::Bodies;
pub(crate) use rules::derives;

/// The flag of types whose static fields can get their values at any time before they are used
const BEFORE_FIELD_INIT: u32 = 0x10_0000;

/// Creates the C# code of methods from .NET instructions or from ARM64 code.
pub struct Decompiler {
    code: Arc<Code>,
    source: Source,
}

/// Where the instructions of methods come from
enum Source {
    Il(Box<dyn IlSource>),
    Arm64(Box<Program>),
}

/// The code of a method before lambda expressions and names are added
struct ReadBlock {
    /// The number of the variable for the first parameter
    first_parameter: VarId,
    block: Block,
    is_async: bool,
}

impl Decompiler {
    pub fn new(code: Arc<Code>, il: Box<dyn IlSource>) -> Self {
        Self { code, source: Source::Il(il) }
    }

    /// Recovers the methods of a game which was built with IL2CPP.
    pub fn for_program(program: Program) -> Self {
        Self { code: program.code.clone(), source: Source::Arm64(Box::new(program)) }
    }

    /// The parts of a method which cannot be recovered, with their distance from the start
    pub fn gaps(&self, id: MethodId) -> Result<Vec<(u64, String)>> {
        let Source::Arm64(program) = &self.source else { return Ok(Vec::new()) };
        let owner = own_type(&self.code, id.owner);
        let method = definition_ref(&self.code, owner.clone(), id, Vec::new());
        let mut context = Context { code: &self.code, owner, variables: Vec::new(), parameters: method.parameters.len() };
        let first = self.add_parameters(&mut context, id, &method);
        Ok(self.lift(program, &mut context, id, &method, first)?.gaps)
    }

    /// Whether a method has code in the game
    pub fn has_code(&self, id: MethodId) -> bool {
        self.definition(id).body != Body::None || matches!(&self.source, Source::Arm64(program) if program.own_address(id).is_some())
    }

    /// The instructions of a method in the program
    pub fn instructions(&self, id: MethodId) -> Vec<Instruction> {
        let Source::Arm64(program) = &self.source else { return Vec::new() };
        program.own_address(id).map(|a| program.function(a)).unwrap_or_default()
    }

    /// The bytes of an instruction of a native method
    pub fn word(&self, id: MethodId, distance: u64) -> Option<u32> {
        let Source::Arm64(program) = &self.source else { return None };
        program.il2cpp.binary.u32(program.own_address(id)? + distance).ok()
    }

    fn lift(&self, program: &Program, context: &mut Context, id: MethodId, method: &MethodRef, first: VarId) -> Result<Lifted> {
        let address = program.own_address(id).ok_or_else(|| Error::new("the method has no code of its own"))?;
        self.lift_at(program, context, method, first, address)
    }

    /// Reads the code of a method at an address, which can be one of several for a generic method.
    fn lift_at(&self, program: &Program, context: &mut Context, method: &MethodRef, first: VarId, address: u64) -> Result<Lifted> {
        let data = |field: &FieldRef| program.field_data(field);
        lifter::lift(program, context, Arc::new(method.clone()), first, &data, address).map_err(|e| Error::new(e.0))
    }

    fn add_parameters(&self, context: &mut Context, id: MethodId, method: &MethodRef) -> VarId {
        let definition = self.definition(id);
        let first = context.variables.len() as VarId;
        for (index, (name, var_type)) in parameter_names(definition).into_iter().zip(&method.parameters).enumerate() {
            let reference = ReferenceKind::new(definition.parameters.get(index).map_or(0, |p| p.flags));
            context.variables.push(Variable { name, var_type: var_type.clone(), is_temporary: false, reference });
        }
        first
    }

    fn definition(&self, id: MethodId) -> &Method {
        &self.code.get(id.owner).methods[id.index as usize]
    }

    /// Reads the instructions of a method. The object is that of the context.
    fn read_graph(&self, context: &mut Context, method: &MethodRef) -> Result<(Graph, VarId)> {
        let id = method.id.ok_or_else(|| Error::new("the method is not in the game"))?;
        let il = match &self.source {
            Source::Il(il) => il,
            Source::Arm64(program) => {
                let is_own = method.owner.arguments().iter().enumerate().all(|(i, t)| *t == Type::TypeParameter(i as u16));
                let address = if is_own && method.arguments.is_empty() {
                    program.own_address(id)
                } else {
                    program.instance_address(id, method.owner.arguments(), &method.arguments)
                };
                let address = address.ok_or_else(|| Error::new("the method has no code of its own"))?;
                let first_argument = self.add_parameters(context, id, method);
                let mut graph = self.lift_at(program, context, method, first_argument, address)?.graph;
                graph.count_edges();
                split::split_variables(context, &mut graph, first_argument + method.parameters.len() as VarId);
                library::restore_list_calls(&self.code, &method.owner, &mut graph);
                crate::arm64::cleanup::remove_unused(context, &mut graph);
                flow::remove_delegate_caches(&mut graph);
                thread_returns(&mut graph);
                return Ok((graph, first_argument));
            }
        };
        let mut body = il.read(id)?.ok_or_else(|| Error::new("the method has no code"))?;
        body.substitute(method.owner.arguments(), &method.arguments);
        let first_argument = self.add_parameters(context, id, method);
        let first_local = context.variables.len() as VarId;
        let locals = std::mem::take(&mut body.locals);
        context.variables.extend(locals.into_iter().map(|var_type| Variable {
            name: String::new(),
            var_type,
            is_temporary: false,
            reference: ReferenceKind::Ref,
        }));
        let layout = Layout { has_this: !method.is_static, first_argument, first_local, result: method.result.clone() };
        let mut graph = stack::build(context, &body, layout, &|field| il.field_data(field))?;
        flow::remove_delegate_caches(&mut graph);
        thread_returns(&mut graph);
        Ok((graph, first_argument))
    }

    fn read_block(&self, context: &mut Context, method: &MethodRef) -> Result<ReadBlock> {
        let (mut graph, first_parameter) = self.read_graph(context, method)?;
        let first_local = first_parameter + method.parameters.len() as VarId;
        let mut kind = None;
        if let Some(creation) = machines::find_creation(context, &graph)
            && let Some(machine) = self.read_machine(context, &creation)
        {
            graph = machine;
            kind = Some(creation.kind);
        } else {
            self.restore_calls(context, &mut graph, method.id);
        }
        if matches!(self.source, Source::Arm64(_)) {
            operators::write_operators(context, &mut graph);
        }
        rename_backing_fields(&mut graph);
        if matches!(self.source, Source::Arm64(_)) {
            known::follow_numbers(&mut graph, context.variables.len(), first_local);
        }
        fold(context, &mut graph);
        switches::restore_switches(&mut graph);
        graph.count_edges();
        split::split_variables(context, &mut graph, first_local);
        for _ in 0..50 {
            Simplifier { context, graph: &mut graph, usages: Vec::new() }.run();
            if kind != Some(Machine::Async) || !machines::restore_awaits(context, &mut graph) {
                break;
            }
            // The ways on which the method paused are gone.
            if matches!(self.source, Source::Arm64(_)) {
                known::follow_numbers(&mut graph, context.variables.len(), first_local);
                crate::arm64::cleanup::remove_unused(context, &mut graph);
            }
        }
        let mut block = structure::structure(&mut graph).ok_or_else(|| Error::new("the code is nested too deeply"))?;
        block.splice(0..0, graph.notes.drain(..).map(Stmt::Comment));
        if kind == Some(Machine::Iterator) {
            restore_yield(&mut block);
        }
        Ok(ReadBlock { first_parameter, block, is_async: kind == Some(Machine::Async) })
    }

    /// Reads the code of a method with `yield` or `await`.
    fn read_machine<'a>(&self, context: &mut Context<'a>, creation: &machines::Creation) -> Option<Graph> {
        let id = self.code.definition(&creation.machine)?;
        let index = self.code.get(id).methods.iter().position(|m| m.name.ends_with("MoveNext"))? as u32;
        let method = definition_ref(&self.code, creation.machine.clone(), MethodId { owner: id, index }, Vec::new());
        let owner = std::mem::replace(&mut context.owner, creation.machine.clone());
        let count = context.variables.len();
        let result = self.restore_machine(context, creation, &method);
        context.owner = owner;
        let Some(mut graph) = result else {
            context.variables.truncate(count);
            return None;
        };
        machines::Fields::new(context, &creation.machine, &creation.values).replace(context, &mut graph);
        Some(graph)
    }

    fn restore_machine(&self, context: &mut Context, creation: &machines::Creation, method: &MethodRef) -> Option<Graph> {
        let read = self.read_graph(context, method);
        let (mut graph, _) = read.ok()?;
        match creation.kind {
            Machine::Async => {
                machines::restore_async(context, &mut graph);
                self.restore_calls(context, &mut graph, method.id);
                machines::restore_result(context, &mut graph);
                fold(context, &mut graph);
                machines::restore_awaits(context, &mut graph);
                handlers::restore_handlers(context, &mut graph);
            }
            Machine::Iterator => {
                self.restore_calls(context, &mut graph, method.id);
                let mut read = |context: &mut Context, method: &MethodRef| self.read_graph(context, method).ok().map(|r| r.0);
                if !machines::restore_iterator(&mut graph, context, &mut read) {
                    return None;
                }
            }
        }
        graph.count_edges();
        Some(graph)
    }

    /// Turns the code of a method into C#.
    pub fn decompile(&self, id: MethodId) -> Result<MethodBody> {
        let owner = own_type(&self.code, id.owner);
        let method = definition_ref(&self.code, owner.clone(), id, Vec::new());
        let mut context = Context { code: &self.code, owner, variables: Vec::new(), parameters: method.parameters.len() };
        let ReadBlock { mut block, is_async, .. } = self.read_block(&mut context, &method)?;
        closures::Closures::new(self, &mut context).run(&mut block);
        whole::join_fields(&context, &mut block);
        self.use_properties(&context, &mut block);
        if matches!(self.source, Source::Arm64(_)) {
            engine::restore_members(&mut context, &mut block);
            loops::restore_loops(&mut context, &mut block);
        }
        polish::polish(&mut context, &mut block);
        if matches!(self.source, Source::Arm64(_)) {
            operators::restore_operators(&context, &mut block);
        }
        if matches!(self.source, Source::Arm64(_)) {
            whole::join_fields(&context, &mut block);
            engine::hide_members(&mut context, &mut block);
        }
        if &*method.name == "Finalize" && method.parameters.is_empty() {
            unwrap_finalizer(&mut block);
        }
        let result = if is_async { task_result(&method.result) } else { method.result.clone() };
        casts::add_casts(&context, &mut block, &result, self.definition(id));
        if matches!(self.source, Source::Arm64(_)) {
            patterns::restore_patterns(&mut context, &mut block);
        }
        if matches!(self.source, Source::Arm64(_)) {
            conform::separate_copies(&mut context, &mut block);
        }
        conform::call_managed(&context, &mut block);
        rules::apply(&context, &mut block, &result);
        conform::conform(&context, &mut block, &result, self.definition(id));
        pins::add_pins(&mut context, &mut block);
        let mut constructor_call = if &*method.name == ".ctor" { take_constructor_call(&context, &mut block) } else { None };
        // Native code can leave out constructors in between, and C# cannot.
        let parent = self.code.get(id.owner).parent.as_ref().and_then(|p| self.code.definition(p));
        let is_distant = |call: &ConstructorCall| call.is_base && self.code.definition(&call.method.owner) != parent;
        if constructor_call.as_ref().is_some_and(is_distant) {
            constructor_call = None;
        }
        if constructor_call.is_none() && &*method.name == ".ctor" {
            constructor_call = self.base_constructor(&context, &mut block);
        }
        if let Some(call) = &mut constructor_call {
            inline_arguments(&context, call, &mut block);
            rules::overload(&context, &call.method, &mut call.arguments);
        }
        let mut body = MethodBody { variables: Vec::new(), block, is_async, constructor_call, is_unsafe: false };
        body.is_unsafe = rules::is_unsafe(&context, &body);
        rules::read_only_references(&mut context, self.definition(id), &mut body.block);
        body.variables = context.variables;
        Ok(body)
    }

    /// Adds declarations and names, which have to be the last changes.
    fn finish(&self, id: MethodId, body: &mut MethodBody) {
        let mut context = Context {
            code: &self.code,
            owner: own_type(&self.code, id.owner),
            variables: std::mem::take(&mut body.variables),
            parameters: self.definition(id).parameters.len(),
        };
        variables::name_variables(&mut context, &body.block);
        variables::declare(&context, &mut body.block);
        let method = self.definition(id);
        let result = if body.is_async { task_result(&method.return_type) } else { method.return_type.clone() };
        let has_values = body.constructor_call.as_ref().is_some_and(|c| !c.is_base);
        assigned::complete(&context, method, &result, has_values, &mut body.block);
        body.variables = context.variables;
    }

    /// Moves the first values of fields from the constructors to the fields.
    fn take_field_values(&self, id: TypeId, bodies: &mut TypeBodies) {
        let definition = self.code.get(id);
        let is_value = |value: &Expr| {
            let mut result = true;
            value.visit(&mut |part| result &= !matches!(part, Expr::Variable(_) | Expr::This | Expr::Base));
            result
        };
        // The field and the value of the statements at the start
        let leading = |body: &MethodBody, is_static: bool| -> Vec<(u32, Expr)> {
            let mut result = Vec::new();
            for statement in &body.block {
                let Stmt::Expr(Expr::Assign(None, target, value)) = statement else { break };
                let Expr::Field(object, field) = &**target else { break };
                let is_own = if is_static { object.is_none() } else { object.as_deref() == Some(&Expr::This) };
                match field.id {
                    Some((owner, index)) if owner == id && is_own && is_value(value) && !result.iter().any(|(i, _)| *i == index) => {
                        result.push((index, (**value).clone()));
                    }
                    _ => break,
                }
            }
            result
        };
        let index_of = |name: &str| definition.methods.iter().position(|m| &*m.name == name).map(|i| i as u32);
        let take = |bodies: &mut TypeBodies, methods: &[u32], values: Vec<(u32, Expr)>, source: u32| {
            let count = values.len();
            let variables = bodies.methods[&source].variables.clone();
            for (field, value) in values {
                let body = MethodBody { variables: variables.clone(), block: vec![Stmt::Expr(value)], ..Default::default() };
                bodies.fields.insert(field, body);
            }
            for method in methods {
                if let Some(body) = bodies.methods.get_mut(method) {
                    body.block.drain(..count);
                }
            }
        };
        if definition.kind == Kind::Class {
            let constructors: Vec<u32> = definition
                .methods
                .iter()
                .enumerate()
                .filter(|(_, m)| &*m.name == ".ctor")
                .map(|(i, _)| i as u32)
                .filter(|i| bodies.methods.get(i).is_none_or(|b| b.constructor_call.as_ref().is_none_or(|c| c.is_base)))
                .collect();
            let lists: Option<Vec<Vec<(u32, Expr)>>> = constructors
                .iter()
                .map(|i| {
                    let body = bodies.methods.get(i)?;
                    // Only what is in front of the call of the other constructor belongs to the fields.
                    let count = body.constructor_call.as_ref().map_or(0, |c| c.position);
                    let mut list = leading(body, false);
                    list.truncate(count);
                    Some(list)
                })
                .collect();
            if let Some(lists) = lists
                && let Some((first, others)) = lists.split_first()
            {
                let count = others.iter().map(|o| first.iter().zip(o).take_while(|(a, b)| a == b).count()).min().unwrap_or(first.len());
                take(bodies, &constructors, first[..count].to_vec(), constructors[0]);
            }
        }
        if let Some(index) = index_of(".cctor").filter(|_| definition.flags & BEFORE_FIELD_INIT != 0)
            && let Some(body) = bodies.methods.get(&index)
        {
            let values = leading(body, true);
            take(bodies, &[index], values, index);
        }
    }
}

impl BodySource for Decompiler {
    fn bodies(&self, of: TypeId) -> TypeBodies {
        let mut result = TypeBodies::default();
        let methods = &self.code.get(of).methods;
        for (index, method) in methods.iter().enumerate() {
            if !self.has_code(MethodId { owner: of, index: index as u32 }) {
                continue;
            }
            if method.name.ends_with("$BurstManaged") {
                continue;
            }
            let managed = methods.iter().position(|m| {
                m.name.strip_suffix("$BurstManaged") == Some(&*method.name)
                    && m.parameters.len() == method.parameters.len()
                    && m.parameters.iter().zip(&method.parameters).all(|(a, b)| a.parameter_type == b.parameter_type)
            });
            let id = MethodId { owner: of, index: managed.unwrap_or(index) as u32 };
            // An error in one method must not stop the export of all others.
            let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.decompile(id)));
            if let Ok(Ok(body)) = body {
                result.methods.insert(index as u32, body);
            }
        }
        self.take_field_values(of, &mut result);
        for (&index, body) in &mut result.methods {
            self.finish(MethodId { owner: of, index }, body);
        }
        for body in result.fields.values_mut() {
            let mut context = Context {
                code: &self.code,
                owner: own_type(&self.code, of),
                variables: std::mem::take(&mut body.variables),
                parameters: 0,
            };
            variables::name_variables(&mut context, &body.block);
            variables::declare(&context, &mut body.block);
            body.variables = context.variables;
        }
        result
    }
}

/// The type of the values which an asynchronous method returns
fn task_result(task: &Type) -> Type {
    task.arguments().last().cloned().unwrap_or(Type::VOID)
}

/// `result = x; goto end; … end: return result;` as `return x;`
fn thread_returns(graph: &mut Graph) {
    let ends: HashMap<usize, Expr> = graph
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, node)| match &node.end {
            End::Return(Some(value @ Expr::Variable(_))) if node.statements.is_empty() => Some((i, value.clone())),
            _ => None,
        })
        .collect();
    for node in &mut graph.nodes {
        if let End::Jump(next) = node.end
            && let Some(Expr::Variable(result)) = ends.get(&next)
            && let Some((variable, value)) = node.statements.last().and_then(variable_assignment)
            && variable == *result
        {
            node.end = End::Return(Some(value.clone()));
            node.statements.pop();
        }
    }
}

/// Follows jumps whose conditions are known.
fn fold(context: &Context, graph: &mut Graph) {
    for node in &mut graph.nodes {
        if let Some(value) = node.end.expression_mut() {
            value.transform(&mut |part| simplify_expression(context, part));
        }
        let next = match &node.end {
            End::Branch(Expr::Constant(Constant::Bool(value)), yes, no) => Some(if *value { *yes } else { *no }),
            End::Switch(value, cases, other) => {
                value.as_int().map(|value| cases.iter().find(|(label, _)| label.as_int() == Some(value)).map_or(*other, |c| c.1))
            }
            _ => None,
        };
        if let Some(next) = next {
            node.end = End::Jump(next);
        }
    }
}

/// The fields of properties without own code have the names of the properties.
fn rename_backing_fields(graph: &mut Graph) {
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part| {
            if let Expr::Field(_, field) = part
                && let Some(name) = field.name.strip_prefix('<').and_then(|n| n.strip_suffix(">k__BackingField"))
            {
                let name: Arc<str> = name.into();
                Arc::make_mut(field).name = name;
            }
            if let Expr::New(_, _, members) = part {
                for member in members {
                    if let Initializer::Member(name, _) = member
                        && let Some(property) = name.strip_prefix('<').and_then(|n| n.strip_suffix(">k__BackingField"))
                    {
                        *name = property.into();
                    }
                }
            }
        });
    });
}

/// `return` does not exist in iterators.
fn restore_yield(block: &mut Block) {
    let mut has_yield = false;
    fn change(block: &mut Block, has_yield: &mut bool) {
        for statement in block {
            match statement {
                Stmt::Return(_) => {
                    *statement = Stmt::YieldBreak;
                    *has_yield = true;
                }
                Stmt::YieldReturn(_) => *has_yield = true,
                other => other.blocks_mut(&mut |inner| change(inner, has_yield)),
            }
        }
    }
    change(block, &mut has_yield);
    if !has_yield {
        block.push(Stmt::YieldBreak);
    }
}

/// `~Name()` calls the finalizer of the parent on its own.
fn unwrap_finalizer(block: &mut Block) {
    let is_call =
        |s: &Stmt| matches!(s, Stmt::Expr(Expr::Call(Some(target), method, _)) if **target == Expr::Base && &*method.name == "Finalize");
    if let [Stmt::Try(_, catches, Some(last)), rest @ ..] = block.as_mut_slice()
        && catches.is_empty()
        && matches!(last.as_slice(), [call] if is_call(call))
        && rest.iter().all(|s| matches!(s, Stmt::Return(None)))
        && let Stmt::Try(inner, ..) = block.swap_remove(0)
    {
        *block = inner;
    }
}

/// There can be no statements in front of the call of another constructor.
fn inline_arguments(context: &Context, call: &mut ConstructorCall, block: &mut Block) {
    let mut replace = |variable: VarId, value: &Expr| {
        let mut is_used = false;
        for argument in &mut call.arguments {
            argument.transform(&mut |part| {
                if *part == Expr::Variable(variable) {
                    *part = value.clone();
                    is_used = true;
                }
            });
        }
        is_used
    };
    for index in (0..call.position).rev() {
        if let Some((variable, value)) = block.get(index).and_then(variable_assignment)
            && replace(variable, value)
            && tree::count_in(block, variable) == 1
        {
            block.remove(index);
            call.position -= 1;
        }
    }
    let mut left = Vec::new();
    call.arguments.iter().for_each(|a| {
        a.visit(&mut |part| {
            if let Expr::Variable(variable) = part
                && !context.is_parameter(*variable)
            {
                left.push(*variable);
            }
        });
    });
    for variable in left {
        for argument in &mut call.arguments {
            argument.transform(&mut |part| {
                if *part == Expr::Variable(variable) {
                    *part = Expr::Default(context.variable_type(variable));
                }
            });
        }
    }
}

/// Removes the call of another constructor from the statements.
fn take_constructor_call(context: &Context, block: &mut Block) -> Option<ConstructorCall> {
    let position = block.iter().position(|statement| {
        matches!(statement, Stmt::Expr(Expr::Call(Some(target), method, _))
            if &*method.name == ".ctor" && matches!(**target, Expr::This | Expr::Base))
    })?;
    let Stmt::Expr(Expr::Call(Some(target), method, arguments)) = block.remove(position) else { return None };
    // Native code can leave out a constructor in between.
    let is_base = *target == Expr::Base || context.code.definition(&method.owner) != context.code.definition(&context.owner);
    Some(ConstructorCall { is_base, method, arguments, position })
}
