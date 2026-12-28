//! Restores the operators of vectors, which native code calculates part by part.
//!
//! `new Vector3(a.x + b.x, a.y + b.y, a.z + b.z)` is `a + b` again. All parts have to fit exactly, and the type must have
//! the operator: builds only contain methods which the code of the game uses.

use std::sync::Arc;

use super::stack::{Graph, is_pure};
use super::tree::transform_block;
use super::types::Context;
use crate::ast::*;
use crate::il::definition_ref;
use crate::model::*;

/// More ways to put the parts of sums together are not tried.
const MAX_TRIES: u32 = 200;

const FLOAT: Type = Type::Primitive(Primitive::F32);

pub fn restore_operators(context: &Context, block: &mut Block) {
    transform_block(block, &mut |value| {
        restore_numbers(context, value);
        if let Some(better) = whole_vector(context, value).or_else(|| length(context, value)) {
            *value = better;
        }
    });
}

/// The number of bits of an integer
fn bits(of: &Type) -> Option<u32> {
    let Type::Primitive(of) = of else { return None };
    Some(match of {
        Primitive::I8 | Primitive::U8 => 8,
        Primitive::I16 | Primitive::U16 => 16,
        Primitive::I32 | Primitive::U32 => 32,
        Primitive::I64 | Primitive::U64 => 64,
        _ => return None,
    })
}

/// Small changes of calculations with integers. Compilers use shifts for products.
fn restore_numbers(context: &Context, value: &mut Expr) {
    match value {
        // `(int)(ulong)x` for a number with 32 bits
        Expr::Cast(to, inner) if bits(to) == Some(32) => {
            if let Expr::Cast(wide, small) = &mut **inner
                && bits(wide) == Some(64)
                && bits(&context.type_of(small)).is_some_and(|b| b <= 32)
            {
                let small = std::mem::replace(&mut **small, Expr::NULL);
                if context.type_of(&small) == *to {
                    *value = small;
                } else {
                    **inner = small;
                }
            }
        }
        Expr::Binary(op @ BinaryOp::ShiftLeft, a, by) => {
            let is_number = bits(&context.type_of(a)).is_some_and(|b| b >= 32) && a.as_int().is_none();
            if let Some(count @ 1..=6) = by.as_int().filter(|_| is_number) {
                *op = BinaryOp::Multiply;
                **by = Expr::int(1 << count);
            }
        }
        // Next to other calculations with bits it was a shift.
        Expr::Binary(BinaryOp::Or | BinaryOp::And | BinaryOp::Xor, a, b) => {
            for side in [a, b] {
                if let Expr::Binary(op @ BinaryOp::Multiply, _, by) = &mut **side
                    && let Expr::Constant(Constant::I32(factor)) = &mut **by
                    && matches!(*factor, 2 | 4 | 8 | 16 | 32 | 64)
                {
                    *op = BinaryOp::ShiftLeft;
                    *factor = factor.trailing_zeros().cast_signed();
                }
            }
        }
        // `a - x + (x << 5)` is `a + x * 31`.
        Expr::Binary(BinaryOp::Add, a, b) => {
            if let Expr::Binary(BinaryOp::Subtract, first, x) = &mut **a
                && let Expr::Binary(BinaryOp::Multiply, y, by) = &**b
                && let Expr::Constant(Constant::I32(factor @ 2..)) = **by
                && matches!(**x, Expr::Variable(_))
                && x == y
                && context.type_of(x) == Type::Primitive(Primitive::I32)
            {
                let first = std::mem::replace(&mut **first, Expr::NULL);
                let x = std::mem::replace(&mut **x, Expr::NULL);
                let product = Expr::Binary(BinaryOp::Multiply, Box::new(x), Box::new(Expr::int(factor - 1)));
                *value = Expr::Binary(BinaryOp::Add, Box::new(first), Box::new(product));
            }
        }
        _ => {}
    }
}

/// The names of the parts of a type, and whether it is a vector for calculations with all operators
fn part_names(context: &Context, of: &Type) -> Option<&'static [&'static str]> {
    match context.code.name_of(of)? {
        ("UnityEngine", "Vector2") => Some(&["x", "y"]),
        ("UnityEngine", "Vector3") => Some(&["x", "y", "z"]),
        ("UnityEngine", "Vector4" | "Quaternion") => Some(&["x", "y", "z", "w"]),
        ("UnityEngine", "Color") => Some(&["r", "g", "b", "a"]),
        _ => None,
    }
}

