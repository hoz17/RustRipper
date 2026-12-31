//! Undoes calls over other methods, with which Obfuz hides what code does.
//!
//! Instead of `target.Method(value)`, the code has `Dispatch(target, value, number)`. The method `Dispatch` is there for many
//! calls with similar parameters, and the number says which one is meant. The numbers are in static fields and encrypted with a
//! key which is different for each game. But the key is not needed: a method for three calls is only used with the
//! numbers 0, 1 and 2, so the fields for a method with one call have the number 0, and so on. Obfuz also creates the field for a
//! number after the ones for all smaller numbers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Range, RangeInclusive};

use rayon::prelude::*;

use crate::ast::MethodId;
use crate::dotnet::DotNet;
use crate::il::{IlBody, Instruction, Op};
use crate::model::{Code, Type, TypeId};

/// How the names of all types which Obfuz adds begin
const PREFIXES: [&str; 2] = ["$Obfuz$", "$ObfuzRVA$"];

type FieldId = (TypeId, u32);

/// The real calls behind methods which only pass them on
#[derive(Default)]
pub struct Proxies {
    /// For each method, the calls which it can make
    calls: HashMap<MethodId, Vec<Op>>,
    /// The types with the fields for the numbers
    holders: HashSet<TypeId>,
    /// The number in each field
    numbers: HashMap<FieldId, usize>,
}

impl Proxies {
    /// Finds the methods, and the types which are not needed any more after all calls are changed.
    pub fn find(dotnet: &DotNet, code: &Code) -> (Self, HashSet<TypeId>) {
        let is_added = |id: TypeId| PREFIXES.iter().any(|prefix| code.get(id).name.starts_with(prefix));
        let types =
            dotnet.modules.iter().flat_map(|module| module.first_type..module.first_type + module.count(crate::dotnet::table::TYPE_DEF));
        let types: Vec<TypeId> = types.collect();
        let added: HashSet<TypeId> = types.iter().copied().filter(|&id| is_added(id)).collect();
        if added.is_empty() {
            return Default::default();
        }
        let methods = |id: TypeId| (0..code.get(id).methods.len() as u32).map(move |index| MethodId { owner: id, index });
        let body = |id: MethodId| {
            let mut body = dotnet.read_body(code, id).ok().flatten()?;
            remove_marks(&mut body);
            Some(body)
        };
        let calls: HashMap<MethodId, Vec<Op>> =
            added.par_iter().flat_map_iter(|&id| methods(id)).filter_map(|id| Some((id, passed_calls(&body(id)?.instructions)?))).collect();
        let mut proxies = Self { calls, holders: added.clone(), numbers: HashMap::new() };
        let others: Vec<TypeId> = types.into_iter().filter(|id| !added.contains(id)).collect();
        // Which fields are used for which method
        let uses: HashSet<(MethodId, FieldId)> = others
            .par_iter()
            .flat_map_iter(|&id| methods(id))
            .filter_map(body)
            .flat_map_iter(|body| proxies.uses(&body.instructions).into_iter().map(|(_, method, field)| (method, field)))
            .collect();
        proxies.find_numbers(&uses, &|(id, _)| code.get(id).assembly);
        // What still refers to the added types
        let references = |types: &[TypeId]| -> HashSet<TypeId> {
            let bodies = types.par_iter().flat_map_iter(|&id| methods(id)).filter_map(body);
            let used = bodies.flat_map_iter(|mut body| {
                proxies.restore(&mut body);
                body.instructions.iter().filter_map(|i| used_type(&i.op)).filter(|id| added.contains(id)).collect::<Vec<_>>()
            });
            let fields =
                types.par_iter().flat_map_iter(|&id| &code.get(id).fields).filter_map(|field| match field.field_type.definition() {
                    Type::Class(id) if added.contains(id) => Some(*id),
                    _ => None,
                });
            used.chain(fields).collect()
        };
        let mut needed = references(&others);
        let mut new: Vec<TypeId> = needed.iter().copied().collect();
        while !new.is_empty() {
            new = references(&new).into_iter().filter(|&id| needed.insert(id)).collect();
        }
        (proxies, added.difference(&needed).copied().collect())
    }

    /// The calls of methods which pass calls on: the instructions from the one which loads the number to the call, the method
    /// and the field with the number.
    fn uses(&self, instructions: &[Instruction]) -> Vec<(RangeInclusive<usize>, MethodId, FieldId)> {
        let of = |end: usize| {
            let Op::Call(method, ..) = &instructions[end].op else { return None };
            let method = method.id.filter(|id| self.calls.contains_key(id))?;
            // Removed marks can be in between.
            let start = instructions[..end].iter().rposition(|instruction| !matches!(instruction.op, Op::Nop))?;
            let Op::LoadField(field) = &instructions[start].op else { return None };
            let field = field.id.filter(|(owner, _)| self.holders.contains(owner))?;
            Some((start..=end, method, field))
        };
        (0..instructions.len()).filter_map(of).collect()
    }

