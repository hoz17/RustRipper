//! What each instruction does with the values.

use super::blocks::Failure;
use super::decoder::*;
use super::layout::Shape;
use super::lifter::{Exit, Lift, Lifter, gap};
use super::program::Usage;
use super::structs::Pieces;
use super::value::*;
use super::walks::is_distance;
use crate::ast::*;
use crate::decompile::access::is_accessible;
use crate::decompile::flow::conditional;
use crate::decompile::types::{is_bool, is_float, lowest_bit, negate};
use crate::model::*;
use std::sync::Arc;

const INT: Type = Type::Primitive(Primitive::I32);
const LONG: Type = Type::Primitive(Primitive::I64);

fn number(value: i64, wide: bool) -> Expr {
    if wide { Expr::Constant(Constant::I64(value)) } else { Expr::int(value as i32) }
}

fn shifted(value: i64, shift: Shift, by: u8, wide: bool) -> i64 {
    let by = u32::from(by);
    match (shift, wide) {
        (Shift::Left, true) => value.wrapping_shl(by),
        (Shift::Right, true) => (value as u64).wrapping_shr(by) as i64,
        (Shift::SignedRight, true) => value.wrapping_shr(by),
        (Shift::Rotate, true) => value.rotate_right(by),
        (Shift::Left, false) => i64::from((value as u32).wrapping_shl(by)),
        (Shift::Right, false) => i64::from((value as u32).wrapping_shr(by)),
        (Shift::SignedRight, false) => i64::from((value as i32).wrapping_shr(by) as u32),
        (Shift::Rotate, false) => i64::from((value as u32).rotate_right(by)),
    }
}

/// Whether a condition is true for the flags `NZCV`
fn is_true(condition: Condition, flags: u8) -> bool {
    use Condition::*;
    let (n, z, c, v) = (flags & 8 != 0, flags & 4 != 0, flags & 2 != 0, flags & 1 != 0);
    match condition {
        Equal => z,
        NotEqual => !z,
        CarrySet => c,
        CarryClear => !c,
        Negative => n,
        Positive => !n,
        Overflow => v,
        NoOverflow => !v,
        Higher => c && !z,
        LowerOrSame => !(c && !z),
        GreaterOrEqual => n == v,
        Less => n != v,
        Greater => !z && n == v,
        LessOrEqual => z || n != v,
        Always => true,
    }
}

impl Lifter<'_, '_> {
    /// Runs an instruction. Returns something if the block ends with it.
    pub fn execute(&mut self, op: &Op) -> Lift<Option<Exit>> {
        if let Some(part) = self.flow.table_parts.get(&self.address).copied() {
            if let Some(index) = part {
                self.table = Some(self.integer_of(index, false)?);
            }
            return Ok(None);
        }
        match *op {
            Op::BranchZero { d, is_zero, .. } | Op::BranchBit { d, bit: 0, is_set: is_zero, .. }
                if let Value::ClauseTest(of) = self.state.get(d) =>
            {
                // One of the instructions says when the bit is zero, the other one when it is set.
                let is_zero = is_zero == matches!(op, Op::BranchZero { .. });
                return self.catch(of.clone(), is_zero).map(Some);
            }
            Op::Nop => {}
            Op::Unknown(_) => return Err(gap("an unknown instruction")),
            Op::Set { d, value } => self.state.set(d, Value::Number(value)),
            Op::Address { d, value } => self.state.set(d, Value::Number(value as i64)),
            Op::SetPart { wide, d, value, shift } => {
                let Value::Number(old) = *self.state.get(d) else { return Err(gap("a change of a part of a number")) };
                let new = old & !(0xffff << shift) | value;
                self.state.set(d, Value::Number(if wide { new } else { new & 0xffff_ffff }));
            }
            Op::Alu { op, wide, flags, d, n, m } => self.alu(op, wide, flags, d, n, m)?,
            Op::Bits { wide, signed, d, n, low, count, to } => {
                let value = self.bits(wide, signed, n, low.into(), count.into(), to.into())?;
                self.state.set(d, value);
            }
            Op::InsertBits { wide, d, n, low, count, to } => self.insert_bits(wide, d, n, low.into(), count.into(), to.into())?,
            Op::Join { wide, d, n, m, low } => {
                let value = match (self.state.get(n), self.state.get(m)) {
                    (Value::Number(value), _) if n == m => Value::Number(shifted(*value, Shift::Rotate, low, wide)),
                    _ => {
                        let (high, low_part) = (self.integer_of(n, wide)?, self.integer_of(m, wide)?);
                        self.bits_of_two(high, low_part, low.into(), wide)
                    }
                };
                self.state.set(d, value);
            }
            Op::Select { kind, wide, d, n, m, condition } => self.select(kind, wide, d, n, m, condition)?,
            Op::Divide { wide, signed, d, n, m } => self.integer(d, BinaryOp::Divide, !signed, wide, n, m)?,
            Op::Shift { kind, wide, d, n, m } => {
                let op = match kind {
                    Shift::Left => BinaryOp::ShiftLeft,
                    Shift::Right | Shift::SignedRight => BinaryOp::ShiftRight,
                    Shift::Rotate => {
                        let Value::Number(by) = *self.state.get(m) else { return Err(gap("a rotated number")) };
                        let value = self.integer_of(n, wide)?;
                        let value = self.bits_of_two(value.clone(), value, by as u32 % if wide { 64 } else { 32 }, wide);
                        self.state.set(d, value);
                        return Ok(None);
                    }
                };
                let (a, b) = (self.integer_of(n, wide)?, self.integer_of(m, false)?);
                let value = self.context.binary(op, kind == Shift::Right, a, b);
                self.set_number(d, value);
            }
            Op::MultiplyAdd { wide, subtract, widen, d, n, m, a } => self.multiply(wide, subtract, widen, d, n, m, a)?,
            Op::MultiplyHigh { signed, d, n, m } => {
                let (n, by) = match (self.state.get(n), self.state.get(m)) {
                    (_, Value::Number(by)) => (n, *by),
                    (Value::Number(by), _) => (m, *by),
                    _ => return Err(gap("the upper half of a product")),
                };
                let value = self.integer_of(n, true)?;
                let multiplier = if signed { by.into() } else { i128::from(by as u64) };
                self.state.set(d, Value::Product(Box::new(Product { value, multiplier, shift: 64, is_signed: signed, is_sign: false })));
            }
            Op::Load { .. } => self.load(op)?,
            Op::Store { .. } => self.store(op)?,
            Op::LoadLane { size, d, base, lane, lanes } => self.load_lane(size, d, base, lane, lanes)?,
            Op::StoreLane { size, d, base, lane } => {
                let value = self.narrow(self.state.get(d), u32::from(lane) * u32::from(size), size.into());
                let address = self.state.get(base).clone();
                self.store_bytes(&address, size.into(), value)?;
            }
            Op::Branch(target) => return self.jump(target),
            Op::BranchIf(condition, target) => {
                let test = self.test(condition)?;
                return self.branch(test, target);
            }
            Op::BranchZero { wide, d, is_zero, target } => {
                let value = self.state.get(d).clone();
                let test = self.compare(if is_zero { Condition::Equal } else { Condition::NotEqual }, wide, &value, &Value::ZERO)?;
                let exit = self.branch(test, target)?;
                if let Some(Exit::Branch(_, yes, no)) = exit {
                    self.know_zero(d, wide, &value, if is_zero { yes } else { no });
                }
                return Ok(exit);
            }
            Op::BranchBit { d, bit, is_set, target } => {
                let test = self.test_bit(d, bit, is_set)?;
                return self.branch(test, target);
            }
            Op::BranchTo(register) => return self.jump_to(register),
            Op::Call(target) => return self.call(target),
            Op::CallTo(register) => self.call_register(register)?,
            Op::Return => return self.leave().map(Some),
            Op::CompareIf { wide, negative, n, m, flags, condition } => {
                let first = self.test(condition)?;
                let m = self.operand(m, wide)?;
                let m = match m {
                    Value::Number(value) if negative => Value::Number(value.wrapping_neg()),
                    _ if negative => return Err(gap("a comparison with a negative number")),
                    m => m,
                };
                let compare = Flags::Compare { wide, n: self.state.get(n).clone(), m };
                self.state.flags = Flags::If(Box::new(first), Box::new(compare), flags);
            }
            Op::FpCompareIf { double, n, m, flags, condition } => {
                let first = self.test(condition)?;
                let compare = Flags::Float { double, n: self.state.get(n).clone(), m: Some(self.state.get(m).clone()) };
                self.state.flags = Flags::If(Box::new(first), Box::new(compare), flags);
            }
            Op::ThreadPointer(d) => self.state.set(d, Value::ThreadPointer),
            Op::ToFp { wide, d, n } | Op::FromFp { wide, d, n } => {
                let value = self.narrow(self.state.get(n), 0, if wide { 8 } else { 4 });
                self.state.set(d, value);
            }
            Op::IntToFp { wide, signed, double, d, n, fraction } => {
                let to = if double { Primitive::F64 } else { Primitive::F32 };
                let value = self.integer_from(&self.state.get(n).clone(), wide)?;
                let value = self.context.convert(value, to, !signed);
                let value = if fraction > 0 {
                    let limit = 2f64.powi(fraction.into());
                    let limit = Expr::Constant(if double { Constant::F64(limit) } else { Constant::F32(limit as f32) });
                    self.context.binary(BinaryOp::Divide, false, value, limit)
                } else {
                    value
                };
                self.set_number(d, value);
            }
            Op::FpToInt { wide, signed, double, round, d, n } => {
                let mut value = self.float_of(n, double)?;
                if let Some(round) = round.filter(|r| *r != Fp1::Truncate) {
                    value = self.round(round, double, value)?;
                }
                let to = match (wide, signed) {
                    (false, true) => Primitive::I32,
                    (false, false) => Primitive::U32,
                    (true, true) => Primitive::I64,
                    (true, false) => Primitive::U64,
                };
                let value = self.context.convert(value, to, false);
                self.set_number(d, value);
            }
            Op::Fp1 { op, double, d, n } => self.float_one(op, double, d, n)?,
            Op::Fp2 { op, double, d, n, m } => {
                let (a, b) = (self.float_of(n, double)?, self.float_of(m, double)?);
                let value = self.float_two(op, double, a, b)?;
                self.set_number(d, value);
            }
            Op::Fp3 { double, negative_product, negative_sum, d, n, m, a } => {
                let (n, m, a) = (self.float_of(n, double)?, self.float_of(m, double)?, self.float_of(a, double)?);
                let product = self.context.binary(BinaryOp::Multiply, false, n, m);
                let product = self.keep(product);
                let value = match (negative_product, negative_sum) {
                    (false, false) => self.context.binary(BinaryOp::Add, false, a, product),
                    (true, false) => self.context.binary(BinaryOp::Subtract, false, a, product),
                    (false, true) => self.context.binary(BinaryOp::Subtract, false, product, a),
                    (true, true) => {
                        let sum = self.context.binary(BinaryOp::Add, false, a, product);
                        self.context.negative(sum)
                    }
                };
                self.set_number(d, value);
            }
            Op::FpCompare { double, n, m } => {
                let m = m.map(|m| self.state.get(m).clone());
                self.state.flags = Flags::Float { double, n: self.state.get(n).clone(), m };
            }
            Op::FpSelect { double, d, n, m, condition } => {
                let size = if double { 8 } else { 4 };
                let (a, b) = (self.narrow(self.state.get(n), 0, size), self.narrow(self.state.get(m), 0, size));
                let test = self.test(condition)?;
                let value = self.choose_test(test, a, b)?;
                self.state.set(d, value);
            }
            Op::FpSet { double, d, value } => {
                let constant = if double { Constant::F64(value) } else { Constant::F32(value as f32) };
                self.state.set(d, Value::Expr(Expr::Constant(constant)));
            }
            Op::FpZero(d) => self.state.set(d, Value::ZERO),
            Op::VectorMove { d, n } => {
                let value = self.state.get(n).clone();
                self.state.set(d, value);
            }
            Op::Vector { .. } => self.vector(op)?,
        }
        Ok(None)
    }

