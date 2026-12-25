//! Recognizes the statements of C# which the compiler takes apart.

use super::flow::{Usage, is_variable, variable_assignment};
use super::stack::is_pure;
use super::structure::{can_complete, has_continue};
use super::tree::*;
use super::types::{Context, negate};
use crate::ast::*;
use crate::model::*;

pub fn polish(context: &mut Context, block: &mut Block) {
    return_values(context, block);
    // Statements in other ones are only recognized after them.
    for _ in 0..4 {
        let totals = count_variables(block, context.variables.len());
        let mut polisher = Polisher { context, totals, has_changed: false };
        transform_lists(block, &mut |list| polisher.list(list));
        if !polisher.has_changed {
            break;
        }
    }
    transform_lists(block, &mut |list| tidy(list));
    let context = &*context;
    transform_block(block, &mut |value| infer_arguments(context, value));
}

struct Polisher<'a, 'b> {
    context: &'b mut Context<'a>,
    /// How often each variable is used in the whole method
    totals: Vec<u32>,
    has_changed: bool,
}

/// Expressions without conversions
fn bare(value: &Expr) -> &Expr {
    match value {
        Expr::Cast(_, inner) | Expr::As(inner, _) | Expr::AddressOf(inner) => bare(inner),
        other => other,
    }
}

/// The object and the arguments of a call of a method with a name
fn call_of<'a>(value: &'a Expr, name: &str) -> Option<(Option<&'a Expr>, &'a [Expr])> {
    match value {
        Expr::Call(target, method, arguments) if method.name.rsplit('.').next() == Some(name) => Some((target.as_deref(), arguments)),
        _ => None,
    }
}

fn is_break(block: &[Stmt]) -> bool {
    matches!(block, [Stmt::Break])
}

/// The variable which is changed by a step of a loop, such as `i++`
fn step_variable(value: &Expr) -> Option<VarId> {
    let target = match value {
        Expr::Increment(_, _, target) | Expr::Assign(_, target, _) => target,
        _ => return None,
    };
    match **target {
        Expr::Variable(variable) => Some(variable),
        _ => None,
    }
}

/// Whether a value is a new enumerator
fn is_enumerator(value: &Expr) -> bool {
    call_of(value, "GetEnumerator").is_some()
}

/// Moves everything except the first condition into the loop.
fn split_condition(statement: &mut Stmt) -> bool {
    let Stmt::While(condition, body) = statement else { return false };
    let mut rest: Option<Expr> = None;
    while let Expr::Binary(BinaryOp::AndAlso, first, second) = condition {
        let (first, second) = (std::mem::replace(&mut **first, Expr::NULL), std::mem::replace(&mut **second, Expr::NULL));
        rest = Some(match rest {
            Some(rest) => Expr::Binary(BinaryOp::AndAlso, Box::new(second), Box::new(rest)),
            None => second,
        });
        *condition = first;
    }
    let Some(rest) = rest else { return false };
    body.insert(0, Stmt::If(negate(rest), vec![Stmt::Break], Vec::new()));
    true
}

impl Polisher<'_, '_> {
    fn total(&self, variable: VarId) -> u32 {
        self.totals.get(variable as usize).copied().unwrap_or(u32::MAX)
    }

    fn list(&mut self, list: &mut Block) {
        let mut index = 0;
        while index < list.len() {
            self.simple(&mut list[index]);
            let is_changed =
                self.loops(list, index) || self.each(list, index) || self.each_element(list, index) || self.resources(list, index);
            if is_changed {
                self.has_changed = true;
                index = index.saturating_sub(2);
            } else {
                index += 1;
            }
        }
    }

