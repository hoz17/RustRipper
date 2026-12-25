//! Finds the functions which the compiler has replaced by calculations.

use crate::ir::*;
use crate::simplify::negated;

/// Changes an expression and all parts of it, the inner ones first.
pub fn tidy(value: &mut Expr) {
    value.for_each_mut(&mut tidy);
    for _ in 0..8 {
        let Some(better) = improve(value) else { return };
        *value = better;
    }
}

fn number_of(value: &Expr) -> Option<f32> {
    match &value.kind {
        Kind::Number(bits) if value.base() == Base::Float && bits.iter().all(|b| *b == bits[0]) => Some(f32::from_bits(bits[0])),
        Kind::Swizzle(inner, _) if inner.size() == 1 => number_of(inner),
        _ => None,
    }
}

/// The single number which is repeated in a vector, or the number itself
fn repeated(value: &Expr) -> Option<Expr> {
    match &value.kind {
        _ if value.size() == 1 => Some(value.clone()),
        Kind::Swizzle(inner, components) if inner.size() == 1 || components.iter().all(|c| *c == components[0]) => {
            Some(inner.component(components[0].min(inner.size().max(1) - 1)))
        }
        Kind::Number(bits) if bits.iter().all(|b| *b == bits[0]) => Some(value.component(0)),
        _ => None,
    }
}

/// The value without its sign, if it has one
fn without_sign(value: &Expr) -> Option<Expr> {
    match &value.kind {
        Kind::Unary(Unary::Negate, inner) => Some((**inner).clone()),
        Kind::Number(bits) if value.base() == Base::Float && bits.iter().all(|b| b >> 31 == 1) => {
            Some(Expr::new(Kind::Number(bits.iter().map(|b| b ^ 1 << 31).collect()), value.ty.clone()))
        }
        // The sign of a repeated number is a sign of the whole.
        Kind::Swizzle(inner, components) if inner.size() == 1 => without_sign(inner).map(|v| v.swizzled(components)),
        Kind::Binary(Binary::Multiply, left, right) if value.base() == Base::Float => {
            let left = without_sign(left)?;
            Some(Expr::binary(Binary::Multiply, left, (**right).clone()))
        }
        _ => None,
    }
}

fn improve(value: &Expr) -> Option<Expr> {
    match &value.kind {
        // The opposite of a truth value, and numbers instead of it
        Kind::Unary(op @ (Unary::Invert | Unary::Negate), inner) if inner.base() != Base::Float && truth(inner).is_some() => {
            let (yes, no) = if *op == Unary::Invert { (0, u32::MAX) } else { (1, 0) };
            let number = |bits| Expr::splat(bits, inner.base(), inner.size());
            Some(Expr::select(truth(inner)?.clone(), number(yes), number(no)))
        }
        Kind::Unary(Unary::Negate, inner) => without_sign(inner),
        Kind::Convert(inner) if value.base() == Base::Float => match &inner.kind {
            // Whether a small number has a sign does not matter.
            Kind::Bits(whole) if whole.base() != Base::Float && is_small(whole) => Some((**whole).clone().converted(Base::Float)),
            Kind::Select(condition, yes, no) => {
                let converted = |e: &Expr| match (whole_number(e), e.base()) {
                    (Some(bits), Base::Int) => Some(Expr::splat((bits as i32 as f32).to_bits(), Base::Float, e.size())),
                    (Some(bits), Base::UInt) => Some(Expr::splat((bits as f32).to_bits(), Base::Float, e.size())),
                    _ => None,
                };
                Some(Expr::select((**condition).clone(), converted(yes)?, converted(no)?))
            }
            _ => None,
        },
        Kind::Unary(Unary::Not, inner) => {
            let result = negated((**inner).clone());
            (result != *value).then_some(result)
        }
        Kind::Binary(op, left, right) => binary(*op, left, right, value),
        Kind::Select(condition, yes, no) => {
            if yes == no {
                return Some((**yes).clone());
            }
            if condition.size() > 1
                && let Some(one) = repeated(condition)
            {
                return Some(Expr::select(one, (**yes).clone(), (**no).clone()));
            }
            if let Some(result) = chosen_truth(condition, yes, no) {
                return Some(result);
            }
            if let Kind::Unary(Unary::Not, inner) = &condition.kind {
                return Some(Expr::select((**inner).clone(), (**no).clone(), (**yes).clone()));
            }
            if value.base() == Base::Bool
                && let (Kind::Number(a), Kind::Number(b)) = (&yes.kind, &no.kind)
                && condition.size() == value.size()
                && a.iter().all(|b| *b != 0)
                && b.iter().all(|b| *b == 0)
            {
                return Some((**condition).clone());
            }
            None
        }
        Kind::Bits(inner) => match &inner.kind {
            Kind::Select(condition, yes, no) if [yes, no].iter().any(|v| matches!(v.kind, Kind::Number(_) | Kind::Bits(_))) => {
                let base = value.base();
                Some(Expr::select((**condition).clone(), (**yes).clone().with_bits_of(base), (**no).clone().with_bits_of(base)))
            }
            _ => recast(inner, value.base()),
        },
        Kind::Call(name, arguments) => call(name, arguments, value),
        Kind::Construct(parts) => {
            // Parts which were different values before can be components of one variable.
            let again = Expr::construct(parts.clone(), value.base());
            if again != *value {
                return Some(again);
            }
            // `float3(x.xx, x)` is `x` for all components.
            let one = parts.first().and_then(repeated);
            if let Some(one) = one
                && parts.iter().all(|p| repeated(p).as_ref() == Some(&one))
            {
                return Some(one.widened(value.size()));
            }
            transposed(parts).or_else(|| joined(parts, value))
        }
        _ => None,
    }
}

