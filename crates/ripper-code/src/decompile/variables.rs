//! Declares variables where they are used and gives them names.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::flow::variable_assignment;
use super::tree::*;
use super::types::Context;
use crate::ast::*;
use crate::model::*;
use crate::names::short_name;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    None,
    /// The variable has a value after it on every way.
    Written,
    /// The variable can be read before it has a value.
    Read,
    /// The code does not go on after it.
    Left,
}

/// Adds declarations of all variables of a method.
pub fn declare(context: &Context, block: &mut Block) {
    let mut declared = HashSet::new();
    declared.extend(0..context.parameters as VarId);
    all_bound(block, &mut declared);
    declare_in(context, block, &mut declared);
}

fn used(statement: &Stmt) -> HashSet<VarId> {
    let mut result = HashSet::new();
    visit_variables(statement, &mut |v| {
        result.insert(v);
    });
    result
}

/// All variables which are declared by statements like `foreach` or are parameters of lambda expressions
fn all_bound(block: &[Stmt], declared: &mut HashSet<VarId>) {
    for statement in block {
        bound(statement, declared);
        statement.expressions(&mut |value| {
            visit_expression(value, &mut |part| {
                if let Expr::Lambda(lambda) = part {
                    all_bound(&lambda.block, declared);
                }
            });
        });
        statement.blocks(&mut |inner| all_bound(inner, declared));
        if let Stmt::LocalFunction(function) = statement {
            all_bound(&function.block, declared);
        }
    }
}

/// The variables which a statement declares itself for the code in it
fn bound(statement: &Stmt, declared: &mut HashSet<VarId>) {
    own_variables(statement, &mut |v| {
        declared.insert(v);
    });
    if let Stmt::LocalFunction(function) = statement {
        declared.extend(&function.parameters);
    }
    let mut lambdas = |value: &Expr| {
        visit_expression(value, &mut |part| match part {
            Expr::Lambda(lambda) => declared.extend(&lambda.parameters),
            Expr::Is(_, _, Some(variable)) => {
                declared.insert(*variable);
            }
            _ => {}
        });
    };
    statement.expressions(&mut lambdas);
}

fn declare_in(context: &Context, block: &mut Block, declared: &mut HashSet<VarId>) {
    // `if (!(value is Type name)) return;` declares the name for the statements behind it, too.
    for statement in block.iter() {
        if let Stmt::If(condition, ..) = statement {
            visit_expression(condition, &mut |part| {
                if let Expr::Is(_, _, Some(variable)) = part {
                    declared.insert(*variable);
                }
            });
        }
    }
    let uses: Vec<HashSet<VarId>> = block.iter().map(used).collect();
    let mut places: HashMap<VarId, (usize, usize)> = HashMap::new();
    for (index, variables) in uses.iter().enumerate() {
        for &variable in variables.iter().filter(|v| !declared.contains(v)) {
            places.entry(variable).and_modify(|p| p.1 += 1).or_insert((index, 1));
        }
    }
    let mut places: Vec<(VarId, usize, usize)> = places.into_iter().map(|(v, (index, count))| (v, index, count)).collect();
    // Later declarations are inserted first, so that the numbers of the statements stay right.
    places.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(b.0.cmp(&a.0)));
    for (variable, index, count) in places {
        if count == 1 && can_be_inside(context, &block[index], variable) {
            continue;
        }
        declared.insert(variable);
        if let Some((written, value)) = variable_assignment(&block[index])
            && written == variable
            && count_in_expression(value, variable) == 0
        {
            let value = value.clone();
            block[index] = Stmt::Declare(variable, Some(value));
            continue;
        }
        if count == 1
            && let Stmt::For(start, ..) = &mut block[index]
            && let [first] = start.as_mut_slice()
            && let Some((written, value)) = variable_assignment(first)
            && written == variable
        {
            *first = Stmt::Declare(variable, Some(value.clone()));
            continue;
        }
        let of = &context.variables[variable as usize].var_type;
        let is_needed = matches!(access(context, &block[index..], variable), Access::Read);
        let is_reference = matches!(of, Type::Reference(_));
        let value = (is_needed && !is_reference)
            .then(|| if context.code.is_value_type(of) || !is_class(context, of) { Expr::Default(of.clone()) } else { Expr::NULL });
        block.insert(index, Stmt::Declare(variable, value));
    }
    for statement in block.iter_mut() {
        statement.expressions_mut(&mut |value| {
            transform_lambdas(value, &mut |lambda| declare_in(context, &mut lambda.block, declared));
        });
        statement.blocks_mut(&mut |inner| declare_in(context, inner, declared));
        if let Stmt::LocalFunction(function) = statement {
            declare_in(context, &mut Arc::make_mut(function).block, declared);
        }
    }
}