    fn simple(&mut self, statement: &mut Stmt) {
        match statement {
            // The exception is copied into a variable at the start.
            Stmt::Try(_, catches, _) => {
                for catch in catches {
                    // `catch (E e) when (…)` begins with a check of the type.
                    if let (Some(variable), Some(filter), None) = (catch.variable, &mut catch.filter, &catch.exception) {
                        let mut of = Type::OBJECT;
                        let mut remove_check = |value: &mut Expr| match value {
                            Expr::Is(inner, to, copy) if is_variable(bare(inner), variable) => {
                                of = to.clone();
                                Some(*copy)
                            }
                            _ => None,
                        };
                        let copy = match filter {
                            Expr::Binary(BinaryOp::AndAlso, check, rest) => match remove_check(check) {
                                Some(copy) => {
                                    *filter = std::mem::replace(rest, Expr::NULL);
                                    copy
                                }
                                None => None,
                            },
                            check => match remove_check(check) {
                                Some(copy) => {
                                    catch.filter = None;
                                    copy
                                }
                                None => None,
                            },
                        };
                        if of == Type::OBJECT {
                            of = self.context.system_type("Exception");
                        }
                        let name = copy.unwrap_or(variable);
                        self.context.variables[name as usize].var_type = of.clone();
                        catch.variable = Some(name);
                        catch.exception = Some(of);
                        self.has_changed = true;
                    }
                    if let Some(variable) = catch.variable
                        && let Some((copy, value)) = catch.block.first().and_then(variable_assignment)
                        && is_variable(bare(value), variable)
                        && self.total(variable) == 2
                        && catch.filter.is_none()
                    {
                        catch.variable = Some(copy);
                        catch.block.remove(0);
                        self.has_changed = true;
                    }
                    if let Some(variable) = catch.variable
                        && count_in(&catch.block, variable) == 0
                        && catch.filter.as_ref().is_none_or(|f| count_in_expression(f, variable) == 0)
                    {
                        catch.variable = None;
                        self.has_changed = true;
                    }
                    if catch.variable.is_none() && catch.exception == Some(Type::OBJECT) {
                        catch.exception = None;
                    }
                }
            }
            // `if (a) { if (b) { … } }`
            Stmt::If(condition, then, other) if other.is_empty() => {
                if let [Stmt::If(_, _, inner_other)] = then.as_slice()
                    && inner_other.is_empty()
                    && false
                {
                    let _ = condition;
                }
            }
            Stmt::Expr(value) => {
                // `if (a != null) a.b();` with a value which is only used here
                if let Expr::Assign(None, target, inner) = value
                    && target == inner
                {
                    *statement = Stmt::Expr(Expr::NULL);
                }
            }
            _ => {}
        }
        // Calls which only happen if there is an object
        if let Stmt::If(condition, then, other) = statement
            && other.is_empty()
            && let [Stmt::Expr(call)] = then.as_slice()
            && let Some((object @ Expr::Variable(variable), true)) = super::flow::null_check(self.context, condition)
            && self.context.variables[*variable as usize].is_temporary
            && matches!(call, Expr::Call(..) | Expr::Invoke(..))
            && let Some(rest) = super::flow::null_conditional(object, call)
        {
            let value = Expr::NullConditional(Box::new(object.clone()), Box::new(rest));
            self.totals[*variable as usize] -= 1;
            *statement = Stmt::Expr(value);
            self.has_changed = true;
        }
    }

