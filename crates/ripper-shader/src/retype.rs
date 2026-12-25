//! Finds the types of variables in programs which do not have them.
//!
//! The registers of Direct3D have no type, so numbers with other types are written as `asfloat(x)` and read as `asint(x)`.
//! When a variable gets the type of its values, these conversions disappear.

use crate::hlsl::visit_vars;
use crate::ir::*;
use crate::split::simple;

/// What speaks for each type of a variable
#[derive(Clone, Copy, Default)]
struct Votes {
    float: u32,
    int: u32,
    unsigned: u32,
    /// Writes of a value which is true or false
    truths: u32,
    /// Other writes
    others: u32,
}

impl Votes {
    fn add(&mut self, base: Base, weight: u32) {
        match base {
            Base::Float => self.float += weight,
            Base::Int => self.int += weight,
            Base::UInt => self.unsigned += weight,
            Base::Bool => {}
        }
    }

    fn best(&self, old: Base) -> Base {
        if self.truths > 0 && self.others == 0 {
            return Base::Bool;
        }
        let whole = self.int + self.unsigned;
        match () {
            () if whole == 0 && self.float == 0 => old,
            () if self.float >= whole => Base::Float,
            () if self.unsigned > self.int => Base::UInt,
            () => Base::Int,
        }
    }
}

/// Whether all components of a number are 0, or all bits are set
fn is_truth_number(value: &Expr) -> bool {
    matches!(&value.kind, Kind::Number(bits) if value.base() != Base::Bool && bits.iter().all(|b| matches!(*b, 0 | u32::MAX)))
}

/// The condition of `condition ? -1 : 0`, through conversions
fn truth(value: &Expr) -> Option<Expr> {
    match &value.kind {
        Kind::Bits(inner) => truth(inner),
        Kind::Swizzle(inner, components) if inner.size() == 1 => truth(inner).map(|c| c.swizzled(components)),
        Kind::Select(condition, yes, no) if is_truth_number(yes) && is_truth_number(no) => {
            let first = |e: &Expr| if let Kind::Number(bits) = &e.kind { bits[0] } else { 0 };
            let is_same = |e: &Expr| matches!(&e.kind, Kind::Number(bits) if bits.iter().all(|b| *b == bits[0]));
            (is_same(yes) && is_same(no) && first(yes) != 0 && first(no) == 0).then(|| (**condition).clone().widened(value.size()))
        }
        _ => None,
    }
}

/// Counts what the value which is written to a variable says about its type.
fn vote_for_value(value: &Expr, votes: &mut Votes) {
    match &value.kind {
        Kind::Number(_) | Kind::Var(_) => {}
        Kind::Swizzle(inner, _) => vote_for_value(inner, votes),
        Kind::Bits(inner) if matches!(simple(inner), Some(_)) || matches!(inner.kind, Kind::Number(_)) => {}
        Kind::Bits(inner) => votes.add(inner.base(), 2),
        Kind::Select(_, yes, no) => {
            vote_for_value(yes, votes);
            vote_for_value(no, votes);
        }
        Kind::Construct(parts) => parts.iter().for_each(|part| vote_for_value(part, votes)),
        _ => votes.add(value.base(), 2),
    }
}

/// Counts how the variables in an expression are used.
fn vote_for_uses(value: &Expr, all: &mut [Votes]) {
    match &value.kind {
        Kind::Bits(inner) => match simple(inner) {
            Some((id, _)) => all[id].add(value.base(), 1),
            None => vote_for_uses(inner, all),
        },
        // These only pass a value on.
        Kind::Select(..) | Kind::Construct(_) | Kind::Swizzle(..) => value.for_each(&mut |part| {
            if simple(part).is_none() {
                vote_for_uses(part, all);
            }
        }),
        _ => value.for_each(&mut |part| match simple(part) {
            Some((id, _)) => all[id].add(part.base(), 1),
            None => vote_for_uses(part, all),
        }),
    }
}