/// Whether the highest bit of a whole number is never set
fn is_small(value: &Expr) -> bool {
    let is_positive = |e: &Expr| matches!(&e.kind, Kind::Number(bits) if bits.iter().all(|b| b >> 31 == 0));
    matches!(&value.kind, Kind::Binary(Binary::BitAnd, a, b) if is_positive(a) || is_positive(b))
}

/// The same bits with another type, if this removes conversions
fn recast(value: &Expr, base: Base) -> Option<Expr> {
    match &value.kind {
        Kind::Bits(inner) => Some((**inner).clone().with_bits_of(base)),
        Kind::Swizzle(inner, components) if inner.size() == 1 => {
            let is_number = matches!(&inner.kind, Kind::Select(_, yes, no) if [yes, no].iter().any(|v| matches!(v.kind, Kind::Number(_))));
            let result = if is_number { Some((**inner).clone().with_bits_of(base)) } else { recast(inner, base) };
            result.map(|v| improve(&v).unwrap_or(v).swizzled(components))
        }
        Kind::Construct(parts) => {
            let changed: Vec<_> = parts.iter().map(|part| recast(part, base)).collect();
            changed.iter().any(Option::is_some).then(|| {
                let parts = changed.into_iter().zip(parts).map(|(new, old)| new.unwrap_or_else(|| old.clone().with_bits_of(base)));
                Expr::construct(parts.collect(), base)
            })
        }
        // These give the same bits for numbers with and without a sign.
        Kind::Binary(
            op @ (Binary::Add | Binary::Subtract | Binary::Multiply | Binary::BitAnd | Binary::BitOr | Binary::BitXor | Binary::ShiftLeft),
            left,
            right,
        ) if value.base() != Base::Float && base != Base::Float => {
            let (new_left, new_right) = (recast(left, base), recast(right, base));
            if new_left.is_none() && new_right.is_none() {
                return None;
            }
            let other = |new: Option<Expr>, old: &Expr| new.unwrap_or_else(|| old.clone().with_bits_of(base));
            Some(Expr::binary(*op, other(new_left, left), other(new_right, right)))
        }
        _ => None,
    }
}

/// `a ? b : false` is `a && b`, and so on.
fn chosen_truth(condition: &Expr, yes: &Expr, no: &Expr) -> Option<Expr> {
    if yes.base() != Base::Bool {
        return None;
    }
    let known = |e: &Expr| match &e.kind {
        Kind::Number(bits) if bits.iter().all(|b| (*b != 0) == (bits[0] != 0)) => Some(bits[0] != 0),
        _ => None,
    };
    let condition = condition.clone().widened(yes.size());
    Some(match (known(yes), known(no)) {
        (Some(true), Some(false)) => condition,
        (Some(false), Some(true)) => negated(condition),
        (None, Some(false)) => Expr::binary(Binary::And, condition, yes.clone()),
        (None, Some(true)) => Expr::binary(Binary::Or, negated(condition), yes.clone()),
        (Some(true), None) => Expr::binary(Binary::Or, condition, no.clone()),
        (Some(false), None) => Expr::binary(Binary::And, negated(condition), no.clone()),
        _ => return None,
    })
}