    /// Finds the conditions and steps of loops.
    fn loops(&mut self, list: &mut Block, index: usize) -> bool {
        // A value which is only used for the next statement
        if let Some((variable, value)) = variable_assignment(&list[index])
            && self.context.variables[variable as usize].is_temporary
            && self.total(variable) == 2
            && let Some(Stmt::Expr(Expr::NullConditional(object, _))) = list.get(index + 1)
            && is_variable(object, variable)
        {
            let value = value.clone();
            if let Stmt::Expr(Expr::NullConditional(object, _)) = &mut list[index + 1] {
                **object = value;
            }
            list.remove(index);
            return true;
        }
        match &mut list[index] {
            Stmt::While(condition, body) if *condition == Expr::bool(true) => {
                if let Some(Stmt::If(end, then, other)) = body.first()
                    && other.is_empty()
                    && is_break(then)
                {
                    *condition = negate(end.clone());
                    body.remove(0);
                    return true;
                }
                if let [Stmt::If(start, _, other), Stmt::Break] = body.as_slice()
                    && other.is_empty()
                {
                    *condition = start.clone();
                    body.pop();
                    if let Some(Stmt::If(_, then, _)) = body.pop() {
                        *body = then;
                    }
                    return true;
                }
                if let Some(Stmt::If(end, then, other)) = body.last()
                    && other.is_empty()
                    && is_break(then)
                    && !has_continue(&body[..body.len() - 1])
                {
                    let condition = negate(end.clone());
                    body.pop();
                    let body = std::mem::take(body);
                    list[index] = Stmt::DoWhile(body, condition);
                    return true;
                }
            }
            Stmt::For(start, condition @ None, _, body) => {
                if let Some(Stmt::If(end, then, other)) = body.first()
                    && other.is_empty()
                    && is_break(then)
                {
                    *condition = Some(negate(end.clone()));
                    body.remove(0);
                    return true;
                }
                if let [Stmt::If(first, _, other), Stmt::Break] = body.as_slice()
                    && other.is_empty()
                {
                    *condition = Some(first.clone());
                    body.pop();
                    if let Some(Stmt::If(_, then, _)) = body.pop() {
                        *body = then;
                    }
                    return true;
                }
                let _ = start;
            }
            _ => {}
        }
        // `while` with a step at the end
        if let Stmt::While(condition, body) = &mut list[index]
            && *condition != Expr::bool(true)
            && let Some(Stmt::Expr(last)) = body.last()
            && let Some(variable) = step_variable(last)
            && matches!(last, Expr::Increment(..) | Expr::Assign(Some(_), ..))
            && count_in_expression(condition, variable) > 0
            && !has_continue(body)
        {
            let has_start = index > 0 && variable_assignment(&list[index - 1]).is_some_and(|(v, _)| v == variable);
            if has_start && let Stmt::While(condition, body) = std::mem::replace(&mut list[index], Stmt::Break) {
                let mut body = body;
                let steps = body.pop().into_iter().filter_map(|s| if let Stmt::Expr(value) = s { Some(value) } else { None }).collect();
                let start = list.remove(index - 1);
                list[index - 1] = Stmt::For(vec![start], Some(condition), steps, body);
                return true;
            }
        }
        // The first value of the variable of a loop
        if index > 0
            && let Some((variable, _)) = variable_assignment(&list[index - 1])
            && let Stmt::For(start, _, steps, _) = &list[index]
            && start.is_empty()
            && steps.iter().any(|s| step_variable(s) == Some(variable))
        {
            let statement = list.remove(index - 1);
            if let Stmt::For(start, ..) = &mut list[index - 1] {
                start.push(statement);
            }
            return true;
        }
        false
    }

    /// `foreach` with an enumerator. The condition can contain the one of an `if` with `break` at the start of the loop.
    fn each(&mut self, list: &mut Block, index: usize) -> bool {
        if self.whole_each(list, index) {
            return true;
        }
        let Some(next) = list.get(index + 1).filter(|_| variable_assignment(&list[index]).is_some_and(|(_, v)| is_enumerator(v))) else {
            return false;
        };
        let mut new = next.clone();
        let is_split = match &mut new {
            Stmt::Try(block, ..) => block.first_mut().is_some_and(split_condition),
            other => split_condition(other),
        };
        if !is_split {
            return false;
        }
        let old = std::mem::replace(&mut list[index + 1], new);
        if !self.whole_each(list, index) {
            list[index + 1] = old;
            return false;
        }
        true
    }

