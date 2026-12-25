//! Runs programs with made-up inputs, to test that the steps which make them readable do not change the results.

use std::collections::HashMap;

use crate::ir::*;

/// What a program has computed: the components of its outputs, or that the pixel was discarded
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Outputs(Vec<(String, Vec<u32>, Base)>),
    Discarded,
}

enum Flow {
    Next,
    Break,
    Continue,
    Return,
    Discard,
}

struct Runner<'a> {
    function: &'a Function,
    seed: u32,
    /// The components of the local variables and outputs. Elements of arrays have a longer path.
    memory: HashMap<(VarId, Vec<u32>), Vec<u32>>,
    steps: usize,
}

type Outcome1<T> = Result<T, String>;

fn hash(parts: impl IntoIterator<Item = u32>) -> u32 {
    parts.into_iter().fold(0x811C_9DC5, |state, part| {
        let mixed = (state ^ part).wrapping_mul(0x0100_0193);
        mixed ^ mixed >> 15
    })
}

fn hash_text(text: &str) -> u32 {
    hash(text.bytes().map(u32::from))
}

/// Runs a program. The seed gives different inputs.
pub fn run(function: &Function, seed: u32) -> Result<Outcome, String> {
    let mut runner = Runner { function, seed, memory: HashMap::new(), steps: 0 };
    if let Flow::Discard = runner.block(&function.body)? {
        return Ok(Outcome::Discarded);
    }
    let mut outputs = Vec::new();
    for (id, variable) in function.variables.iter().enumerate() {
        if variable.storage == Storage::Output && matches!(variable.ty, Type::Vector(..)) {
            let value = runner.memory.get(&(id, Vec::new())).cloned().unwrap_or_else(|| vec![0; variable.ty.size() as usize]);
            outputs.push((variable.semantic.clone(), value, variable.ty.base().unwrap_or(Base::Float)));
        }
    }
    Ok(Outcome::Outputs(outputs))
}

/// Whether two results are the same up to the precision of the calculations
pub fn is_same(a: &Outcome, b: &Outcome) -> bool {
    let (Outcome::Outputs(a), Outcome::Outputs(b)) = (a, b) else { return a == b };
    a.iter().all(|(name, x, base)| {
        let Some((_, y, _)) = b.iter().find(|o| o.0 == *name) else { return false };
        x.iter().zip(y).all(|(x, y)| {
            if *base != Base::Float {
                return x == y;
            }
            let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
            !x.is_finite() || !y.is_finite() || (x - y).abs() <= 0.01 * x.abs().max(y.abs()).max(1.0)
        })
    })
}