    /// The value of an operand, after its shift or extension.
    pub fn operand(&mut self, operand: Operand, wide: bool) -> Lift<Value> {
        Ok(match operand {
            Operand::Number(number) => Value::Number(number),
            Operand::Register(register) | Operand::Extended(register, 8, _, 0) => self.state.get(register).clone(),
            Operand::Shifted(register, shift, by) => match self.state.get(register).clone() {
                Value::Number(value) => Value::Number(shifted(value, shift, by, wide)),
                Value::Product(product) if wide && matches!(shift, Shift::Right | Shift::SignedRight) => {
                    self.shifted_product(&product, shift == Shift::SignedRight, by.into())?
                }
                Value::Depth(of) if shift == Shift::Left => Value::Depth(of),
                value => {
                    if shift == Shift::Left
                        && by % 8 == 0
                        && let Some(moved) = self.moved_bytes(&value, u32::from(by) / 8, wide)
                    {
                        return Ok(moved);
                    }
                    if let (true, Shift::Right | Shift::SignedRight, Value::Part(..) | Value::Parts(_)) = (by % 8 == 0, shift, &value) {
                        let size = if wide { 8 } else { 4 } - u32::from(by) / 8;
                        let part = self.narrow(&value, u32::from(by) / 8, size);
                        if part == Value::None {
                            return Err(gap("a part of a structure"));
                        }
                        return Ok(if shift == Shift::Right { part } else { Value::Expr(self.extended(&part, size, true, wide)?) });
                    }
                    if let (true, Shift::Right | Shift::SignedRight) = (wide, shift)
                        && let Some(value) = self.upper_shifted(&value, by.into(), shift == Shift::SignedRight)
                    {
                        return Ok(value);
                    }
                    let value = self.integer_from(&value, wide)?;
                    let op = match shift {
                        Shift::Left => BinaryOp::ShiftLeft,
                        Shift::Right | Shift::SignedRight => BinaryOp::ShiftRight,
                        Shift::Rotate => return Ok(self.bits_of_two(value.clone(), value, by.into(), wide)),
                    };
                    let value = self.context.binary(op, shift == Shift::Right, value, Expr::int(by.into()));
                    Value::Expr(self.keep(value))
                }
            },
            Operand::Extended(register, bytes, signed, by) => {
                let value = match self.state.get(register).clone() {
                    Value::Depth(of) => return Ok(Value::Depth(of)),
                    Value::Number(value) => {
                        let unused = 64 - u32::from(bytes) * 8;
                        let value = if signed { value << unused >> unused } else { ((value << unused) as u64 >> unused) as i64 };
                        return Ok(Value::Number(value << by));
                    }
                    value => value,
                };
                let value = self.extended(&value, bytes.into(), signed, wide)?;
                if by == 0 {
                    return Ok(Value::Expr(value));
                }
                let value = self.context.binary(BinaryOp::ShiftLeft, false, value, Expr::int(by.into()));
                Value::Expr(self.keep(value))
            }
        })
    }

    /// Small values which are moved to the upper bytes of a register belong to a structure.
    fn moved_bytes(&self, value: &Value, by: u32, wide: bool) -> Option<Value> {
        let limit = if wide { 8 } else { 4 };
        let size = match value {
            Value::Expr(value) => {
                let of = self.context.type_of(value);
                // Numbers are really multiplied most of the time.
                match self.shape(&of) {
                    Shape::Integer(4, _) if by == 4 => 4,
                    Shape::Float(4) if by == 4 => 4,
                    Shape::Integer(1, _) if is_bool(&of) => 1,
                    _ => return None,
                }
            }
            Value::Part(_, _, size) => (*size).min(limit - by),
            _ => return None,
        };
        (by + size <= limit).then(|| Value::Parts(vec![(by, size, self.narrow(value, 0, size))]))
    }

    /// The lowest bytes of a value as a larger number
    fn extended(&mut self, value: &Value, bytes: u32, signed: bool, wide: bool) -> Lift<Expr> {
        let value = match value {
            Value::Part(..) | Value::Parts(_) => self.narrow(value, 0, bytes),
            value => value.clone(),
        };
        let from = match (bytes, signed) {
            (1, true) => Primitive::I8,
            (1, false) => Primitive::U8,
            (2, true) => Primitive::I16,
            (2, false) => Primitive::U16,
            (4, true) => Primitive::I32,
            (4, false) => Primitive::U32,
            _ => return self.integer_from(&value, wide),
        };
        if let Value::Number(value) = value {
            let unused = 64 - bytes * 8;
            let value = if signed { value << unused >> unused } else { ((value << unused) as u64 >> unused) as i64 };
            return Ok(number(value, wide));
        }
        let Value::Expr(value) = value else { return Err(gap("a number which is not known")) };
        let of = self.context.type_of(&value);
        let Shape::Integer(size, has_sign) = self.shape(&of) else { return Err(gap("a number which is not known")) };
        let value = if u32::from(size) == bytes && (has_sign == signed || is_bool(&of)) || u32::from(size) < bytes && !has_sign {
            value
        } else {
            self.context.convert(value, from, false)
        };
        Ok(if wide {
            // The numbers of elements are never negative.
            if !signed && bytes == 4 && matches!(value, Expr::Cast(Type::Primitive(Primitive::U32), _)) {
                self.context.convert(value, Primitive::I64, true)
            } else {
                self.context.convert(value, Primitive::I64, false)
            }
        } else {
            value
        })
    }

    fn set_number(&mut self, d: Reg, value: Expr) {
        if d == ZR {
            return;
        }
        let value = match value {
            Expr::Constant(ref constant) => constant
                .as_i64()
                .map(|v| if matches!(constant, Constant::I64(_) | Constant::U64(_)) { v } else { i64::from(v as u32) })
                .map(Value::Number),
            _ => None,
        }
        .unwrap_or_else(|| Value::Expr(if is_simple(&value) { value } else { self.keep(value) }));
        self.state.set(d, value);
    }