    fn whole_each(&mut self, list: &mut Block, index: usize) -> bool {
        let Some((enumerator, value)) = variable_assignment(&list[index]) else { return false };
        let collection = match call_of(value, "GetEnumerator") {
            Some((Some(target), [])) => target.clone(),
            Some((None, [target])) => target.clone(),
            _ => return false,
        };
        let is_use = |value: &Expr, name: &str| match value {
            Expr::Call(Some(target), method, _) | Expr::Property(Some(target), method, _) => {
                method.name.rsplit('.').next() == Some(name) && is_variable(bare(target), enumerator)
            }
            _ => false,
        };
        let is_loop = |s: &Stmt| matches!(s, Stmt::While(condition, _) if is_use(condition, "MoveNext"));
        let mut before = Vec::new();
        // The loop is in a `try` statement if the enumerator has to be closed.
        let (body, rest) = match list.get(index + 1) {
            Some(statement @ Stmt::While(_, body)) if is_loop(statement) => (body, None),
            Some(Stmt::Try(block, catches, Some(finally))) if catches.is_empty() && is_disposal(finally, enumerator) => {
                let is_simple = |s: &&Stmt| {
                    variable_assignment(s).is_some_and(|(_, value)| match value {
                        Expr::Constant(_) | Expr::Default(_) => true,
                        Expr::Variable(from) => *from != enumerator,
                        _ => false,
                    })
                };
                // Variables for the loop can get their first values after the enumerator.
                let count = block.iter().take_while(is_simple).count();
                let Some(first @ Stmt::While(_, body)) = block.get(count) else { return false };
                if !is_loop(first) {
                    return false;
                }
                before = block[..count].to_vec();
                (body, Some(block[count + 1..].to_vec()))
            }
            _ => return false,
        };
        let uses = count_in(body, enumerator);
        let finally_uses = match list.get(index + 1) {
            Some(Stmt::Try(_, _, Some(finally))) => count_in(finally, enumerator),
            _ => 0,
        };
        if uses > 1 || self.total(enumerator) != uses + finally_uses + 2 {
            return false;
        }
        let mut body = body.clone();
        let mut uses = uses;
        let reads_of = |body: &[Stmt], name: VarId| {
            let mut result = 0;
            visit_block(body, &mut |part| {
                if let Expr::Call(Some(target), method, _) | Expr::Property(Some(target), method, _) = part
                    && method.name.rsplit('.').next() == Some("get_Current")
                    && is_variable(bare(target), name)
                {
                    result += 1;
                }
            });
            result
        };
        if uses == 1 && reads_of(&body, enumerator) == 0 {
            // The elements can come from a copy of the enumerator.
            let copy = body.iter().enumerate().find_map(|(place, statement)| {
                let (copy, value) = variable_assignment(statement)?;
                is_variable(bare(value), enumerator).then_some((place, copy))
            });
            let Some((place, copy)) = copy else { return false };
            uses = reads_of(&body[place + 1..], copy);
            if uses == 0 || self.total(copy) != uses + 1 || self.context.is_parameter(copy) {
                return false;
            }
            body.remove(place);
            transform_block(&mut body, &mut |part| {
                if is_variable(part, copy) {
                    *part = Expr::Variable(enumerator);
                }
            });
        }
        let element = self.current_type(value, &collection);
        let mut variable = None;
        // Other statements can be in front of it.
        let place = body.iter().position(|s| variable_assignment(s).is_some_and(|(_, v)| is_use(bare(v), "get_Current"))).unwrap_or(0);
        if let Some((first, value)) = body.get(place).and_then(variable_assignment).filter(|_| uses == 1) {
            let of = match value {
                Expr::Cast(of, inner) if is_use(inner, "get_Current") => Some(of.clone()),
                other if is_use(other, "get_Current") => Some(self.context.type_of(other)),
                _ => None,
            };
            let is_changed = self.is_changed(&body[place + 1..], first) || count_in(&body[..place], first) > 0;
            if let Some(of) = of
                && !is_changed
                && self.total(first) == count_in(&body, first)
                && !self.context.is_parameter(first)
            {
                self.context.variables[first as usize].var_type = of;
                variable = Some(first);
                body.remove(place);
            }
        }
        let variable = variable.unwrap_or_else(|| {
            let mut of = element;
            if uses == 1 {
                visit_block(&body, &mut |part| {
                    if is_use(part, "get_Current") {
                        of = self.context.type_of(part);
                    }
                });
            }
            let new = self.context.add_variable(of);
            self.context.variables[new as usize].is_temporary = false;
            transform_block(&mut body, &mut |part| {
                if is_use(part, "get_Current") {
                    *part = Expr::Variable(new);
                }
            });
            self.totals.push(2);
            new
        });
        self.totals.resize(self.context.variables.len(), 2);
        list[index] = Stmt::Foreach(variable, collection, body);
        list.splice(index + 1..=index + 1, rest.unwrap_or_default());
        list.splice(index..index, before);
        true
    }

