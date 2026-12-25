//! Instructions which calculate several numbers at once. Each number becomes its own expression.

use super::decoder::*;
use super::layout::Shape;
use super::lifter::{Lift, Lifter, gap};
use super::structs::Pieces;
use super::value::*;
use crate::ast::*;
use crate::decompile::types::is_bool;
use crate::model::*;

impl Lifter<'_, '_> {
    /// The lanes of a register
    fn lanes(&self, register: Reg, size: u32, count: u32) -> Vec<Value> {
        let value = self.state.get(register);
        (0..count).map(|i| if value.is_zero() { Value::ZERO } else { self.narrow(value, i * size, size) }).collect()
    }

    fn set_lanes(&mut self, d: Reg, size: u32, values: Vec<Value>) {
        let total = size * values.len() as u32;
        let parts: Pieces =
            values.into_iter().enumerate().filter(|(_, v)| *v != Value::None).map(|(i, v)| (i as u32 * size, size, v)).collect();
        self.state.set(d, Self::joined(parts, total));
    }

    /// The numbers which an instruction works with: the size of each and their count
    fn arrangement(lanes: u8) -> (u32, u32) {
        (if lanes & LONG != 0 { 8 } else { 4 }, u32::from(lanes & !LONG))
    }

    /// Loads one number of a vector, or the same number for all of them.
    pub fn load_lane(&mut self, size: u8, d: Reg, base: Reg, lane: Option<u8>, lanes: u8) -> Lift<()> {
        let address = self.state.get(base).clone();
        let old = self.state.get(d).clone();
        self.load(&Op::Load { size, signed: None, d, second: None, base, place: Place::Offset(0) })?;
        let value = self.state.get(d).clone();
        let _ = address;
        let size = u32::from(size);
        match lane {
            None => self.set_lanes(d, size, vec![value; lanes.into()]),
            Some(lane) => {
                let count = 16 / size;
                let mut values: Vec<Value> =
                    (0..count).map(|i| if old.is_zero() { Value::ZERO } else { self.narrow(&old, i * size, size) }).collect();
                values[usize::from(lane)] = value;
                self.set_lanes(d, size, values);
            }
        }
        Ok(())
    }

