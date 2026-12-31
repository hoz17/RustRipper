//! The instructions of all versions of Lua in one form.

use ripper_io::{Result, bail};

/// A version of Lua whose instructions are known, as it is written in the header of a compiled file
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Version {
    V51,
    V52,
    V53,
    V54,
}

/// Where an instruction takes a value from
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Operand {
    Register(u8),
    Constant(u32),
    Integer(i64),
    Float(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Or,
    And,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    BitOr,
    BitXor,
    BitAnd,
    ShiftLeft,
    ShiftRight,
    Concat,
    Add,
    Subtract,
    Multiply,
    Divide,
    FloorDivide,
    Modulo,
    Power,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnaryOperator {
    Not,
    Minus,
    Length,
    BitNot,
}

/// One instruction. Registers are numbers of places on the stack, and targets are indexes of instructions. Numbers of values
/// are `None` if there are as many as the last call or `...` returned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    /// Nothing which can be seen in the source code
    Nothing,
    Load {
        to: u8,
        value: Operand,
    },
    Boolean {
        to: u8,
        value: bool,
        skips: bool,
    },
    Nil {
        to: u8,
        last: u8,
    },
    Move {
        to: u8,
        from: u8,
    },
    GetUpvalue {
        to: u8,
        index: u8,
    },
    SetUpvalue {
        index: u8,
        from: u8,
    },
    GetGlobal {
        to: u8,
        name: u32,
    },
    SetGlobal {
        name: u32,
        from: u8,
    },
    GetUpTable {
        to: u8,
        table: u8,
        key: Operand,
    },
    SetUpTable {
        table: u8,
        key: Operand,
        value: Operand,
    },
    GetTable {
        to: u8,
        table: u8,
        key: Operand,
    },
    SetTable {
        table: u8,
        key: Operand,
        value: Operand,
    },
    /// `fields` is the highest number of named fields which the source has between the brackets.
    NewTable {
        to: u8,
        fields: u32,
    },
    Method {
        to: u8,
        object: u8,
        name: Operand,
    },
    Binary {
        to: u8,
        operator: Operator,
        left: Operand,
        right: Operand,
    },
    Unary {
        to: u8,
        operator: UnaryOperator,
        from: u8,
    },
    Concat {
        to: u8,
        first: u8,
        last: u8,
    },
    Jump {
        target: u32,
    },
    /// The jump after a comparison or test happens if the result is `when`.
    Compare {
        operator: Operator,
        left: Operand,
        right: Operand,
        when: bool,
    },
    Test {
        from: u8,
        when: bool,
    },
    TestSet {
        to: u8,
        from: u8,
        when: bool,
    },
    Call {
        function: u8,
        arguments: Option<u8>,
        results: Option<u8>,
    },
    Return {
        first: u8,
        count: Option<u8>,
    },
    ForPrepare {
        base: u8,
        target: u32,
    },
    ForLoop {
        base: u8,
        target: u32,
    },
    /// Goes to the call of the iterator, which is at the end of the loop
    IteratePrepare {
        base: u8,
        target: u32,
    },
    /// Calls the iterator. The variables of the loop follow after the hidden ones.
    IterateCall {
        base: u8,
        count: u8,
    },
    IterateLoop {
        target: u32,
    },
    SetList {
        table: u8,
        count: Option<u8>,
        start: u32,
    },
    Closure {
        to: u8,
        index: u32,
    },
    Vararg {
        to: u8,
        count: Option<u8>,
    },
    Close,
    ToBeClosed {
        from: u8,
    },
}

impl Op {
    /// Whether the instruction uses the value of a register. Lists without a count use all registers from the first one.
    pub fn reads(&self, register: u8) -> bool {
        let is = |operand: &Operand| *operand == Operand::Register(register);
        let in_list =
            |first: u8, count: Option<u8>| register >= first && count.is_none_or(|c| u16::from(register) < u16::from(first) + u16::from(c));
        match self {
            Self::Move { from, .. } | Self::SetUpvalue { from, .. } | Self::SetGlobal { from, .. } | Self::Unary { from, .. } => {
                *from == register
            }
            Self::Test { from, .. } | Self::TestSet { from, .. } | Self::ToBeClosed { from } => *from == register,
            Self::GetUpTable { key, .. } => is(key),
            Self::SetUpTable { key, value, .. } => is(key) || is(value),
            Self::GetTable { table, key, .. } => *table == register || is(key),
            Self::SetTable { table, key, value } => *table == register || is(key) || is(value),
            Self::Method { object, name, .. } => *object == register || is(name),
            Self::Binary { left, right, .. } | Self::Compare { left, right, .. } => is(left) || is(right),
            Self::Concat { first, last, .. } => (*first..=*last).contains(&register),
            Self::Call { function, arguments, .. } => in_list(*function, arguments.map(|c| c.saturating_add(1))),
            Self::Return { first, count } => in_list(*first, *count),
            Self::ForPrepare { base, .. } | Self::ForLoop { base, .. } => in_list(*base, Some(3)),
            Self::IteratePrepare { base, .. } | Self::IterateCall { base, .. } => in_list(*base, Some(3)),
            Self::SetList { table, count, .. } => in_list(*table, count.map(|c| c.saturating_add(1))),
            _ => false,
        }
    }

    /// Whether the instruction changes a register. Calls with any number of results change all registers from the first one.
    pub fn writes(&self, register: u8) -> bool {
        let in_list =
            |first: u8, count: Option<u8>| register >= first && count.is_none_or(|c| u16::from(register) < u16::from(first) + u16::from(c));
        match self {
            Self::Load { to, .. } | Self::Boolean { to, .. } | Self::Move { to, .. } | Self::GetUpvalue { to, .. } => *to == register,
            Self::GetGlobal { to, .. } | Self::GetUpTable { to, .. } | Self::GetTable { to, .. } | Self::NewTable { to, .. } => {
                *to == register
            }
            Self::Binary { to, .. } | Self::Unary { to, .. } | Self::Concat { to, .. } | Self::Closure { to, .. } => *to == register,
            Self::TestSet { to, .. } => *to == register,
            Self::Nil { to, last } => (*to..=*last).contains(&register),
            Self::Method { to, .. } => in_list(*to, Some(2)),
            // The registers of the arguments have no value after a call.
            Self::Call { function, .. } => register >= *function,
            Self::Vararg { to, count } => in_list(*to, *count),
            Self::ForPrepare { base, .. } | Self::ForLoop { base, .. } => in_list(*base, Some(4)),
            Self::IterateCall { base, .. } => register >= *base,
            _ => false,
        }
    }
}

/// The number of values which is stored as one more than it is, or 0 for all
fn count(stored: u32) -> Option<u8> {
    stored.checked_sub(1).map(|c| c as u8)
}

fn target(pc: usize, offset: i64, length: usize) -> Result<u32> {
    let target = pc as i64 + 1 + offset;
    if target < 0 || target >= length as i64 {
        bail!("an instruction jumps out of the function");
    }
    Ok(target as u32)
}

/// The captured variables of a function: whether each one is on the stack of the function around it, and the number there
pub type Captured = Vec<(bool, u8)>;

/// Reads the instructions of a function. For Lua 5.1, `upvalues` are the numbers of captured variables of its functions, and
/// the second result has these variables.
pub fn read(version: Version, code: &[u32], upvalues: &[u8]) -> Result<(Vec<Op>, Vec<Captured>)> {
    let mut captured = vec![Vec::new(); upvalues.len()];
    let mut result = Vec::with_capacity(code.len());
    while result.len() < code.len() {
        let pc = result.len();
        if version == Version::V54 {
            result.push(read_54(code, pc)?);
            continue;
        }
        let op = read_old(version, code, pc)?;
        result.push(op);
        match op {
            Op::Closure { index, .. } if version == Version::V51 => {
                let Some(&number) = upvalues.get(index as usize) else { bail!("a function is missing") };
                let list = &mut captured[index as usize];
                list.clear();
                for i in 0..usize::from(number) {
                    let Some(&word) = code.get(pc + 1 + i) else { bail!("the variables of a function are missing") };
                    // `MOVE` captures a register and `GETUPVAL` a variable which the function has captured itself.
                    list.push((word & 0x3F == 0, (word >> 23) as u8));
                    result.push(Op::Nothing);
                }
            }
            // The next word is a number.
            Op::SetList { .. } if version == Version::V51 && code[pc] >> 14 & 0x1FF == 0 => result.push(Op::Nothing),
            _ => {}
        }
    }
    if result.len() != code.len() {
        bail!("the last instruction is not complete");
    }
    Ok((result, captured))
}

const ARITHMETIC_54: [Operator; 12] = [
    Operator::Add,
    Operator::Subtract,
    Operator::Multiply,
    Operator::Modulo,
    Operator::Power,
    Operator::Divide,
    Operator::FloorDivide,
    Operator::BitAnd,
    Operator::BitOr,
    Operator::BitXor,
    Operator::ShiftLeft,
    Operator::ShiftRight,
];

/// The numbers of things in a function, to which its instructions can refer
pub struct Limits {
    pub registers: u8,
    pub constants: usize,
    pub captured: usize,
    pub functions: usize,
}

/// What the parts A, B, C and k of each instruction of Lua 5.4 are: `R` for a register, `K` for a constant, `U` for a captured
/// variable, `V` for a constant or a register depending on k, `0` for unused parts and `*` for numbers. Other letters are for
/// instructions with one long part: `k` for a constant, `f` for a function, `j` for a jump and `n` for numbers.
#[rustfmt::skip]
const PARTS_54: [&[u8]; 83] = [
    b"RR00", b"Rn", b"Rn", b"Rk", b"R000", b"R000", b"R000", b"R000", b"R*00", b"RU00", b"RU00", b"RUK0", b"RRR0", b"RR*0", b"RRK0",
    b"UKV*", b"RRV*", b"R*V*", b"RKV*", b"R***", b"RRV*", b"RR*0", b"RRK0", b"RRK0", b"RRK0", b"RRK0", b"RRK0", b"RRK0", b"RRK0", b"RRK0",
    b"RRK0", b"RRK0", b"RR*0", b"RR*0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0", b"RRR0",
    b"RRR0", b"RR*0", b"R***", b"RK**", b"RR00", b"RR00", b"RR00", b"RR00", b"R*00", b"R000", b"R000", b"*j", b"RR**", b"RR**", b"RR**",
    b"RK**", b"R***", b"R***", b"R***", b"R***", b"R***", b"R00*", b"RR0*", b"R***", b"R***", b"R***", b"***0", b"R**0", b"Rn", b"Rn",
    b"Rn", b"R0*0", b"Rn", b"R***", b"Rf", b"R0*0", b"*00*", b"*n",
];

/// Counts the instructions of Lua 5.4 which the compiler would not create.
pub fn count_strange(code: &[u32], limits: &Limits) -> usize {
    let is_strange = |(pc, &word): (usize, &u32)| {
        let Some(parts) = PARTS_54.get((word & 0x7F) as usize) else { return true };
        let (a, k, b, c) = ((word >> 7 & 0xFF) as usize, word >> 15 & 1, (word >> 16 & 0xFF) as usize, (word >> 24) as usize);
        let is_right = |kind: u8, value: usize| match kind {
            b'R' => value < usize::from(limits.registers),
            b'K' => value < limits.constants,
            b'U' => value < limits.captured,
            b'V' => value < if k != 0 { limits.constants } else { usize::from(limits.registers) },
            b'0' => value == 0,
            _ => true,
        };
        let long = (word >> 15) as usize;
        !match **parts {
            [first, b'k'] => is_right(first, a) && long < limits.constants,
            [first, b'f'] => is_right(first, a) && long < limits.functions,
            [_, b'j'] => (0..=code.len() as i64).contains(&(pc as i64 + 1 + i64::from(word >> 7) - 0xFF_FFFF)),
            [first, _] => is_right(first, a),
            [first, second, third, last] => is_right(first, a) && is_right(second, b) && is_right(third, c) && is_right(last, k as usize),
            _ => true,
        }
    };
    code.iter().enumerate().filter(|&instruction| is_strange(instruction)).count()
}

fn read_54(code: &[u32], pc: usize) -> Result<Op> {
    let word = code[pc];
    let to = (word >> 7) as u8;
    let k = word >> 15 & 1 != 0;
    let (b, c) = (word >> 16 & 0xFF, word >> 24);
    let bx = word >> 15;
    let signed = |v: u32| i64::from(v) - 127;
    let extra = || code.get(pc + 1).map_or(0, |w| w >> 7);
    let register = |v: u32| Operand::Register(v as u8);
    let value = || if k { Operand::Constant(c) } else { register(c) };
    // The instruction after a calculation says which operator it was, and whether the operands were exchanged.
    let next = code.get(pc + 1).copied().unwrap_or_default();
    let calculation = |right: Operand| -> Result<Op> {
        let event = (next >> 24) as usize;
        let Some(&operator) = event.checked_sub(6).and_then(|e| ARITHMETIC_54.get(e)) else { bail!("a calculation is not complete") };
        // `x - 1` is stored as `x + -1`.
        let right = match (right, next & 0x7F) {
            (Operand::Integer(_), 47) => Operand::Integer(signed(next >> 16 & 0xFF)),
            _ => right,
        };
        let (left, right) = if next >> 15 & 1 != 0 && next & 0x7F != 46 { (right, register(b)) } else { (register(b), right) };
        Ok(Op::Binary { to, operator, left, right })
    };
    let compare = |operator, right| Op::Compare { operator, left: register(u32::from(to)), right, when: k };
    let immediate = || if c != 0 { Operand::Float(signed(b) as f64) } else { Operand::Integer(signed(b)) };
    let length = code.len();
    Ok(match word & 0x7F {
        0 => Op::Move { to, from: b as u8 },
        1 => Op::Load { to, value: Operand::Integer(i64::from(bx) - 65535) },
        2 => Op::Load { to, value: Operand::Float((i64::from(bx) - 65535) as f64) },
        3 => Op::Load { to, value: Operand::Constant(bx) },
        4 => Op::Load { to, value: Operand::Constant(extra()) },
        5 => Op::Boolean { to, value: false, skips: false },
        6 => Op::Boolean { to, value: false, skips: true },
        7 => Op::Boolean { to, value: true, skips: false },
        8 => Op::Nil { to, last: to.saturating_add(b as u8) },
        9 => Op::GetUpvalue { to, index: b as u8 },
        10 => Op::SetUpvalue { index: b as u8, from: to },
        11 => Op::GetUpTable { to, table: b as u8, key: Operand::Constant(c) },
        12 => Op::GetTable { to, table: b as u8, key: register(c) },
        13 => Op::GetTable { to, table: b as u8, key: Operand::Integer(i64::from(c)) },
        14 => Op::GetTable { to, table: b as u8, key: Operand::Constant(c) },
        15 => Op::SetUpTable { table: to, key: Operand::Constant(b), value: value() },
        16 => Op::SetTable { table: to, key: register(b), value: value() },
        17 => Op::SetTable { table: to, key: Operand::Integer(i64::from(b)), value: value() },
        18 => Op::SetTable { table: to, key: Operand::Constant(b), value: value() },
        19 => Op::NewTable { to, fields: if b == 0 { 0 } else { 1 << (b - 1).min(31) } },
        20 => Op::Method { to, object: b as u8, name: value() },
        21 | 32 | 33 => calculation(Operand::Integer(signed(c)))?,
        22..=31 => calculation(Operand::Constant(c))?,
        34..=45 => calculation(register(c))?,
        46..=48 | 81 | 82 => Op::Nothing,
        49 => Op::Unary { to, operator: UnaryOperator::Minus, from: b as u8 },
        50 => Op::Unary { to, operator: UnaryOperator::BitNot, from: b as u8 },
        51 => Op::Unary { to, operator: UnaryOperator::Not, from: b as u8 },
        52 => Op::Unary { to, operator: UnaryOperator::Length, from: b as u8 },
        53 => Op::Concat { to, first: to, last: to.saturating_add((b as u8).saturating_sub(1)) },
        54 => Op::Close,
        55 => Op::ToBeClosed { from: to },
        56 => Op::Jump { target: target(pc, i64::from(word >> 7) - 0xFF_FFFF, length)? },
        57 => compare(Operator::Equal, register(b)),
        58 => compare(Operator::Less, register(b)),
        59 => compare(Operator::LessEqual, register(b)),
        60 => compare(Operator::Equal, Operand::Constant(b)),
        61 => compare(Operator::Equal, immediate()),
        62 => compare(Operator::Less, immediate()),
        63 => compare(Operator::LessEqual, immediate()),
        64 => compare(Operator::Greater, immediate()),
        65 => compare(Operator::GreaterEqual, immediate()),
        66 => Op::Test { from: to, when: k },
        67 => Op::TestSet { to, from: b as u8, when: k },
        68 | 69 => Op::Call { function: to, arguments: count(b), results: if word & 0x7F == 69 { None } else { count(c) } },
        70 => Op::Return { first: to, count: count(b) },
        71 => Op::Return { first: to, count: Some(0) },
        72 => Op::Return { first: to, count: Some(1) },
        73 => Op::ForLoop { base: to, target: target(pc, -i64::from(bx), length)? },
        74 => Op::ForPrepare { base: to, target: target(pc, i64::from(bx), length)? },
        75 => Op::IteratePrepare { base: to, target: target(pc, i64::from(bx), length)? },
        76 => Op::IterateCall { base: to, count: c as u8 },
        77 => Op::IterateLoop { target: target(pc, -i64::from(bx), length)? },
        78 => Op::SetList { table: to, count: if b == 0 { None } else { Some(b as u8) }, start: c + if k { extra() << 8 } else { 0 } },
        79 => Op::Closure { to, index: bx },
        80 => Op::Vararg { to, count: count(c) },
        other => bail!("the instruction {other} is unknown"),
    })
}

/// The names of the instructions of the versions before 5.4, which have the same form
#[derive(Clone, Copy, PartialEq, Eq)]
enum Old {
    Move,
    LoadK,
    LoadKx,
    LoadBool,
    LoadNil,
    GetUpval,
    GetGlobal,
    GetTabUp,
    GetTable,
    SetGlobal,
    SetTabUp,
    SetUpval,
    SetTable,
    NewTable,
    SelfOp,
    Binary(Operator),
    Unary(UnaryOperator),
    Concat,
    Jmp,
    Eq,
    Lt,
    Le,
    Test,
    TestSet,
    Call,
    TailCall,
    Return,
    ForLoop,
    ForPrep,
    TForCall,
    TForLoop,
    SetList,
    Close,
    Closure,
    Vararg,
    ExtraArg,
}

const OLD_51: [Old; 38] = {
    use Old::*;
    [
        Move,
        LoadK,
        LoadBool,
        LoadNil,
        GetUpval,
        GetGlobal,
        GetTable,
        SetGlobal,
        SetUpval,
        SetTable,
        NewTable,
        SelfOp,
        Binary(Operator::Add),
        Binary(Operator::Subtract),
        Binary(Operator::Multiply),
        Binary(Operator::Divide),
        Binary(Operator::Modulo),
        Binary(Operator::Power),
        Unary(UnaryOperator::Minus),
        Unary(UnaryOperator::Not),
        Unary(UnaryOperator::Length),
        Concat,
        Jmp,
        Eq,
        Lt,
        Le,
        Test,
        TestSet,
        Call,
        TailCall,
        Return,
        ForLoop,
        ForPrep,
        TForLoop,
        SetList,
        Close,
        Closure,
        Vararg,
    ]
};

const OLD_52: [Old; 40] = {
    use Old::*;
    [
        Move,
        LoadK,
        LoadKx,
        LoadBool,
        LoadNil,
        GetUpval,
        GetTabUp,
        GetTable,
        SetTabUp,
        SetUpval,
        SetTable,
        NewTable,
        SelfOp,
        Binary(Operator::Add),
        Binary(Operator::Subtract),
        Binary(Operator::Multiply),
        Binary(Operator::Divide),
        Binary(Operator::Modulo),
        Binary(Operator::Power),
        Unary(UnaryOperator::Minus),
        Unary(UnaryOperator::Not),
        Unary(UnaryOperator::Length),
        Concat,
        Jmp,
        Eq,
        Lt,
        Le,
        Test,
        TestSet,
        Call,
        TailCall,
        Return,
        ForLoop,
        ForPrep,
        TForCall,
        TForLoop,
        SetList,
        Closure,
        Vararg,
        ExtraArg,
    ]
};

const OLD_53: [Old; 47] = {
    use Old::*;
    [
        Move,
        LoadK,
        LoadKx,
        LoadBool,
        LoadNil,
        GetUpval,
        GetTabUp,
        GetTable,
        SetTabUp,
        SetUpval,
        SetTable,
        NewTable,
        SelfOp,
        Binary(Operator::Add),
        Binary(Operator::Subtract),
        Binary(Operator::Multiply),
        Binary(Operator::Modulo),
        Binary(Operator::Power),
        Binary(Operator::Divide),
        Binary(Operator::FloorDivide),
        Binary(Operator::BitAnd),
        Binary(Operator::BitOr),
        Binary(Operator::BitXor),
        Binary(Operator::ShiftLeft),
        Binary(Operator::ShiftRight),
        Unary(UnaryOperator::Minus),
        Unary(UnaryOperator::BitNot),
        Unary(UnaryOperator::Not),
        Unary(UnaryOperator::Length),
        Concat,
        Jmp,
        Eq,
        Lt,
        Le,
        Test,
        TestSet,
        Call,
        TailCall,
        Return,
        ForLoop,
        ForPrep,
        TForCall,
        TForLoop,
        SetList,
        Closure,
        Vararg,
        ExtraArg,
    ]
};

fn read_old(version: Version, code: &[u32], pc: usize) -> Result<Op> {
    let word = code[pc];
    let number = (word & 0x3F) as usize;
    let name = match version {
        Version::V51 => OLD_51.get(number),
        Version::V52 => OLD_52.get(number),
        _ => OLD_53.get(number),
    };
    let Some(&name) = name else { bail!("the instruction {number} is unknown") };
    let to = (word >> 6) as u8;
    let (b, c) = (word >> 23, word >> 14 & 0x1FF);
    let bx = word >> 14;
    let jump = || target(pc, i64::from(bx) - 131_071, code.len());
    let operand = |v: u32| if v & 0x100 != 0 { Operand::Constant(v & 0xFF) } else { Operand::Register(v as u8) };
    let extra = || code.get(pc + 1).map_or(0, |w| w >> 6);
    let compare = |operator| Op::Compare { operator, left: operand(b), right: operand(c), when: to != 0 };
    Ok(match name {
        Old::Move => Op::Move { to, from: b as u8 },
        Old::LoadK => Op::Load { to, value: Operand::Constant(bx) },
        Old::LoadKx => Op::Load { to, value: Operand::Constant(extra()) },
        Old::LoadBool => Op::Boolean { to, value: b != 0, skips: c != 0 },
        Old::LoadNil if version == Version::V51 => Op::Nil { to, last: b as u8 },
        Old::LoadNil => Op::Nil { to, last: to.saturating_add(b as u8) },
        Old::GetUpval => Op::GetUpvalue { to, index: b as u8 },
        Old::SetUpval => Op::SetUpvalue { index: b as u8, from: to },
        Old::GetGlobal => Op::GetGlobal { to, name: bx },
        Old::SetGlobal => Op::SetGlobal { name: bx, from: to },
        Old::GetTabUp => Op::GetUpTable { to, table: b as u8, key: operand(c) },
        Old::SetTabUp => Op::SetUpTable { table: to, key: operand(b), value: operand(c) },
        Old::GetTable => Op::GetTable { to, table: b as u8, key: operand(c) },
        Old::SetTable => Op::SetTable { table: to, key: operand(b), value: operand(c) },
        // The number is rounded up, and has three bits and an exponent.
        Old::NewTable => Op::NewTable { to, fields: if c < 8 { c } else { ((c & 7) + 8) << ((c >> 3) - 1).min(27) } },
        Old::SelfOp => Op::Method { to, object: b as u8, name: operand(c) },
        Old::Binary(operator) => Op::Binary { to, operator, left: operand(b), right: operand(c) },
        Old::Unary(operator) => Op::Unary { to, operator, from: b as u8 },
        Old::Concat => Op::Concat { to, first: b as u8, last: c as u8 },
        Old::Jmp => {
            let target = jump()?;
            if version == Version::V51 && pc > 0 && code[pc - 1] & 0x3F == iterator_call(version) {
                return Ok(Op::IterateLoop { target });
            }
            // Generic loops of these versions begin with an ordinary jump to the call of the iterator.
            match code.get(target as usize) {
                Some(w) if target as usize > pc && w & 0x3F == iterator_call(version) && iterates(code, pc, target as usize) => {
                    Op::IteratePrepare { base: (w >> 6) as u8, target }
                }
                _ => Op::Jump { target },
            }
        }
        Old::Eq => compare(Operator::Equal),
        Old::Lt => compare(Operator::Less),
        Old::Le => compare(Operator::LessEqual),
        Old::Test => Op::Test { from: to, when: c != 0 },
        Old::TestSet => Op::TestSet { to, from: b as u8, when: c != 0 },
        Old::Call => Op::Call { function: to, arguments: count(b), results: count(c) },
        Old::TailCall => Op::Call { function: to, arguments: count(b), results: None },
        Old::Return => Op::Return { first: to, count: count(b) },
        Old::ForLoop => Op::ForLoop { base: to, target: jump()? },
        Old::ForPrep => Op::ForPrepare { base: to, target: jump()? },
        Old::TForCall => Op::IterateCall { base: to, count: c as u8 },
        Old::TForLoop if version == Version::V51 => Op::IterateCall { base: to, count: c as u8 },
        Old::TForLoop => Op::IterateLoop { target: jump()? },
        Old::SetList => {
            let block = match (c, version) {
                (0, Version::V51) => code.get(pc + 1).copied().unwrap_or_default(),
                (0, _) => extra(),
                _ => c,
            };
            Op::SetList { table: to, count: if b == 0 { None } else { Some(b as u8) }, start: block.saturating_sub(1).saturating_mul(50) }
        }
        Old::Close => Op::Close,
        Old::Closure => Op::Closure { to, index: bx },
        Old::Vararg => Op::Vararg { to, count: count(b) },
        Old::ExtraArg => Op::Nothing,
    })
}

fn iterator_call(version: Version) -> u32 {
    match version {
        Version::V51 => 33,
        Version::V52 => 34,
        _ => 41,
    }
}

/// Whether the loop with the call of the iterator at `call` begins after the jump `pc`. A jump to the same place from inside the
/// loop goes to the end of its body.
fn iterates(code: &[u32], pc: usize, call: usize) -> bool {
    let Some(back) = code.get(call + 1) else { return false };
    call as i64 + 2 + i64::from(back >> 14) - 131_071 == pc as i64 + 1
}
