//! Restores divisions and products with constants, for which compilers use faster instructions.
//!
//! `x / 10` is `(x * 1717986919L >> 34) + sign`, and `x * 31` is `(x << 5) - x`.

use std::collections::HashMap;

use super::decoder::Alu;
use super::lifter::{Lift, Lifter, gap};
use super::value::{Product, Value};
use crate::ast::*;
use crate::model::*;

/// How many variables are followed to find out how a number was calculated
const MAX_DEPTH: u32 = 8;

const I32: Type = Type::Primitive(Primitive::I32);
const U32: Type = Type::Primitive(Primitive::U32);
const I64: Type = Type::Primitive(Primitive::I64);
const U64: Type = Type::Primitive(Primitive::U64);

/// `value * multiplier / 2^shift`, rounded down
#[derive(Clone, Debug, PartialEq)]
struct Scaled {
    value: Expr,
    multiplier: i128,
    shift: u32,
}

/// The number by which all values with some bits are divided with a multiplication and a shift, if it is a division.
///
/// With `divisor * multiplier = 2^shift + error`, the quotient is right for all values below `2^bits` if
/// `0 < error <= 2^(shift - bits)` (Granlund and Montgomery, Division by Invariant Integers using Multiplication).
pub fn divisor_of(multiplier: i128, shift: u32, bits: u32) -> Option<i64> {
    if multiplier <= 0 || shift < bits || shift > 120 {
        return None;
    }
    let power = 1i128 << shift;
    let divisor = (power + multiplier - 1) / multiplier;
    let error = divisor.checked_mul(multiplier)? - power;
    let is_right = divisor > 1 && error > 0 && error <= 1i128 << (shift - bits);
    i64::try_from(divisor).ok().filter(|_| is_right)
}

impl Lifter<'_, '_> {
    /// Moves the upper half of a product to the right. For numbers without a sign, this is the whole division.
    pub fn shifted_product(&self, product: &Product, is_signed: bool, by: u32) -> Lift<Value> {
        let product = Product { shift: product.shift + by, ..product.clone() };
        if product.is_signed {
            return match (is_signed, by) {
                (true, _) => Ok(Value::Product(Box::new(product))),
                (false, 63) => Ok(Value::Product(Box::new(Product { shift: product.shift - by, is_sign: true, ..product }))),
                _ => Err(gap("the upper half of a product")),
            };
        }
        // An even number is divided by its powers of two first.
        let mut value = &product.value;
        while let Expr::Variable(variable) = value
            && let Some(known @ (Expr::Variable(_) | Expr::Binary(BinaryOp::ShiftRight, ..))) = self.definitions.get(variable)
        {
            value = known;
        }
        let (value, before) = match shifted(value) {
            Some((inner, before)) if before < 64 => (self.without_sign(inner), before),
            _ => (&product.value, 0),
        };
        let divisor = divisor_of(product.multiplier, product.shift, 64 - before).and_then(|d| d.checked_mul(1 << before));
        let divisor = divisor.ok_or_else(|| gap("the upper half of a product"))?;
        let divisor = Expr::Constant(Constant::I64(divisor));
        Ok(Value::Expr(self.context.binary(BinaryOp::Divide, true, value.clone(), divisor)))
    }

    /// A number without the conversion to one which has no sign
    fn without_sign<'e>(&self, value: &'e Expr) -> &'e Expr {
        match value {
            Expr::Cast(U64, inner) if width(&self.context.type_of(inner)) == Some(64) => inner,
            _ => value,
        }
    }

    /// Adds the sign to a product, which makes it a division, or the number itself if the multiplier has 65 bits.
    pub fn sum_with_product(&mut self, op: Alu, product: &Product, other: &Value) -> Lift<Value> {
        let unknown = || gap("the upper half of a product");
        match other {
            Value::Expr(value) if op == Alu::Add && product.is_signed && product.shift == 64 && *value == product.value => {
                let multiplier = product.multiplier + (1 << 64);
                Ok(Value::Product(Box::new(Product { multiplier, ..product.clone() })))
            }
            Value::Product(other) if op == Alu::Add && product.is_signed && product.is_sign != other.is_sign => {
                let (whole, sign) = if product.is_sign { (&**other, product) } else { (product, &**other) };
                if whole.value != sign.value || whole.multiplier != sign.multiplier {
                    return Err(unknown());
                }
                let divisor = divisor_of(whole.multiplier, whole.shift, 63).ok_or_else(unknown)?;
                let divisor = Expr::Constant(Constant::I64(divisor));
                Ok(Value::Expr(self.context.binary(BinaryOp::Divide, false, whole.value.clone(), divisor)))
            }
            _ => Err(unknown()),
        }
    }
}