    /// Runs an instruction which calculates several numbers.
    pub fn vector(&mut self, op: &Op) -> Lift<()> {
        let &Op::Vector { op, lanes, d, n, m, lane } = op else { return Ok(()) };
        let (size, count) = Self::arrangement(lanes);
        let double = size == 8;
        let selected = |lifter: &Self, register: Reg| -> Vec<Value> {
            match lane {
                Some(lane) => vec![lifter.narrow(lifter.state.get(register), u32::from(lane) * size, size); count as usize],
                None => lifter.lanes(register, size, count),
            }
        };
        let two = |op: Fp2| -> Option<Fp2> { Some(op) };
        let float = match op {
            VectorOp::Add => two(Fp2::Add),
            VectorOp::Subtract => two(Fp2::Subtract),
            VectorOp::Multiply => two(Fp2::Multiply),
            VectorOp::Divide => two(Fp2::Divide),
            VectorOp::Distance => two(Fp2::Distance),
            VectorOp::Maximum => two(Fp2::Maximum),
            VectorOp::Minimum => two(Fp2::Minimum),
            _ => None,
        };
        if let Some(op) = float {
            let (a, b) = (self.lanes(n, size, count), selected(self, m));
            let mut result = Vec::new();
            for (a, b) in a.iter().zip(&b) {
                // Lanes which are not known are often not used.
                if *a == Value::None || *b == Value::None {
                    result.push(Value::None);
                    continue;
                }
                let (a, b) = (self.float_from(a, double)?, self.float_from(b, double)?);
                let value = self.float_two(op, double, a, b)?;
                result.push(Value::Expr(self.keep(value)));
            }
            self.set_lanes(d, size, result);
            return Ok(());
        }
        let one = match op {
            VectorOp::Negate => Some(Fp1::Negate),
            VectorOp::Absolute => Some(Fp1::Absolute),
            VectorOp::Root => Some(Fp1::Root),
            _ => None,
        };
        if let Some(op) = one {
            let mut result = Vec::new();
            for value in self.lanes(n, size, count) {
                if value == Value::None {
                    result.push(Value::None);
                    continue;
                }
                let value = self.float_from(&value, double)?;
                let value = self.float_function(op, double, value)?;
                result.push(Value::Expr(self.keep(value)));
            }
            self.set_lanes(d, size, result);
            return Ok(());
        }
        let integer = match op {
            VectorOp::IntAdd => Some(BinaryOp::Add),
            VectorOp::IntSubtract => Some(BinaryOp::Subtract),
            VectorOp::IntMultiply => Some(BinaryOp::Multiply),
            _ => None,
        };
        if let Some(op) = integer {
            let (a, b) = (self.lanes(n, size, count), selected(self, m));
            let mut result = Vec::new();
            for (a, b) in a.iter().zip(&b) {
                if *a == Value::None || *b == Value::None {
                    result.push(Value::None);
                    continue;
                }
                let (a, b) = (self.integer_from(a, double)?, self.integer_from(b, double)?);
                let value = self.context.binary(op, false, a, b);
                result.push(Value::Expr(self.keep(value)));
            }
            self.set_lanes(d, size, result);
            return Ok(());
        }
        match op {
            VectorOp::Constant(bits) => {
                let low = Value::Number(bits as i64);
                let value = if bits == 0 { Value::ZERO } else { Self::joined(vec![(0, 8, low.clone()), (8, 8, low)], 16) };
                self.state.set(d, value);
            }
            VectorOp::Fill => {
                let value = self.narrow(self.state.get(n), 0, size);
                self.set_lanes(d, size, vec![value; count as usize]);
            }
            VectorOp::FillLane(from) => {
                let value = self.narrow(self.state.get(n), u32::from(from) * size, size);
                if value == Value::None {
                    return Err(gap("a part of a vector"));
                }
                self.set_lanes(d, size, vec![value; count as usize]);
            }
            VectorOp::InsertLane(to, from) => self.insert_lane(d, 4, to, self.narrow(self.state.get(n), u32::from(from) * 4, 4))?,
            VectorOp::InsertLane64(to, from) => self.insert_lane(d, 8, to, self.narrow(self.state.get(n), u32::from(from) * 8, 8))?,
            VectorOp::Insert(to) => self.insert_lane(d, 4, to, self.narrow(self.state.get(n), 0, 4))?,
            VectorOp::Insert64(to) => self.insert_lane(d, 8, to, self.narrow(self.state.get(n), 0, 8))?,
            VectorOp::Narrow | VectorOp::NarrowHigh => {
                let start = if op == VectorOp::Narrow { 0 } else { 4 };
                let value = self.state.get(n);
                let result = (0..count).map(|i| self.narrow(value, i * 8 + start, 4)).collect();
                self.set_lanes(d, 4, result);
            }
            VectorOp::Widen(_) | VectorOp::ToDouble | VectorOp::ToSingle => {
                let from = if op == VectorOp::ToSingle { 8 } else { 4 };
                let mut result = Vec::new();
                for value in self.lanes(n, from, count) {
                    if value == Value::None {
                        result.push(Value::None);
                        continue;
                    }
                    let (value, to, is_unsigned) = match op {
                        VectorOp::Widen(true) => (self.integer_from(&value, false)?, Primitive::I64, false),
                        VectorOp::Widen(_) => {
                            let value = self.integer_from(&value, false)?;
                            (self.context.convert(value, Primitive::U32, false), Primitive::U64, true)
                        }
                        VectorOp::ToDouble => (self.float_from(&value, false)?, Primitive::F64, false),
                        _ => (self.float_from(&value, true)?, Primitive::F32, false),
                    };
                    let value = self.context.convert(value, to, is_unsigned);
                    result.push(Value::Expr(self.keep(value)));
                }
                self.set_lanes(d, 12 - from, result);
            }
            VectorOp::Extract(from) => {
                let value = self.narrow(self.state.get(n), u32::from(from) * 4, 4);
                self.state.set(d, value);
            }
            VectorOp::Extract64(from) => {
                let value = self.narrow(self.state.get(n), u32::from(from) * 8, 8);
                self.state.set(d, value);
            }
            VectorOp::Zip64(lane) => {
                let of = |register: Reg| self.narrow(self.state.get(register), u32::from(lane) * 8, 8);
                let values = vec![of(n), of(m)];
                self.set_lanes(d, 8, values);
            }
            // Halves can be numbers with 64 bits, which have no lanes with 32 bits.
            VectorOp::Join(2) => {
                let (a, b) = (self.lanes(n, 8, 2), self.lanes(m, 8, 2));
                self.set_lanes(d, 8, arranged(VectorOp::Join(1), &a, &b));
            }
            VectorOp::ZipLow
            | VectorOp::ZipHigh
            | VectorOp::TakeEven
            | VectorOp::TakeOdd
            | VectorOp::TransposeEven
            | VectorOp::TransposeOdd
            | VectorOp::ReversePairs
            | VectorOp::Join(_) => {
                let (a, b) = (self.lanes(n, size, count), self.lanes(m, size, count));
                self.set_lanes(d, size, arranged(op, &a, &b));
            }
            VectorOp::MultiplyAdd | VectorOp::MultiplySubtract => {
                let (a, b, sums) = (self.lanes(n, size, count), selected(self, m), self.lanes(d, size, count));
                let mut result = Vec::new();
                for ((a, b), sum) in a.iter().zip(&b).zip(&sums) {
                    if [a, b, sum].contains(&&Value::None) {
                        result.push(Value::None);
                        continue;
                    }
                    let (a, b, sum) = (self.float_from(a, double)?, self.float_from(b, double)?, self.float_from(sum, double)?);
                    let product = self.context.binary(BinaryOp::Multiply, false, a, b);
                    let product = self.keep(product);
                    let op = if op == VectorOp::MultiplyAdd { BinaryOp::Add } else { BinaryOp::Subtract };
                    let value = self.context.binary(op, false, sum, product);
                    result.push(Value::Expr(self.keep(value)));
                }
                self.set_lanes(d, size, result);
            }
            VectorOp::AddPairs => {
                let mut all = self.lanes(n, size, count.max(2));
                // The instruction for one number adds the two numbers of one register.
                if count > 1 {
                    all.extend(self.lanes(m, size, count));
                }
                let mut result = Vec::new();
                for pair in all.chunks(2).take(count as usize) {
                    if pair.contains(&Value::None) {
                        result.push(Value::None);
                        continue;
                    }
                    let (a, b) = (self.float_from(&pair[0], double)?, self.float_from(&pair[1], double)?);
                    let value = self.context.binary(BinaryOp::Add, false, a, b);
                    result.push(Value::Expr(self.keep(value)));
                }
                self.set_lanes(d, size, result);
            }
            VectorOp::FromSigned | VectorOp::FromUnsigned | VectorOp::ToSigned | VectorOp::ToUnsigned => {
                let mut result = Vec::new();
                for value in self.lanes(n, size, count) {
                    if value == Value::None {
                        result.push(Value::None);
                        continue;
                    }
                    let value = if matches!(op, VectorOp::ToSigned | VectorOp::ToUnsigned) {
                        let value = self.float_from(&value, double)?;
                        let to = match (op, double) {
                            (VectorOp::ToSigned, true) => Primitive::I64,
                            (VectorOp::ToSigned, false) => Primitive::I32,
                            (_, true) => Primitive::U64,
                            _ => Primitive::U32,
                        };
                        self.context.convert(value, to, false)
                    } else {
                        let value = self.integer_from(&value, double)?;
                        self.context.convert(value, if double { Primitive::F64 } else { Primitive::F32 }, op == VectorOp::FromUnsigned)
                    };
                    result.push(Value::Expr(self.keep(value)));
                }
                self.set_lanes(d, size, result);
            }
            VectorOp::Equal(zero) | VectorOp::GreaterOrEqual(zero) | VectorOp::Greater(zero) => {
                let compare = match op {
                    VectorOp::Equal(_) => BinaryOp::Equal,
                    VectorOp::Greater(_) => BinaryOp::Greater,
                    _ => BinaryOp::GreaterOrEqual,
                };
                self.compare_lanes(compare, d, n, if zero { None } else { Some(m) }, size, count)?;
            }
            VectorOp::LessOrEqual => self.compare_lanes(BinaryOp::LessOrEqual, d, n, None, size, count)?,
            VectorOp::Less => self.compare_lanes(BinaryOp::Less, d, n, None, size, count)?,
            VectorOp::Choose | VectorOp::InsertIf | VectorOp::InsertUnless => self.choose_lanes(op, d, n, m, size, count)?,
            VectorOp::And | VectorOp::Clear | VectorOp::Or => {
                let (a, b) = (self.state.get(n).clone(), self.state.get(m).clone());
                let value = match op {
                    VectorOp::Or if a == b || b.is_zero() => a,
                    VectorOp::Or if a.is_zero() => b,
                    VectorOp::And if a.is_zero() || b.is_zero() => Value::ZERO,
                    _ => return Err(gap("the bits of a vector")),
                };
                self.state.set(d, value);
            }
            _ => return Err(gap("a rare instruction for vectors")),
        }
        Ok(())
    }

