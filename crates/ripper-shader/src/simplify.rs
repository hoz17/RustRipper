//! Makes programs shorter and easier to read without changing what they do.

use std::collections::{HashMap, HashSet};

use crate::hlsl::visit_vars;
use crate::ir::*;
use crate::retype::retype;
use crate::split::{simple, split};
use crate::tidy::tidy;

/// The most operations which one expression has after others are put into it
const MAX_WEIGHT: usize = 16;

/// Runs all steps until nothing changes any more.
pub fn simplify(function: &mut Function) {
    outputs_to_locals(function);
    for _ in 0..12 {
        split(function);
        retype(function);
        let before = count(&function.body);
        tidy_all(&mut function.body);
        join_branches(&mut function.body);
        Folder::run(function);
        tidy_all(&mut function.body);
        join_branches(&mut function.body);
        if count(&function.body) == before {
            break;
        }
    }
    move_conditions(&mut function.body);
    split(function);
    // Values which belong together have the same variable only now.
    tidy_all(&mut function.body);
    remove_unused(function);
    name_locals(function);
}

fn count(body: &[Stmt]) -> usize {
    let mut result = 0;
    for_each_statement(body, &mut |_| result += 1);
    result
}

fn tidy_all(body: &mut [Stmt]) {
    for statement in body {
        statement.for_each_expr_mut(&mut tidy);
        statement.blocks_mut().into_iter().for_each(|block| tidy_all(block));
    }
}

/// The opposite of a truth value
pub fn negated(value: Expr) -> Expr {
    match value.kind {
        Kind::Unary(Unary::Not, inner) => *inner,
        Kind::Binary(op @ (Binary::Equal | Binary::NotEqual), left, right) => {
            Expr::new(Kind::Binary(op.opposite().unwrap_or(op), left, right), value.ty)
        }
        Kind::Binary(op, left, right) if op.opposite().is_some() && left.base() != Base::Float => {
            Expr::new(Kind::Binary(op.opposite().unwrap_or(op), left, right), value.ty)
        }
        kind => Expr::unary(Unary::Not, Expr::new(kind, value.ty)),
    }
}

/// Collects the outputs in local variables, and writes them once at the end. Local variables can be split.
fn outputs_to_locals(function: &mut Function) {
    let mut locals: HashMap<VarId, VarId> = HashMap::new();
    let mut order = Vec::new();
    for id in 0..function.variables.len() {
        let variable = &function.variables[id];
        if variable.storage == Storage::Output && matches!(variable.ty, Type::Vector(..)) {
            let local = Variable::new(variable.name.clone(), variable.ty.clone(), Storage::Local);
            locals.insert(id, function.add(local));
            order.push(id);
        }
    }
    let mut written = HashSet::new();
    for_each_statement(&function.body, &mut |s| {
        if let Stmt::Assign(target, _) = s {
            visit_vars(target, &mut |id| {
                written.insert(id);
            });
        }
    });
    let ends: Vec<Stmt> =
        order.iter().filter(|id| written.contains(id)).map(|id| Stmt::Assign(function.var(*id), function.var(locals[id]))).collect();
    fn change(value: &mut Expr, locals: &HashMap<VarId, VarId>) {
        if let Kind::Var(id) = &mut value.kind
            && let Some(local) = locals.get(id)
        {
            *id = *local;
        }
        value.for_each_mut(&mut |part| change(part, locals));
    }
    fn change_all(body: &mut Vec<Stmt>, locals: &HashMap<VarId, VarId>, ends: &[Stmt]) {
        for mut statement in std::mem::take(body) {
            statement.for_each_expr_mut(&mut |e| change(e, locals));
            statement.blocks_mut().into_iter().for_each(|b| change_all(b, locals, ends));
            if statement == Stmt::Return {
                body.extend(ends.iter().cloned());
            }
            body.push(statement);
        }
    }
    change_all(&mut function.body, &locals, &ends);
    let is_reachable = !matches!(function.body.last(), Some(Stmt::Return | Stmt::Discard));
    if is_reachable {
        function.body.extend(ends);
    }
}

/// Whether the value depends on neighboring pixels. It must not move into a condition.
fn needs_neighbors(value: &Expr) -> bool {
    let mut result = match &value.kind {
        Kind::Method(_, name, _) => matches!(*name, "Sample" | "SampleBias" | "SampleCmp"),
        Kind::Call(name, _) => name.starts_with("dd") || *name == "fwidth",
        _ => false,
    };
    value.for_each(&mut |part| result |= needs_neighbors(part));
    result
}