    /// The value of a register as a whole number
    pub fn integer_of(&mut self, register: Reg, wide: bool) -> Lift<Expr> {
        let value = self.state.get(register).clone();
        self.integer_from(&value, wide)
    }

    /// A value as an expression with 32 or 64 bits.
    pub fn integer_from(&mut self, value: &Value, wide: bool) -> Lift<Expr> {
        let size = if wide { 8 } else { 4 };
        match value {
            Value::Number(value) => Ok(number(*value, wide)),
            Value::Part(..) | Value::Parts(_) => match self.narrow(value, 0, size) {
                inner @ (Value::Expr(_) | Value::Number(_)) => self.integer_from(&inner, wide),
                Value::Parts(parts) if matches!(parts.as_slice(), [(0, _, Value::Expr(_))]) => self.integer_from(&parts[0].2, wide),
                Value::Parts(parts) => self.join_number(&parts, wide),
                _ => Err(gap("a number of several parts")),
            },
            Value::Expr(value) => {
                if let Some(only) = self.only_field(value) {
                    return self.integer_from(&Value::Expr(only), wide);
                }
                let of = self.context.type_of(value);
                match (self.shape(&of), wide) {
                    (Shape::Integer(8, _), false) => Ok(self.context.convert(value.clone(), Primitive::I32, false)),
                    (Shape::Integer(..), false) => Ok(value.clone()),
                    (Shape::Integer(8, _), true) => Ok(value.clone()),
                    (Shape::Integer(4, true), true) => {
                        let value = self.context.convert(value.clone(), Primitive::U32, false);
                        Ok(self.context.convert(value, Primitive::I64, true))
                    }
                    (Shape::Integer(..), true) => Ok(self.context.convert(value.clone(), Primitive::I64, true)),
                    (Shape::Float(4), false) => self.expect(&Value::Expr(value.clone()), &INT),
                    (Shape::Float(8), true) => self.expect(&Value::Expr(value.clone()), &LONG),
                    _ => Err(gap("a calculation with something that is not a number")),
                }
            }
            Value::None => Err(gap("a number which is not known")),
            other if is_distance(other) => self.distance_number(other, wide).ok_or_else(|| gap("a distance")),
            other => Err(gap(&format!("a calculation with {}", super::structs::describe(other)))),
        }
    }

    /// A number whose parts have different sources, such as `(ulong)a << 32 | b`
    pub fn join_number(&mut self, parts: &super::structs::Pieces, wide: bool) -> Lift<Expr> {
        let to = if wide { Primitive::U64 } else { Primitive::U32 };
        let mut constant = 0u64;
        let mut result: Option<Expr> = None;
        for (start, count, part) in parts {
            let part = match part {
                Value::Number(number) => {
                    constant |= (*number as u64 & u64::MAX >> (64 - count.min(&8) * 8)) << (start * 8);
                    continue;
                }
                Value::Expr(part) => part,
                _ => return Err(gap("a number of several parts")),
            };
            let of = self.context.type_of(part);
            let part = match self.shape(&of) {
                _ if is_bool(&of) => Expr::Conditional(Box::new(part.clone()), Box::new(Expr::int(1)), Box::new(Expr::int(0))),
                Shape::Integer(..) => part.clone(),
                Shape::Float(4) => self.expect(&Value::Expr(part.clone()), &INT)?,
                _ => return Err(gap("a number of several parts")),
            };
            // Numbers with a sign must not change the parts above.
            let own = match count {
                1 => Primitive::U8,
                2 => Primitive::U16,
                4 => Primitive::U32,
                _ => return Err(gap("a number of several parts")),
            };
            let part = self.context.convert(part, own, false);
            let part = self.context.convert(part, to, true);
            let part = match start {
                0 => part,
                _ => self.context.binary(BinaryOp::ShiftLeft, true, part, Expr::int((start * 8) as i32)),
            };
            result = Some(match result {
                Some(other) => self.context.binary(BinaryOp::Or, true, other, part),
                None => part,
            });
        }
        let constant_part = match to {
            Primitive::U64 => Expr::Constant(Constant::U64(constant)),
            _ => Expr::Constant(Constant::U32(constant as u32)),
        };
        let value = match result {
            Some(value) if constant == 0 => value,
            Some(value) => self.context.binary(BinaryOp::Or, true, value, constant_part),
            None => constant_part,
        };
        Ok(self.keep(value))
    }

    fn integer(&mut self, d: Reg, op: BinaryOp, is_unsigned: bool, wide: bool, n: Reg, m: Reg) -> Lift<()> {
        let (a, b) = (self.integer_of(n, wide)?, self.integer_of(m, wide)?);
        let value = self.context.binary(op, is_unsigned, a, b);
        self.set_number(d, value);
        Ok(())
    }

    fn alu(&mut self, op: Alu, wide: bool, flags: bool, d: Reg, n: Reg, m: Operand) -> Lift<()> {
        // `d = m`
        if (op, n, flags) == (Alu::Or, ZR, false)
            && let Operand::Register(m) = m
        {
            let value = if wide { self.state.get(m).clone() } else { self.low_half(m) };
            self.state.set(d, value);
            return Ok(());
        }
        // Three, five and nine times a number
        if op == Alu::Add
            && !flags
            && let Operand::Shifted(m, Shift::Left, by) = m
            && m == n
            && matches!(self.state.get(n), Value::Expr(_))
        {
            let value = self.integer_of(n, wide)?;
            let factor = number(1 + (1 << by), wide);
            let value = self.context.binary(BinaryOp::Multiply, false, value, factor);
            self.set_number(d, value);
            return Ok(());
        }
        let a = self.state.get(n).clone();
        let b = self.operand(m, wide)?;
        if let (Alu::Add, Value::Parents(of), Value::Depth(other)) = (op, &a, &b) {
            self.state.set(d, Value::ParentAt(of.clone(), other.clone()));
            return Ok(());
        }
        if flags && op == Alu::Subtract && d == ZR {
            self.state.flags = Flags::Compare { wide, n: a, m: b };
            return Ok(());
        }
        if flags
            && op == Alu::Add
            && d == ZR
            && let Value::Number(b) = b
        {
            self.state.flags = Flags::Compare { wide, n: a, m: Value::Number(b.wrapping_neg()) };
            return Ok(());
        }
        let value = self.alu_value(op, wide, &a, &b)?;
        let value = match value {
            Value::Number(value) if !wide => Value::Number(value & 0xffff_ffff),
            Value::Expr(value) if !is_simple(&value) => Value::Expr(self.keep(value)),
            value => value,
        };
        if flags {
            self.state.flags = match op {
                Alu::Subtract => Flags::Subtract { wide, result: value.clone(), n: a, m: b },
                _ => Flags::Result(wide, value.clone()),
            };
        }
        self.state.set(d, value);
        Ok(())
    }

    /// The value of a register whose upper half is cleared
    fn low_half(&self, register: Reg) -> Value {
        match self.state.get(register) {
            Value::Number(value) => Value::Number(value & 0xffff_ffff),
            Value::Expr(value) => match self.shape(&self.context.type_of(value)) {
                Shape::Integer(8, _) => Value::Expr(self.context.convert(value.clone(), Primitive::I32, false)),
                _ => Value::Expr(value.clone()),
            },
            value @ (Value::Part(..) | Value::Parts(_)) => self.narrow(value, 0, 4),
            other => other.clone(),
        }
    }