/// `new Vector3(…)` as a calculation with whole vectors
fn whole_vector(context: &Context, value: &Expr) -> Option<Expr> {
    let Expr::New(method, arguments, members) = value else { return None };
    let names = part_names(context, &method.owner)?;
    if arguments.len() != names.len() || !members.is_empty() {
        return None;
    }
    if context.code.name_of(&method.owner)?.1 == "Quaternion" {
        return quaternion_product(context, &method.owner, arguments);
    }
    let is_calculation = |e: &Expr| matches!(e, Expr::Binary(..) | Expr::Unary(UnaryOp::Negate, _));
    if !arguments.iter().all(is_calculation) {
        return None;
    }
    let mut lifter = Lifter { context, constructor: method, names, tries: 0 };
    let parts: Vec<&Expr> = arguments.iter().collect();
    lifter.lift(&parts).filter(|(_, is_vector)| *is_vector).map(|(value, _)| value)
}

struct Lifter<'a, 'c> {
    context: &'a Context<'c>,
    constructor: &'a Arc<MethodRef>,
    names: &'static [&'static str],
    tries: u32,
}

impl Lifter<'_, '_> {
    /// Whether the type has a method with these parameters
    fn has(&self, name: &str, parameters: &[&Type]) -> bool {
        find_method(self.context, &self.constructor.owner, name, parameters).is_some()
    }

    /// The vector with these parts, and whether it has another vector in it
    fn lift(&mut self, parts: &[&Expr]) -> Option<(Expr, bool)> {
        self.tries += 1;
        if self.tries > MAX_TRIES {
            return None;
        }
        let of = &self.constructor.owner;
        if let Some(object) = whole_object(self.context, of, self.names, parts) {
            return Some((object.clone(), true));
        }
        if parts.iter().all(|p| matches!(p, Expr::Constant(Constant::F32(_)))) {
            let arguments = parts.iter().map(|p| (*p).clone()).collect();
            return Some((Expr::New(self.constructor.clone(), arguments, Vec::new()), false));
        }
        if let Some(inner) = parts.iter().map(|p| negated(p)).collect::<Option<Vec<_>>>() {
            let (inner, is_vector) = self.lift(&inner)?;
            let can_negate = self.has("op_UnaryNegation", &[of]);
            return can_negate.then(|| (Expr::Unary(UnaryOp::Negate, Box::new(inner)), is_vector));
        }
        let Expr::Binary(op, ..) = parts[0] else { return None };
        let sides = parts.iter().map(|p| match p {
            Expr::Binary(other, a, b) if other == op => Some((&**a, &**b)),
            _ => None,
        });
        let sides = sides.collect::<Option<Vec<(&Expr, &Expr)>>>()?;
        match op {
            BinaryOp::Add if self.has("op_Addition", &[of, of]) => self.lift_sides(*op, &sides),
            BinaryOp::Subtract if self.has("op_Subtraction", &[of, of]) => {
                let (a, is_vector) = self.lift(&sides.iter().map(|s| s.0).collect::<Vec<_>>())?;
                let (b, is_other) = self.lift(&sides.iter().map(|s| s.1).collect::<Vec<_>>())?;
                Some((binary(*op, a, b), is_vector || is_other))
            }
            BinaryOp::Divide if self.has("op_Division", &[of, &FLOAT]) => {
                let by = sides[0].1;
                if !is_pure(by) || sides.iter().any(|s| s.1 != by) {
                    return None;
                }
                let (a, is_vector) = self.lift(&sides.iter().map(|s| s.0).collect::<Vec<_>>())?;
                Some((binary(*op, a, by.clone()), is_vector))
            }
            BinaryOp::Multiply if self.has("op_Multiply", &[of, &FLOAT]) => {
                for by in [sides[0].1, sides[0].0] {
                    if !is_pure(by) || self.context.type_of(by) != FLOAT {
                        continue;
                    }
                    let others = sides.iter().map(|&(a, b)| {
                        if b == by {
                            Some(a)
                        } else if a == by {
                            Some(b)
                        } else {
                            None
                        }
                    });
                    if let Some(others) = others.collect::<Option<Vec<_>>>()
                        && let Some((a, is_vector)) = self.lift(&others)
                    {
                        return Some((binary(*op, a, by.clone()), is_vector));
                    }
                }
                self.lift_products(&sides)
            }
            _ => None,
        }
    }

    /// `new Vector3(a.x * b.x, a.y * b.y, a.z * b.z)`
    fn lift_products(&mut self, sides: &[(&Expr, &Expr)]) -> Option<(Expr, bool)> {
        let of = &self.constructor.owner;
        let scale = find_method(self.context, of, "Scale", &[of, of]).filter(|m| m.is_static);
        if scale.is_none() && !self.has("op_Multiply", &[of, of]) {
            return None;
        }
        let (product, is_vector) = self.lift_sides(BinaryOp::Multiply, sides)?;
        match (scale, product) {
            (Some(scale), Expr::Binary(_, a, b)) => Some((Expr::Call(None, Arc::new(scale), vec![*a, *b]), is_vector)),
            (_, product) => Some((product, is_vector)),
        }
    }