fn has_call(value: &Expr) -> bool {
    let mut result = matches!(value.kind, Kind::Method(..));
    value.for_each(&mut |part| result |= has_call(part));
    result
}

/// Writes loops which end if a condition is false so that they start with it: `while (c) { … }` instead of
/// `while (true) { if (c) { …; continue; } else { break; } }`.
fn move_conditions(body: &mut [Stmt]) {
    for statement in body {
        statement.blocks_mut().into_iter().for_each(|block| move_conditions(block));
        let Stmt::Loop(body) = statement else { continue };
        let is_end = |block: &[Stmt]| block == [Stmt::Break];
        let place = body.iter().position(|s| matches!(s, Stmt::If(_, yes, no) if is_end(no) || is_end(yes) && !no.is_empty()));
        if let Some(place) = place {
            let after = body.split_off(place + 1);
            let Some(Stmt::If(condition, yes, no)) = body.pop() else { unreachable!("the place was found") };
            let (condition, inner) = if is_end(&no) { (negated(condition), yes) } else { (condition, no) };
            body.push(Stmt::If(condition, vec![Stmt::Break], Vec::new()));
            body.extend(inner);
            body.extend(after);
        }
        remove_last_continue(body);
    }
}

/// The end of a loop continues with its start anyway.
fn remove_last_continue(body: &mut Vec<Stmt>) {
    if body.last() == Some(&Stmt::Continue) {
        body.pop();
    }
    if let Some(Stmt::If(_, yes, no)) = body.last_mut() {
        remove_last_continue(yes);
        remove_last_continue(no);
    }
}

/// `if (c) { x = a; } else { x = b; }` is `x = c ? a : b;`.
fn join_branches(body: &mut Vec<Stmt>) {
    for statement in body.iter_mut() {
        statement.blocks_mut().into_iter().for_each(join_branches);
        let Stmt::If(condition, yes, no) = statement else { continue };
        if yes.is_empty() && !no.is_empty() {
            *condition = negated(condition.clone());
            std::mem::swap(yes, no);
        }
        if let ([Stmt::Assign(a, x)], [Stmt::Assign(b, y)]) = (&yes[..], &no[..])
            && a == b
            && [x, y].iter().all(|v| !needs_neighbors(v) && !has_call(v) && v.weight() <= MAX_WEIGHT / 2)
            && !matches!(x.kind, Kind::Select(..))
        {
            let value = Expr::select(condition.clone(), x.clone(), y.clone());
            *statement = Stmt::Assign(a.clone(), value);
        }
    }
    body.retain(|s| !matches!(s, Stmt::If(_, yes, no) if yes.is_empty() && no.is_empty()));
}

/// Puts values where they are used.
struct Folder {
    /// How often each variable is written and read
    writes: Vec<u32>,
    reads: Vec<u32>,
    /// Variables which can have a new value at any time, such as buffers which are written
    is_changing: Vec<bool>,
}

impl Folder {
    fn run(function: &mut Function) {
        let count = function.variables.len();
        let mut folder = Folder { writes: vec![0; count], reads: vec![0; count], is_changing: vec![false; count] };
        for (id, variable) in function.variables.iter().enumerate() {
            folder.is_changing[id] = match &variable.ty {
                Type::Buffer(_, is_writable) => *is_writable,
                Type::Texture(texture) => texture.is_writable,
                _ => false,
            };
        }
        for_each_statement(&function.body, &mut |s| {
            s.for_each_expr(&mut |e| visit_vars(e, &mut |id| folder.reads[id] += 1));
            if let Stmt::Assign(target, _) = s
                && let Some((id, _)) = simple(target)
            {
                folder.writes[id] += 1;
                folder.reads[id] -= 1;
            }
        });
        let is_local: Vec<bool> = function
            .variables
            .iter()
            .map(|v| v.storage == Storage::Local && matches!(v.ty, Type::Vector(..)) && v.table.is_empty())
            .collect();
        folder.block(&mut function.body, &is_local);
    }

    fn block(&mut self, body: &mut Vec<Stmt>, is_local: &[bool]) {
        for index in 0..body.len() {
            let (before, after) = body.split_at_mut(index + 1);
            let statement = &mut before[index];
            if let Stmt::Assign(target, value) = statement
                && let Kind::Var(id) = target.kind
                && is_local[id]
                && self.writes[id] == 1
                && self.try_move(id, value, after)
            {
                // An empty condition is removed below.
                *statement = Stmt::If(Expr::splat(1, Base::Bool, 1), Vec::new(), Vec::new());
                continue;
            }
            statement.blocks_mut().into_iter().for_each(|block| self.block(block, is_local));
        }
        body.retain(|s| !matches!(s, Stmt::If(_, yes, no) if yes.is_empty() && no.is_empty()));
    }