/// The whole number which all components have
fn whole_number(value: &Expr) -> Option<u32> {
    match &value.kind {
        Kind::Number(bits) if value.base() != Base::Float && bits.iter().all(|b| *b == bits[0]) => Some(bits[0]),
        _ => None,
    }
}

/// The condition of `condition ? -1 : 0`, which is how programs for Direct3D store what is true
fn truth(value: &Expr) -> Option<&Expr> {
    match &value.kind {
        Kind::Select(condition, yes, no) if whole_number(yes) == Some(u32::MAX) && whole_number(no) == Some(0) => Some(condition),
        _ => None,
    }
}

/// Calculations with the bits of truth values
fn truth_values(op: Binary, left: &Expr, right: &Expr) -> Option<Expr> {
    if !matches!(op, Binary::BitAnd | Binary::BitOr) {
        return None;
    }
    let size = left.size();
    let numbers = |condition: Expr| Expr::select(condition, Expr::splat(u32::MAX, left.base(), size), Expr::splat(0, left.base(), size));
    match (truth(left), truth(right)) {
        (Some(a), Some(b)) => {
            let op = if op == Binary::BitAnd { Binary::And } else { Binary::Or };
            Some(numbers(Expr::binary(op, a.clone().widened(size), b.clone().widened(size))))
        }
        // A value which is only used if something is true
        (Some(condition), None) if op == Binary::BitAnd => {
            Some(Expr::select(condition.clone(), right.clone(), Expr::splat(0, left.base(), size)))
        }
        (None, Some(condition)) if op == Binary::BitAnd => {
            Some(Expr::select(condition.clone(), left.clone(), Expr::splat(0, left.base(), size)))
        }
        _ => None,
    }
}