    /// The type of the elements of a collection
    fn current_type(&self, enumerator: &Expr, collection: &Expr) -> Type {
        let _ = collection;
        match self.context.type_of(enumerator) {
            Type::Generic(generic) => match generic.1.as_slice() {
                [only] => only.clone(),
                _ => Type::OBJECT,
            },
            _ => Type::OBJECT,
        }
    }

    fn is_changed(&self, block: &[Stmt], variable: VarId) -> bool {
        any_expression(block, &mut |part| match part {
            Expr::Assign(_, target, _) | Expr::Increment(_, _, target) | Expr::AddressOf(target) => {
                is_part_of(target, variable, self.context)
            }
            _ => false,
        })
    }

    /// `foreach` with an array
    fn each_element(&mut self, list: &mut Block, index: usize) -> bool {
        let Some((array, value)) = variable_assignment(&list[index]) else { return false };
        if self.context.is_parameter(array) || self.total(array) != 3 {
            return false;
        }
        let Some(Stmt::For(start, Some(condition), steps, body)) = list.get(index + 1) else { return false };
        let ([start], [Expr::Increment(_, false, step)]) = (start.as_slice(), steps.as_slice()) else { return false };
        let Some((number, first)) = variable_assignment(start) else { return false };
        let is_length = matches!(condition, Expr::Binary(BinaryOp::Less, a, b)
            if is_variable(a, number) && matches!(&**b, Expr::Length(of) if is_variable(of, array)));
        if first.as_int() != Some(0) || !is_variable(step, number) || !is_length || self.total(number) != 4 {
            return false;
        }
        let Some((variable, element)) = body.first().and_then(variable_assignment) else { return false };
        let (cast, element) = match element {
            Expr::Cast(of, inner) => (Some(of.clone()), &**inner),
            other => (None, other),
        };
        let is_element = matches!(element, Expr::Element(of, place) if is_variable(of, array) && matches!(place.as_slice(), [p] if is_variable(p, number)));
        if !is_element || self.is_changed(&body[1..], variable) || self.total(variable) != count_in(body, variable) {
            return false;
        }
        if let Some(of) = cast {
            self.context.variables[variable as usize].var_type = of;
        }
        let value = value.clone();
        let body = body[1..].to_vec();
        list[index] = Stmt::Foreach(variable, value, body);
        list.remove(index + 1);
        true
    }