    fn alu_value(&mut self, op: Alu, wide: bool, a: &Value, b: &Value) -> Lift<Value> {
        if let (Value::Product(product), other) | (other, Value::Product(product)) = (a, b) {
            return self.sum_with_product(op, product, other);
        }
        if let (Value::Number(a), Value::Number(b)) = (a, b) {
            return Ok(Value::Number(match op {
                Alu::Add => a.wrapping_add(*b),
                Alu::Subtract => a.wrapping_sub(*b),
                Alu::And => a & b,
                Alu::Clear => a & !b,
                Alu::Or => a | b,
                Alu::OrNot => a | !b,
                Alu::Xor => a ^ b,
                Alu::XorNot => a ^ !b,
            }));
        }
        // A number in the upper half of a register
        if let (Alu::Add, Value::Number(_), Value::Parts(_)) = (op, a, b) {
            return self.alu_value(op, wide, b, a);
        }
        if let (Alu::Add | Alu::Subtract, Value::Parts(parts), Value::Number(by)) = (op, a, b)
            && let [(4, 4, upper @ Value::Expr(_))] | [(0, 4, Value::Number(0)), (4, 4, upper @ Value::Expr(_))] = parts.as_slice()
            && *by as u32 == 0
        {
            let value = self.alu_value(op, false, upper, &Value::Number(by >> 32 & 0xffff_ffff))?;
            let value = match value {
                Value::Expr(value) if !is_simple(&value) => Value::Expr(self.keep(value)),
                value => value,
            };
            return Ok(Value::Parts(vec![(4, 4, value)]));
        }
        // The stack starts at a multiple of 16.
        if let (Value::Stack(offset), Value::Number(bits)) = (a, b) {
            match op {
                Alu::Or if (0..16).contains(bits) => return Ok(Value::Stack(offset | bits)),
                Alu::And if (-16..0).contains(bits) => return Ok(Value::Stack(offset & bits)),
                _ => {}
            }
        }
        let is_address = |lifter: &Self, value: &Value| match value {
            Value::Number(_) => false,
            Value::Expr(value) => !lifter.is_number(value) && !is_float(&lifter.context.type_of(value)),
            Value::Part(..) | Value::Parts(_) => false,
            _ => true,
        };
        if op == Alu::Add && (is_address(self, a) || is_address(self, b)) {
            return self.add(a, b);
        }
        if op == Alu::Subtract && is_address(self, a) {
            return match b {
                Value::Number(by) => Ok(a.moved(by.wrapping_neg())),
                Value::Stack(b) if let Value::Stack(a) = a => Ok(Value::Number(a - b)),
                _ => Err(gap("the difference of two addresses")),
            };
        }
        if matches!(op, Alu::Or | Alu::Add)
            && let Some(value) = self.combined(a, b, if wide { 8 } else { 4 })
        {
            return Ok(value);
        }
        // The lowest bytes of a value
        if let (Alu::And, Value::Number(mask @ (0xff | 0xffff | 0xffff_ffff))) = (op, b) {
            let size = match mask {
                0xff => 1,
                0xffff => 2,
                _ => 4,
            };
            if matches!(a, Value::Part(..) | Value::Parts(_)) {
                return Ok(self.narrow(a, 0, size));
            }
            let value = self.extended(a, size, false, false)?;
            return Ok(Value::Expr(value));
        }
        // The bytes above are cleared.
        if let (Alu::And, Value::Number(mask), Value::Part(..) | Value::Parts(_)) = (op, b, a) {
            let total = if wide { 8 } else { 4 };
            let mask = if wide { *mask as u64 } else { u64::from(*mask as u32) };
            if let Some(value) = self.masked(a, mask, total) {
                return Ok(value);
            }
        }
        if let (Alu::And, Value::Number(1), Value::Expr(value)) = (op, b, a)
            && let Some(condition) = self.lowest_bit(value)
        {
            return Ok(Value::Expr(condition));
        }
        if let (Alu::Clear, Value::Number(1), Value::Expr(value)) = (op, a, b)
            && let Some(condition) = self.lowest_bit(value)
        {
            return Ok(Value::Expr(negate(condition)));
        }
        let (x, y) = (self.integer_from(a, wide)?, self.integer_from(b, wide)?);
        let both_bool = is_bool(&self.context.type_of(&x)) && is_bool(&self.context.type_of(&y));
        let context = &self.context;
        let result = match op {
            Alu::Add => context.binary(BinaryOp::Add, false, x, y),
            Alu::Subtract if a.is_zero() => context.negative(context.convert(y, if wide { Primitive::I64 } else { Primitive::I32 }, false)),
            Alu::Subtract => context.binary(BinaryOp::Subtract, false, x, y),
            Alu::And if both_bool => Expr::Binary(BinaryOp::AndAlso, Box::new(x), Box::new(y)),
            Alu::Or if both_bool => Expr::Binary(BinaryOp::OrElse, Box::new(x), Box::new(y)),
            Alu::And => context.binary(BinaryOp::And, false, x, y),
            Alu::Or => context.binary(BinaryOp::Or, false, x, y),
            Alu::Xor if is_bool(&context.type_of(&x)) && *b == Value::Number(1) => negate(x),
            Alu::Xor => context.binary(BinaryOp::Xor, false, x, y),
            Alu::OrNot if a.is_zero() => complement(context.convert(y, if wide { Primitive::I64 } else { Primitive::I32 }, false)),
            Alu::Clear | Alu::OrNot | Alu::XorNot => {
                let op = match op {
                    Alu::Clear => BinaryOp::And,
                    Alu::OrNot => BinaryOp::Or,
                    _ => BinaryOp::Xor,
                };
                if op == BinaryOp::And && both_bool {
                    Expr::Binary(BinaryOp::AndAlso, Box::new(x), Box::new(negate(y)))
                } else {
                    let y = match y {
                        Expr::Constant(ref c) if c.as_i64().is_some() => number(!c.as_i64().unwrap_or(0), wide),
                        y => complement(context.convert(y, if wide { Primitive::I64 } else { Primitive::I32 }, false)),
                    };
                    context.binary(op, false, x, y)
                }
            }
        };
        Ok(match result {
            Expr::Constant(ref constant) if constant.as_i64().is_some() => Value::Number(constant.as_i64().unwrap_or(0)),
            result => Value::Expr(result),
        })
    }