fn binary(op: Binary, left: &Expr, right: &Expr, value: &Expr) -> Option<Expr> {
    let is_float = left.base() == Base::Float;
    if let Some(result) = truth_values(op, left, right) {
        return Some(result);
    }
    // The compiler multiplies the number of an element by its size, and the size is divided out again.
    if op == Binary::Divide
        && !is_float
        && let (Kind::Binary(inner, value, factor), Some(size)) = (&left.kind, whole_number(right))
        && let Some(factor) = whole_number(factor)
        && (*inner == Binary::Multiply && factor == size || *inner == Binary::ShiftLeft && factor < 32 && 1 << factor == size)
    {
        return Some((**value).clone());
    }
    // A calculation with one of two whole numbers is one of two other whole numbers.
    if !is_float
        && left.base() != Base::Bool
        && matches!(op, Binary::Multiply | Binary::Add | Binary::Subtract | Binary::BitAnd | Binary::BitOr | Binary::BitXor)
        && let Kind::Select(condition, yes, no) = &left.kind
        && let (Kind::Number(yes), Kind::Number(no), Kind::Number(other)) = (&yes.kind, &no.kind, &right.kind)
        && yes.len() == other.len()
        && no.len() == other.len()
    {
        let calculated = |numbers: &[u32]| {
            let results = numbers.iter().zip(other).map(|(&a, &b)| match op {
                Binary::Multiply => a.wrapping_mul(b),
                Binary::Add => a.wrapping_add(b),
                Binary::Subtract => a.wrapping_sub(b),
                Binary::BitAnd => a & b,
                Binary::BitOr => a | b,
                _ => a ^ b,
            });
            Expr::new(Kind::Number(results.collect()), left.ty.clone())
        };
        return Some(Expr::select((**condition).clone(), calculated(yes), calculated(no)));
    }
    // Values which are true or false were numbers in the compiled program.
    if matches!(op, Binary::NotEqual | Binary::Equal)
        && let Kind::Number(zero) = &right.kind
        && zero.iter().all(|b| *b == 0)
        && let Kind::Select(condition, yes, no) = &left.kind
        && let (Kind::Number(yes), Kind::Number(no)) = (&yes.kind, &no.kind)
        && yes.iter().all(|b| *b & 0x7FFF_FFFF != 0)
        && no.iter().all(|b| *b == 0)
    {
        let condition = (**condition).clone().widened(value.size());
        return Some(if op == Binary::NotEqual { condition } else { negated(condition) });
    }
    // A comparison of one of two values with a number is one of two truth values.
    if matches!(op, Binary::NotEqual | Binary::Equal)
        && !is_float
        && let (Kind::Select(condition, yes, no), Kind::Number(wanted)) = (&left.kind, &right.kind)
        && [yes, no].iter().any(|v| matches!(v.kind, Kind::Number(_)))
    {
        let compared = |choice: &Expr| match &choice.kind {
            Kind::Number(bits) => {
                let results = bits.iter().zip(wanted).map(|(a, b)| u32::from((a == b) == (op == Binary::Equal)));
                Expr::new(Kind::Number(results.collect()), value.ty.clone())
            }
            _ => Expr::binary(op, choice.clone(), right.clone()),
        };
        return Some(Expr::select((**condition).clone(), compared(yes), compared(no)));
    }
    // Comparisons with a number do not need the type of the register.
    if matches!(op, Binary::NotEqual | Binary::Equal)
        && let (Kind::Bits(inner), Kind::Number(_)) = (&left.kind, &right.kind)
        && inner.base() != Base::Float
        && !is_float
    {
        return Some(Expr::binary(op, (**inner).clone(), right.clone().with_bits_of(inner.base())));
    }
    match op {
        Binary::Add if !is_float => match (&left.kind, &right.kind) {
            (_, Kind::Unary(Unary::Negate, right)) => Some(Expr::binary(Binary::Subtract, left.clone(), (**right).clone())),
            (Kind::Unary(Unary::Negate, left), _) => Some(Expr::binary(Binary::Subtract, right.clone(), (**left).clone())),
            _ => None,
        },
        Binary::Add | Binary::Subtract if is_float => {
            if number_of(right) == Some(0.0) {
                return Some(left.clone());
            }
            if op == Binary::Add && number_of(left) == Some(0.0) {
                return Some(right.clone());
            }
            if let Some(right) = without_sign(right) {
                return Some(Expr::binary(if op == Binary::Add { Binary::Subtract } else { Binary::Add }, left.clone(), right));
            }
            if op == Binary::Add
                && let Some(left) = without_sign(left)
            {
                return Some(Expr::binary(Binary::Subtract, right.clone(), left));
            }
            if op == Binary::Add {
                transformed(value).or_else(|| interpolated(left, right)).or_else(|| interpolated(right, left))
            } else {
                None
            }
        }
        Binary::Multiply if is_float => {
            if number_of(right) == Some(1.0) {
                return Some(left.clone());
            }
            if number_of(left) == Some(1.0) {
                return Some(right.clone());
            }
            // The sign stands before the whole product.
            if let (Some(left), Some(right)) = (without_sign(left), without_sign(right)) {
                return Some(Expr::binary(Binary::Multiply, left, right));
            }
            if number_of(left).is_some() && number_of(right).is_none() {
                return Some(Expr::binary(Binary::Multiply, right.clone(), left.clone()));
            }
            normalized(left, right).or_else(|| normalized(right, left))
        }
        Binary::Divide if is_float => {
            // 1 / (1 / x) is x.
            if number_of(left) == Some(1.0)
                && let Kind::Binary(Binary::Divide, one, inner) = &right.kind
                && number_of(one) == Some(1.0)
            {
                return Some((**inner).clone());
            }
            None
        }
        // Numbers stand on the right side of a comparison.
        Binary::Less | Binary::LessEqual | Binary::Greater | Binary::GreaterEqual
            if matches!(left.kind, Kind::Number(_)) && !matches!(right.kind, Kind::Number(_)) =>
        {
            let turned = match op {
                Binary::Less => Binary::Greater,
                Binary::LessEqual => Binary::GreaterEqual,
                Binary::Greater => Binary::Less,
                _ => Binary::LessEqual,
            };
            Some(Expr::binary(turned, right.clone(), left.clone()))
        }
        _ => None,
    }
}