    /// `using` and `lock`
    fn resources(&mut self, list: &mut Block, index: usize) -> bool {
        let Some((variable, value)) = variable_assignment(&list[index]) else { return false };
        // `lock` has a second variable which says whether the object is really locked.
        let is_enter = |statement: &Stmt| match statement {
            Stmt::Expr(value) => {
                call_of(value, "Enter").is_some_and(|(_, arguments)| arguments.first().is_some_and(|a| is_variable(bare(a), variable)))
            }
            _ => false,
        };
        let is_exit = |finally: &[Stmt]| {
            any_expression(finally, &mut |part| {
                call_of(part, "Exit").is_some_and(|(_, arguments)| arguments.first().is_some_and(|a| is_variable(bare(a), variable)))
            })
        };
        let next = list.get(index + 1);
        if let Some(Stmt::Try(body, catches, Some(finally))) = list.get(index + 2)
            && catches.is_empty()
            && is_exit(finally)
        {
            let is_new = next.and_then(variable_assignment).is_some_and(|(_, v)| v.as_int() == Some(0));
            let block = if is_new && body.first().is_some_and(is_enter) {
                Some(body[1..].to_vec())
            } else if next.is_some_and(is_enter) {
                Some(body.clone())
            } else {
                None
            };
            if let Some(block) = block {
                list[index] = Stmt::Lock(value.clone(), block);
                list.drain(index + 1..=index + 2);
                return true;
            }
        }
        if let Some(Stmt::Try(body, catches, Some(finally))) = next
            && catches.is_empty()
            && is_disposal(finally, variable)
            && is_disposable(self.context, finally, variable)
            && !self.is_changed(body, variable)
            && !self.context.is_parameter(variable)
            && self.total(variable) == 1 + count_in(body, variable) + count_in(finally, variable)
        {
            let is_used = count_in(body, variable) > 0;
            let statement = Stmt::Using(is_used.then_some(variable), value.clone(), body.clone());
            list[index] = statement;
            list.remove(index + 1);
            return true;
        }
        false
    }
}

/// Whether changing a place changes a variable, because it is a part of it
fn is_part_of(target: &Expr, variable: VarId, context: &Context) -> bool {
    match target {
        Expr::Variable(v) => *v == variable,
        Expr::Field(Some(inner), _) => context.code.is_value_type(&context.type_of(inner)) && is_part_of(inner, variable, context),
        _ => false,
    }
}

/// Whether the type of a variable has the method which closes it. Others are only tested for it.
fn is_disposable(context: &Context, finally: &[Stmt], variable: VarId) -> bool {
    let of = context.variable_type(variable);
    any_expression(finally, &mut |part| {
        matches!(part, Expr::Call(Some(_), method, _)
            if method.name.ends_with("Dispose") && super::rules::derives(context, &of, &method.owner))
    })
}

/// Whether a block only closes an object
fn is_disposal(block: &[Stmt], variable: VarId) -> bool {
    let mut copies = vec![variable];
    let is_known = |copies: &[VarId], value: &Expr| matches!(bare(value), Expr::Variable(v) if copies.contains(v));
    let is_call = |copies: &[VarId], statement: &Stmt| match statement {
        Stmt::Expr(Expr::NullConditional(object, call)) => is_known(copies, object) && call_of(call, "Dispose").is_some(),
        Stmt::Expr(value) => call_of(value, "Dispose").is_some_and(|(target, _)| target.is_some_and(|t| is_known(copies, t))),
        _ => false,
    };
    for (index, statement) in block.iter().enumerate() {
        if let Some((copy, value)) = variable_assignment(statement)
            && is_known(&copies, value)
        {
            copies.push(copy);
            continue;
        }
        let is_last = index + 1 == block.len();
        return is_last
            && match statement {
                Stmt::If(condition, then, other) => {
                    let is_check = match condition {
                        Expr::Binary(BinaryOp::NotEqual, a, b) => is_known(&copies, a) && **b == Expr::NULL,
                        Expr::Is(value, ..) => is_known(&copies, value),
                        _ => false,
                    };
                    is_check && other.is_empty() && matches!(then.as_slice(), [only] if is_call(&copies, only))
                }
                other => is_call(&copies, other),
            };
    }
    false
}