fn is_class(context: &Context, of: &Type) -> bool {
    match of {
        Type::Array(_) | Type::Matrix(..) => true,
        Type::TypeParameter(_) | Type::MethodParameter(_) => false,
        other => !context.code.is_value_type(other),
    }
}

/// Changes the outermost lambda expressions in an expression.
fn transform_lambdas(value: &mut Expr, action: &mut dyn FnMut(&mut Lambda)) {
    if let Expr::Lambda(lambda) = value {
        action(Arc::make_mut(lambda));
        return;
    }
    value.parts_mut(&mut |part| transform_lambdas(part, action));
}

/// Whether a variable can be declared in one of the blocks of a statement
fn can_be_inside(context: &Context, statement: &Stmt, variable: VarId) -> bool {
    let mut lambdas = 0;
    let mut direct = 0;
    let mut has_first_read = false;
    statement.expressions(&mut |value| {
        direct += outside_lambdas(value, variable);
        visit_outer_lambdas(value, &mut |lambda| {
            if count_in(&lambda.block, variable) > 0 {
                lambdas += 1;
                has_first_read |= access(context, &lambda.block, variable) == Access::Read;
            }
        });
    });
    if direct > 0 {
        return false;
    }
    let mut blocks = 0;
    let is_loop = matches!(statement, Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::Foreach(..));
    if let Stmt::For(start, ..) = statement
        && count_in(start, variable) > 0
    {
        return false;
    }
    statement.blocks(&mut |inner| {
        if count_in(inner, variable) > 0 {
            blocks += 1;
            // The value would be lost at the end of each round.
            has_first_read |= is_loop && access(context, inner, variable) == Access::Read;
        }
    });
    if let Stmt::LocalFunction(function) = statement {
        blocks += 1;
        has_first_read |= access(context, &function.block, variable) == Access::Read;
    }
    blocks + lambdas == 1 && !has_first_read
}

fn outside_lambdas(value: &Expr, variable: VarId) -> u32 {
    let mut result = 0;
    value.visit(&mut |part| result += u32::from(matches!(part, Expr::Variable(v) | Expr::Is(_, _, Some(v)) if *v == variable)));
    result
}

fn visit_outer_lambdas(value: &Expr, action: &mut dyn FnMut(&Lambda)) {
    value.visit(&mut |part| {
        if let Expr::Lambda(lambda) = part {
            action(lambda);
        }
    });
}

/// What happens first with a variable in a block
fn access(context: &Context, block: &[Stmt], variable: VarId) -> Access {
    let result = list_access(context, block, variable);
    if result == Access::Written && reads_after_label(context, block, variable) {
        return Access::Read;
    }
    result
}

/// Whether a jump can lead to code which reads a variable, so that it maybe has no value yet
fn reads_after_label(context: &Context, block: &[Stmt], variable: VarId) -> bool {
    block.iter().enumerate().any(|(index, statement)| {
        if matches!(statement, Stmt::Label(_)) {
            return list_access(context, &block[index + 1..], variable) == Access::Read;
        }
        let mut result = false;
        statement.blocks(&mut |inner| result |= reads_after_label(context, inner, variable));
        result
    })
}