/// `a + t * (b - a)` is `lerp(a, b, t)`.
fn interpolated(start: &Expr, product: &Expr) -> Option<Expr> {
    let Kind::Binary(Binary::Multiply, x, y) = &product.kind else { return None };
    for (factor, difference) in [(x, y), (y, x)] {
        if let Kind::Binary(Binary::Subtract, end, first) = &difference.kind
            && **first == *start
        {
            return Some(Expr::call("lerp", vec![start.clone(), (**end).clone(), (**factor).clone()], start.ty.clone()));
        }
        // With a number, the difference has another form: `1 + t * (b - 1)`, where the compiler writes `b + -1`.
        if let Kind::Binary(Binary::Add, end, first) = &difference.kind
            && let (Some(a), Some(b)) = (number_of(first), number_of(start))
            && a == -b
        {
            return Some(Expr::call("lerp", vec![start.clone(), (**end).clone(), (**factor).clone()], start.ty.clone()));
        }
    }
    None
}

/// `v * rsqrt(dot(v, v))` is `normalize(v)`.
fn normalized(vector: &Expr, factor: &Expr) -> Option<Expr> {
    let factor = repeated(factor)?;
    let Kind::Call("rsqrt", arguments) = &factor.kind else { return None };
    let Kind::Call("dot", parts) = &arguments[0].kind else { return None };
    if parts[0] == parts[1] && parts[0] == *vector {
        return Some(Expr::call("normalize", vec![vector.clone()], vector.ty.clone()));
    }
    // Some components of the normalized vector
    let whole = &parts[0];
    if parts[0] != parts[1] || whole.size() < vector.size() {
        return None;
    }
    let components: Option<Vec<u8>> =
        (0..vector.size()).map(|c| (0..whole.size()).find(|&w| whole.component(w) == vector.component(c))).collect();
    Some(Expr::call("normalize", vec![whole.clone()], whole.ty.clone()).swizzled(&components?))
}

/// The matrix, the number of a column and the components of it
fn column(value: &Expr) -> Option<(&Expr, u32, Vec<u8>)> {
    let (inner, components) = match &value.kind {
        Kind::Swizzle(inner, components) => (&**inner, components.clone()),
        _ => (value, (0..value.size()).collect()),
    };
    match &inner.kind {
        Kind::Index(matrix, index) if matches!(matrix.ty, Type::Matrix { .. }) => match &index.kind {
            Kind::Number(bits) => Some((matrix, bits[0], components)),
            _ => None,
        },
        _ => None,
    }
}

fn terms<'a>(value: &'a Expr, result: &mut Vec<&'a Expr>) {
    match &value.kind {
        Kind::Binary(Binary::Add, left, right) => {
            terms(left, result);
            terms(right, result);
        }
        _ => result.push(value),
    }
}

/// The factors for the columns of a matrix, and the components of the columns which are used
struct Product<'a> {
    matrix: &'a Expr,
    components: Vec<u8>,
    factors: [Option<Expr>; 4],
}

/// Reads a term as the product of a matrix with a vector: a column with a factor, or a product which was already found.
fn product(term: &Expr) -> Option<Product<'_>> {
    let mut factors = [const { None }; 4];
    if let Some((matrix, number, components)) = column(term) {
        *factors.get_mut(number as usize)? = Some(Expr::number(1.0));
        return Some(Product { matrix, components, factors });
    }
    if let Kind::Binary(Binary::Multiply, left, right) = &term.kind {
        for (a, b) in [(left, right), (right, left)] {
            if let (Some((matrix, number, components)), Some(factor)) = (column(a), repeated(b)) {
                *factors.get_mut(number as usize)? = Some(factor);
                return Some(Product { matrix, components, factors });
            }
        }
    }
    let (inner, components) = match &term.kind {
        Kind::Swizzle(inner, components) => (&**inner, components.clone()),
        _ => (term, (0..term.size()).collect()),
    };
    let Kind::Call("mul", arguments) = &inner.kind else { return None };
    let matrix = if let Kind::Convert(matrix) = &arguments[0].kind { matrix } else { &arguments[0] };
    if !matches!(matrix.ty, Type::Matrix { .. }) {
        return None;
    }
    for (index, factor) in factors.iter_mut().enumerate().take(arguments[1].size() as usize) {
        let value = arguments[1].component(index as u8);
        *factor = (number_of(&value) != Some(0.0)).then_some(value);
    }
    Some(Product { matrix, components, factors })
}