/// Returns values directly instead of through a variable.
fn return_values(context: &Context, block: &mut Block) {
    let count = context.variables.len();
    let totals = count_variables(block, count);
    // Variables which can still be used after `return`
    let mut kept = vec![false; count];
    let mut keep = |statement: &Stmt| visit_variables(statement, &mut |v| kept[v as usize] = true);
    fn find(block: &[Stmt], keep: &mut dyn FnMut(&Stmt)) {
        for statement in block {
            if let Stmt::Try(_, _, Some(finally)) = statement {
                finally.iter().for_each(&mut *keep);
            }
            statement.expressions(&mut |value| {
                visit_expression(value, &mut |part| {
                    if let Expr::Lambda(lambda) = part {
                        lambda.block.iter().for_each(&mut *keep);
                    }
                });
            });
            statement.blocks(&mut |inner| find(inner, keep));
            if let Stmt::LocalFunction(function) = statement {
                function.block.iter().for_each(&mut *keep);
            }
        }
    }
    find(block, &mut keep);
    let _ = totals;
    transform_lists(block, &mut |list| {
        let mut index = 0;
        while index + 1 < list.len() {
            let is_pair = match (variable_assignment(&list[index]), &list[index + 1]) {
                (Some((variable, _)), Stmt::Return(Some(Expr::Variable(result)))) => {
                    variable == *result && !context.is_parameter(variable) && !kept[variable as usize]
                }
                _ => false,
            };
            if is_pair && let Stmt::Expr(Expr::Assign(_, _, value)) = list.remove(index) {
                list[index] = Stmt::Return(Some(*value));
            }
            index += 1;
        }
    });
}

/// Small changes which make the code easier to read
fn tidy(list: &mut Block) {
    list.retain(|s| !matches!(s, Stmt::Expr(Expr::Constant(_))));
    for statement in list.iter_mut() {
        match statement {
            // Jumps at the end of a loop to its start
            Stmt::While(_, body) | Stmt::Foreach(_, _, body) | Stmt::For(_, _, _, body) => {
                if let Some(Stmt::Continue) = body.last() {
                    body.pop();
                }
            }
            Stmt::Expr(value) => {
                // The result of `i++` is not needed.
                if let Expr::Increment(is_prefix, ..) = value {
                    *is_prefix = false;
                }
            }
            _ => {}
        }
    }
    // Statements after a jump cannot be reached, except if they have a label.
    let mut index = 0;
    while index < list.len() {
        if !can_complete(&list[..=index]) {
            let next = list[index + 1..].iter().position(|s| matches!(s, Stmt::Label(_) | Stmt::LocalFunction(_)));
            let end = next.map_or(list.len(), |n| index + 1 + n);
            list.drain(index + 1..end);
        }
        index += 1;
    }
    // `if (a) { return; } else { … }`
    let mut index = 0;
    while index < list.len() {
        if let Stmt::If(_, then, other) = &mut list[index]
            && !other.is_empty()
            && !can_complete(then)
        {
            let other = std::mem::take(other);
            list.splice(index + 1..index + 1, other);
        }
        index += 1;
    }
}

/// Finds out which type arguments are clear from the arguments.
fn infer_arguments(context: &Context, value: &mut Expr) {
    let (method, arguments) = match value {
        Expr::Call(_, method, arguments) if !method.arguments.is_empty() && !method.is_inferred => (method, arguments),
        _ => return,
    };
    let Some(definition) = method.id.map(|id| &context.code.get(id.owner).methods[id.index as usize]) else { return };
    let mut found: Vec<Option<Type>> = vec![None; method.arguments.len()];
    let mut is_certain = true;
    let mut lambdas = Vec::new();
    for (parameter, argument) in definition.parameters.iter().zip(arguments.iter()) {
        if !uses_method_parameter(&parameter.parameter_type) {
            continue;
        }
        match argument {
            Expr::Lambda(lambda) => lambdas.push((&parameter.parameter_type, lambda.clone())),
            Expr::Constant(Constant::Null) | Expr::Default(_) => {}
            Expr::Delegate(..) => is_certain = false,
            other => {
                let of = context.type_of(other);
                is_certain &= infer(context, &parameter.parameter_type, &of, &mut found);
            }
        }
    }
    // The result of a lambda expression is the last thing that can be found out.
    for (parameter, lambda) in lambdas {
        let Some(owner) = context.code.definition(parameter) else { return };
        let Some(invoke) = context.code.get(owner).methods.iter().find(|m| &*m.name == "Invoke") else { return };
        let result = invoke.return_type.substitute(parameter.arguments(), &[]);
        let inputs = invoke.parameters.iter().map(|p| p.parameter_type.substitute(parameter.arguments(), &[]));
        for input in inputs {
            is_certain &= all_known(&input, &found);
        }
        if uses_method_parameter(&result) {
            let mut results = Vec::new();
            find_results(&lambda.block, &mut results);
            let [first, ..] = results.as_slice() else { return };
            let of = context.type_of(first);
            if *first == Expr::NULL || lambda.is_async || results.iter().any(|r| context.type_of(r) != of) {
                return;
            }
            is_certain &= infer(context, &result, &of, &mut found);
        }
    }
    let is_same = found.iter().zip(&method.arguments).all(|(a, b)| a.as_ref() == Some(b));
    if is_certain && is_same {
        std::sync::Arc::make_mut(method).is_inferred = true;
    }
}