/// The expressions of variables, and their types
struct Known<'a> {
    definitions: &'a HashMap<VarId, Expr>,
    type_of: &'a dyn Fn(&Expr) -> Type,
}

fn shifted(value: &Expr) -> Option<(&Expr, u32)> {
    let Expr::Binary(BinaryOp::ShiftRight, inner, by) = value else { return None };
    Some((inner, u32::try_from(by.as_int()?).ok()?))
}

fn number(of: &Type, value: i64) -> Option<Expr> {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(Expr::Constant(match of {
        Type::Primitive(Primitive::I32) => Constant::I32(value as i32),
        Type::Primitive(Primitive::U32) => Constant::U32(value as u32),
        Type::Primitive(Primitive::I64) => Constant::I64(value),
        Type::Primitive(Primitive::U64) => Constant::U64(value as u64),
        _ => return None,
    }))
}

/// The size of a number with 32 or 64 bits
fn width(of: &Type) -> Option<u32> {
    match *of {
        I32 | U32 => Some(32),
        I64 | U64 => Some(64),
        _ => None,
    }
}

/// `value` as a number of another type with the same size
fn converted(value: Expr, from: &Type, to: &Type) -> Expr {
    if from == to { value } else { Expr::Cast(to.clone(), Box::new(value)) }
}

fn binary(op: BinaryOp, a: Expr, b: Expr) -> Expr {
    Expr::Binary(op, Box::new(a), Box::new(b))
}