fn list_access(context: &Context, block: &[Stmt], variable: VarId) -> Access {
    for statement in block {
        let result = statement_access(context, statement, variable);
        if result != Access::None {
            return result;
        }
    }
    Access::None
}

/// What happens if one of several blocks is run
fn join(results: &[Access]) -> Access {
    if results.contains(&Access::Read) {
        Access::Read
    } else if results.iter().all(|r| *r == Access::Left) && !results.is_empty() {
        Access::Left
    } else if results.iter().all(|r| matches!(r, Access::Written | Access::Left)) {
        Access::Written
    } else {
        Access::None
    }
}

/// A block which is maybe not run, or not to its end: only reading matters.
fn maybe(result: Access) -> Access {
    if result == Access::Read { Access::Read } else { Access::None }
}

fn statement_access(context: &Context, statement: &Stmt, variable: VarId) -> Access {
    let expression = |value: &Expr| expression_access(context, value, variable);
    let list = |block: &[Stmt]| list_access(context, block, variable);
    match statement {
        Stmt::Expr(value) | Stmt::Declare(_, Some(value)) | Stmt::YieldReturn(value) => expression(value),
        Stmt::If(condition, a, b) => match expression(condition) {
            Access::None => join(&[list(a), list(b)]),
            other => other,
        },
        Stmt::While(condition, body) => match expression(condition) {
            Access::None => {
                let inner = list(body);
                if *condition == Expr::bool(true) && !super::structure::has_break(body) && inner != Access::None {
                    return inner;
                }
                // `break` can come before the variable gets a value.
                maybe(inner)
            }
            other => other,
        },
        Stmt::DoWhile(body, condition) => {
            let is_whole = !super::structure::has_break(body) && !super::structure::has_continue(body);
            match list(body) {
                Access::None => expression(condition),
                Access::Read => Access::Read,
                other if is_whole => other,
                _ => maybe(expression(condition)),
            }
        }
        Stmt::For(start, condition, steps, body) => {
            let first = list(start);
            if first != Access::None {
                return first;
            }
            if let Some(condition) = condition {
                let result = expression(condition);
                if result != Access::None {
                    return result;
                }
            }
            let inner = list(body);
            if inner == Access::Read || inner == Access::None && steps.iter().any(|s| expression(s) == Access::Read) {
                return Access::Read;
            }
            Access::None
        }
        Stmt::Foreach(_, value, body) => match expression(value) {
            Access::None => maybe(list(body)),
            other => other,
        },
        Stmt::Switch(value, parts) => match expression(value) {
            Access::None => {
                let mut results: Vec<Access> = parts
                    .iter()
                    .map(|(_, block)| {
                        let result = list(block);
                        // `break` before the end of the block
                        let is_early = block.split_last().is_some_and(|(_, rest)| super::structure::has_break(rest));
                        if is_early { maybe(result) } else { result }
                    })
                    .collect();
                if !parts.iter().any(|(labels, _)| labels.contains(&None)) {
                    results.push(Access::None);
                }
                // The end of a part leads to the code after the statement.
                results.iter_mut().zip(parts).for_each(|(r, (_, block))| {
                    if *r == Access::Left && matches!(block.last(), Some(Stmt::Break)) {
                        *r = Access::None;
                    }
                });
                join(&results)
            }
            other => other,
        },
        Stmt::Return(value) | Stmt::Throw(value) => match value.as_ref().map_or(Access::None, expression) {
            Access::Read => Access::Read,
            _ => Access::Left,
        },
        Stmt::YieldBreak | Stmt::Break | Stmt::Continue | Stmt::Goto(_) => Access::Left,
        Stmt::Try(body, catches, finally) => {
            let inner = list(body);
            if inner == Access::Read {
                return inner;
            }
            let handlers: Vec<Access> = catches.iter().map(|c| list(&c.block)).collect();
            if handlers.contains(&Access::Read) {
                return Access::Read;
            }
            let last = finally.as_ref().map_or(Access::None, |f| list(f));
            if last != Access::None {
                return last;
            }
            let mut all = handlers;
            all.push(inner);
            join(&all)
        }
        Stmt::Using(_, value, body) | Stmt::Fixed(_, value, body) | Stmt::Lock(value, body) => match expression(value) {
            Access::None => list(body),
            other => other,
        },
        // The function can be called before the variable has a value, but this is an error which was in no original code.
        Stmt::LocalFunction(_) | Stmt::Declare(_, None) | Stmt::Label(_) | Stmt::Comment(_) => Access::None,
    }
}