/// The sum of the columns of a matrix, each multiplied by a component of a vector, is a product with the matrix.
fn transformed(value: &Expr) -> Option<Expr> {
    let mut all = Vec::new();
    terms(value, &mut all);
    let found: Vec<Option<Product>> = all.iter().map(|term| product(term)).collect();
    for first in found.iter().flatten() {
        let mut factors = [const { None }; 4];
        let mut used = Vec::new();
        for (index, other) in found.iter().enumerate() {
            let Some(other) = other else { continue };
            let is_free = other.factors.iter().zip(&factors).all(|(a, b): (_, &Option<Expr>)| a.is_none() || b.is_none());
            if other.matrix == first.matrix && other.components == first.components && is_free {
                used.push(index);
                factors.iter_mut().zip(&other.factors).filter(|(_, new)| new.is_some()).for_each(|(old, new)| old.clone_from(new));
            }
        }
        let highest = first.components.iter().copied().max().unwrap_or_default();
        let size = match factors.each_ref().map(Option::is_some) {
            [true, true, false, false] if highest < 2 => 2,
            [true, true, true, false] if highest < 3 => 3,
            [true, true, _, _] => 4,
            _ => continue,
        };
        // Only columns with numbers are not worth it, and neither is a product which is there already.
        if used.len() < 2 {
            continue;
        }
        let vector = factors.into_iter().take(size).map(|f| f.unwrap_or_else(|| Expr::number(0.0))).collect();
        let matrix = if size == 4 {
            first.matrix.clone()
        } else {
            let ty = Type::Matrix { rows: size as u8, columns: size as u8 };
            Expr::new(Kind::Convert(Box::new(first.matrix.clone())), ty)
        };
        let result =
            Expr::call("mul", vec![matrix, Expr::construct(vector, Base::Float)], Type::floats(size as u8)).swizzled(&first.components);
        let rest = all.iter().enumerate().filter(|(i, _)| !used.contains(i)).map(|(_, t)| (*t).clone());
        return Some(rest.fold(result, |sum, term| Expr::binary(Binary::Add, sum, term)));
    }
    None
}

/// The same calculation for each component is one calculation with vectors.
fn joined(parts: &[Expr], value: &Expr) -> Option<Expr> {
    let first = parts.first()?;
    let base = value.base();
    let pick = |select: &dyn Fn(&Expr) -> Option<Expr>| -> Option<Expr> {
        let all: Option<Vec<Expr>> = parts.iter().map(|p| select(p).map(|v| v.widened(p.size()))).collect();
        let all = all?;
        let base = all[0].base();
        all.iter().all(|a| a.base() == base).then(|| Expr::construct(all, base))
    };
    let result = match &first.kind {
        Kind::Binary(op, ..) => {
            let side = |is_left: bool| {
                pick(&|p| match &p.kind {
                    Kind::Binary(other, left, right) if other == op => Some(if is_left { (**left).clone() } else { (**right).clone() }),
                    _ => None,
                })
            };
            let mut result = Expr::binary(*op, side(true)?, side(false)?);
            result.ty = value.ty.clone();
            result
        }
        Kind::Unary(op, _) => Expr::unary(
            *op,
            pick(&|p| match &p.kind {
                Kind::Unary(other, inner) if other == op => Some((**inner).clone()),
                _ => None,
            })?,
        ),
        Kind::Select(condition, ..) if condition.size() == 1 => {
            let side = |is_yes: bool| {
                pick(&|p| match &p.kind {
                    Kind::Select(other, yes, no) if other == condition => Some(if is_yes { (**yes).clone() } else { (**no).clone() }),
                    _ => None,
                })
            };
            Expr::select((**condition).clone(), side(true)?, side(false)?)
        }
        Kind::Convert(_) => pick(&|p| if let Kind::Convert(inner) = &p.kind { Some((**inner).clone()) } else { None })?.converted(base),
        Kind::Call(name, arguments) if is_componentwise(name) => {
            let mut all = Vec::new();
            for index in 0..arguments.len() {
                all.push(pick(&|p| match &p.kind {
                    Kind::Call(other, arguments) if other == name => Some(arguments[index].clone()),
                    _ => None,
                })?);
            }
            Expr::call(name, all, value.ty.clone())
        }
        _ => return None,
    };
    (result.size() == value.size() && result.weight() < value.weight()).then_some(result)
}