impl Known<'_> {
    /// A number without conversions which keep all of its bits
    fn bare<'e>(&'e self, value: &'e Expr) -> &'e Expr {
        let mut value = value;
        for _ in 0..MAX_DEPTH {
            let Expr::Cast(to, inner) = self.resolve(value) else { break };
            let (to, from) = (width(to), width(&(self.type_of)(inner)));
            if to.is_some() && to == from {
                value = inner;
            } else if let Expr::Cast(_, small) = self.resolve(inner)
                && to == Some(32)
                && from == Some(64)
                && width(&(self.type_of)(small)) == Some(32)
            {
                value = small;
            } else {
                break;
            }
        }
        value
    }

    /// How a variable was calculated
    fn resolve<'e>(&'e self, value: &'e Expr) -> &'e Expr {
        let mut value = value;
        for _ in 0..MAX_DEPTH {
            match value {
                Expr::Variable(variable) => match self.definitions.get(variable) {
                    Some(known) => value = known,
                    None => break,
                },
                _ => break,
            }
        }
        value
    }

    /// The product of a number with 32 bits, without the lowest bits
    fn scaled(&self, value: &Expr, depth: u32) -> Option<Scaled> {
        let value = self.resolve(value);
        if depth > MAX_DEPTH {
            return None;
        }
        let of = (self.type_of)(value);
        match value {
            Expr::Binary(BinaryOp::Multiply, a, b) if of == I64 => {
                let (value, by) = if let Some(by) = b.as_int() { (a, by) } else { (b, a.as_int()?) };
                let Expr::Cast(_, inner) = self.resolve(value) else { return None };
                let is_small = i32::try_from(by).is_ok() && (self.type_of)(inner) == I32;
                is_small.then(|| Scaled { value: (**inner).clone(), multiplier: by.into(), shift: 0 })
            }
            Expr::Binary(BinaryOp::ShiftRight, ..) if of == I64 || of == I32 => {
                let (inner, by) = shifted(value)?;
                let scaled = self.scaled(inner, depth + 1)?;
                Some(Scaled { shift: scaled.shift + by, ..scaled })
            }
            Expr::Cast(to, inner) if matches!(*to, I32 | U32) => {
                let inner = self.resolve(inner);
                if let Some((product, 32)) = shifted(inner)
                    && let Expr::Cast(U64, product) = self.resolve(product)
                {
                    let scaled = self.scaled(product, depth + 1).filter(|s| s.shift == 0)?;
                    return Some(Scaled { shift: 32, ..scaled });
                }
                // Only the upper half fits.
                self.scaled(inner, depth + 1).filter(|s| s.shift >= 32)
            }
            Expr::Binary(BinaryOp::Add, a, b) if width(&of) == Some(32) => [(a, b), (b, a)].into_iter().find_map(|(half, other)| {
                // The multiplier has 33 bits.
                let scaled = self.scaled(half, depth + 1).filter(|s| s.shift == 32 && s.value == *self.bare(other))?;
                Some(Scaled { multiplier: scaled.multiplier + (1 << 32), ..scaled })
            }),
            _ => None,
        }
    }

    /// The number whose sign bit this is
    fn sign_of(&self, value: &Expr) -> Option<Scaled> {
        let mut value = self.resolve(value);
        if let Expr::Cast(to, inner) = value
            && matches!(*to, I32 | U32)
        {
            value = self.resolve(inner);
        }
        let (inner, by) = shifted(value)?;
        let Expr::Cast(to, number) = self.resolve(inner) else { return None };
        let is_sign = matches!((to, by), (&U64, 63) | (&U32, 31));
        is_sign.then(|| self.scaled(number, 0)).flatten()
    }

    fn division(&self, a: &Expr, b: &Expr) -> Option<Expr> {
        let quotient = self.scaled(a, 0)?;
        let sign = self.sign_of(b)?;
        if sign.value != quotient.value || (sign.multiplier > 0) != (quotient.multiplier > 0) {
            return None;
        }
        let divisor = number(&I32, divisor_of(quotient.multiplier, quotient.shift, 31)?)?;
        Some(binary(BinaryOp::Divide, quotient.value, divisor))
    }

    /// `(ulong)x * 3435973837 >> 35` is `x / 10` for a number without a sign.
    fn unsigned_division(&self, value: &Expr) -> Option<Expr> {
        let (product, shift) = shifted(value)?;
        let of = (self.type_of)(value);
        let Expr::Binary(BinaryOp::Multiply, a, b) = self.resolve(self.bare(product)) else { return None };
        let (value, by) = if let Some(by) = b.as_int() { (a, by) } else { (b, a.as_int()?) };
        let Expr::Cast(_, inner) = self.resolve(value) else { return None };
        if of != U64 || shift < 32 || (self.type_of)(inner) != U32 || !(1..1 << 32).contains(&by) {
            return None;
        }
        let divisor = number(&U32, divisor_of(by.into(), shift, 32)?)?;
        Some(Expr::Cast(of, Box::new(binary(BinaryOp::Divide, (**inner).clone(), divisor))))
    }

    /// The number which was made ready for a division by `2^bits` that rounds to zero: `x < 0 ? x + 2^bits - 1 : x`
    fn rounded<'e>(&'e self, value: &'e Expr, bits: u32) -> Option<&'e Expr> {
        let more = (1i64 << bits) - 1;
        match self.resolve(value) {
            Expr::Conditional(condition, below, other) => {
                let x = self.bare(other);
                let is_negative = matches!(self.resolve(condition), Expr::Binary(BinaryOp::Less, a, b)
                    if self.bare(a) == x && b.as_int() == Some(0) && matches!((self.type_of)(a), I32 | I64));
                let is_sum = matches!(self.resolve(below), Expr::Binary(BinaryOp::Add, a, b)
                    if self.bare(a) == x && b.as_int() == Some(more));
                (is_negative && is_sum).then_some(x)
            }
            Expr::Binary(BinaryOp::Add, a, b) if bits == 1 => [(a, b), (b, a)].into_iter().find_map(|(x, sign)| {
                let x = self.bare(x);
                let (inner, by) = shifted(self.resolve(self.bare(sign)))?;
                let Expr::Cast(to, number) = self.resolve(inner) else { return None };
                let is_sign = matches!((to, by), (&U64, 63) | (&U32, 31)) && self.bare(number) == x;
                is_sign.then_some(x)
            }),
            _ => None,
        }
    }

    /// Divisions by `2^n` and what is left of them
    fn small_division(&self, value: &Expr) -> Option<Expr> {
        let of = (self.type_of)(value);
        if !matches!(of, I32 | I64) {
            return None;
        }
        let divided = |x: &Expr, bits: u32| {
            let from = (self.type_of)(x);
            (from == of).then(|| Some(binary(BinaryOp::Divide, x.clone(), number(&of, 1 << bits)?))).flatten()
        };
        match value {
            Expr::Binary(BinaryOp::ShiftRight, ..) => {
                let (inner, bits) = shifted(value).filter(|s| (1..31).contains(&s.1))?;
                divided(self.rounded(inner, bits)?, bits)
            }
            // `x / 4 * 4`
            Expr::Binary(BinaryOp::And, inner, mask) => {
                let size = mask.as_int().filter(|m| (-(1 << 30)..-1).contains(m))?.checked_neg()?;
                let bits = (size.count_ones() == 1).then_some(size.trailing_zeros())?;
                let quotient = divided(self.rounded(inner, bits)?, bits)?;
                Some(binary(BinaryOp::Multiply, quotient, number(&of, size)?))
            }
            // `-x < 0 ? x & 3 : -(-x & 3)` and `x < 0 ? -(x & 1) : x & 1` are `x % 4` and `x % 2`.
            Expr::Conditional(condition, yes, no) => {
                let Expr::Binary(op @ (BinaryOp::Less | BinaryOp::GreaterOrEqual), tested, zero) = self.resolve(condition) else {
                    return None;
                };
                let masked = |value: &'_ Expr| match self.resolve(value) {
                    Expr::Binary(BinaryOp::And, x, mask) => Some((self.bare(x).clone(), mask.as_int()?)),
                    _ => None,
                };
                let negated = |value: &'_ Expr| match self.resolve(value) {
                    Expr::Unary(UnaryOp::Negate, inner) => Some((**inner).clone()),
                    _ => None,
                };
                if !matches!((self.type_of)(tested), I32 | I64) {
                    return None;
                }
                let (below, above) = if *op == BinaryOp::Less { (yes, no) } else { (no, yes) };
                let tested = self.bare(tested);
                let (x, mask) = if let Some((x, mask)) = masked(below) {
                    let (other, second) = masked(&negated(above)?)?;
                    let is_negated = other == *tested && negated(tested).is_some_and(|n| *self.bare(&n) == x);
                    (is_negated && mask == second).then_some((x, mask))?
                } else {
                    let ((x, mask), (other, second)) = (masked(&negated(below)?)?, masked(above)?);
                    (x == *tested && x == other && mask == second).then_some((x, mask))?
                };
                let size = mask.checked_add(1).filter(|s| (2..1 << 30).contains(s) && s.count_ones() == 1)?;
                let is_same = zero.as_int() == Some(0) && (self.type_of)(&x) == of;
                is_same.then(|| Some(binary(BinaryOp::Remainder, x, number(&of, size)?))).flatten()
            }
            _ => None,
        }
    }

    /// `x - x / y * y` is `x % y`. The factor is that of the second number, which is added.
    fn remainder(&self, x: &Expr, quotient: &Expr, factor: i64, of: &Type) -> Option<Expr> {
        let Expr::Binary(BinaryOp::Divide, dividend, divisor) = self.resolve(quotient) else { return None };
        let is_rest = *self.bare(dividend) == *self.bare(x) && divisor.as_int().and_then(i64::checked_neg) == Some(factor);
        let from = (self.type_of)(dividend);
        is_rest.then(|| converted(Expr::Binary(BinaryOp::Remainder, dividend.clone(), divisor.clone()), &from, of))
    }

    /// A number as a product with a constant
    fn product<'e>(&'e self, value: &'e Expr) -> (&'e Expr, i64) {
        let is_small = width(&(self.type_of)(value)) == Some(32);
        let (mut value, mut factor) = (self.bare(value), 1i64);
        for _ in 0..MAX_DEPTH {
            let inner = match self.resolve(value) {
                Expr::Binary(BinaryOp::Multiply, a, b) => b.as_int().map(|by| (&**a, by)),
                Expr::Binary(BinaryOp::ShiftLeft, a, b) => match b.as_int() {
                    Some(by @ 0..=30) => Some((&**a, 1 << by)),
                    _ => None,
                },
                _ => None,
            };
            let Some((next, by)) = inner else { break };
            let Some(all) = factor.checked_mul(by) else { break };
            #[expect(clippy::cast_possible_truncation)]
            let all = if is_small { i64::from(all as i32) } else { all };
            (value, factor) = (self.bare(next), all);
        }
        (value, factor)
    }

    /// The same number, calculated in a simpler way
    fn simpler(&self, value: &Expr) -> Option<Expr> {
        if let Expr::Conditional(..) = value {
            return self.small_division(value);
        }
        let Expr::Binary(op, a, b) = value else { return None };
        let of = (self.type_of)(value);
        width(&of)?;
        let multiple = |base: &Expr, factor: i64| {
            let base = converted(base.clone(), &(self.type_of)(base), &of);
            Some(binary(BinaryOp::Multiply, base, number(&of, factor)?))
        };
        match op {
            BinaryOp::ShiftRight => self.unsigned_division(value).or_else(|| self.small_division(value)),
            BinaryOp::And => self.small_division(value),
            BinaryOp::Add => {
                if width(&of) == Some(32)
                    && let Some(quotient) = self.division(a, b).or_else(|| self.division(b, a))
                {
                    return Some(converted(quotient, &I32, &of));
                }
                let ((x, first), (y, second)) = (self.product(a), self.product(b));
                if let Some(rest) = self.remainder(a, y, second, &of).or_else(|| self.remainder(b, x, first, &of)) {
                    return Some(rest);
                }
                // `~(x / y * y) + x` is `x % y - 1`.
                let smaller = [(a, b), (b, a)].into_iter().find_map(|(inverse, x)| {
                    let Expr::Unary(UnaryOp::Complement, multiple) = self.resolve(self.bare(inverse)) else { return None };
                    let (quotient, factor) = self.product(multiple);
                    let rest = self.remainder(x, quotient, factor.checked_neg()?, &of)?;
                    Some(binary(BinaryOp::Subtract, rest, number(&of, 1)?))
                });
                if smaller.is_some() {
                    return smaller;
                }
                let is_multiple = x == y && x.as_int().is_none() && (first, second) != (1, 1);
                is_multiple.then(|| multiple(x, first.checked_add(second).filter(|f| *f != 0)?)).flatten()
            }
            BinaryOp::Subtract => {
                let ((x, first), (y, second)) = (self.product(a), self.product(b));
                if let Some(rest) = self.remainder(a, y, second.checked_neg()?, &of) {
                    return Some(rest);
                }
                let is_multiple = x == y && x.as_int().is_none() && (first, second) != (1, 1);
                is_multiple.then(|| multiple(x, first.checked_sub(second).filter(|f| *f != 0)?)).flatten()
            }
            BinaryOp::ShiftLeft => {
                let (x, factor) = self.product(value);
                let is_product = matches!(self.resolve(self.bare(a)), Expr::Binary(BinaryOp::Multiply, ..));
                is_product.then(|| multiple(x, factor)).flatten()
            }
            _ => None,
        }
    }
}