    /// Puts a value into the statements after it, if it is the same there.
    fn try_move(&mut self, id: VarId, value: &Expr, after: &mut [Stmt]) -> bool {
        let count = self.reads[id];
        if count == 0 {
            // The variables in it are not needed for this any more.
            visit_vars(value, &mut |v| self.reads[v] -= 1);
            return true;
        }
        let weight = value.weight();
        let is_short = weight == 0 || matches!(&value.kind, Kind::Unary(_, inner) if inner.weight() == 0);
        if count > 1 && !is_short {
            return false;
        }
        // The variables which must not change until the last use
        let mut parts = HashSet::new();
        visit_vars(value, &mut |v| {
            parts.insert(v);
        });
        let has_changing = parts.iter().any(|&v| self.is_changing[v]);
        let needs_neighbors = needs_neighbors(value);
        let (mut found, mut end) = (0, 0);
        for (index, statement) in after.iter().enumerate() {
            let mut here = 0;
            statement.for_each_expr(&mut |e| visit_vars(e, &mut |v| here += u32::from(v == id)));
            let mut inside = 0;
            let (mut changes, mut largest) = (false, 0);
            let mut has_blocks = false;
            for_each_statement(std::slice::from_ref(statement), &mut |s| {
                let mut uses = 0;
                s.for_each_expr(&mut |e| visit_vars(e, &mut |v| uses += u32::from(v == id)));
                inside += uses;
                if uses > 0 {
                    s.for_each_expr(&mut |e| largest = largest.max(e.weight()));
                }
                if let Stmt::Assign(target, _) = s {
                    visit_target(target, &mut |v| changes |= parts.contains(&v) || self.is_changing[v] && has_changing);
                }
                has_blocks |= matches!(s, Stmt::If(..) | Stmt::Loop(_) | Stmt::Switch(..));
            });
            inside -= here;
            found += here + inside;
            if largest + weight > MAX_WEIGHT && weight > 0 {
                return false;
            }
            if inside > 0 && (needs_neighbors || changes) {
                return false;
            }
            if inside > 0 && weight > 0 && has_loop(statement) {
                return false;
            }
            end = index + 1;
            if found == count {
                break;
            }
            // Later statements would see the new value. In this statement, a write comes after all reads.
            if changes || has_changing && has_blocks {
                return false;
            }
        }
        if found != count {
            return false;
        }
        for statement in &mut after[..end] {
            replace_in(statement, id, value);
        }
        visit_vars(value, &mut |v| self.reads[v] += count - 1);
        true
    }
}

fn has_loop(statement: &Stmt) -> bool {
    let mut result = false;
    for_each_statement(std::slice::from_ref(statement), &mut |s| result |= matches!(s, Stmt::Loop(_)));
    result
}

/// Calls a function with the variable which a target changes.
fn visit_target(target: &Expr, action: &mut impl FnMut(VarId)) {
    let mut base = target;
    while let Kind::Index(inner, _) | Kind::Swizzle(inner, _) | Kind::Field(inner, _) = &base.kind {
        base = inner;
    }
    if let Kind::Var(id) = base.kind {
        action(id);
    }
}

fn replace_in(statement: &mut Stmt, id: VarId, value: &Expr) {
    fn replace(target: &mut Expr, id: VarId, value: &Expr) {
        if let Some((found, components)) = simple(target) {
            if found == id {
                *target = value.clone().swizzled(&components);
            }
            return;
        }
        target.for_each_mut(&mut |part| replace(part, id, value));
        // Selections of components go into what was put here.
        if let Kind::Swizzle(inner, components) = &target.kind {
            *target = (**inner).clone().swizzled(&components.clone());
        }
    }
    statement.for_each_expr_mut(&mut |e| replace(e, id, value));
    statement.blocks_mut().into_iter().flatten().for_each(|s| replace_in(s, id, value));
}