/// Products with the columns of a matrix as components of a vector are a product with the matrix from the other side.
fn transposed(parts: &[Expr]) -> Option<Expr> {
    let mut vector: Option<&Expr> = None;
    let mut matrix: Option<&Expr> = None;
    if parts.len() < 3 {
        return None;
    }
    for (index, part) in parts.iter().take(3).enumerate() {
        let Kind::Call("dot", arguments) = &part.kind else { return None };
        let (known, (found, number, components)) = match (column(&arguments[0]), column(&arguments[1])) {
            (Some(c), _) => (&arguments[1], c),
            (_, Some(c)) => (&arguments[0], c),
            _ => return None,
        };
        if number != index as u32 || components != [0, 1, 2] || vector.is_some_and(|v| v != known) || matrix.is_some_and(|m| m != found) {
            return None;
        }
        (vector, matrix) = (Some(known), Some(found));
    }
    let small = Expr::new(Kind::Convert(Box::new(matrix?.clone())), Type::Matrix { rows: 3, columns: 3 });
    let product = Expr::call("mul", vec![vector?.clone(), small], Type::floats(3));
    if parts.len() == 3 {
        return Some(product);
    }
    let all = std::iter::once(product).chain(parts[3..].iter().cloned()).collect();
    Some(Expr::construct(all, Base::Float))
}

fn call(name: &'static str, arguments: &[Expr], value: &Expr) -> Option<Expr> {
    let ty = value.ty.clone();
    match name {
        "clamp" if number_of(&arguments[1]) == Some(0.0) && number_of(&arguments[2]) == Some(1.0) => {
            Some(Expr::call("saturate", vec![arguments[0].clone()], ty))
        }
        "min" | "max" => {
            let (limit, other_name, other_limit) = if name == "min" { (1.0, "max", 0.0) } else { (0.0, "min", 1.0) };
            for (inner, bound) in [(0, 1), (1, 0)] {
                if number_of(&arguments[bound]) == Some(limit)
                    && let Kind::Call(found, parts) = &arguments[inner].kind
                    && *found == other_name
                {
                    for (x, bound) in [(0, 1), (1, 0)] {
                        if number_of(&parts[bound]) == Some(other_limit) {
                            return Some(Expr::call("saturate", vec![parts[x].clone()], ty));
                        }
                    }
                }
            }
            // The number stands at the end.
            (matches!(arguments[0].kind, Kind::Number(_)) && !matches!(arguments[1].kind, Kind::Number(_)))
                .then(|| Expr::call(name, vec![arguments[1].clone(), arguments[0].clone()], ty))
        }
        "sqrt" => match &arguments[0].kind {
            Kind::Call("dot", parts) if parts[0] == parts[1] => Some(Expr::call("length", vec![parts[0].clone()], ty)),
            _ => None,
        },
        // Powers are computed with logarithms.
        "exp2" => match &arguments[0].kind {
            Kind::Binary(Binary::Multiply, left, right) => {
                for (logarithm, exponent) in [(left, right), (right, left)] {
                    let (inner, components) = match &logarithm.kind {
                        Kind::Swizzle(inner, components) => (inner, Some(components)),
                        _ => (logarithm, None),
                    };
                    if let Kind::Call("log2", parts) = &inner.kind {
                        let base = components.map_or_else(|| parts[0].clone(), |c| parts[0].clone().swizzled(c));
                        return Some(Expr::call("pow", vec![base, (**exponent).clone()], ty));
                    }
                }
                None
            }
            _ => None,
        },
        "mad" => {
            let product = Expr::binary(Binary::Multiply, arguments[0].clone(), arguments[1].clone());
            Some(Expr::binary(Binary::Add, product, arguments[2].clone()))
        }
        _ => None,
    }
}