/// Gives local variables the types which fit best. The values stay the same, bit by bit.
pub fn retype(function: &mut Function) {
    let mut votes = vec![Votes::default(); function.variables.len()];
    let mut is_free: Vec<bool> = function
        .variables
        .iter()
        .map(|v| v.storage == Storage::Local && v.table.is_empty() && matches!(v.ty, Type::Vector(base, _) if base != Base::Bool))
        .collect();
    for_each_statement(&function.body, &mut |s| {
        if let Stmt::Assign(target, value) = s {
            match simple(target) {
                Some((id, _)) => {
                    vote_for_value(value, &mut votes[id]);
                    if truth(value).is_some() {
                        votes[id].truths += 1;
                    } else if !is_truth_number(value) {
                        votes[id].others += 1;
                    }
                    vote_for_uses(value, &mut votes);
                }
                None => {
                    // Parts with a computed number keep their type.
                    let mut base = target;
                    while let Kind::Index(inner, _) | Kind::Swizzle(inner, _) | Kind::Field(inner, _) = &base.kind {
                        base = inner;
                    }
                    visit_vars(base, &mut |id| is_free[id] = false);
                    vote_for_uses(value, &mut votes);
                }
            }
        } else {
            s.for_each_expr(&mut |e| vote_for_uses(e, &mut votes));
        }
    });
    let mut changed = vec![None; votes.len()];
    for (id, variable) in function.variables.iter_mut().enumerate() {
        let Type::Vector(old, size) = variable.ty else { continue };
        let best = votes[id].best(old);
        if is_free[id] && best != old {
            variable.ty = Type::Vector(best, size);
            changed[id] = Some((variable.ty.clone(), old));
        }
    }
    if changed.iter().any(Option::is_some) {
        change_all(&mut function.body, &changed);
    }
}

type Changed = [Option<(Type, Base)>];

/// Reads a variable with its new type as the old one.
fn read_as(value: Expr, old: Base) -> Expr {
    if value.base() != Base::Bool {
        return value.with_bits_of(old);
    }
    let size = value.size();
    Expr::select(value, Expr::splat(u32::MAX, Base::Int, size), Expr::splat(0, Base::Int, size)).with_bits_of(old)
}

fn change(value: &mut Expr, changed: &Changed) {
    if let Some((id, components)) = simple(value) {
        if let Some((ty, old)) = &changed[id] {
            *value = read_as(Expr::new(Kind::Var(id), ty.clone()).swizzled(&components), *old);
        }
        return;
    }
    value.for_each_mut(&mut |part| change(part, changed));
    // `asint(asfloat(x))` is `x`.
    if let Kind::Bits(inner) = &mut value.kind {
        let inner = std::mem::replace(&mut **inner, Expr::number(0.0));
        *value = inner.with_bits_of(value.base());
    }
}

fn change_all(body: &mut [Stmt], changed: &Changed) {
    for statement in body {
        if let Stmt::Assign(target, value) = statement
            && let Some((id, components)) = simple(target)
        {
            change(value, changed);
            if let Some((ty, _)) = &changed[id] {
                *target = Expr::new(Kind::Var(id), ty.clone()).swizzled(&components);
                let old = std::mem::replace(value, Expr::number(0.0));
                *value = match (target.base(), truth(&old)) {
                    (Base::Bool, Some(condition)) => condition,
                    (Base::Bool, None) => match old.kind {
                        Kind::Number(bits) => Expr::new(Kind::Number(bits.iter().map(|b| u32::from(*b != 0)).collect()), target.ty.clone()),
                        // This does not happen, because then the variable does not become a truth value.
                        _ => Expr::binary(Binary::NotEqual, old.clone().with_bits_of(Base::Int), Expr::splat(0, Base::Int, old.size())),
                    },
                    (base, _) => old.with_bits_of(base),
                };
            }
        } else {
            statement.for_each_expr_mut(&mut |e| change(e, changed));
        }
        statement.blocks_mut().into_iter().for_each(|block| change_all(block, changed));
    }
}