    fn find_numbers(&mut self, uses: &HashSet<(MethodId, FieldId)>, assembly: &dyn Fn(FieldId) -> u32) {
        // How many calls the smallest method has which uses a field. The number of the field is smaller.
        let mut limits: BTreeMap<FieldId, usize> = BTreeMap::new();
        for (method, field) in uses {
            let limit = limits.entry(*field).or_insert(usize::MAX);
            *limit = (*limit).min(self.calls[method].len());
        }
        let mut fields: Vec<(FieldId, usize)> = limits.into_iter().collect();
        fields.sort_by_key(|&(field, limit)| (assembly(field), limit, field));
        // Each assembly has its own fields.
        for fields in fields.chunk_by(|a, b| assembly(a.0) == assembly(b.0)) {
            // If the numbers were wrong, a method would be used with a number that is too large.
            if fields.iter().enumerate().all(|(number, &(_, limit))| number < limit) {
                self.numbers.extend(fields.iter().enumerate().map(|(number, &(field, _))| (field, number)));
            }
        }
    }

    /// Replaces the calls in the code of a method by the real ones.
    pub fn restore(&self, body: &mut IlBody) {
        if self.holders.is_empty() {
            return;
        }
        remove_marks(body);
        for (range, method, field) in self.uses(&body.instructions) {
            let number = self.numbers.get(&field);
            let Some(op) = number.and_then(|&number| self.calls[&method].get(number)) else { continue };
            let end = *range.end();
            body.instructions[range].iter_mut().for_each(|instruction| instruction.op = Op::Nop);
            body.instructions[end].op = op.clone();
        }
    }
}

/// Removes instructions without an effect which only mark the program: they are behind a condition which is always true.
fn remove_marks(body: &mut IlBody) {
    let instructions = &mut body.instructions;
    let marks: Vec<Range<usize>> = instructions
        .windows(2)
        .enumerate()
        .filter_map(|(start, pair)| match (&pair[0].op, &pair[1].op) {
            (Op::Constant(value), Op::BranchTrue(end)) if value.as_i64().is_some_and(|v| v != 0) && *end > start => Some(start..*end),
            _ => None,
        })
        .collect();
    if marks.is_empty() {
        return;
    }
    let targets: HashSet<usize> = instructions
        .iter()
        .flat_map(|instruction| match &instruction.op {
            Op::Branch(to) | Op::BranchTrue(to) | Op::BranchFalse(to) | Op::BranchCompare(_, to) | Op::Leave(to) => vec![*to],
            Op::Switch(targets) => targets.clone(),
            _ => Vec::new(),
        })
        .chain(body.regions.iter().flat_map(|region| [region.body.start, region.body.end, region.handler.start, region.handler.end]))
        .collect();
    for mark in marks {
        // Loops can also have such a condition, but something jumps into them.
        if !(mark.start + 1..mark.end).any(|place| targets.contains(&place)) {
            instructions[mark].iter_mut().for_each(|instruction| instruction.op = Op::Nop);
        }
    }
}

/// The calls in a method which only passes all of its parameters on, except for the last one, which chooses the call.
fn passed_calls(instructions: &[Instruction]) -> Option<Vec<Op>> {
    let is_passed =
        |(i, instruction): &(usize, &Instruction)| matches!(instruction.op, Op::LoadArgument(number) if usize::from(number) == *i);
    let count = instructions.iter().enumerate().take_while(is_passed).count();
    let Op::Switch(targets) = &instructions.get(count)?.op else { return None };
    let call = |&target: &usize| {
        let op = &instructions.get(target)?.op;
        let next = match instructions.get(target + 1)?.op {
            Op::Branch(end) => &instructions.get(end)?.op,
            ref op => op,
        };
        (matches!(op, Op::Call(..)) && matches!(next, Op::Return)).then(|| op.clone())
    };
    targets.iter().map(call).collect()
}