    fn insert_lane(&mut self, d: Reg, size: u32, lane: u8, value: Value) -> Lift<()> {
        if value == Value::None {
            return Err(gap("a part of a vector"));
        }
        let mut values = self.lanes(d, size, 16 / size);
        values[usize::from(lane)] = value;
        self.set_lanes(d, size, values);
        Ok(())
    }

    /// The results are kept as conditions until something is chosen with them.
    fn compare_lanes(&mut self, op: BinaryOp, d: Reg, n: Reg, m: Option<Reg>, size: u32, count: u32) -> Lift<()> {
        let double = size == 8;
        let a = self.lanes(n, size, count);
        let b = m.map_or(vec![Value::ZERO; count as usize], |m| self.lanes(m, size, count));
        let mut result = Vec::new();
        for (a, b) in a.iter().zip(&b) {
            if *a == Value::None || *b == Value::None {
                result.push(Value::None);
                continue;
            }
            let (a, b) = (self.float_from(a, double)?, self.float_from(b, double)?);
            let value = self.context.binary(op, false, a, b);
            result.push(Value::Expr(self.keep(value)));
        }
        // The value of a lane is longer than a condition, so the parts are not joined.
        let parts = result.into_iter().enumerate().filter(|(_, v)| *v != Value::None).map(|(i, v)| (i as u32 * size, size, v)).collect();
        self.state.set(d, Value::Parts(parts));
        Ok(())
    }