    /// The compiler can change the order of the two sides, for each part in another way.
    fn lift_sides(&mut self, op: BinaryOp, sides: &[(&Expr, &Expr)]) -> Option<(Expr, bool)> {
        for order in 0..1u32 << (sides.len() - 1) {
            let is_changed = |index: usize| index > 0 && order >> (index - 1) & 1 != 0;
            let side = |is_first: bool| -> Vec<&Expr> {
                sides.iter().enumerate().map(|(i, s)| if is_changed(i) == is_first { s.1 } else { s.0 }).collect()
            };
            let (first, second) = (side(false), side(true));
            if let Some((a, is_vector)) = self.lift(&first)
                && let Some((b, is_other)) = self.lift(&second)
            {
                return Some((binary(op, a, b), is_vector || is_other));
            }
        }
        None
    }
}

fn binary(op: BinaryOp, a: Expr, b: Expr) -> Expr {
    Expr::Binary(op, Box::new(a), Box::new(b))
}

fn negated(value: &Expr) -> Option<&Expr> {
    if let Expr::Unary(UnaryOp::Negate, inner) = value { Some(inner) } else { None }
}

/// The object of a part and the number of the part
fn part<'e>(context: &Context, value: &'e Expr, of: &Type) -> Option<(&'e Expr, usize)> {
    let Expr::Field(Some(object), field) = value else { return None };
    let names = part_names(context, of)?;
    let index = names.iter().position(|n| *n == &*field.name)?;
    (field.owner == *of && is_pure(object)).then_some((&**object, index))
}

/// The object if the values are all of its parts in their order
fn whole_object<'e>(context: &Context, of: &Type, names: &[&str], parts: &[&'e Expr]) -> Option<&'e Expr> {
    let (object, _) = part(context, parts[0], of)?;
    let fits = |(index, value): (usize, &&Expr)| part(context, value, of) == Some((object, index));
    (parts.len() == names.len() && parts.iter().enumerate().all(fits)).then_some(object)
}

pub fn find_method(context: &Context, of: &Type, name: &str, parameters: &[&Type]) -> Option<MethodRef> {
    let owner = context.code.definition(of)?;
    let methods = &context.code.get(owner).methods;
    let index = methods.iter().position(|m| {
        &*m.name == name
            && m.parameters.len() == parameters.len()
            && m.parameters.iter().zip(parameters).all(|(p, wanted)| p.parameter_type == **wanted)
    })?;
    Some(definition_ref(context.code, of.clone(), MethodId { owner, index: index as u32 }, Vec::new()))
}

/// The products of a sum. The flags are true for those which are subtracted.
fn products<'e>(value: &'e Expr, is_negative: bool, result: &mut Vec<(bool, &'e Expr, &'e Expr)>) -> Option<()> {
    match value {
        Expr::Binary(BinaryOp::Add, a, b) => {
            products(a, is_negative, result)?;
            products(b, is_negative, result)
        }
        Expr::Binary(BinaryOp::Subtract, a, b) => {
            products(a, is_negative, result)?;
            products(b, !is_negative, result)
        }
        Expr::Binary(BinaryOp::Multiply, a, b) => {
            result.push((is_negative, a, b));
            (result.len() <= 4).then_some(())
        }
        _ => None,
    }
}

/// `a.x * b.x + a.y * b.y + a.z * b.z` as `Vector3.Dot(a, b)` or `a.sqrMagnitude`, and the root of it as `a.magnitude`
fn length(context: &Context, value: &Expr) -> Option<Expr> {
    if let Expr::Call(None, method, arguments) = value
        && let ("Sqrt", [Expr::Property(Some(object), property, _)]) = (&*method.name, &arguments[..])
        && &*property.name == "get_sqrMagnitude"
    {
        let magnitude = find_method(context, &property.owner, "get_magnitude", &[])?;
        return Some(Expr::Property(Some(object.clone()), Arc::new(magnitude), Vec::new()));
    }
    let Expr::Binary(BinaryOp::Add, ..) = value else { return None };
    let mut all = Vec::new();
    products(value, false, &mut all)?;
    let Expr::Field(Some(_), first) = all.first()?.1 else { return None };
    let of = &first.owner;
    let names = part_names(context, of)?;
    if all.len() != names.len() || matches!(context.code.name_of(of)?.1, "Quaternion" | "Color") {
        return None;
    }
    let (a, _) = part(context, all[0].1, of)?;
    let (b, _) = part(context, all[0].2, of)?;
    let mut seen = 0u32;
    for (is_negative, x, y) in &all {
        let ((x, i), (y, j)) = (part(context, x, of)?, part(context, y, of)?);
        if *is_negative || i != j || seen >> i & 1 != 0 || (x, y) != (a, b) && (y, x) != (a, b) {
            return None;
        }
        seen |= 1 << i;
    }
    if a == b {
        let property = find_method(context, of, "get_sqrMagnitude", &[])?;
        return Some(Expr::Property(Some(Box::new(a.clone())), Arc::new(property), Vec::new()));
    }
    let dot = find_method(context, of, "Dot", &[of, of])?;
    Some(Expr::Call(None, Arc::new(dot), vec![a.clone(), b.clone()]))
}