fn find_results(block: &[Stmt], results: &mut Vec<Expr>) {
    for statement in block {
        if let Stmt::Return(Some(value)) = statement {
            results.push(value.clone());
        }
        statement.blocks(&mut |inner| find_results(inner, results));
    }
}

fn uses_method_parameter(of: &Type) -> bool {
    match of {
        Type::MethodParameter(_) => true,
        Type::Generic(generic) => generic.1.iter().any(uses_method_parameter),
        Type::Array(t) | Type::Matrix(t, _) | Type::Pointer(t) | Type::Reference(t) => uses_method_parameter(t),
        _ => false,
    }
}

fn all_known(of: &Type, found: &[Option<Type>]) -> bool {
    match of {
        Type::MethodParameter(number) => found.get(usize::from(*number)).is_some_and(Option::is_some),
        Type::Generic(generic) => generic.1.iter().all(|t| all_known(t, found)),
        Type::Array(t) | Type::Matrix(t, _) | Type::Pointer(t) | Type::Reference(t) => all_known(t, found),
        _ => true,
    }
}

/// Compares the type of a parameter with that of an argument. Returns false if C# could come to another result.
fn infer(context: &Context, parameter: &Type, argument: &Type, found: &mut [Option<Type>]) -> bool {
    match (parameter, argument) {
        (Type::MethodParameter(number), _) => {
            let Some(place) = found.get_mut(usize::from(*number)) else { return false };
            match place {
                Some(known) => known == argument,
                None => {
                    *place = Some(argument.clone());
                    true
                }
            }
        }
        (Type::Array(a), Type::Array(b)) | (Type::Reference(a), Type::Reference(b)) | (Type::Pointer(a), Type::Pointer(b)) => {
            infer(context, a, b, found)
        }
        (Type::Reference(a), other) => infer(context, a, other, found),
        (Type::Generic(a), _) => {
            // The argument can be derived from the type or implement it.
            let mut open = vec![argument.clone()];
            let mut count = 0;
            while let Some(of) = open.pop() {
                count += 1;
                if count > 100 {
                    return false;
                }
                if let Type::Generic(b) = &of
                    && a.0 == b.0
                {
                    return a.1.iter().zip(&b.1).all(|(x, y)| infer(context, x, y, found));
                }
                if let Type::Array(element) = &of {
                    // Arrays implement the interfaces of lists.
                    if let ([only], true) =
                        (a.1.as_slice(), context.code.name_of(&a.0).is_some_and(|n| n.0 == "System.Collections.Generic"))
                    {
                        return infer(context, only, element, found);
                    }
                    return false;
                }
                if let Some(id) = context.code.definition(&of) {
                    let definition = context.code.get(id);
                    open.extend(definition.interfaces.iter().map(|i| i.substitute(of.arguments(), &[])));
                    open.extend(definition.parent.iter().map(|p| p.substitute(of.arguments(), &[])));
                }
            }
            false
        }
        _ => true,
    }
}

/// Whether a value can be left out
#[allow(dead_code)]
fn is_unused(usage: Usage, value: &Expr) -> bool {
    usage.reads == 0 && is_pure(value)
}