/// The type whose members an instruction uses
fn used_type(op: &Op) -> Option<TypeId> {
    let owner = match op {
        Op::Call(method, ..) | Op::NewObject(method) | Op::LoadFunction(method, _) | Op::MethodToken(method) => &method.owner,
        Op::LoadField(field) | Op::LoadFieldAddress(field) | Op::StoreField(field) | Op::FieldToken(field) => &field.owner,
        Op::TypeToken(of) | Op::NewArray(of) | Op::Cast(of) => of,
        _ => return None,
    };
    match owner.definition() {
        Type::Class(id) => Some(*id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::ast::{FieldRef, MethodRef};
    use crate::model::Constant;

    const HOLDER: TypeId = 7;

    fn call(owner: TypeId, index: u32) -> Op {
        let method = MethodRef {
            owner: Type::Class(owner),
            name: format!("Method{index}").into(),
            id: Some(MethodId { owner, index }),
            arguments: Vec::new(),
            parameters: Vec::new(),
            result: Type::OBJECT,
            is_static: true,
            is_inferred: false,
        };
        Op::Call(Arc::new(method), false, None)
    }

    fn number(field: u32) -> Op {
        let id = Some((HOLDER, field));
        Op::LoadField(Arc::new(FieldRef {
            owner: Type::Class(HOLDER),
            name: "Value".into(),
            id,
            field_type: Type::OBJECT,
            is_static: true,
        }))
    }

    fn body(ops: Vec<Op>) -> IlBody {
        let instructions = ops.into_iter().enumerate().map(|(i, op)| Instruction { offset: i as u32, op }).collect();
        IlBody { instructions, ..Default::default() }
    }

    fn text(body: &IlBody) -> Vec<String> {
        let name = |op: &Op| match op {
            Op::Nop => None,
            Op::Call(method, ..) => Some(format!("{:?}.{}", method.owner, method.name)),
            other => Some(format!("{other:?}")),
        };
        body.instructions.iter().filter_map(|i| name(&i.op)).collect()
    }

    /// A method which passes two values to one of several methods
    fn passing(targets: u32) -> Vec<Instruction> {
        let end = 3 + targets as usize * 2;
        let mut ops = vec![Op::LoadArgument(0), Op::LoadArgument(1), Op::Switch((0..targets as usize).map(|i| 3 + i * 2).collect())];
        (0..targets).for_each(|i| ops.extend([call(targets, i), Op::Branch(end)]));
        ops.push(Op::Return);
        body(ops).instructions
    }

    /// Methods for one, two and four calls
    fn proxies() -> Proxies {
        let calls = [1, 2, 4].map(|count| (MethodId { owner: 100, index: count }, passed_calls(&passing(count)).unwrap()));
        Proxies { calls: calls.into(), holders: [HOLDER].into(), ..Default::default() }
    }

    #[test]
    fn numbers_follow_from_the_uses() {
        let mut proxies = proxies();
        let used = |method: u32, fields: &[u32]| -> Vec<(MethodId, FieldId)> {
            fields.iter().map(|&field| (MethodId { owner: 100, index: method }, (HOLDER, field))).collect()
        };
        // The field with the number 5 was created first, because something else has the same value.
        let uses = [used(1, &[6]), used(2, &[6, 5]), used(4, &[6, 5, 8, 9])].concat();
        proxies.find_numbers(&uses.into_iter().collect(), &|_| 0);
        assert_eq!([6, 5, 8, 9].map(|field| proxies.numbers[&(HOLDER, field)]), [0, 1, 2, 3]);

        let mut body = body(vec![
            Op::LoadArgument(3),
            number(8),
            // A mark
            Op::Constant(Constant::I32(77)),
            Op::BranchTrue(7),
            Op::Constant(Constant::I32(1)),
            Op::Constant(Constant::I32(2)),
            Op::Pop,
            call(100, 4),
            number(6),
            call(100, 1),
            Op::Return,
        ]);
        proxies.restore(&mut body);
        assert_eq!(text(&body), ["LoadArgument(3)", "Class(4).Method2", "Class(1).Method0", "Return"]);
    }

    #[test]
    fn impossible_numbers_are_not_used() {
        let mut proxies = proxies();
        let method = MethodId { owner: 100, index: 1 };
        proxies.find_numbers(&[(method, (HOLDER, 0)), (method, (HOLDER, 1))].into(), &|_| 0);
        assert!(proxies.numbers.is_empty());
        let mut body = body(vec![number(0), call(100, 1), Op::Return]);
        proxies.restore(&mut body);
        assert!(text(&body)[1].ends_with("Method1"));
    }

    #[test]
    fn other_methods_do_not_pass_calls() {
        let mut other = passing(2);
        other[3].op = Op::Pop;
        assert!(passed_calls(&other).is_none() && passed_calls(&other[..2]).is_none());
    }

    #[test]
    fn loops_are_not_marks() {
        let ops = || vec![Op::Constant(Constant::I32(1)), Op::BranchTrue(4), Op::Pop, Op::Pop, Op::Return, Op::Branch(2)];
        let mut body = body(ops());
        remove_marks(&mut body);
        assert_eq!(text(&body).len(), ops().len());
    }
}