/// The products of which the parts of `a * b` consist: the sign and the parts of `a` and `b`
const QUATERNION: [[(bool, usize, usize); 4]; 4] = [
    [(false, 3, 0), (false, 0, 3), (false, 1, 2), (true, 2, 1)],
    [(false, 3, 1), (false, 1, 3), (false, 2, 0), (true, 0, 2)],
    [(false, 3, 2), (false, 2, 3), (false, 0, 1), (true, 1, 0)],
    [(false, 3, 3), (true, 0, 0), (true, 1, 1), (true, 2, 2)],
];

fn quaternion_product(context: &Context, of: &Type, arguments: &[Expr]) -> Option<Expr> {
    find_method(context, of, "op_Multiply", &[of, of])?;
    let mut sums = Vec::new();
    for argument in arguments {
        let mut all = Vec::new();
        products(argument, false, &mut all)?;
        let parts = all.into_iter().map(|(sign, x, y)| Some((sign, part(context, x, of)?, part(context, y, of)?)));
        sums.push(parts.collect::<Option<Vec<_>>>().filter(|p| p.len() == 4)?);
    }
    let (_, (first, _), (second, _)) = sums[0][0];
    let fits = |a: &Expr, b: &Expr| {
        sums.iter().zip(&QUATERNION).all(|(sum, wanted)| {
            wanted
                .iter()
                .all(|&(sign, i, j)| sum.iter().any(|&(s, x, y)| s == sign && (x == (a, i) && y == (b, j) || y == (a, i) && x == (b, j))))
        })
    };
    let (a, b) = if fits(first, second) {
        (first, second)
    } else if fits(second, first) {
        (second, first)
    } else {
        return None;
    };
    Some(binary(BinaryOp::Multiply, a.clone(), b.clone()))
}

/// Writes the call of an operator as the operator itself.
pub fn written(method: &MethodRef, mut arguments: Vec<Expr>) -> Result<Expr, Vec<Expr>> {
    let binary = super::types::OPERATORS.iter().find(|(name, _)| *name == &*method.name).map(|(_, op)| *op);
    if let (Some(op), 2) = (binary, arguments.len()) {
        let b = Box::new(arguments.pop().unwrap_or(Expr::NULL));
        let a = Box::new(arguments.pop().unwrap_or(Expr::NULL));
        return Ok(Expr::Binary(op, a, b));
    }
    if arguments.len() != 1 {
        return Err(arguments);
    }
    let value = Box::new(arguments.remove(0));
    Ok(match &*method.name {
        "op_UnaryNegation" => Expr::Unary(UnaryOp::Negate, value),
        "op_OnesComplement" => Expr::Unary(UnaryOp::Complement, value),
        "op_LogicalNot" => Expr::Unary(UnaryOp::Not, value),
        "op_UnaryPlus" => *value,
        "op_Explicit" | "op_Implicit" => Expr::Cast(method.result.clone(), value),
        "op_Increment" | "op_Decrement" => {
            let op = if &*method.name == "op_Increment" { BinaryOp::Add } else { BinaryOp::Subtract };
            let one = Expr::Cast(method.result.clone(), Box::new(Expr::int(1)));
            Expr::Binary(op, value, Box::new(one))
        }
        _ => return Err(vec![*value]),
    })
}

/// Calls of operators appear when the calls of other methods are restored.
pub fn write_operators(context: &Context, graph: &mut Graph) {
    graph.expressions_mut(&mut |value| {
        value.transform(&mut |part: &mut Expr| {
            if let Expr::Call(None, method, arguments) = part
                && method.name.starts_with("op_")
            {
                let values = std::mem::take(arguments).into_iter().map(|argument| match argument {
                    Expr::AddressOf(inner) => *inner,
                    other => match context.type_of(&other) {
                        Type::Reference(of) => Expr::Dereference(Box::new(other), (*of).clone()),
                        _ => other,
                    },
                });
                match written(method, values.collect()) {
                    Ok(result) => *part = result,
                    Err(old) => *arguments = old,
                }
            }
        });
    });
}