/// Removes variables which are not used, so that the numbers of the others are small.
fn remove_unused(function: &mut Function) {
    let mut used: Vec<bool> = function.variables.iter().map(|v| v.storage != Storage::Local).collect();
    for_each_statement(&function.body, &mut |s| s.for_each_expr(&mut |e| visit_vars(e, &mut |id| used[id] = true)));
    let mut numbers = vec![0; used.len()];
    let mut kept = Vec::new();
    for (id, variable) in std::mem::take(&mut function.variables).into_iter().enumerate() {
        if used[id] {
            numbers[id] = kept.len();
            kept.push(variable);
        }
    }
    function.variables = kept;
    function.groups.iter_mut().for_each(|g| g.members.iter_mut().for_each(|m| m.1 = numbers[m.1]));
    fn change(value: &mut Expr, numbers: &[VarId]) {
        if let Kind::Var(id) = &mut value.kind {
            *id = numbers[*id];
        }
        value.for_each_mut(&mut |part| change(part, numbers));
    }
    fn change_all(body: &mut [Stmt], numbers: &[VarId]) {
        for statement in body {
            statement.for_each_expr_mut(&mut |e| change(e, numbers));
            statement.blocks_mut().into_iter().for_each(|b| change_all(b, numbers));
        }
    }
    change_all(&mut function.body, &numbers);
}

/// Names the local variables after what they contain, or numbers them in the order in which they appear.
fn name_locals(function: &mut Function) {
    let mut taken: HashSet<String> = function.variables.iter().filter(|v| v.storage != Storage::Local).map(|v| v.name.clone()).collect();
    // These are the parameters and the result of the functions.
    taken.extend(["v", "i", "o"].map(str::to_owned));
    let mut names: HashMap<VarId, String> = HashMap::new();
    let mut order = Vec::new();
    for_each_statement(&function.body, &mut |s| {
        if let Stmt::Assign(target, value) = s
            && let Some((id, _)) = simple(target)
        {
            order.push((id, suggestion(function, value)));
        }
        s.for_each_expr(&mut |e| visit_vars(e, &mut |id| order.push((id, None))));
    });
    let mut number = 0;
    for (id, name) in order {
        if function.variables[id].storage != Storage::Local || !function.variables[id].table.is_empty() || names.contains_key(&id) {
            continue;
        }
        let name = name.map(|base| {
            let free = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}{n}") }).find(|n| !taken.contains(n));
            free.unwrap_or(base)
        });
        let name = name.unwrap_or_else(|| {
            loop {
                let name = format!("t{number}");
                number += 1;
                if !taken.contains(&name) {
                    break name;
                }
            }
        });
        taken.insert(name.clone());
        names.insert(id, name);
    }
    for (id, name) in names {
        function.variables[id].name = name;
    }
}

/// A name for a variable with the given value, if the value says what it is
fn suggestion(function: &Function, value: &Expr) -> Option<String> {
    let global = |e: &Expr| match e.kind {
        Kind::Var(id) if function.variables[id].storage == Storage::Global => Some(function.variables[id].name.as_str()),
        _ => None,
    };
    let lower = |name: &str| {
        let name = name.trim_start_matches('_');
        let mut letters = name.chars();
        let first = letters.next().filter(|c| c.is_ascii_alphabetic())?;
        Some(format!("{}{}", first.to_ascii_lowercase(), letters.as_str()))
    };
    match &value.kind {
        Kind::Swizzle(inner, _) => match inner.kind {
            Kind::Method(..) | Kind::Call(..) => suggestion(function, inner),
            _ => None,
        },
        Kind::Method(texture, name, _) if name.starts_with("Sample") || *name == "Load" => {
            lower(global(texture)?).map(|n| format!("{n}Color"))
        }
        Kind::Call("mul", arguments) => {
            let names: Vec<&str> = arguments.iter().filter_map(|a| global(if let Kind::Convert(m) = &a.kind { m } else { a })).collect();
            match names[..] {
                ["unity_ObjectToWorld", ..] if arguments[0].ty != (Type::Matrix { rows: 3, columns: 3 }) => {
                    Some("worldPosition".to_owned())
                }
                ["unity_ObjectToWorld", ..] => Some("worldDirection".to_owned()),
                ["unity_WorldToObject", ..] => Some("worldNormal".to_owned()),
                ["unity_MatrixVP", ..] => Some("clipPosition".to_owned()),
                ["unity_MatrixV", ..] => Some("viewPosition".to_owned()),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loops_start_with_their_condition() {
        let condition = Expr { kind: Kind::Var(0), ty: Type::Vector(Base::Bool, 1) };
        let step = Stmt::Do(Expr { kind: Kind::Var(1), ty: Type::Vector(Base::Float, 1) });
        let choice = Stmt::If(condition.clone(), vec![step.clone(), Stmt::Continue], vec![Stmt::Break]);
        let mut body = vec![Stmt::Loop(vec![choice])];
        move_conditions(&mut body);
        assert_eq!(body, [Stmt::Loop(vec![Stmt::If(negated(condition), vec![Stmt::Break], Vec::new()), step])]);
    }
}