impl Lifter<'_, '_> {
    /// A calculation with constants as it was before the compiler changed it
    pub fn simpler(&self, value: Expr) -> Expr {
        let type_of = |e: &Expr| self.context.type_of(e);
        let known = Known { definitions: &self.definitions, type_of: &type_of };
        known.simpler(&value).unwrap_or(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_divisors() {
        // Multipliers of real compilers, with their shifts behind the product
        assert_eq!(divisor_of(0x6666_6667, 34, 31), Some(10));
        assert_eq!(divisor_of(0x5555_5556, 32, 31), Some(3));
        assert_eq!(divisor_of(0x9249_2493, 34, 31), Some(7));
        assert_eq!(divisor_of(0x8888_8889, 37, 31), Some(60));
        assert_eq!(divisor_of(0xcccc_cccd, 35, 32), Some(10));
        assert_eq!(divisor_of(0xa2e3_ff1d_e205_81e3, 103, 63), Some(864_000_000_000));
        // Not exact for all numbers
        assert_eq!(divisor_of(0x6666_6666, 34, 31), None);
        assert_eq!(divisor_of(0x6666_6667, 30, 31), None);
        assert_eq!(divisor_of(-5, 40, 31), None);
    }

    #[test]
    fn divisors_are_right_for_all_kinds_of_numbers() {
        for (multiplier, shift) in [(0x6666_6667i128, 34), (0x9249_2493, 34), (0x8888_8889, 37), (0x51eb_851f, 37)] {
            let divisor = i128::from(divisor_of(multiplier, shift, 31).unwrap());
            for value in (-70_000i128..70_000).chain([i32::MAX.into(), i32::MIN.into(), 1 << 30, -(1 << 30) - 1]) {
                let quotient = (value * multiplier >> shift) + i128::from(value < 0);
                assert_eq!(quotient, value / divisor, "{value} / {divisor}");
            }
        }
    }

    fn types(value: &Expr) -> Type {
        match value {
            Expr::Cast(of, _) => of.clone(),
            Expr::Binary(_, a, _) => types(a),
            Expr::Constant(Constant::I64(_)) | Expr::Variable(100..) => I64,
            Expr::Constant(Constant::U32(_)) => U32,
            Expr::Unary(_, a) => types(a),
            _ => I32,
        }
    }

    fn cast(of: Type, value: Expr) -> Expr {
        Expr::Cast(of, Box::new(value))
    }

    #[test]
    fn restores_a_division_and_its_rest() {
        let long = |value| Expr::Constant(Constant::I64(value));
        let mut definitions = HashMap::new();
        // Variable 100 is the product, 1 the quotient, and 0 the number.
        definitions.insert(100, binary(BinaryOp::Multiply, cast(I64, Expr::Variable(0)), long(0x6666_6667)));
        let quotient = cast(I32, binary(BinaryOp::ShiftRight, Expr::Variable(100), Expr::int(34)));
        let sign = cast(I32, binary(BinaryOp::ShiftRight, cast(U64, Expr::Variable(100)), Expr::int(63)));
        let sum = binary(BinaryOp::Add, quotient, sign);
        let known = Known { definitions: &definitions, type_of: &types };
        let division = binary(BinaryOp::Divide, Expr::Variable(0), Expr::int(10));
        assert_eq!(known.simpler(&sum), Some(division.clone()));

        definitions.insert(1, division);
        // `x - ((q + (q << 2)) << 1)`
        let five = binary(BinaryOp::Add, Expr::Variable(1), binary(BinaryOp::ShiftLeft, Expr::Variable(1), Expr::int(2)));
        let known = Known { definitions: &definitions, type_of: &types };
        let five = known.simpler(&five).unwrap();
        assert_eq!(five, binary(BinaryOp::Multiply, Expr::Variable(1), Expr::int(5)));
        definitions.insert(2, five);
        let rest = binary(BinaryOp::Subtract, Expr::Variable(0), binary(BinaryOp::ShiftLeft, Expr::Variable(2), Expr::int(1)));
        let known = Known { definitions: &definitions, type_of: &types };
        assert_eq!(known.simpler(&rest), Some(binary(BinaryOp::Remainder, Expr::Variable(0), Expr::int(10))));
    }

    #[test]
    fn restores_products() {
        let definitions = HashMap::new();
        let known = Known { definitions: &definitions, type_of: &types };
        let shifted = |by| binary(BinaryOp::ShiftLeft, Expr::Variable(0), Expr::int(by));
        let times = |by| Some(binary(BinaryOp::Multiply, Expr::Variable(0), Expr::int(by)));
        assert_eq!(known.simpler(&binary(BinaryOp::Subtract, shifted(5), Expr::Variable(0))), times(31));
        assert_eq!(known.simpler(&binary(BinaryOp::Add, Expr::Variable(0), shifted(1))), times(3));
        assert_eq!(known.simpler(&binary(BinaryOp::Add, Expr::Variable(0), Expr::Variable(0))), None);
        assert_eq!(known.simpler(&binary(BinaryOp::Add, Expr::Variable(1), shifted(1))), None);
    }
    #[test]
    fn restores_divisions_by_powers_of_two() {
        let mut definitions = HashMap::new();
        let x = Expr::Variable(0);
        let below = |value: Expr| binary(BinaryOp::Less, value, Expr::int(0));
        let choose = |a, b, c| Expr::Conditional(Box::new(a), Box::new(b), Box::new(c));
        definitions.insert(1, choose(below(x.clone()), binary(BinaryOp::Add, x.clone(), Expr::int(3)), x.clone()));
        definitions.insert(2, Expr::Unary(UnaryOp::Negate, Box::new(x.clone())));
        let known = Known { definitions: &definitions, type_of: &types };
        let quotient = binary(BinaryOp::Divide, x.clone(), Expr::int(4));
        assert_eq!(known.simpler(&binary(BinaryOp::ShiftRight, Expr::Variable(1), Expr::int(2))), Some(quotient.clone()));
        assert_eq!(known.simpler(&binary(BinaryOp::ShiftRight, Expr::Variable(1), Expr::int(3))), None);
        let multiple = known.simpler(&binary(BinaryOp::And, Expr::Variable(1), Expr::int(-4))).unwrap();
        assert_eq!(multiple, binary(BinaryOp::Multiply, quotient, Expr::int(4)));
        let rest = Some(binary(BinaryOp::Remainder, x.clone(), Expr::int(4)));
        assert_eq!(known.simpler(&binary(BinaryOp::Subtract, x.clone(), multiple)), rest);
        let last = |value| binary(BinaryOp::And, value, Expr::int(3));
        let negated = |value| Expr::Unary(UnaryOp::Negate, Box::new(value));
        let chosen = choose(below(Expr::Variable(2)), last(x.clone()), negated(last(Expr::Variable(2))));
        assert_eq!(known.simpler(&chosen), rest);
        let chosen = choose(below(x.clone()), negated(last(x.clone())), last(x.clone()));
        assert_eq!(known.simpler(&chosen), rest);
        assert_eq!(known.simpler(&choose(below(x.clone()), last(x.clone()), negated(last(x)))), None);
    }

    #[test]
    fn restores_the_rest_of_a_sum() {
        let mut definitions = HashMap::new();
        definitions.insert(1, cast(U32, binary(BinaryOp::Divide, Expr::Variable(0), Expr::int(7))));
        let known = Known { definitions: &definitions, type_of: &types };
        // `(uint)x + (q - (q << 3))`
        let q = || cast(U32, Expr::Variable(1));
        let six = known.simpler(&binary(BinaryOp::Subtract, q(), binary(BinaryOp::ShiftLeft, q(), Expr::int(3)))).unwrap();
        let sum = binary(BinaryOp::Add, cast(U32, Expr::Variable(0)), six);
        let rest = binary(BinaryOp::Remainder, Expr::Variable(0), Expr::int(7));
        assert_eq!(known.simpler(&sum), Some(cast(U32, rest)));
    }
}