    fn choose_lanes(&mut self, op: VectorOp, d: Reg, n: Reg, m: Reg, size: u32, count: u32) -> Lift<()> {
        let mask = match op {
            VectorOp::Choose => d,
            _ => m,
        };
        let Value::Parts(masks) = self.state.get(mask).clone() else { return Err(gap("the bits of a vector")) };
        // The size of the lanes follows from the comparison.
        let size = masks.first().map_or(size, |p| p.1);
        let count = (size * count).max(8) / size;
        let (yes, no) = match op {
            VectorOp::Choose => (self.lanes(n, size, count), self.lanes(m, size, count)),
            VectorOp::InsertIf => (self.lanes(n, size, count), self.lanes(d, size, count)),
            _ => (self.lanes(d, size, count), self.lanes(n, size, count)),
        };
        let mut result = Vec::new();
        for (index, (a, b)) in yes.into_iter().zip(no).enumerate() {
            let condition = masks.iter().find(|p| p.0 == index as u32 * size && p.1 == size).map(|p| p.2.clone());
            let value = match condition {
                Some(Value::Expr(condition)) if is_bool(&self.context.type_of(&condition)) => {
                    if a == Value::None || b == Value::None {
                        Value::None
                    } else {
                        self.choose_float(condition, a, b, size == 8)?
                    }
                }
                _ => Value::None,
            };
            result.push(value);
        }
        if result.iter().all(|v| *v == Value::None) {
            return Err(gap("the bits of a vector"));
        }
        self.set_lanes(d, size, result);
        Ok(())
    }