fn expression_access(context: &Context, value: &Expr, variable: VarId) -> Access {
    match value {
        Expr::Variable(v) if *v == variable => return Access::Read,
        Expr::Assign(op, target, inner) if matches!(**target, Expr::Variable(v) if v == variable) => {
            return match expression_access(context, inner, variable) {
                Access::None if op.is_none() => Access::Written,
                Access::None => Access::Read,
                other => other,
            };
        }
        Expr::Lambda(lambda) => {
            // Lambda expressions need a value for everything that they read.
            return maybe(if count_in(&lambda.block, variable) > 0 { list_access(context, &lambda.block, variable) } else { Access::None });
        }
        Expr::Binary(BinaryOp::AndAlso | BinaryOp::OrElse | BinaryOp::Coalesce, a, b) | Expr::NullConditional(a, b) => {
            return match expression_access(context, a, variable) {
                Access::None => maybe(expression_access(context, b, variable)),
                other => other,
            };
        }
        Expr::Conditional(condition, a, b) => {
            return match expression_access(context, condition, variable) {
                Access::None => join(&[expression_access(context, a, variable), expression_access(context, b, variable)]),
                other => other,
            };
        }
        Expr::Call(_, method, arguments) | Expr::New(method, arguments, _) => {
            // `out` gives the variable a value.
            let definition = method.id.map(|id| &context.code.get(id.owner).methods[id.index as usize]);
            let is_out = |index: usize| {
                definition.and_then(|d| d.parameters.get(index)).is_some_and(|p| {
                    p.flags & (parameter_flags::OUT | parameter_flags::IN) == parameter_flags::OUT
                        && matches!(p.parameter_type, Type::Reference(_))
                })
            };
            let mut result = Access::None;
            if let Expr::Call(Some(target), ..) = value {
                result = expression_access(context, target, variable);
            }
            let mut is_written = false;
            for (index, argument) in arguments.iter().enumerate() {
                if result != Access::None {
                    return result;
                }
                match argument {
                    Expr::AddressOf(inner) if is_out(index) && matches!(**inner, Expr::Variable(v) if v == variable) => is_written = true,
                    other => result = expression_access(context, other, variable),
                }
            }
            return if result == Access::None && is_written { Access::Written } else { result };
        }
        _ => {}
    }
    let mut result = Access::None;
    value.parts(&mut |part| {
        if result == Access::None {
            result = expression_access(context, part, variable);
        }
    });
    result
}

/// Names which are not in a list yet
struct Names {
    used: HashSet<String>,
}

impl Names {
    fn add(&mut self, name: &str) -> String {
        let mut result = name.to_owned();
        let mut number = 2;
        while !self.used.insert(result.clone()) {
            result = format!("{name}{number}");
            number += 1;
        }
        result
    }
}

/// `GameObject` as `gameObject` and `UIManager` as `uiManager`
fn camel_case(name: &str) -> String {
    let characters: Vec<char> = name.chars().collect();
    let count = characters.iter().take_while(|c| c.is_uppercase()).count();
    // The last capital letter belongs to the next word.
    let lower = if count > 1 && count < characters.len() { count - 1 } else { count };
    characters.iter().enumerate().flat_map(|(i, c)| if i < lower { c.to_lowercase().collect::<Vec<_>>() } else { vec![*c] }).collect()
}