    /// Values which are in different bytes of a register
    fn combined(&self, a: &Value, b: &Value, size: u32) -> Option<Value> {
        let has_offset = |v: &Value| matches!(v, Value::Parts(parts) if parts[0].0 > 0);
        if !has_offset(a) && !has_offset(b) {
            return None;
        }
        let pieces = |value: &Value| -> Option<Pieces> {
            Some(match value {
                Value::Parts(parts) => parts.clone(),
                Value::Number(0) => Vec::new(),
                Value::Expr(inner) => {
                    let size = self.shape(&self.context.type_of(inner)).size()?;
                    vec![(0, size.into(), value.clone())]
                }
                Value::Part(_, _, size) => vec![(0, *size, value.clone())],
                Value::Number(number) => {
                    let other = if has_offset(a) { a } else { b };
                    let Value::Parts(other) = other else { return None };
                    // Its upper bytes must not be lost.
                    let bits = *number as u64 & u64::MAX >> (64 - size * 8);
                    if bits >> (other[0].0 * 8) != 0 {
                        return None;
                    }
                    vec![(0, other[0].0, self.narrow(value, 0, other[0].0))]
                }
                _ => return None,
            })
        };
        let mut all = pieces(a)?;
        all.extend(pieces(b)?);
        all.sort_by_key(|p| p.0);
        let is_free = all.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0);
        is_free.then(|| Self::joined(all, size))
    }

    /// The bytes of a value for which a mask is set
    fn masked(&self, value: &Value, mask: u64, size: u32) -> Option<Value> {
        let mut parts = Vec::new();
        let mut offset = 0;
        while offset < size {
            let is_kept = |at: u32| mask >> (at * 8) & 0xff == 0xff;
            let is_cleared = |at: u32| mask >> (at * 8) & 0xff == 0;
            if !is_kept(offset) && !is_cleared(offset) {
                return None;
            }
            let mut end = offset + 1;
            while end < size && is_kept(end) == is_kept(offset) && (is_kept(end) || is_cleared(end)) {
                end += 1;
            }
            if is_kept(offset) {
                parts.push((offset, end - offset, self.narrow(value, offset, end - offset)));
            } else {
                parts.push((offset, end - offset, Value::ZERO));
            }
            offset = end;
        }
        if parts.iter().any(|p| p.2 == Value::None) { None } else { Some(Self::joined(parts, size)) }
    }

    /// The number in the upper half of a register, moved to the right by less than its own size
    fn upper_shifted(&mut self, value: &Value, by: u32, signed: bool) -> Option<Value> {
        let Value::Parts(parts) = value else { return None };
        let ([(4, 4, upper @ Value::Expr(_))] | [(0, 4, Value::Number(0)), (4, 4, upper @ Value::Expr(_))]) = parts.as_slice() else {
            return None;
        };
        if !(1..32).contains(&by) {
            return None;
        }
        let upper = self.extended(upper, 4, signed, true).ok()?;
        let value = self.context.binary(BinaryOp::ShiftLeft, false, upper, Expr::int(32 - by as i32));
        Some(Value::Expr(self.keep(value)))
    }

    /// The bits of two numbers next to each other, without the lowest ones
    fn bits_of_two(&mut self, high: Expr, low: Expr, by: u32, wide: bool) -> Value {
        if by == 0 {
            return Value::Expr(low);
        }
        let of = Type::Primitive(if wide { Primitive::U64 } else { Primitive::U32 });
        let width = if wide { 64 } else { 32 };
        let is_same = high == low;
        let low = self.keep_as(low, of.clone());
        let high = if is_same { low.clone() } else { self.keep_as(high, of) };
        let low = self.context.binary(BinaryOp::ShiftRight, true, low, Expr::int(by as i32));
        let high = self.context.binary(BinaryOp::ShiftLeft, false, high, Expr::int(width - by as i32));
        let value = self.context.binary(BinaryOp::Or, false, low, high);
        Value::Expr(self.keep(value))
    }

    fn bits(&mut self, wide: bool, signed: bool, n: Reg, low: u32, count: u32, to: u32) -> Lift<Value> {
        let value = self.state.get(n).clone();
        if let Value::Product(product) = &value {
            let is_shift = wide && to == 0 && low + count == 64;
            return if is_shift { self.shifted_product(product, signed, low) } else { Err(gap("the upper half of a product")) };
        }
        if wide
            && to == 0
            && low + count == 64
            && let Some(value) = self.upper_shifted(&value, low, signed)
        {
            return Ok(value);
        }
        let width = if wide { 64 } else { 32 };
        if let Value::Number(value) = value {
            let bits = (value as u64) >> low;
            let unused = 64 - count;
            let bits = if signed { (bits << unused) as i64 >> unused } else { ((bits << unused) >> unused) as i64 };
            let result = bits << to;
            return Ok(Value::Number(if wide { result } else { result & 0xffff_ffff }));
        }
        if low % 8 == 0 && count % 8 == 0 && to == 0 && signed && low > 0 && matches!(value, Value::Part(..) | Value::Parts(_)) {
            let part = self.narrow(&value, low / 8, count / 8);
            return Ok(Value::Expr(self.extended(&part, count / 8, true, wide)?));
        }
        if low == 0 && count == 32 && to == 32 && matches!(value, Value::Expr(_)) {
            return Ok(Value::Parts(vec![(4, 4, Value::Expr(self.integer_from(&value, false)?))]));
        }
        if low % 8 == 0 && count % 8 == 0 && to % 8 == 0 && !signed {
            if matches!(value, Value::Part(..) | Value::Parts(_)) {
                let part = self.narrow(&value, low / 8, count / 8);
                if part == Value::None {
                    return Err(gap("a part of a structure"));
                }
                return Ok(if to == 0 { part } else { Value::Parts(vec![(to / 8, count / 8, part)]) });
            }
            if low == 0
                && to > 0
                && let Some(moved) = self.moved_bytes(&value, to / 8, wide)
            {
                return Ok(moved);
            }
        }
        if low == 0 && to == 0 && matches!(count, 8 | 16 | 32) {
            return Ok(Value::Expr(self.extended(&value, count / 8, signed, wide)?));
        }
        // A bool is only one bit.
        if low == 0
            && to == 0
            && let Value::Expr(value) = &value
            && is_bool(&self.context.type_of(value))
        {
            return Ok(Value::Expr(value.clone()));
        }
        let result = if low == 0 && count + to == width {
            let value = self.integer_from(&value, wide)?;
            self.context.binary(BinaryOp::ShiftLeft, false, value, Expr::int(to as i32))
        } else if to == 0 && low + count == width {
            let value = self.integer_from(&value, wide)?;
            self.context.binary(BinaryOp::ShiftRight, !signed, value, Expr::int(low as i32))
        } else if low == 0 && count == 32 && wide {
            let value = self.extended(&value, 4, signed, true)?;
            self.context.binary(BinaryOp::ShiftLeft, false, value, Expr::int(to as i32))
        } else if !signed {
            let value = self.integer_from(&value, wide)?;
            let value = if low > 0 { self.context.binary(BinaryOp::ShiftRight, false, value, Expr::int(low as i32)) } else { value };
            let mask = number(((1u64 << count) - 1) as i64, wide);
            let value = self.context.binary(BinaryOp::And, false, value, mask);
            if to > 0 { self.context.binary(BinaryOp::ShiftLeft, false, value, Expr::int(to as i32)) } else { value }
        } else {
            let value = self.integer_from(&value, wide)?;
            let left = Expr::int((width - low - count) as i32);
            let value = self.context.binary(BinaryOp::ShiftLeft, false, value, left);
            self.context.binary(BinaryOp::ShiftRight, false, value, Expr::int((width - count - to) as i32))
        };
        Ok(Value::Expr(if is_simple(&result) { result } else { self.keep(result) }))
    }

    fn insert_bits(&mut self, wide: bool, d: Reg, n: Reg, low: u32, count: u32, to: u32) -> Lift<()> {
        let (old, new) = (self.state.get(d).clone(), self.state.get(n).clone());
        let size = if wide { 8 } else { 4 };
        if let (Value::Number(old), Value::Number(new)) = (&old, &new) {
            let mask = if count >= 64 { -1 } else { (1 << count) - 1 };
            let value = old & !(mask << to) | (new >> low & mask) << to;
            self.state.set(d, Value::Number(value));
            return Ok(());
        }
        if low % 8 == 0 && count % 8 == 0 && to % 8 == 0 {
            let (start, length) = (to / 8, count / 8);
            let mut parts: Pieces = Vec::new();
            for (from, end) in [(0, start), (start + length, size)] {
                if from < end {
                    let value = match self.narrow(&old, from, end - from) {
                        // The bytes were never set.
                        Value::None => continue,
                        value => value,
                    };
                    parts.push((from, end - from, value));
                }
            }
            let value = self.narrow(&new, low / 8, length);
            if value == Value::None {
                return Err(gap("a part of a number"));
            }
            parts.push((start, length, value));
            parts.sort_by_key(|p| p.0);
            self.state.set(d, Self::joined(parts, size));
            return Ok(());
        }
        let (old, new) = (self.integer_from(&old, wide)?, self.integer_from(&new, wide)?);
        let mask = (1i64 << count) - 1;
        let context = &self.context;
        let new = if low > 0 { context.binary(BinaryOp::ShiftRight, false, new, Expr::int(low as i32)) } else { new };
        let new = context.binary(BinaryOp::And, false, new, number(mask, wide));
        let new = if to > 0 { context.binary(BinaryOp::ShiftLeft, false, new, Expr::int(to as i32)) } else { new };
        let old = context.binary(BinaryOp::And, false, old, number(!(mask << to), wide));
        let value = context.binary(BinaryOp::Or, false, old, new);
        self.set_number(d, value);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn multiply(&mut self, wide: bool, subtract: bool, widen: Option<bool>, d: Reg, n: Reg, m: Reg, a: Reg) -> Lift<()> {
        let mut factor = |register: Reg| -> Lift<Expr> {
            let value = self.state.get(register).clone();
            match widen {
                Some(signed) => self.extended(&value, 4, signed, true),
                None => self.integer_from(&value, wide),
            }
        };
        let (x, y) = (factor(n)?, factor(m)?);
        // The constant comes last.
        let (x, y) = if x.as_int().is_some() { (y, x) } else { (x, y) };
        let product = match (x.as_int(), y.as_int()) {
            (Some(x), Some(y)) => number(x.wrapping_mul(y), wide),
            _ => self.context.binary(BinaryOp::Multiply, false, x, y),
        };
        let sum = self.state.get(a).clone();
        if a == ZR || sum.is_zero() {
            let product = if subtract { self.context.negative(product) } else { product };
            self.set_number(d, product);
            return Ok(());
        }
        let product = match product.as_int() {
            Some(value) => Value::Number(value),
            None => Value::Expr(self.keep(product)),
        };
        // `a - a / b * b` is the rest of a division.
        if subtract
            && let (Value::Expr(sum), Value::Expr(Expr::Variable(product))) = (&sum, &product)
            && let Some(rest) = self.remainder(sum, *product)
        {
            self.set_number(d, rest);
            return Ok(());
        }
        let value = self.alu_value(if subtract { Alu::Subtract } else { Alu::Add }, wide, &sum, &product)?;
        let value = match value {
            Value::Expr(value) if !is_simple(&value) => Value::Expr(self.keep(value)),
            value => value,
        };
        self.state.set(d, value);
        Ok(())
    }

    fn remainder(&self, sum: &Expr, product: VarId) -> Option<Expr> {
        let Some(Expr::Binary(BinaryOp::Multiply, a, b)) = self.definitions.get(&product) else { return None };
        for (quotient, divisor) in [(a, b), (b, a)] {
            let Expr::Variable(quotient) = &**quotient else { continue };
            if let Some(Expr::Binary(BinaryOp::Divide, x, y)) = self.definitions.get(quotient)
                && **x == *sum
                && y == divisor
            {
                return Some(Expr::Binary(BinaryOp::Remainder, x.clone(), y.clone()));
            }
        }
        None
    }

    fn select(&mut self, kind: Select, wide: bool, d: Reg, n: Reg, m: Reg, condition: Condition) -> Lift<()> {
        let test = self.test(condition)?;
        if (n, m) == (ZR, ZR) && matches!(kind, Select::Increment) {
            let value = match test {
                Test::Known(value) => Value::Number(i64::from(!value)),
                Test::Expr(condition) => Value::Expr(self.keep(negate(condition))),
            };
            self.state.set(d, value);
            return Ok(());
        }
        let a = if wide { self.state.get(n).clone() } else { self.low_half(n) };
        let b = if wide { self.state.get(m).clone() } else { self.low_half(m) };
        let b = match kind {
            Select::Same => b,
            Select::Increment => self.alu_value(Alu::Add, wide, &b, &Value::Number(1))?,
            Select::Invert => self.alu_value(Alu::OrNot, wide, &Value::ZERO, &b)?,
            Select::Negate => self.alu_value(Alu::Subtract, wide, &Value::ZERO, &b)?,
        };
        let value = self.choose_test(test, a, b)?;
        self.state.set(d, value);
        Ok(())
    }

    /// One of two values. Only one of them is left if the result of the test is known.
    pub fn choose_test(&mut self, test: Test, a: Value, b: Value) -> Lift<Value> {
        match test {
            Test::Known(value) => Ok(if value { a } else { b }),
            Test::Expr(condition) => self.choose(condition, a, b),
        }
    }

    /// The structure whose only field this is, if the code cannot use the field: a `DateTime` has only a private number.
    pub fn around_hidden(&self, value: &Value) -> Option<(Expr, Type)> {
        let Value::Expr(Expr::Field(Some(object), field)) = value else { return None };
        let of = self.context.type_of(object);
        let (owner, index) = field.id?;
        let flags = self.context.code.get(owner).fields.get(index as usize)?.flags;
        let is_only = self.shape(&of) == Shape::Struct && self.size_of(&of) == self.size_of(&field.field_type);
        (is_only && !is_accessible(self.context, owner, flags)).then(|| ((**object).clone(), of))
    }

    /// One of two values
    pub fn choose(&mut self, condition: Expr, a: Value, b: Value) -> Lift<Value> {
        if a == b {
            return Ok(a);
        }
        if let (Some(x), Some(y)) = (self.text_behind(&a), self.text_behind(&b)) {
            let value = conditional(self.context, condition, x, y);
            return Ok(Value::Behind(self.keep_as(value, Type::STRING)));
        }
        if let (Some((x, of)), Some((y, other))) = (self.around_hidden(&a), self.around_hidden(&b))
            && of == other
            && let Some(size) = self.size_of(&of)
        {
            let value = conditional(self.context, condition, x, y);
            let value = self.keep_as(value, of.clone());
            return Ok(self.part(&Arc::new((value, of)), 0, size));
        }
        let of = match (&a, &b) {
            (Value::Expr(x), Value::Expr(y)) => {
                let (x, y) = (self.context.type_of(x), self.context.type_of(y));
                self.common(x, y)
            }
            (Value::Expr(x), Value::Number(n)) | (Value::Number(n), Value::Expr(x)) => {
                let of = self.context.type_of(x);
                match self.shape(&of) {
                    Shape::Integer(1, _) if is_bool(&of) && !matches!(n, 0 | 1) => Some(INT),
                    Shape::Integer(..) | Shape::Float(_) => Some(of),
                    Shape::Object if *n == 0 => Some(of),
                    _ => None,
                }
            }
            (Value::Number(x), Value::Number(y)) => {
                let is_small = |v: &i64| i32::try_from(*v).is_ok() || *v >> 32 == 0;
                Some(if is_small(x) && is_small(y) { INT } else { LONG })
            }
            _ => None,
        };
        let Some(of) = of else {
            if a == Value::None || b == Value::None {
                return Err(gap("one of two values which is not known"));
            }
            return Ok(Value::Choice(Box::new((condition, a, b))));
        };
        let (x, y) = (self.expect(&a, &of)?, self.expect(&b, &of)?);
        let value = conditional(self.context, condition, x, y);
        // The type can only be seen from the other value.
        Ok(Value::Expr(match value {
            Expr::Conditional(..) => self.keep_as(value, of),
            value => self.keep(value),
        }))
    }

    /// The flags as a condition
    pub fn test(&mut self, condition: Condition) -> Lift<Test> {
        let flags = self.state.flags.clone();
        self.test_flags(condition, &flags)
    }

    fn test_flags(&mut self, condition: Condition, flags: &Flags) -> Lift<Test> {
        use Condition::*;
        match flags {
            _ if condition == Always => Ok(Test::Known(true)),
            Flags::None => Err(gap("a condition which is not known")),
            Flags::Compare { wide, n, m } => self.compare(condition, *wide, n, m),
            Flags::Subtract { wide, result, n, m } => match condition {
                Equal | NotEqual | Negative | Positive => self.compare(condition, *wide, result, &Value::ZERO),
                _ => self.compare(condition, *wide, n, m),
            },
            Flags::Result(wide, value) => {
                let condition = match condition {
                    CarrySet | CarryClear | Overflow | NoOverflow | Higher | LowerOrSame => return Err(gap("a rare condition")),
                    Negative => Less,
                    Positive => GreaterOrEqual,
                    other => other,
                };
                self.compare(condition, *wide, value, &Value::ZERO)
            }
            Flags::Float { double, n, m } => self.compare_floats(condition, *double, n, m.as_ref()),
            Flags::If(first, inner, fixed) => {
                let second = self.test_flags(condition, inner)?;
                let otherwise = is_true(condition, *fixed);
                let join = |op, a: Expr, b: Expr| Expr::Binary(op, Box::new(a), Box::new(b));
                Ok(match (&**first, second) {
                    (Test::Known(true), second) => second,
                    (Test::Known(false), _) => Test::Known(otherwise),
                    (Test::Expr(_), Test::Known(second)) if second == otherwise => Test::Known(second),
                    (Test::Expr(first), Test::Known(second)) => Test::Expr(if second { first.clone() } else { negate(first.clone()) }),
                    (Test::Expr(first), Test::Expr(second)) => Test::Expr(if otherwise {
                        join(BinaryOp::OrElse, negate(first.clone()), second)
                    } else {
                        join(BinaryOp::AndAlso, first.clone(), second)
                    }),
                })
            }
        }
    }

    fn compare(&mut self, condition: Condition, wide: bool, n: &Value, m: &Value) -> Lift<Test> {
        use Condition::*;
        let is_equality = matches!(condition, Equal | NotEqual);
        if let Some(test) = self.compare_runtime(condition, n, m)? {
            return Ok(test);
        }
        let only = |value: &Value| match value {
            Value::Expr(inner) => self.only_field(inner).map(Value::Expr),
            // An object in a structure
            Value::Part(..) if wide => Some(self.narrow(value, 0, 8)).filter(|inner| matches!(inner, Value::Expr(_))),
            _ => None,
        };
        let (only_n, only_m) = (only(n), only(m));
        let (n, m) = (only_n.as_ref().unwrap_or(n), only_m.as_ref().unwrap_or(m));
        if let (Value::Number(a), Value::Number(b)) = (n, m) {
            let (a, b) = if wide { (*a, *b) } else { (i64::from(*a as i32), i64::from(*b as i32)) };
            let (x, y) = if wide { (a as u64, b as u64) } else { (u64::from(a as u32), u64::from(b as u32)) };
            return Ok(Test::Known(match condition {
                Equal => a == b,
                NotEqual => a != b,
                CarrySet => x >= y,
                CarryClear => x < y,
                Higher => x > y,
                LowerOrSame => x <= y,
                GreaterOrEqual => a >= b,
                Less => a < b,
                Greater => a > b,
                LessOrEqual => a <= b,
                Negative => a.wrapping_sub(b) < 0,
                Positive => a.wrapping_sub(b) >= 0,
                _ => return Err(gap("a rare condition")),
            }));
        }
        let is_object = |lifter: &Self, value: &Value| match value {
            Value::Expr(value) => matches!(lifter.shape(&lifter.context.type_of(value)), Shape::Object | Shape::Unknown | Shape::Pointer),
            Value::Known(Usage::Text(_)) => true,
            _ => false,
        };
        if is_equality && (is_object(self, n) || is_object(self, m)) {
            let expression = |lifter: &mut Self, value: &Value| match value {
                Value::Expr(value) => Ok(value.clone()),
                Value::Number(0) => Ok(Expr::NULL),
                value => lifter.expect(value, &Type::OBJECT),
            };
            let (a, b) = (expression(self, n)?, expression(self, m)?);
            let op = if condition == Equal { BinaryOp::Equal } else { BinaryOp::NotEqual };
            return Ok(Test::Expr(self.context.binary(op, false, a, b)));
        }
        let (op, is_unsigned) = match condition {
            Equal => (BinaryOp::Equal, false),
            NotEqual => (BinaryOp::NotEqual, false),
            CarrySet => (BinaryOp::GreaterOrEqual, true),
            CarryClear => (BinaryOp::Less, true),
            Higher => (BinaryOp::Greater, true),
            LowerOrSame => (BinaryOp::LessOrEqual, true),
            GreaterOrEqual | Positive => (BinaryOp::GreaterOrEqual, false),
            Less | Negative => (BinaryOp::Less, false),
            Greater => (BinaryOp::Greater, false),
            LessOrEqual => (BinaryOp::LessOrEqual, false),
            _ => return Err(gap("a rare condition")),
        };
        let compared = match self.compare_places(op, n, m) {
            Some(value) => value,
            None => {
                let (a, b) = (self.integer_from(n, wide)?, self.integer_from(m, wide)?);
                self.context.binary(op, is_unsigned, a, b)
            }
        };
        Ok(match compared {
            Expr::Constant(Constant::Bool(value)) => Test::Known(value),
            value => Test::Expr(value),
        })
    }

    /// Comparisons which are not in the original code
    fn compare_runtime(&mut self, condition: Condition, n: &Value, m: &Value) -> Lift<Option<Test>> {
        use Condition::*;
        let equal = |value: bool| match condition {
            Equal => Some(Test::Known(value)),
            NotEqual => Some(Test::Known(!value)),
            _ => None,
        };
        Ok(match (n, m) {
            // The stack is never damaged.
            (Value::Guard, Value::Guard) => equal(true),
            (Value::StoreCheck, _) => equal(false),
            (Value::Expr(Expr::Variable(variable)), Value::Number(0)) if self.is_exception(*variable) => equal(false),
            (Value::Depth(_), Value::Depth(_)) => match condition {
                CarryClear | Less | LowerOrSame => Some(Test::Known(false)),
                _ => Some(Test::Known(true)),
            },
            // New objects and addresses are never null.
            (
                Value::New(..)
                | Value::Place(_)
                | Value::Address(_)
                | Value::Stack(_)
                | Value::Known(_)
                | Value::ClassOf(_)
                | Value::Generic(_)
                | Value::Behind(_)
                | Value::GenericVirtual(..)
                | Value::Virtual(..)
                | Value::InterfaceMethod(..)
                | Value::Delegate(..)
                | Value::Literal(..)
                | Value::Unwound
                | Value::Wrapper
                | Value::NewWrapper
                | Value::Statics(_),
                Value::Number(0),
            ) => equal(false),
            _ => match self.type_test(n, m).or_else(|| self.type_test(m, n)) {
                Some((object, of)) => {
                    let is = match &object {
                        Expr::Variable(variable) if self.context.type_of(&object) == of => {
                            let _ = variable;
                            return Ok(equal(true));
                        }
                        _ => Expr::Is(Box::new(object), of, None),
                    };
                    match condition {
                        Equal => Some(Test::Expr(is)),
                        NotEqual => Some(Test::Expr(negate(is))),
                        _ => None,
                    }
                }
                None => None,
            },
        })
    }

    /// The object and the type if two values are only equal if the object has the type
    fn type_test(&self, class: &Value, expected: &Value) -> Option<(Expr, Type)> {
        match (class, expected) {
            (Value::ClassOf(object), Value::Known(Usage::Class(of))) => Some((object.clone(), of.clone())),
            (Value::ParentAt(list, _), Value::Known(Usage::Class(of))) => match &**list {
                Value::ClassOf(object) => Some((object.clone(), of.clone())),
                _ => None,
            },
            (Value::ElementOf(a), Value::ElementOf(b)) => match (&**a, &**b) {
                (Value::ClassOf(object), Value::Known(Usage::Class(of))) => Some((object.clone(), of.clone())),
                _ => None,
            },
            _ => None,
        }
    }

    fn compare_floats(&mut self, condition: Condition, double: bool, n: &Value, m: Option<&Value>) -> Lift<Test> {
        use Condition::*;
        let of = Type::Primitive(if double { Primitive::F64 } else { Primitive::F32 });
        let a = self.float_from(n, double)?;
        let b = match m {
            Some(m) => self.float_from(m, double)?,
            None => self.expect(&Value::ZERO, &of)?,
        };
        // The second part is whether the condition is true if a number is not a number.
        let (op, is_unordered) = match condition {
            Equal => (BinaryOp::Equal, false),
            NotEqual => (BinaryOp::NotEqual, false),
            Negative | CarryClear => (BinaryOp::Less, false),
            LowerOrSame => (BinaryOp::LessOrEqual, false),
            Greater => (BinaryOp::Greater, false),
            GreaterOrEqual => (BinaryOp::GreaterOrEqual, false),
            Less => (BinaryOp::Less, true),
            LessOrEqual => (BinaryOp::LessOrEqual, true),
            Higher => (BinaryOp::Greater, true),
            Positive | CarrySet => (BinaryOp::GreaterOrEqual, true),
            Overflow | NoOverflow => {
                let owner = Type::Primitive(if double { Primitive::F64 } else { Primitive::F32 });
                let method = self.find_method(&owner, "IsNaN", 1).ok_or_else(|| gap("a rare condition"))?;
                let test = |value: Expr| Expr::Call(None, method.clone(), vec![value]);
                let value = if a == b || matches!(b, Expr::Constant(_)) {
                    test(a)
                } else {
                    Expr::Binary(BinaryOp::OrElse, Box::new(test(a)), Box::new(test(b)))
                };
                return Ok(Test::Expr(if condition == Overflow { value } else { negate(value) }));
            }
            Always => return Ok(Test::Known(true)),
        };
        Ok(Test::Expr(self.context.binary(op, is_unordered, a, b)))
    }

    fn test_bit(&mut self, d: Reg, bit: u8, is_set: bool) -> Lift<Test> {
        let value = self.state.get(d).clone();
        let make = |test: Expr| Test::Expr(if is_set { test } else { negate(test) });
        if let Value::Number(value) = value {
            return Ok(Test::Known((value >> bit & 1 != 0) == is_set));
        }
        // The sign
        if matches!(bit, 31 | 63) {
            let value = self.integer_from(&value, bit == 63)?;
            let op = if is_set { BinaryOp::Less } else { BinaryOp::GreaterOrEqual };
            let zero = number(0, bit == 63);
            return Ok(Test::Expr(self.context.binary(op, false, value, zero)));
        }
        let inner = match &value {
            Value::Part(..) | Value::Parts(_) => self.narrow(&value, u32::from(bit) / 8, 1),
            other => other.clone(),
        };
        if let Value::Expr(inner) = &inner
            && let Some(condition) = self.lowest_bit(inner).filter(|_| bit == 0 || bit % 8 == 0 && is_bool(&self.context.type_of(inner)))
        {
            return Ok(make(condition));
        }
        if let Value::Number(inner) = inner {
            return Ok(Test::Known((inner >> (bit % 8) & 1 != 0) == is_set));
        }
        let value = self.integer_from(&value, bit > 31)?;
        let mask = number(1 << bit, bit > 31);
        let value = self.context.binary(BinaryOp::And, false, value, mask);
        let op = if is_set { BinaryOp::NotEqual } else { BinaryOp::Equal };
        Ok(Test::Expr(self.context.binary(op, false, value, number(0, bit > 31))))
    }

    fn lowest_bit(&self, value: &Expr) -> Option<Expr> {
        lowest_bit(value, &|part| is_bool(&self.context.type_of(part)))
    }

    fn jump(&mut self, target: u64) -> Lift<Option<Exit>> {
        match self.flow.index_of(target) {
            Some(_) => Ok(Some(Exit::Jump(self.flow.target(self.block, target)))),
            None => self.tail_call(target).map(Some),
        }
    }

    fn branch(&mut self, test: Test, target: u64) -> Lift<Option<Exit>> {
        let targets = self.flow.blocks[self.block].targets.clone();
        let [yes, no] = targets[..] else {
            // The other way leaves the function.
            let [next] = targets[..] else { return Err(gap("a jump out of the method")) };
            return if self.flow.index_of(target).is_none() && !matches!(test, Test::Known(true)) {
                Ok(Some(Exit::Jump(next)))
            } else {
                Err(gap("a jump out of the method"))
            };
        };
        let condition = match test {
            Test::Known(value) => return Ok(Some(Exit::Jump(if value { yes } else { no }))),
            Test::Expr(condition) => condition,
        };
        match (self.failure(yes), self.failure(no)) {
            (None, None) => {
                self.refine(&condition, yes, no);
                Ok(Some(Exit::Branch(condition, yes, no)))
            }
            (Some(_), Some(_)) | (Some(Failure::Check), None) => Ok(Some(Exit::Jump(no))),
            (None, Some(Failure::Check)) => Ok(Some(Exit::Jump(yes))),
            (Some(Failure::Cast), None) => {
                self.cast_after(&negate(condition), no);
                Ok(Some(Exit::Jump(no)))
            }
            (None, Some(Failure::Cast)) => {
                self.cast_after(&condition, yes);
                Ok(Some(Exit::Jump(yes)))
            }
        }
    }

    /// Uses zero for a register in the branch for this case, which can return it.
    fn know_zero(&mut self, register: Reg, wide: bool, value: &Value, target: usize) {
        let Value::Expr(known) = value else { return };
        let is_whole = wide || self.shape(&self.context.type_of(known)).size().is_some_and(|s| s <= 4);
        if is_whole && self.flow.blocks[target].live >> register & 1 != 0 {
            let mut state = self.refined.remove(&target).unwrap_or_else(|| self.state.clone());
            state.set(register, Value::ZERO);
            self.refined.insert(target, state);
        }
    }

    /// Remembers the types of objects which were tested.
    fn refine(&mut self, condition: &Expr, yes: usize, no: usize) {
        let mut facts = |condition: &Expr, target: usize| {
            let mut open = vec![condition];
            let mut found = Vec::new();
            while let Some(part) = open.pop() {
                match part {
                    Expr::Is(object, of, None) => found.push(((**object).clone(), of.clone())),
                    Expr::Binary(BinaryOp::AndAlso, a, b) => open.extend([&**a, &**b]),
                    _ => {}
                }
            }
            if !found.is_empty() {
                let mut state = self.state.clone();
                state.facts.extend(found);
                self.refined.insert(target, state);
            }
        };
        facts(condition, yes);
        facts(&negate(condition.clone()), no);
    }

    /// After a cast which was successful, the object has another type.
    fn cast_after(&mut self, condition: &Expr, target: usize) {
        let mut open = vec![condition];
        while let Some(part) = open.pop() {
            match part {
                Expr::Is(object, of, None) => {
                    if self.context.code.is_value_type(of) {
                        let mut state = self.refined.remove(&target).unwrap_or_else(|| self.state.clone());
                        state.facts.push(((**object).clone(), of.clone()));
                        self.refined.insert(target, state);
                        continue;
                    }
                    let new = self.keep_as(Expr::Cast(of.clone(), object.clone()), of.clone());
                    let old = Value::Expr((**object).clone());
                    self.state.replace(&mut |value| {
                        if *value == old {
                            *value = Value::Expr(new.clone());
                        }
                    });
                }
                Expr::Binary(BinaryOp::AndAlso, a, b) => open.extend([&**a, &**b]),
                _ => {}
            }
        }
    }

    fn jump_to(&mut self, register: Reg) -> Lift<Option<Exit>> {
        let Some(targets) = self.flow.tables.get(&self.address).cloned() else {
            self.call_register(register)?;
            return self.leave().map(Some);
        };
        let Some(index) = self.table.take() else { return Err(gap("a jump to one of several places")) };
        let index = self.context.index(index);
        let blocks: Vec<usize> = targets.iter().map(|t| self.flow.target(self.block, *t)).collect();
        // The most common target is the best one for everything else.
        let last = blocks[blocks.len() - 1];
        let cases = blocks.iter().take(blocks.len() - 1).enumerate().filter(|(_, b)| **b != last).map(|(i, b)| (Expr::int(i as i32), *b));
        Ok(Some(Exit::Switch(index, cases.collect(), last)))
    }

    /// The end of the method
    pub fn leave(&mut self) -> Lift<Exit> {
        self.flush();
        let of = self.method.result.clone();
        let value = match self.shape(&of) {
            Shape::Void => return Ok(Exit::Return(None)),
            Shape::Struct => self.struct_result(&of)?,
            Shape::Float(_) => {
                let value = self.state.get(V0).clone();
                self.expect(&value, &of)?
            }
            _ => {
                let value = self.state.get(0).clone();
                self.expect(&value, &of)?
            }
        };
        let value = self.context.coerce(value, &of);
        Ok(Exit::Return(Some(value)))
    }

    /// The structure in the registers for results
    pub fn struct_result(&mut self, of: &Type) -> Lift<Expr> {
        use super::layout::Passing;
        let layout = self.layout(of).ok_or_else(|| gap("a result of an unknown size"))?;
        let mut pieces: Pieces = Vec::new();
        match layout.passing() {
            Passing::Address => return self.take_stack(RESULT, of),
            Passing::Floats(size) => {
                for index in 0..layout.size / u32::from(size) {
                    let value = self.narrow(self.state.get(V0 + index as Reg), 0, size.into());
                    pieces.push((index * u32::from(size), size.into(), value));
                }
            }
            Passing::Registers => {
                for index in 0..layout.size.div_ceil(8) {
                    let size = (layout.size - index * 8).min(8);
                    let value = self.narrow(self.state.get(index as Reg), 0, size);
                    pieces.push((index * 8, size, value));
                }
            }
        }
        self.build(of, &pieces)
    }

    pub fn float_of(&mut self, register: Reg, double: bool) -> Lift<Expr> {
        let value = self.state.get(register).clone();
        self.float_from(&value, double)
    }

    pub fn float_from(&mut self, value: &Value, double: bool) -> Lift<Expr> {
        let value = match value {
            Value::Part(..) | Value::Parts(_) => self.narrow(value, 0, if double { 8 } else { 4 }),
            value => value.clone(),
        };
        self.expect(&value, &Type::Primitive(if double { Primitive::F64 } else { Primitive::F32 }))
    }

    /// Calls a method of `Mathf` or `Math`.
    pub fn math(&mut self, name: &str, arguments: Vec<Expr>) -> Lift<Expr> {
        let double = arguments.first().is_some_and(|a| self.context.type_of(a) == Type::Primitive(Primitive::F64));
        let code = self.context.code;
        let of = Type::Primitive(if double { Primitive::F64 } else { Primitive::F32 });
        let owners = if double { [("System", "Math"), ("System", "Math")] } else { [("UnityEngine", "Mathf"), ("System", "Math")] };
        for (namespace, owner) in owners {
            let Some(id) = code.find(None, namespace, owner) else { continue };
            let index = code.get(id).methods.iter().position(|m| {
                &*m.name == name && m.parameters.len() == arguments.len() && m.parameters.iter().all(|p| p.parameter_type == of)
            });
            if let Some(index) = index {
                let method = self.program.instance_method(MethodId { owner: id, index: index as u32 }, &[], Vec::new());
                return Ok(Expr::Call(None, std::sync::Arc::new(method), arguments));
            }
        }
        // There are only variants for `double`.
        let Some(id) = code.find(None, "System", "Math").filter(|_| !double) else { return Err(gap(&format!("the function {name}"))) };
        let long = Type::Primitive(Primitive::F64);
        let index = code
            .get(id)
            .methods
            .iter()
            .position(|m| {
                &*m.name == name && m.parameters.len() == arguments.len() && m.parameters.iter().all(|p| p.parameter_type == long)
            })
            .ok_or_else(|| gap(&format!("the function {name}")))?;
        let method = self.program.instance_method(MethodId { owner: id, index: index as u32 }, &[], Vec::new());
        let value = Expr::Call(None, std::sync::Arc::new(method), arguments);
        Ok(Expr::Cast(of, Box::new(value)))
    }

    fn round(&mut self, op: Fp1, _double: bool, value: Expr) -> Lift<Expr> {
        match op {
            Fp1::Ceiling => self.math("Ceil", vec![value.clone()]).or_else(|_| self.math("Ceiling", vec![value])),
            Fp1::Floor => self.math("Floor", vec![value]),
            Fp1::RoundEven => self.math("Round", vec![value]),
            Fp1::Truncate => self.math("Truncate", vec![value]),
            _ => Err(gap("a rounded number")),
        }
    }

    fn float_one(&mut self, op: Fp1, double: bool, d: Reg, n: Reg) -> Lift<()> {
        if op == Fp1::Move {
            let value = self.narrow(self.state.get(n), 0, if double { 8 } else { 4 });
            self.state.set(d, value);
            return Ok(());
        }
        if matches!(op, Fp1::FromSigned | Fp1::FromUnsigned) {
            let value = self.state.get(n).clone();
            let value = self.integer_from(&value, double)?;
            let to = if double { Primitive::F64 } else { Primitive::F32 };
            let value = self.context.convert(value, to, op == Fp1::FromUnsigned);
            self.set_number(d, value);
            return Ok(());
        }
        let value = self.float_of(n, double)?;
        let value = self.float_function(op, double, value)?;
        self.set_number(d, value);
        Ok(())
    }

    pub fn float_function(&mut self, op: Fp1, double: bool, value: Expr) -> Lift<Expr> {
        Ok(match op {
            Fp1::Absolute => self.math("Abs", vec![value])?,
            Fp1::Negate => self.context.negative(value),
            Fp1::Root => self.math("Sqrt", vec![value])?,
            Fp1::Convert => self.context.convert(value, if double { Primitive::F32 } else { Primitive::F64 }, false),
            _ => self.round(op, double, value)?,
        })
    }

    pub fn float_two(&mut self, op: Fp2, _double: bool, a: Expr, b: Expr) -> Lift<Expr> {
        Ok(match op {
            Fp2::Multiply => self.context.binary(BinaryOp::Multiply, false, a, b),
            Fp2::Divide => self.context.binary(BinaryOp::Divide, false, a, b),
            Fp2::Add => self.context.binary(BinaryOp::Add, false, a, b),
            Fp2::Subtract => self.context.binary(BinaryOp::Subtract, false, a, b),
            Fp2::Maximum => self.math("Max", vec![a, b])?,
            Fp2::Minimum => self.math("Min", vec![a, b])?,
            Fp2::NegativeMultiply => {
                let product = self.context.binary(BinaryOp::Multiply, false, a, b);
                self.context.negative(product)
            }
            Fp2::Distance => {
                let difference = self.context.binary(BinaryOp::Subtract, false, a, b);
                let difference = self.keep(difference);
                self.math("Abs", vec![difference])?
            }
        })
    }

    /// The type for the result of a calculation with two types.
    pub fn common(&self, a: Type, b: Type) -> Option<Type> {
        self.merge_types(a, b)
    }
}

fn complement(value: Expr) -> Expr {
    Expr::Unary(UnaryOp::Complement, Box::new(value))
}

/// Values which can be written several times instead of using a variable
pub fn is_simple(value: &Expr) -> bool {
    match value {
        Expr::Constant(_) | Expr::Enum(..) | Expr::Variable(_) | Expr::This | Expr::Default(_) => true,
        Expr::Cast(Type::Primitive(_), inner) => is_simple(inner),
        Expr::Field(Some(inner), _) => matches!(**inner, Expr::Variable(_) | Expr::Field(..)) && is_simple(inner),
        _ => false,
    }
}