impl Runner<'_> {
    fn block(&mut self, body: &[Stmt]) -> Outcome1<Flow> {
        for statement in body {
            self.steps += 1;
            if self.steps > 200_000 {
                return Err("too many steps".to_owned());
            }
            let flow = match statement {
                Stmt::Assign(target, value) => {
                    let value = self.value(value)?;
                    self.store(target, value)?;
                    Flow::Next
                }
                Stmt::Do(value) => {
                    self.value(value)?;
                    Flow::Next
                }
                Stmt::If(condition, yes, no) => {
                    let condition = self.value(condition)?[0] != 0;
                    self.block(if condition { yes } else { no })?
                }
                Stmt::Loop(body) => loop {
                    self.steps += 1;
                    if self.steps > 200_000 {
                        return Err("too many steps".to_owned());
                    }
                    match self.block(body)? {
                        Flow::Next | Flow::Continue => {}
                        Flow::Break => break Flow::Next,
                        flow => break flow,
                    }
                },
                Stmt::Switch(value, cases) => {
                    let value = self.value(value)?[0];
                    let case = cases.iter().find(|c| c.0.contains(&Some(value))).or_else(|| cases.iter().find(|c| c.0.contains(&None)));
                    match case.map(|c| self.block(&c.1)).transpose()? {
                        None | Some(Flow::Break) => Flow::Next,
                        Some(flow) => flow,
                    }
                }
                Stmt::Break => Flow::Break,
                Stmt::Continue => Flow::Continue,
                Stmt::Discard => Flow::Discard,
                Stmt::Return => Flow::Return,
            };
            if !matches!(flow, Flow::Next) {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }

    /// The variable and the numbers which lead to a part of it
    fn path(&mut self, place: &Expr) -> Outcome1<(VarId, Vec<u32>)> {
        match &place.kind {
            Kind::Var(id) => Ok((*id, Vec::new())),
            Kind::Field(object, field) => {
                let (id, mut path) = self.path(object)?;
                path.push(*field as u32);
                Ok((id, path))
            }
            Kind::Index(object, index) => {
                let index = self.value(index)?;
                let (id, mut path) = self.path(object)?;
                path.extend(index);
                Ok((id, path))
            }
            other => Err(format!("{other:?} is no place")),
        }
    }

    fn store(&mut self, target: &Expr, value: Vec<u32>) -> Outcome1<()> {
        if let Kind::Swizzle(object, components) = &target.kind {
            let mut whole = self.value(object)?;
            components.iter().zip(value).for_each(|(&c, v)| whole[c as usize] = v);
            return self.store(object, whole);
        }
        if let Kind::Index(object, index) = &target.kind
            && matches!(object.ty, Type::Vector(..))
        {
            let mut whole = self.value(object)?;
            let index = self.value(index)?[0] as usize;
            if let Some(component) = whole.get_mut(index) {
                *component = value[0];
            }
            return self.store(object, whole);
        }
        let place = self.path(target)?;
        self.memory.insert(place, value);
        Ok(())
    }

    /// A made-up value for something which the game sets
    fn outside(&self, name: &str, path: &[u32], component: u32, base: Base) -> u32 {
        let value = hash([self.seed, hash_text(name)].into_iter().chain(path.iter().copied()).chain([component]));
        match base {
            Base::Float => (((value >> 8 & 0xFFFF) as f32 / 65536.0) * 3.0 - 1.0).to_bits(),
            Base::Bool => value >> 9 & 1,
            _ => value >> 9 & 3,
        }
    }

    fn matrix(&mut self, value: &Expr) -> Outcome1<Vec<Vec<f32>>> {
        let Type::Matrix { rows, columns } = value.ty else { return Err("no matrix".to_owned()) };
        if let Kind::Convert(inner) = &value.kind {
            let whole = self.matrix(inner)?;
            return Ok(whole.iter().take(rows as usize).map(|r| r[..columns as usize].to_vec()).collect());
        }
        let (id, path) = self.path(value)?;
        let name = &self.function.variables[id].name;
        let element = |row: u32, column: u32| {
            let path: Vec<u32> = path.iter().copied().chain([column]).collect();
            f32::from_bits(self.outside(name, &path, row, Base::Float))
        };
        Ok((0..rows as u32).map(|r| (0..columns as u32).map(|c| element(r, c)).collect()).collect())
    }

    fn floats(&mut self, value: &Expr) -> Outcome1<Vec<f32>> {
        Ok(self.value(value)?.into_iter().map(f32::from_bits).collect())
    }

    fn value(&mut self, value: &Expr) -> Outcome1<Vec<u32>> {
        let base = value.base();
        Ok(match &value.kind {
            Kind::Number(bits) => bits.clone(),
            Kind::Index(object, index) if matches!(object.ty, Type::Vector(..)) => {
                let (whole, index) = (self.value(object)?, self.value(index)?[0] as usize);
                vec![whole.get(index).copied().unwrap_or_default()]
            }
            Kind::Var(_) | Kind::Field(..) | Kind::Index(..) => {
                let (id, path) = self.path(value)?;
                let variable = &self.function.variables[id];
                if let Some(&element) = path.first()
                    && !variable.table.is_empty()
                {
                    let element = variable.table.get(element as usize).cloned().unwrap_or_else(|| variable.table[0].clone());
                    return self.value(&element);
                }
                match variable.storage {
                    Storage::Input | Storage::Global => {
                        let key = if variable.semantic.is_empty() { &variable.name } else { &variable.semantic };
                        (0..value.size() as u32).map(|c| self.outside(key, &path, c, base)).collect()
                    }
                    _ => self.memory.get(&(id, path)).cloned().unwrap_or_else(|| vec![0; value.size() as usize]),
                }
            }
            Kind::Swizzle(object, components) => {
                let whole = self.value(object)?;
                components.iter().map(|&c| whole.get(c as usize).copied().unwrap_or(whole[0])).collect()
            }
            Kind::Unary(op, inner) => {
                let is_float = inner.base() == Base::Float;
                let inner = self.value(inner)?;
                inner
                    .into_iter()
                    .map(|v| match op {
                        Unary::Negate if is_float => v ^ 1 << 31,
                        Unary::Negate => v.wrapping_neg(),
                        Unary::Not => u32::from(v == 0),
                        Unary::Invert => !v,
                    })
                    .collect()
            }
            Kind::Binary(op, left, right) => {
                let base = left.base();
                let (left, right) = (self.value(left)?, self.value(right)?);
                left.into_iter().zip(right).map(|(a, b)| binary(*op, a, b, base)).collect()
            }
            Kind::Select(condition, yes, no) => {
                let (condition, yes, no) = (self.value(condition)?, self.value(yes)?, self.value(no)?);
                (0..yes.len()).map(|i| if condition[i.min(condition.len() - 1)] != 0 { yes[i] } else { no[i] }).collect()
            }
            Kind::Convert(inner) => {
                let from = inner.base();
                self.value(inner)?.into_iter().map(|v| convert(v, from, base)).collect()
            }
            Kind::Bits(inner) => self.value(inner)?,
            Kind::Construct(parts) => {
                let mut result = Vec::new();
                for part in parts {
                    result.extend(self.value(part)?);
                }
                result
            }
            Kind::Method(object, name, arguments) => {
                let texture = match object.kind {
                    Kind::Var(id) => self.function.variables[id].name.clone(),
                    _ => String::new(),
                };
                let mut sum = (hash([self.seed, hash_text(&texture), hash_text(name)]) % 64) as f32;
                for (index, argument) in arguments.iter().enumerate() {
                    if !matches!(argument.ty, Type::Vector(..)) {
                        continue;
                    }
                    let base = argument.base();
                    for (component, bits) in self.value(argument)?.into_iter().enumerate() {
                        sum += f32::from_bits(convert(bits, base, Base::Float)) * (0.7 + index as f32 + component as f32 * 0.3);
                    }
                }
                let number = |c: u8| 0.5 + 0.5 * (sum + c as f32).sin();
                (0..value.size()).map(|c| if base == Base::Float { number(c).to_bits() } else { (number(c) * 8.0) as u32 }).collect()
            }
            Kind::Call(name, arguments) => self.call(name, arguments, value.size())?,
        })
    }

    fn call(&mut self, name: &str, arguments: &[Expr], size: u8) -> Outcome1<Vec<u32>> {
        if name == "mul" {
            let result: Vec<f32> = if matches!(arguments[0].ty, Type::Matrix { .. }) {
                let (matrix, vector) = (self.matrix(&arguments[0])?, self.floats(&arguments[1])?);
                matrix.iter().map(|row| row.iter().zip(&vector).map(|(a, b)| a * b).sum()).collect()
            } else {
                let (vector, matrix) = (self.floats(&arguments[0])?, self.matrix(&arguments[1])?);
                (0..matrix[0].len()).map(|c| matrix.iter().zip(&vector).map(|(row, v)| row[c] * v).sum()).collect()
            };
            return Ok(result.into_iter().map(f32::to_bits).collect());
        }
        if arguments.first().is_some_and(|a| a.base() != Base::Float) {
            return self.whole_numbers(name, arguments, size);
        }
        let values = arguments.iter().map(|a| self.floats(a)).collect::<Outcome1<Vec<_>>>()?;
        let a = &values[0];
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
        let whole: Vec<f32> = match name {
            "dot" => vec![dot(a, &values[1])],
            "length" => vec![dot(a, a).sqrt()],
            "normalize" => a.iter().map(|v| v * (1.0 / dot(a, a).sqrt())).collect(),
            "distance" => vec![a.iter().zip(&values[1]).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt()],
            "reflect" => a.iter().zip(&values[1]).map(|(v, n)| v - 2.0 * dot(a, &values[1]) * n).collect(),
            "cross" => {
                let b = &values[1];
                vec![a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
            }
            "isnan" => return Ok(a.iter().map(|v| u32::from(v.is_nan())).collect()),
            "isinf" => return Ok(a.iter().map(|v| u32::from(v.is_infinite())).collect()),
            _ => {
                let mut result = Vec::new();
                for index in 0..size as usize {
                    let at = |n: usize| values.get(n).map_or(0.0, |v| v[index.min(v.len() - 1)]);
                    result.push(function(name, at(0), at(1), at(2)).ok_or_else(|| format!("{name} is not known"))?);
                }
                result
            }
        };
        Ok(whole.into_iter().map(f32::to_bits).collect())
    }

    fn whole_numbers(&mut self, name: &str, arguments: &[Expr], size: u8) -> Outcome1<Vec<u32>> {
        let is_signed = arguments[0].base() == Base::Int;
        let values = arguments.iter().map(|a| self.value(a)).collect::<Outcome1<Vec<_>>>()?;
        if matches!(name, "any" | "all") {
            let result = if name == "any" { values[0].iter().any(|v| *v != 0) } else { values[0].iter().all(|v| *v != 0) };
            return Ok(vec![u32::from(result)]);
        }
        (0..size as usize)
            .map(|index| {
                let at = |n: usize| values.get(n).map_or(0, |v| v[index.min(v.len() - 1)]);
                let (a, b, c) = (at(0), at(1), at(2));
                let least = |a: u32, b: u32| if is_signed { (a as i32).min(b as i32) as u32 } else { a.min(b) };
                let most = |a: u32, b: u32| if is_signed { (a as i32).max(b as i32) as u32 } else { a.max(b) };
                Ok(match name {
                    "min" => least(a, b),
                    "max" => most(a, b),
                    "clamp" => least(most(a, b), c),
                    "abs" => (a as i32).wrapping_abs() as u32,
                    "sign" => (a as i32).signum() as u32,
                    "countbits" => a.count_ones(),
                    "reversebits" => a.reverse_bits(),
                    "firstbitlow" => {
                        if a == 0 {
                            u32::MAX
                        } else {
                            a.trailing_zeros()
                        }
                    }
                    "firstbithigh" => {
                        if a == 0 {
                            u32::MAX
                        } else {
                            31 - a.leading_zeros()
                        }
                    }
                    "f16tof32" => (a & 0xFFFF) << 13,
                    _ => return Err(format!("{name} is not known")),
                })
            })
            .collect()
    }
}

fn function(name: &str, a: f32, b: f32, c: f32) -> Option<f32> {
    Some(match name {
        "abs" => a.abs(),
        "acos" => a.acos(),
        "asin" => a.asin(),
        "atan" => a.atan(),
        "atan2" => a.atan2(b),
        "ceil" => a.ceil(),
        "clamp" => a.max(b).min(c),
        "cos" => a.cos(),
        "cosh" => a.cosh(),
        // Differences to other pixels are not known here, but a change of the argument changes them.
        "ddx" | "ddx_coarse" | "ddx_fine" => a * 0.37,
        "ddy" | "ddy_coarse" | "ddy_fine" => a * 0.21,
        "fwidth" => a.abs() * 0.58,
        "degrees" => a.to_degrees(),
        "radians" => a.to_radians(),
        "exp" => a.exp(),
        "exp2" => a.exp2(),
        "f32tof16" => f32::from_bits(a.to_bits() >> 13 & 0xFFFF),
        "floor" => a.floor(),
        "fmod" => a % b,
        "frac" => a - a.floor(),
        "lerp" => a + c * (b - a),
        "log" => a.ln(),
        "log2" => a.log2(),
        "mad" => a * b + c,
        "max" => a.max(b),
        "min" => a.min(b),
        "pow" => (b * a.log2()).exp2(),
        "round" => a.round_ties_even(),
        "rsqrt" => 1.0 / a.sqrt(),
        "saturate" => a.max(0.0).min(1.0),
        "sign" => {
            if a == 0.0 {
                0.0
            } else {
                a.signum()
            }
        }
        "sin" => a.sin(),
        "sinh" => a.sinh(),
        "smoothstep" => {
            let t = ((c - a) / (b - a)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }
        "sqrt" => a.sqrt(),
        "step" => f32::from(b >= a),
        "tan" => a.tan(),
        "tanh" => a.tanh(),
        "trunc" => a.trunc(),
        _ => return None,
    })
}

fn convert(bits: u32, from: Base, to: Base) -> u32 {
    match (from, to) {
        (Base::Float, Base::Int) => f32::from_bits(bits) as i32 as u32,
        (Base::Float, Base::UInt) => f32::from_bits(bits) as u32,
        (Base::Float, Base::Bool) => u32::from(f32::from_bits(bits) != 0.0),
        (Base::Int, Base::Float) => (bits as i32 as f32).to_bits(),
        (Base::UInt | Base::Bool, Base::Float) => (bits as f32).to_bits(),
        (_, Base::Bool) => u32::from(bits != 0),
        _ => bits,
    }
}

fn binary(op: Binary, a: u32, b: u32, base: Base) -> u32 {
    if base == Base::Float {
        let (a, b) = (f32::from_bits(a), f32::from_bits(b));
        return match op {
            Binary::Multiply => (a * b).to_bits(),
            Binary::Divide => (a / b).to_bits(),
            Binary::Remainder => (a % b).to_bits(),
            Binary::Add => (a + b).to_bits(),
            Binary::Subtract => (a - b).to_bits(),
            Binary::Less => u32::from(a < b),
            Binary::LessEqual => u32::from(a <= b),
            Binary::Greater => u32::from(a > b),
            Binary::GreaterEqual => u32::from(a >= b),
            Binary::Equal => u32::from(a == b),
            Binary::NotEqual => u32::from(a != b),
            _ => 0,
        };
    }
    let is_signed = base == Base::Int;
    let (x, y) = (a as i32, b as i32);
    match op {
        Binary::Multiply => a.wrapping_mul(b),
        Binary::Divide | Binary::Remainder if b == 0 => u32::MAX,
        Binary::Divide if is_signed => x.wrapping_div(y) as u32,
        Binary::Divide => a / b,
        Binary::Remainder if is_signed => x.wrapping_rem(y) as u32,
        Binary::Remainder => a % b,
        Binary::Add => a.wrapping_add(b),
        Binary::Subtract => a.wrapping_sub(b),
        Binary::ShiftLeft => a << (b & 31),
        Binary::ShiftRight if is_signed => (x >> (b & 31)) as u32,
        Binary::ShiftRight => a >> (b & 31),
        Binary::Less => u32::from(if is_signed { x < y } else { a < b }),
        Binary::LessEqual => u32::from(if is_signed { x <= y } else { a <= b }),
        Binary::Greater => u32::from(if is_signed { x > y } else { a > b }),
        Binary::GreaterEqual => u32::from(if is_signed { x >= y } else { a >= b }),
        Binary::Equal => u32::from(a == b),
        Binary::NotEqual => u32::from(a != b),
        Binary::BitAnd | Binary::And => a & b,
        Binary::BitXor => a ^ b,
        Binary::BitOr | Binary::Or => a | b,
    }
}
