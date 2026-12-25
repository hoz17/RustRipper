//! Loops whose counter is the address of an element or the distance of it in bytes. They get a normal index.

use super::lifter::{Lift, Lifter};
use super::memory::ARRAY_DATA;
use super::value::{Address, Value};
use crate::ast::*;
use crate::model::*;

/// Places which are the same number of bytes apart. The variable for them has the number of the place.
#[derive(Clone, Debug, PartialEq)]
pub struct Walk {
    /// The array, or zero for a distance
    pub base: Value,
    pub first: i64,
    pub step: i64,
}

/// The start of an address, the distance from it, and an index with its size
type Linear = (Value, i64, Option<(Expr, i64)>);

fn divisor(a: i64, b: i64) -> i64 {
    let (mut a, mut b) = (a.abs(), b.abs());
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl Walk {
    pub fn value(&self, variable: VarId) -> Value {
        let index = Some((Expr::Variable(variable), self.step));
        Value::Address(Box::new(Address { base: self.base.clone(), offset: self.first, index }))
    }
}

/// Distances are never so large that a conversion changes them.
fn without_casts(mut value: &Expr) -> &Expr {
    while let Expr::Cast(Type::Primitive(_), inner) = value {
        value = inner;
    }
    value
}

/// Whether a value is a number which is written as a distance with an index
pub fn is_distance(value: &Value) -> bool {
    matches!(value, Value::Address(address) if address.base == Value::ZERO)
}

impl Lifter<'_, '_> {
    /// Splits an address or number into its base, the distance from it, and an index with its factor.
    pub fn linear(&self, value: &Value) -> Option<Linear> {
        Some(match value {
            Value::Number(number) => (Value::ZERO, *number, None),
            Value::Expr(number) if self.is_number(number) => {
                let (index, scale, offset) = self.factors(number);
                (Value::ZERO, offset, Some((index, scale)))
            }
            Value::Expr(_) | Value::Place(_) | Value::Address(_) => value.location(),
            _ => return None,
        })
    }

    /// Whether something consists of elements
    fn is_list(&self, base: &Value) -> bool {
        match base {
            Value::Expr(value) => matches!(self.context.type_of(value), Type::Array(_) | Type::Pointer(_) | Type::STRING),
            Value::Place(place) => matches!(place, Expr::Element(..) | Expr::Dereference(..)),
            _ => false,
        }
    }

    /// The walk for all places which a value has at the start of a block
    pub fn find_walk(&self, values: &[Value]) -> Option<Walk> {
        let all: Vec<Linear> = values.iter().map(|v| self.linear(v)).collect::<Option<_>>()?;
        let (base, start, _) = all.first()?;
        if !self.is_list(base) || all.iter().any(|l| l.0 != *base) {
            return None;
        }
        let mut step = 0;
        for (_, offset, index) in &all {
            step = divisor(step, offset - start);
            step = divisor(step, index.as_ref().map_or(0, |i| i.1));
        }
        if step == 0 {
            return None;
        }
        // The first element has the number zero.
        let is_array = matches!(base, Value::Expr(value) if matches!(self.context.type_of(value), Type::Array(_)));
        let is_behind_header = |l: &Linear| l.1 >= ARRAY_DATA && (l.1 - ARRAY_DATA) % step == 0;
        let first = if is_array && all.iter().all(is_behind_header) { ARRAY_DATA } else { *start };
        Some(Walk { base: base.clone(), first, step })
    }

    /// The numbers of the places
    pub fn walk_sources(&self, walk: &Walk, values: &[Value]) -> Option<Vec<Expr>> {
        values
            .iter()
            .map(|value| {
                let (base, offset, index) = self.linear(value)?;
                let distance = offset - walk.first;
                if base != walk.base || distance % walk.step != 0 {
                    return None;
                }
                let count = Expr::int(i32::try_from(distance / walk.step).ok()?);
                let Some((index, scale)) = index else { return Some(count) };
                if scale % walk.step != 0 {
                    return None;
                }
                let mut result = self.context.index(index);
                if scale != walk.step {
                    result = self.context.binary(BinaryOp::Multiply, false, result, Expr::int((scale / walk.step) as i32));
                }
                Some(if distance == 0 { result } else { self.context.binary(BinaryOp::Add, false, result, count) })
            })
            .collect()
    }

    /// The first value and the step of a variable which counts bytes, if they are those of elements
    pub fn find_distance(&self, variable: VarId, sources: &[Expr], size: i64) -> Option<Walk> {
        let own = Expr::Variable(variable);
        let mut first: Option<i64> = None;
        let mut step = 0;
        for source in sources {
            let mut current = source;
            for _ in 0..4 {
                current = match current {
                    Expr::Cast(Type::Primitive(_), inner) => inner,
                    Expr::Variable(other) if *other != variable => {
                        match self.definitions.get(other).or_else(|| self.last_definitions.get(other)) {
                            Some(known) => known,
                            None => break,
                        }
                    }
                    _ => break,
                };
            }
            match current {
                Expr::Binary(BinaryOp::Add | BinaryOp::Subtract, a, b) if *without_casts(a) == own => step = divisor(step, b.as_int()?),
                current if *current == own => {}
                current => {
                    let (_, offset, index) = match current.as_int() {
                        Some(number) => (Value::ZERO, number, None),
                        None => self.linear(&Value::Expr(source.clone()))?,
                    };
                    let known = *first.get_or_insert(offset);
                    step = divisor(step, offset - known);
                    step = divisor(step, index.map_or(0, |i| i.1));
                }
            }
        }
        (step > 1 && step % size == 0).then_some(Walk { base: Value::ZERO, first: first?, step })
    }

    /// Adds a distance with an index to something.
    pub fn add_distance(&mut self, a: &Value, b: &Value) -> Lift<Option<Value>> {
        let (Some((base, x, first)), Some((other, y, second))) = (self.linear(a), self.linear(b)) else { return Ok(None) };
        let base = match (base, other) {
            (base, Value::Number(0)) | (Value::Number(0), base) => base,
            _ => return Ok(None),
        };
        let index = match (first, second) {
            (Some(one), None) | (None, Some(one)) => Some(one),
            (None, None) => None,
            (Some((a, s)), Some((b, t))) if s == t => {
                let sum = self.context.binary(BinaryOp::Add, false, self.context.index(a), self.context.index(b));
                Some((self.keep(sum), s))
            }
            _ => return Ok(None),
        };
        Ok(Some(Value::Address(Box::new(Address { base, offset: x + y, index }))))
    }

    /// A distance as a normal number
    pub fn distance_number(&mut self, value: &Value, wide: bool) -> Option<Expr> {
        let Value::Address(address) = value else { return None };
        if address.base != Value::ZERO {
            return None;
        }
        let number = |value: i64| if wide { Expr::Constant(Constant::I64(value)) } else { Expr::int(value as i32) };
        let Some((index, scale)) = address.index.clone() else { return Some(number(address.offset)) };
        let index = if wide { self.context.convert(index, Primitive::I64, true) } else { self.context.index(index) };
        let product = self.context.binary(BinaryOp::Multiply, false, index, number(scale));
        Some(match address.offset {
            0 => product,
            offset => self.context.binary(BinaryOp::Add, false, product, number(offset)),
        })
    }

    /// Compares the numbers of two places instead of their addresses.
    pub fn compare_places(&self, op: BinaryOp, a: &Value, b: &Value) -> Option<Expr> {
        if !matches!(a, Value::Address(_)) && !matches!(b, Value::Address(_)) {
            return None;
        }
        let ((base, x, first), (other, y, second)) = (self.linear(a)?, self.linear(b)?);
        let scale = first.as_ref().or(second.as_ref())?.1;
        let is_fitting = |index: &Option<(Expr, i64)>| index.as_ref().is_none_or(|i| i.1 == scale);
        if base != other || !is_fitting(&first) || !is_fitting(&second) || (y - x) % scale != 0 {
            return None;
        }
        let distance = (y - x) / scale;
        let count = |number: i64| i32::try_from(number).ok().map(Expr::int);
        let index = |index: (Expr, i64)| self.context.index(index.0);
        let (a, b) = match (first, second) {
            (Some(a), None) => (index(a), count(distance)?),
            (None, Some(b)) => (count(-distance)?, index(b)),
            (Some(a), Some(b)) if distance == 0 => (index(a), index(b)),
            (Some(a), Some(b)) => (index(a), self.context.binary(BinaryOp::Add, false, index(b), count(distance)?)),
            (None, None) => return None,
        };
        Some(self.context.binary(op, false, a, b))
    }
}