fn singular(name: &str) -> Option<String> {
    let name = name.trim_start_matches('_');
    if let Some(rest) = name.strip_suffix("ies").filter(|r| r.len() > 1) {
        return Some(format!("{rest}y"));
    }
    for ending in ["sses", "xes", "ches", "shes"] {
        if name.ends_with(ending) {
            return Some(name[..name.len() - 2].to_owned());
        }
    }
    name.strip_suffix("List")
        .or_else(|| name.strip_suffix('s').filter(|r| !r.ends_with(['s', 'u', 'i'])))
        .filter(|r| r.len() > 1)
        .map(str::to_owned)
}

fn type_name(context: &Context, of: &Type) -> String {
    match of {
        Type::Primitive(primitive) => match primitive {
            Primitive::Bool => "flag",
            Primitive::Char => "c",
            Primitive::String => "text",
            Primitive::Object => "obj",
            Primitive::IntPtr | Primitive::UIntPtr => "pointer",
            _ => "num",
        }
        .to_owned(),
        Type::Array(_) | Type::Matrix(..) => "array".to_owned(),
        Type::Reference(inner) | Type::Pointer(inner) => type_name(context, inner),
        Type::TypeParameter(_) | Type::MethodParameter(_) => "val".to_owned(),
        Type::FunctionPointer => "pointer".to_owned(),
        _ => {
            let Some((_, name)) = context.code.name_of(of) else { return "obj".to_owned() };
            if name == "Nullable`1" {
                return of.arguments().first().map_or("value".to_owned(), |t| type_name(context, t));
            }
            let name = short_name(name);
            let mut characters = name.chars();
            let is_interface = characters.next() == Some('I') && characters.next().is_some_and(char::is_uppercase);
            let short = if is_interface { &name[1..] } else { name };
            let mut name = camel_case(short);
            if name == short {
                // The variable would hide the type.
                name.push_str("Value");
            }
            match name.trim_start_matches(|c: char| !c.is_alphabetic()) {
                "" => "obj".to_owned(),
                name => name.to_owned(),
            }
        }
    }
}

/// A name from where the value of a variable comes
fn value_name(context: &Context, value: &Expr) -> Option<String> {
    let clean = |name: &str| {
        let name = short_name(name.rsplit('.').next().unwrap_or(name)).trim_start_matches('_');
        let name = name.strip_prefix("m_").unwrap_or(name);
        let is_usable =
            name.len() > 1 && name.chars().all(|c| c.is_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_numeric());
        is_usable.then(|| camel_case(name))
    };
    match value {
        Expr::Cast(_, inner) | Expr::As(inner, _) => value_name(context, inner),
        Expr::Await(inner, _) => value_name(context, inner),
        Expr::Field(_, field) => clean(&field.name),
        Expr::Property(_, method, arguments) if arguments.is_empty() => {
            clean(crate::expression::property_name(&method.name)).filter(|n| !matches!(n.as_str(), "current" | "value" | "item"))
        }
        Expr::Call(_, method, _) => {
            if let [only] = method.arguments.as_slice()
                && method.result == *only
            {
                return Some(type_name(context, only)).filter(|n| n != "val");
            }
            let name = short_name(method.name.rsplit('.').next().unwrap_or(&method.name));
            ["Get", "Create", "Load", "Find", "Calculate", "Compute", "Build", "Read", "Make"]
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))
                .filter(|rest| rest.len() > 2 && rest.starts_with(char::is_uppercase))
                .and_then(clean)
        }
        _ => None,
    }
}