    fn choose_float(&mut self, condition: Expr, a: Value, b: Value, double: bool) -> Lift<Value> {
        let is_integer = |v: &Value| matches!(v, Value::Expr(e) if matches!(self.shape(&self.context.type_of(e)), Shape::Integer(..)));
        if is_integer(&a) || is_integer(&b) {
            return self.choose(condition, a, b);
        }
        let (a, b) = (Value::Expr(self.float_from(&a, double)?), Value::Expr(self.float_from(&b, double)?));
        self.choose(condition, a, b)
    }
}

/// The lanes of the result of an instruction which only moves lanes of two registers
fn arranged<T: Clone>(op: VectorOp, a: &[T], b: &[T]) -> Vec<T> {
    let count = a.len();
    let both = |index: usize| if index < count { a[index].clone() } else { b[index - count].clone() };
    let turns = |index: usize, lane: usize| if index % 2 == 0 { a[lane].clone() } else { b[lane].clone() };
    let lane = |i: usize| match op {
        VectorOp::ZipLow => turns(i, i / 2),
        VectorOp::ZipHigh => turns(i, count / 2 + i / 2),
        VectorOp::TakeEven => both(i * 2),
        VectorOp::TakeOdd => both(i * 2 + 1),
        VectorOp::TransposeEven => turns(i, i / 2 * 2),
        VectorOp::TransposeOdd => turns(i, i / 2 * 2 + 1),
        VectorOp::ReversePairs => a[i ^ 1].clone(),
        VectorOp::Join(start) => both(i + usize::from(start)),
        _ => a[i].clone(),
    };
    (0..count).map(lane).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_are_moved_like_in_the_manual() {
        let moved = |op| arranged(op, &[0, 1, 2, 3], &[4, 5, 6, 7]);
        assert_eq!(moved(VectorOp::ZipLow), [0, 4, 1, 5]);
        assert_eq!(moved(VectorOp::ZipHigh), [2, 6, 3, 7]);
        assert_eq!(moved(VectorOp::TakeEven), [0, 2, 4, 6]);
        assert_eq!(moved(VectorOp::TakeOdd), [1, 3, 5, 7]);
        assert_eq!(moved(VectorOp::TransposeEven), [0, 4, 2, 6]);
        assert_eq!(moved(VectorOp::TransposeOdd), [1, 5, 3, 7]);
        assert_eq!(moved(VectorOp::ReversePairs), [1, 0, 3, 2]);
        // `ext v0.16b, v1.16b, v2.16b, #4`
        assert_eq!(moved(VectorOp::Join(1)), [1, 2, 3, 4]);
        assert_eq!(arranged(VectorOp::Join(1), &[0, 1], &[2, 3]), [1, 2]);
    }

    #[test]
    fn the_size_of_lanes_does_not_depend_on_their_count() {
        assert_eq!(Lifter::arrangement(4), (4, 4));
        assert_eq!(Lifter::arrangement(2), (4, 2));
        // `fmul s0, s1, v2.s[1]` and `faddp s0, v1.2s`
        assert_eq!(Lifter::arrangement(1), (4, 1));
        assert_eq!(Lifter::arrangement(2 | LONG), (8, 2));
        assert_eq!(Lifter::arrangement(1 | LONG), (8, 1));
    }
}