/// Gives names to all variables which have none. Parameters keep theirs.
pub fn name_variables(context: &mut Context, block: &Block) {
    let mut usages = vec![false; context.variables.len()];
    block.iter().for_each(|s| visit_variables(s, &mut |v| usages[v as usize] = true));
    let mut hints: HashMap<VarId, String> = HashMap::new();
    let mut counters: Vec<VarId> = Vec::new();
    let mut parameters: HashSet<VarId> = HashSet::new();
    find_hints(context, block, &mut hints, &mut counters);
    visit_block(block, &mut |part| match part {
        Expr::Assign(None, target, value) => {
            if let Expr::Variable(variable) = **target
                && !hints.contains_key(&variable)
                && let Some(name) = value_name(context, value)
            {
                hints.insert(variable, name);
            }
        }
        Expr::Lambda(lambda) => parameters.extend(&lambda.parameters),
        _ => {}
    });
    let mut names = Names { used: HashSet::new() };
    for (index, variable) in context.variables.iter().enumerate() {
        if index < context.parameters {
            names.used.insert(variable.name.clone());
        }
    }
    let order = first_uses(block);
    let mut all: Vec<VarId> = order;
    all.extend(parameters.iter().copied().filter(|p| !usages[*p as usize]));
    let mut is_named = HashSet::new();
    for variable in all {
        if context.is_parameter(variable) || !is_named.insert(variable) {
            continue;
        }
        let known = &context.variables[variable as usize];
        let known_name = known.name.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '_');
        let is_usable = !known_name.is_empty()
            && known_name.chars().all(|c| c.is_alphanumeric() || c == '_')
            && !known_name.starts_with(|c: char| c.is_numeric());
        let is_whole = matches!(known.var_type, Type::Primitive(Primitive::I32));
        let name = if is_usable && !known.name.starts_with('<') {
            known_name.to_owned()
        } else if let Some(name) = hints.get(&variable) {
            name.clone()
        } else if counters.contains(&variable) && is_whole {
            ["i", "j", "k", "l", "m", "n"].iter().find(|n| !names.used.contains(**n)).unwrap_or(&"i").to_string()
        } else {
            type_name(context, &known.var_type)
        };
        let name = names.add(&name);
        context.variables[variable as usize].name = name;
    }
}

/// The variables in the order in which they are used
fn first_uses(block: &Block) -> Vec<VarId> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    fn walk(block: &[Stmt], add: &mut dyn FnMut(VarId)) {
        for statement in block {
            visit_variables(statement, add);
            statement.expressions(&mut |value| {
                visit_expression(value, &mut |part| {
                    if let Expr::Lambda(lambda) = part {
                        lambda.parameters.iter().for_each(|&p| add(p));
                    }
                });
            });
            statement.blocks(&mut |inner| walk(inner, add));
            if let Stmt::LocalFunction(function) = statement {
                function.parameters.iter().for_each(|&p| add(p));
                walk(&function.block, add);
            }
        }
    }
    walk(block, &mut |v| {
        if seen.insert(v) {
            result.push(v);
        }
    });
    result
}

fn find_hints(context: &Context, block: &[Stmt], hints: &mut HashMap<VarId, String>, counters: &mut Vec<VarId>) {
    for statement in block {
        match statement {
            Stmt::Declare(variable, Some(value)) => {
                if let Some(name) = value_name(context, value) {
                    hints.entry(*variable).or_insert(name);
                }
            }
            Stmt::For(_, _, steps, _) => {
                for step in steps {
                    if let Expr::Increment(_, _, target) = step
                        && let Expr::Variable(variable) = **target
                    {
                        counters.push(variable);
                    }
                }
            }
            Stmt::Foreach(variable, value, _) => {
                let name = value_name(context, value).as_deref().and_then(singular);
                hints.entry(*variable).or_insert_with(|| name.map_or("item".to_owned(), |n| camel_case(&n)));
            }
            Stmt::Try(_, catches, _) => {
                for variable in catches.iter().filter_map(|c| c.variable) {
                    hints.insert(variable, "ex".to_owned());
                }
            }
            _ => {}
        }
        statement.expressions(&mut |value| {
            visit_expression(value, &mut |part| {
                if let Expr::Lambda(lambda) = part {
                    find_hints(context, &lambda.block, hints, counters);
                }
            });
        });
        statement.blocks(&mut |inner| find_hints(context, inner, hints, counters));
        if let Stmt::LocalFunction(function) = statement {
            find_hints(context, &function.block, hints, counters);
        }
    }
}
