//! Decodes the instructions of ARM64 processors which compilers use for C++ code.

use super::blocks::Registers;

/// 0 to 30 are the general registers, [`SP`] is the stack pointer, [`ZR`] is always zero and [`V0`] is the first of the
/// registers for floating point numbers and vectors.
pub type Reg = u8;

pub const SP: Reg = 31;
pub const ZR: Reg = 32;
pub const V0: Reg = 64;
pub const REGISTER_COUNT: usize = 96;

#[derive(Clone, Copy, Debug)]
pub struct Instruction {
    pub address: u64,
    pub op: Op,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shift {
    Left,
    Right,
    /// With the sign
    SignedRight,
    Rotate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operand {
    Register(Reg),
    Shifted(Reg, Shift, u8),
    /// The lowest bytes of a register: their count, whether they have a sign, and how far the result is shifted to the left
    Extended(Reg, u8, bool, u8),
    Number(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alu {
    Add,
    Subtract,
    And,
    /// And with the complement
    Clear,
    Or,
    OrNot,
    Xor,
    XorNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Equal,
    NotEqual,
    CarrySet,
    CarryClear,
    Negative,
    Positive,
    Overflow,
    NoOverflow,
    /// Unsigned
    Higher,
    LowerOrSame,
    GreaterOrEqual,
    Less,
    Greater,
    LessOrEqual,
    Always,
}

impl Condition {
    fn new(number: u32) -> Self {
        use Condition::*;
        const ALL: [Condition; 16] = [
            Equal,
            NotEqual,
            CarrySet,
            CarryClear,
            Negative,
            Positive,
            Overflow,
            NoOverflow,
            Higher,
            LowerOrSame,
            GreaterOrEqual,
            Less,
            Greater,
            LessOrEqual,
            Always,
            Always,
        ];
        ALL[(number & 15) as usize]
    }

    /// The condition which is true if this one is false.
    pub fn opposite(self) -> Self {
        use Condition::*;
        match self {
            Equal => NotEqual,
            NotEqual => Equal,
            CarrySet => CarryClear,
            CarryClear => CarrySet,
            Negative => Positive,
            Positive => Negative,
            Overflow => NoOverflow,
            NoOverflow => Overflow,
            Higher => LowerOrSame,
            LowerOrSame => Higher,
            GreaterOrEqual => Less,
            Less => GreaterOrEqual,
            Greater => LessOrEqual,
            LessOrEqual => Greater,
            Always => Always,
        }
    }
}

/// What a selection does with the second value
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
    Same,
    Increment,
    Invert,
    Negate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Offset(i64),
    /// The register is changed before the access.
    Before(i64),
    /// The register is changed after the access.
    After(i64),
    Index(Operand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fp1 {
    Move,
    Absolute,
    Negate,
    Root,
    /// Between `float` and `double`. The size of the result is the other one.
    Convert,
    RoundEven,
    Ceiling,
    Floor,
    Truncate,
    RoundAway,
    FromSigned,
    FromUnsigned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fp2 {
    Multiply,
    Divide,
    Add,
    Subtract,
    Maximum,
    Minimum,
    NegativeMultiply,
    /// The absolute value of the difference
    Distance,
}

/// A flag in the number of lanes which means lanes with 64 bits. Others have 32 bits.
pub const LONG: u8 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorOp {
    Constant(u64),
    /// Copies a general register into all lanes.
    Fill,
    /// Copies a lane into all lanes.
    FillLane(u8),
    /// Copies a lane of `n` (the second number) into a lane of `d` (the first number).
    InsertLane(u8, u8),
    Insert(u8),
    /// A lane into a general register
    Extract(u8),
    /// The same for lanes with 64 bits
    InsertLane64(u8, u8),
    Extract64(u8),
    /// The same lane with 64 bits of two registers
    Zip64(u8),
    Add,
    Subtract,
    Multiply,
    Divide,
    Distance,
    Maximum,
    Minimum,
    MultiplyAdd,
    MultiplySubtract,
    AddPairs,
    Negate,
    Absolute,
    Root,
    FromSigned,
    FromUnsigned,
    ToSigned,
    /// Lanes of two registers, starting at a lane of the first one
    Join(u8),
    ZipLow,
    ZipHigh,
    TakeEven,
    TakeOdd,
    TransposeEven,
    TransposeOdd,
    /// Comparisons set all bits of a lane. The flag means a comparison with zero.
    Equal(bool),
    GreaterOrEqual(bool),
    Greater(bool),
    LessOrEqual,
    Less,
    IntEqual(bool),
    IntGreaterOrEqual(bool),
    IntGreater(bool),
    /// Selects bits of `n` and `m` with the mask in `d`.
    Choose,
    /// Inserts bits of `n` where the mask in `m` is set.
    InsertIf,
    InsertUnless,
    And,
    Clear,
    Or,
    IntAdd,
    IntSubtract,
    IntMultiply,
    IntMaximum,
    IntMinimum,
    ReversePairs,
    /// A general register into a lane with 64 bits
    Insert64(u8),
    /// The lower or upper half of each lane with 64 bits
    Narrow,
    NarrowHigh,
    /// Lanes with 32 bits as numbers with 64 bits. The flag means numbers with a sign.
    Widen(bool),
    ToDouble,
    ToSingle,
    ToUnsigned,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Nop,
    /// An instruction which cannot be read, and the registers whose values it may change
    Unknown(Registers),
    Alu {
        op: Alu,
        wide: bool,
        flags: bool,
        d: Reg,
        n: Reg,
        m: Operand,
    },
    /// A constant
    Set {
        d: Reg,
        value: i64,
    },
    /// Replaces 16 bits. The value is already at its place.
    SetPart {
        wide: bool,
        d: Reg,
        value: i64,
        shift: u8,
    },
    Address {
        d: Reg,
        value: u64,
    },
    /// Copies bits with or without a sign: those from `low` with this count, to the place `to`.
    Bits {
        wide: bool,
        signed: bool,
        d: Reg,
        n: Reg,
        low: u8,
        count: u8,
        to: u8,
    },
    /// Copies bits into a register whose other bits stay as they are.
    InsertBits {
        wide: bool,
        d: Reg,
        n: Reg,
        low: u8,
        count: u8,
        to: u8,
    },
    /// The bits of two registers after each other, from the lowest ones of `m`
    Join {
        wide: bool,
        d: Reg,
        n: Reg,
        m: Reg,
        low: u8,
    },
    Select {
        kind: Select,
        wide: bool,
        d: Reg,
        n: Reg,
        m: Reg,
        condition: Condition,
    },
    Divide {
        wide: bool,
        signed: bool,
        d: Reg,
        n: Reg,
        m: Reg,
    },
    Shift {
        kind: Shift,
        wide: bool,
        d: Reg,
        n: Reg,
        m: Reg,
    },
    /// `a + n * m` or `a - n * m`. The factors can be smaller than the result.
    MultiplyAdd {
        wide: bool,
        subtract: bool,
        widen: Option<bool>,
        d: Reg,
        n: Reg,
        m: Reg,
        a: Reg,
    },
    /// The upper half of a product
    MultiplyHigh {
        signed: bool,
        d: Reg,
        n: Reg,
        m: Reg,
    },
    /// The second register is `ZR` if there is only one. `signed` has whether the result has 64 bits.
    Load {
        size: u8,
        signed: Option<bool>,
        d: Reg,
        second: Option<Reg>,
        base: Reg,
        place: Place,
    },
    Store {
        size: u8,
        d: Reg,
        second: Option<Reg>,
        base: Reg,
        place: Place,
    },
    /// Loads one lane, or all with the same value.
    LoadLane {
        size: u8,
        d: Reg,
        base: Reg,
        lane: Option<u8>,
        lanes: u8,
    },
    StoreLane {
        size: u8,
        d: Reg,
        base: Reg,
        lane: u8,
    },
    Branch(u64),
    BranchIf(Condition, u64),
    BranchZero {
        wide: bool,
        d: Reg,
        is_zero: bool,
        target: u64,
    },
    BranchBit {
        d: Reg,
        bit: u8,
        is_set: bool,
        target: u64,
    },
    BranchTo(Reg),
    Call(u64),
    CallTo(Reg),
    Return,
    /// Compares if a condition is true and sets the flags otherwise.
    CompareIf {
        wide: bool,
        negative: bool,
        n: Reg,
        m: Operand,
        flags: u8,
        condition: Condition,
    },
    FpCompareIf {
        double: bool,
        n: Reg,
        m: Reg,
        flags: u8,
        condition: Condition,
    },
    ThreadPointer(Reg),
    /// The bits of a general register
    ToFp {
        wide: bool,
        d: Reg,
        n: Reg,
    },
    FromFp {
        wide: bool,
        d: Reg,
        n: Reg,
    },
    /// Whether the integer has a sign, and by how many bits it is divided
    IntToFp {
        wide: bool,
        signed: bool,
        double: bool,
        d: Reg,
        n: Reg,
        fraction: u8,
    },
    /// Rounds in the given way first.
    FpToInt {
        wide: bool,
        signed: bool,
        double: bool,
        round: Option<Fp1>,
        d: Reg,
        n: Reg,
    },
    Fp1 {
        op: Fp1,
        double: bool,
        d: Reg,
        n: Reg,
    },
    Fp2 {
        op: Fp2,
        double: bool,
        d: Reg,
        n: Reg,
        m: Reg,
    },
    /// `a + n * m`, where the product and `a` can be negative
    Fp3 {
        double: bool,
        negative_product: bool,
        negative_sum: bool,
        d: Reg,
        n: Reg,
        m: Reg,
        a: Reg,
    },
    FpCompare {
        double: bool,
        n: Reg,
        m: Option<Reg>,
    },
    FpSelect {
        double: bool,
        d: Reg,
        n: Reg,
        m: Reg,
        condition: Condition,
    },
    FpSet {
        double: bool,
        d: Reg,
        value: f64,
    },
    FpZero(Reg),
    VectorMove {
        d: Reg,
        n: Reg,
    },
    /// The lane of `m` for all lanes, if only one is used
    Vector {
        op: VectorOp,
        lanes: u8,
        d: Reg,
        n: Reg,
        m: Reg,
        lane: Option<u8>,
    },
}

pub fn decode_all(code: &[u8], address: u64) -> Vec<Instruction> {
    let words = code.as_chunks::<4>().0;
    words
        .iter()
        .enumerate()
        .map(|(index, bytes)| {
            let address = address + index as u64 * 4;
            Instruction { address, op: decode(u32::from_le_bytes(*bytes), address) }
        })
        .collect()
}

/// Decodes one instruction. Those which are not known become [`Op::Unknown`], which is no error.
pub fn decode(word: u32, address: u64) -> Op {
    let w = Word(word);
    let result = match w.bits(25, 4) {
        0b1000 | 0b1001 => w.immediate(address),
        0b1010 | 0b1011 => w.branch(address),
        0b0100 | 0b0110 | 0b1100 | 0b1110 => w.memory(),
        0b0101 | 0b1101 => w.registers(),
        0b0111 | 0b1111 => w.floating(),
        _ => None,
    };
    result.unwrap_or_else(|| Op::Unknown(w.changed()))
}

#[derive(Clone, Copy)]
struct Word(u32);

fn signed(value: u32, bits: u32) -> i64 {
    i64::from((value << (32 - bits)) as i32 >> (32 - bits))
}

impl Word {
    fn bits(self, low: u32, count: u32) -> u32 {
        self.0 >> low & ((1 << count) - 1)
    }

    fn bit(self, number: u32) -> bool {
        self.0 >> number & 1 != 0
    }

    fn is(self, mask: u32, value: u32) -> bool {
        self.0 & mask == value
    }

    /// The registers which an instruction may change, without knowing the instruction.
    /// Too many of them only cost readable code, but a missing one leads to wrong code.
    fn changed(self) -> Registers {
        let general = |low: u32| 1 << self.r(low);
        let vector = |low: u32| 1 << self.v(low);
        match self.bits(25, 4) {
            0b1000 | 0b1001 | 0b0101 | 0b1101 => general(0),
            // Only `mrs` and `sysl` have a result.
            0b1010 | 0b1011 if self.is(0xffe0_0000, 0xd520_0000) => general(0),
            // Several vectors
            0b0110 | 0b1110 if self.is(0xbe00_0000, 0x0c00_0000) => {
                let vectors = (0..4).map(|i| 1 << (V0 + (self.bits(0, 5) as Reg + i) % 32)).fold(0, |a, b: Registers| a | b);
                let base = if self.bit(23) { 1 << self.sp(5) } else { 0 };
                if self.bit(22) { vectors | base } else { base }
            }
            0b0110 | 0b1110 => vector(0) | vector(10),
            0b0100 | 0b1100 => general(0) | general(10) | general(16),
            0b0111 | 0b1111 => {
                let is_move = self.is(0xbfe0_ec00, 0x0e00_2c00);
                let is_conversion = self.is(0x5f20_fc00, 0x1e20_0000) || self.is(0x5f20_0000, 0x1e00_0000);
                vector(0) | if is_move || is_conversion { general(0) } else { 0 }
            }
            _ => 0,
        }
    }

    /// A register where 31 is always zero
    fn r(self, low: u32) -> Reg {
        match self.bits(low, 5) as Reg {
            31 => ZR,
            other => other,
        }
    }

    /// A register where 31 is the stack pointer
    fn sp(self, low: u32) -> Reg {
        self.bits(low, 5) as Reg
    }

    fn v(self, low: u32) -> Reg {
        V0 + self.bits(low, 5) as Reg
    }

    fn immediate(self, address: u64) -> Option<Op> {
        let wide = self.bit(31);
        if self.is(0x7fa0_0000, 0x1380_0000) {
            let low = self.bits(10, 6) as u8;
            let is_valid = self.bit(22) == wide && (wide || low < 32);
            return is_valid.then(|| Op::Join { wide, d: self.r(0), n: self.r(5), m: self.r(16), low });
        }
        let kind = self.bits(29, 2);
        match self.bits(23, 3) {
            0 | 1 => {
                let number = signed(self.bits(5, 19) << 2 | kind, 21);
                let value = if wide { (address & !0xfff).wrapping_add_signed(number << 12) } else { address.wrapping_add_signed(number) };
                Some(Op::Address { d: self.r(0), value })
            }
            2 => {
                let flags = self.bit(29);
                let value = i64::from(self.bits(10, 12)) << if self.bit(22) { 12 } else { 0 };
                let op = if self.bit(30) { Alu::Subtract } else { Alu::Add };
                let d = if flags { self.r(0) } else { self.sp(0) };
                Some(Op::Alu { op, wide, flags, d, n: self.sp(5), m: Operand::Number(value) })
            }
            4 => {
                let mask = bit_mask(self.bits(22, 1), self.bits(10, 6), self.bits(16, 6), wide)?;
                let flags = kind == 3;
                let op = [Alu::And, Alu::Or, Alu::Xor, Alu::And][kind as usize];
                let d = if flags { self.r(0) } else { self.sp(0) };
                Some(Op::Alu { op, wide, flags, d, n: self.r(5), m: Operand::Number(mask as i64) })
            }
            5 => {
                let shift = self.bits(21, 2) as u8 * 16;
                if !wide && shift > 16 {
                    return None;
                }
                let value = u64::from(self.bits(5, 16)) << shift;
                let d = self.r(0);
                match kind {
                    0 => Some(Op::Set { d, value: if wide { !value as i64 } else { i64::from(!value as u32) } }),
                    2 => Some(Op::Set { d, value: value as i64 }),
                    3 => Some(Op::SetPart { wide, d, value: value as i64, shift }),
                    _ => None,
                }
            }
            6 => {
                let (rotate, last) = (self.bits(16, 6) as u8, self.bits(10, 6) as u8);
                let size = if wide { 64 } else { 32 };
                if self.bit(22) != wide || rotate >= size || last >= size {
                    return None;
                }
                // The bits are moved to the right or from the start to the left.
                let (low, count, to) = if last >= rotate { (rotate, last - rotate + 1, 0) } else { (0, last + 1, size - rotate) };
                let (d, n) = (self.r(0), self.r(5));
                match kind {
                    0 | 2 => Some(Op::Bits { wide, signed: kind == 0, d, n, low, count, to }),
                    1 => Some(Op::InsertBits { wide, d, n, low, count, to }),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn branch(self, address: u64) -> Option<Op> {
        let target = |low, count| address.wrapping_add_signed(signed(self.bits(low, count), count) * 4);
        if self.is(0xffff_ffe0, 0xd53b_d040) {
            return Some(Op::ThreadPointer(self.r(0)));
        }
        if self.is(0x7c00_0000, 0x1400_0000) {
            let target = target(0, 26);
            return Some(if self.bit(31) { Op::Call(target) } else { Op::Branch(target) });
        }
        if self.is(0xff00_0010, 0x5400_0000) {
            let target = target(5, 19);
            return Some(match Condition::new(self.0) {
                Condition::Always => Op::Branch(target),
                condition => Op::BranchIf(condition, target),
            });
        }
        if self.is(0x7e00_0000, 0x3400_0000) {
            return Some(Op::BranchZero { wide: self.bit(31), d: self.r(0), is_zero: !self.bit(24), target: target(5, 19) });
        }
        if self.is(0x7e00_0000, 0x3600_0000) {
            let bit = (self.bits(31, 1) << 5 | self.bits(19, 5)) as u8;
            return Some(Op::BranchBit { d: self.r(0), bit, is_set: self.bit(24), target: target(5, 14) });
        }
        match self.0 & 0xffff_fc1f {
            0xd61f_0000 => return Some(Op::BranchTo(self.sp(5))),
            0xd63f_0000 => return Some(Op::CallTo(self.sp(5))),
            0xd65f_0000 => return Some(Op::Return),
            _ => {}
        }
        // Hints and barriers
        (self.is(0xffff_f01f, 0xd503_201f) || self.is(0xffff_f01f, 0xd503_301f)).then_some(Op::Nop)
    }

    fn registers(self) -> Option<Op> {
        let wide = self.bit(31);
        let (d, n, m) = (self.r(0), self.r(5), self.r(16));
        let amount = self.bits(10, 6) as u8;
        let shifted = |kind| match (kind, amount) {
            (_, 0) => Operand::Register(m),
            (0, _) => Operand::Shifted(m, Shift::Left, amount),
            (1, _) => Operand::Shifted(m, Shift::Right, amount),
            (2, _) => Operand::Shifted(m, Shift::SignedRight, amount),
            _ => Operand::Shifted(m, Shift::Rotate, amount),
        };
        if self.is(0x1f00_0000, 0x0a00_0000) {
            if !wide && amount >= 32 {
                return None;
            }
            let kind = self.bits(29, 2);
            let op = match (kind, self.bit(21)) {
                (0 | 3, false) => Alu::And,
                (0 | 3, true) => Alu::Clear,
                (1, false) => Alu::Or,
                (1, true) => Alu::OrNot,
                (_, false) => Alu::Xor,
                (_, true) => Alu::XorNot,
            };
            return Some(Op::Alu { op, wide, flags: kind == 3, d, n, m: shifted(self.bits(22, 2)) });
        }
        let sum = if self.bit(30) { Alu::Subtract } else { Alu::Add };
        let flags = self.bit(29);
        if self.is(0x1f20_0000, 0x0b00_0000) {
            let kind = self.bits(22, 2);
            if kind == 3 || !wide && amount >= 32 {
                return None;
            }
            return Some(Op::Alu { op: sum, wide, flags, d, n, m: shifted(kind) });
        }
        if self.is(0x1fe0_0000, 0x0b20_0000) {
            let shift = self.bits(10, 3) as u8;
            if shift > 4 {
                return None;
            }
            let d = if flags { d } else { self.sp(0) };
            return Some(Op::Alu { op: sum, wide, flags, d, n: self.sp(5), m: self.extended(shift) });
        }
        if self.is(0x3fe0_0410, 0x3a40_0000) {
            let m = if self.bit(11) { Operand::Number(i64::from(self.bits(16, 5))) } else { Operand::Register(m) };
            return Some(Op::CompareIf {
                wide,
                negative: !self.bit(30),
                n,
                m,
                flags: self.bits(0, 4) as u8,
                condition: Condition::new(self.bits(12, 4)),
            });
        }
        if self.is(0x3fe0_0000, 0x1a80_0000) {
            let kind = match (self.bit(30), self.bits(10, 2)) {
                (false, 0) => Select::Same,
                (false, 1) => Select::Increment,
                (true, 0) => Select::Invert,
                (true, 1) => Select::Negate,
                _ => return None,
            };
            return Some(Op::Select { kind, wide, d, n, m, condition: Condition::new(self.bits(12, 4)) });
        }
        if self.is(0x7fe0_0000, 0x1ac0_0000) {
            return match amount {
                2 | 3 => Some(Op::Divide { wide, signed: amount == 3, d, n, m }),
                8 => Some(Op::Shift { kind: Shift::Left, wide, d, n, m }),
                9 => Some(Op::Shift { kind: Shift::Right, wide, d, n, m }),
                10 => Some(Op::Shift { kind: Shift::SignedRight, wide, d, n, m }),
                11 => Some(Op::Shift { kind: Shift::Rotate, wide, d, n, m }),
                _ => None,
            };
        }
        if self.is(0x7f00_0000, 0x1b00_0000) {
            let a = self.r(10);
            let subtract = self.bit(15);
            return match self.bits(21, 3) {
                0 => Some(Op::MultiplyAdd { wide, subtract, widen: None, d, n, m, a }),
                1 | 5 if wide => Some(Op::MultiplyAdd { wide, subtract, widen: Some(!self.bit(23)), d, n, m, a }),
                2 | 6 if wide && !subtract => Some(Op::MultiplyHigh { signed: !self.bit(23), d, n, m }),
                _ => None,
            };
        }
        None
    }

    fn extended(self, shift: u8) -> Operand {
        let kind = self.bits(13, 3);
        Operand::Extended(self.r(16), 1 << (kind & 3), kind & 4 != 0, shift)
    }

    fn memory(self) -> Option<Op> {
        // One lane of a vector
        let upper = self.bits(30, 1) as u8;
        let lane = match self.0 & 0xbfbf_fc00 {
            0x0d00_8000 | 0x0d00_9000 => Some((4, Some(upper * 2 + self.bits(12, 1) as u8))),
            0x0d00_8400 => Some((8, Some(upper))),
            0x0d00_c800 if self.bit(22) => Some((4, None)),
            _ => None,
        };
        if let Some((size, lane)) = lane {
            let (d, base) = (self.v(0), self.sp(5));
            return match lane {
                Some(lane) if !self.bit(22) => Some(Op::StoreLane { size, d, base, lane }),
                lane => Some(Op::LoadLane { size, d, base, lane, lanes: if upper != 0 { 4 } else { 2 } }),
            };
        }
        if self.is(0x3a00_0000, 0x2800_0000) {
            return self.pair();
        }
        let is_fp = self.bit(26);
        let kind = self.bits(22, 2);
        let mut size = 1u8 << self.bits(30, 2);
        let is_load = if is_fp { kind & 1 != 0 } else { kind != 0 };
        let mut sign = None;
        if is_fp {
            if kind >= 2 {
                size = 16;
            }
        } else if kind >= 2 {
            if size == 8 || kind == 3 && size == 4 {
                // Loads into the cache have no result.
                return (size == 8).then_some(Op::Nop);
            }
            sign = Some(kind == 2);
        }
        let place = if self.is(0x3b00_0000, 0x3900_0000) {
            Place::Offset(i64::from(self.bits(10, 12)) * i64::from(size))
        } else if self.is(0x3b20_0000, 0x3800_0000) {
            let number = signed(self.bits(12, 9), 9);
            match self.bits(10, 2) {
                0 => Place::Offset(number),
                1 => Place::After(number),
                3 => Place::Before(number),
                _ => return None,
            }
        } else if self.is(0x3b20_0c00, 0x3820_0800) && self.bit(14) {
            Place::Index(self.extended(if self.bit(12) { size.trailing_zeros() as u8 } else { 0 }))
        } else {
            return None;
        };
        let d = if is_fp { self.v(0) } else { self.r(0) };
        let base = self.sp(5);
        if matches!(place, Place::Before(_) | Place::After(_)) && base == d {
            return None;
        }
        Some(if is_load {
            Op::Load { size, signed: sign, d, second: None, base, place }
        } else {
            Op::Store { size, d, second: None, base, place }
        })
    }

    fn pair(self) -> Option<Op> {
        let (kind, is_fp, is_load) = (self.bits(30, 2), self.bit(26), self.bit(22));
        let (size, sign) = match (is_fp, kind) {
            (true, 0..=2) => (4u8 << kind, None),
            (false, 0) => (4, None),
            (false, 1) if is_load => (4, Some(true)),
            (false, 2) => (8, None),
            _ => return None,
        };
        let number = signed(self.bits(15, 7), 7) * i64::from(size);
        let place = match self.bits(23, 2) {
            1 => Place::After(number),
            3 => Place::Before(number),
            _ => Place::Offset(number),
        };
        let base = self.sp(5);
        let (d, second) = if is_fp { (self.v(0), self.v(10)) } else { (self.r(0), self.r(10)) };
        let is_changed = !matches!(place, Place::Offset(_)) && (base == d || base == second);
        if is_load && (d == second || is_changed) {
            return None;
        }
        Some(if is_load {
            Op::Load { size, signed: sign, d, second: Some(second), base, place }
        } else {
            Op::Store { size, d, second: Some(second), base, place }
        })
    }

    fn vector(self) -> Option<Op> {
        use VectorOp::*;
        let lanes = if self.bit(30) { 4 } else { 2 };
        let place = self.bits(16, 5);
        let (d, n, m) = (self.v(0), self.v(5), self.v(16));
        let make = |op, lanes| Some(Op::Vector { op, lanes, d, n, m, lane: None });
        if self.is(0x9ff8_0400, 0x0f00_0400) {
            return make(Constant(self.vector_constant()?), lanes);
        }
        let word = (place & 7 == 4).then_some((place >> 3) as u8);
        let long = (place & 15 == 8).then_some((place >> 4) as u8);
        if let Some(lane) = word {
            if self.is(0xffe0_8400, 0x6e00_0400) {
                return make(InsertLane(lane, self.bits(13, 2) as u8), 4);
            }
            if self.is(0xffe0_fc00, 0x4e00_1c00) {
                return Some(Op::Vector { op: Insert(lane), lanes, d, n: self.r(5), m, lane: None });
            }
            if self.is(0xbfe0_fc00, 0x0e00_0400) {
                return make(FillLane(lane), lanes);
            }
            if self.is(0xffe0_fc00, 0x5e00_0400) {
                return make(FillLane(lane), 1);
            }
            if self.is(0xbfe0_fc00, 0x0e00_0c00) {
                return Some(Op::Vector { op: Fill, lanes, d, n: self.r(5), m, lane: None });
            }
            if self.is(0xffe0_fc00, 0x0e00_3c00) {
                return Some(Op::Vector { op: Extract(lane), lanes, d: self.r(0), n, m, lane: None });
            }
        }
        if let Some(lane) = long {
            if self.is(0xffe0_fc00, 0x4e00_0400) {
                return make(FillLane(lane), 2 | LONG);
            }
            if self.is(0xffe0_fc00, 0x5e00_0400) {
                return make(FillLane(lane), 1 | LONG);
            }
            if self.is(0xffe0_fc00, 0x4e00_0c00) {
                return Some(Op::Vector { op: Fill, lanes: 2 | LONG, d, n: self.r(5), m, lane: None });
            }
            if self.is(0xffe0_fc00, 0x4e00_1c00) {
                return Some(Op::Vector { op: Insert64(lane), lanes, d, n: self.r(5), m, lane: None });
            }
            if self.is(0xffe0_bc00, 0x6e00_0400) {
                return make(InsertLane64(lane, self.bits(14, 1) as u8), 4);
            }
            if self.is(0xffe0_fc00, 0x4e00_3c00) {
                return Some(Op::Vector { op: Extract64(lane), lanes, d: self.r(0), n, m, lane: None });
            }
        }
        if matches!(self.0 & 0xffe0_fc00, 0x4ec0_3800 | 0x4ec0_1800 | 0x4ec0_2800 | 0x4ec0_7800 | 0x4ec0_5800 | 0x4ec0_6800) {
            return make(Zip64(self.bits(14, 1) as u8), 4);
        }
        // Two numbers with 64 bits
        let long = match self.0 & 0xffe0_fc00 {
            0x4e60_d400 => Some(Add),
            0x4ee0_d400 => Some(Subtract),
            0x6e60_dc00 => Some(Multiply),
            0x6e60_fc00 => Some(Divide),
            0x6ee0_d400 => Some(Distance),
            0x4e60_f400 | 0x4e60_c400 => Some(Maximum),
            0x4ee0_f400 | 0x4ee0_c400 => Some(Minimum),
            0x4e60_cc00 => Some(MultiplyAdd),
            0x4ee0_cc00 => Some(MultiplySubtract),
            0x6e60_d400 => Some(AddPairs),
            0x4e60_e400 => Some(Equal(false)),
            0x6e60_e400 => Some(GreaterOrEqual(false)),
            0x6ee0_e400 => Some(Greater(false)),
            0x4ee0_8400 => Some(IntAdd),
            0x6ee0_8400 => Some(IntSubtract),
            _ => match self.0 & 0xffff_fc00 {
                0x6ee0_f800 => Some(Negate),
                0x4ee0_f800 => Some(Absolute),
                0x6ee1_f800 => Some(Root),
                0x4e61_d800 => Some(FromSigned),
                0x6e61_d800 => Some(FromUnsigned),
                0x4ee1_b800 => Some(ToSigned),
                0x6ee1_b800 => Some(ToUnsigned),
                0x4ee0_d800 => Some(Equal(true)),
                0x6ee0_c800 => Some(GreaterOrEqual(true)),
                0x4ee0_c800 => Some(Greater(true)),
                0x6ee0_d800 => Some(LessOrEqual),
                0x4ee0_e800 => Some(Less),
                // From two lanes with 32 bits, or to them
                0x0ea1_2800 => Some(Narrow),
                0x0f20_8400 => Some(NarrowHigh),
                0x0f20_a400 => Some(Widen(true)),
                0x2f20_a400 => Some(Widen(false)),
                0x0e61_7800 => Some(ToDouble),
                0x0e61_6800 => Some(ToSingle),
                _ => None,
            },
        };
        if let Some(op) = long {
            return make(op, 2 | LONG);
        }
        let op = match self.0 & 0xbfe0_fc00 {
            0x0e20_d400 => Add,
            0x0ea0_d400 => Subtract,
            0x2e20_dc00 => Multiply,
            0x2e20_fc00 => Divide,
            0x2ea0_d400 => Distance,
            0x0e20_f400 | 0x0e20_c400 => Maximum,
            0x0ea0_f400 | 0x0ea0_c400 => Minimum,
            0x0e20_cc00 => MultiplyAdd,
            0x0ea0_cc00 => MultiplySubtract,
            0x2e20_d400 => AddPairs,
            0x0e80_3800 => ZipLow,
            0x0e80_7800 => ZipHigh,
            0x0e80_1800 => TakeEven,
            0x0e80_5800 => TakeOdd,
            0x0e80_2800 => TransposeEven,
            0x0e80_6800 => TransposeOdd,
            0x0e20_e400 => Equal(false),
            0x2e20_e400 => GreaterOrEqual(false),
            0x2ea0_e400 => Greater(false),
            0x2ea0_8c00 => IntEqual(false),
            0x0ea0_3c00 => IntGreaterOrEqual(false),
            0x0ea0_3400 => IntGreater(false),
            0x2e60_1c00 => Choose,
            0x2ea0_1c00 => InsertIf,
            0x2ee0_1c00 => InsertUnless,
            0x0e20_1c00 => And,
            0x0e60_1c00 => Clear,
            0x0ea0_1c00 => Or,
            0x0ea0_8400 => IntAdd,
            0x2ea0_8400 => IntSubtract,
            0x0ea0_9c00 => IntMultiply,
            0x0ea0_6400 => IntMaximum,
            0x0ea0_6c00 => IntMinimum,
            _ => match self.0 & 0xbfff_fc00 {
                0x2ea0_f800 => Negate,
                0x0ea0_f800 => Absolute,
                0x2ea1_f800 => Root,
                0x0e21_d800 => FromSigned,
                0x2e21_d800 => FromUnsigned,
                0x0ea1_b800 => ToSigned,
                0x2ea1_b800 => ToUnsigned,
                0x0ea0_0800 => ReversePairs,
                0x0ea0_d800 => Equal(true),
                0x2ea0_c800 => GreaterOrEqual(true),
                0x0ea0_c800 => Greater(true),
                0x2ea0_d800 => LessOrEqual,
                0x0ea0_e800 => Less,
                0x0ea0_9800 => IntEqual(true),
                0x2ea0_8800 => IntGreaterOrEqual(true),
                0x0ea0_8800 => IntGreater(true),
                _ => return self.vector_rest(lanes),
            },
        };
        make(op, lanes)
    }

    fn vector_rest(self, lanes: u8) -> Option<Op> {
        let (d, n, m) = (self.v(0), self.v(5), self.v(16));
        // All lanes with the same lane of the other register
        let long = match self.0 & 0xffe0_f400 {
            0x4fc0_9000 | 0x5fc0_9000 => Some(VectorOp::Multiply),
            0x4fc0_1000 | 0x5fc0_1000 => Some(VectorOp::MultiplyAdd),
            0x4fc0_5000 | 0x5fc0_5000 => Some(VectorOp::MultiplySubtract),
            _ => None,
        };
        if let Some(op) = long {
            let count = if self.bit(28) { 1 } else { 2 };
            return Some(Op::Vector { op, lanes: count | LONG, d, n, m, lane: Some(self.bits(11, 1) as u8) });
        }
        let op = match self.0 & 0x9fc0_f400 {
            0x0f80_9000 | 0x1f80_9000 => Some(VectorOp::Multiply),
            0x0f80_1000 | 0x1f80_1000 => Some(VectorOp::MultiplyAdd),
            0x0f80_5000 | 0x1f80_5000 => Some(VectorOp::MultiplySubtract),
            _ => None,
        };
        if let Some(op) = op {
            let is_single = self.is(0x5000_0000, 0x5000_0000);
            let lane = Some((self.bits(11, 1) << 1 | self.bits(21, 1)) as u8);
            return (!self.bit(29)).then_some(Op::Vector { op, lanes: if is_single { 1 } else { lanes }, d, n, m, lane });
        }
        if self.is(0xbfe0_8400, 0x2e00_0000) && self.bits(11, 2) == 0 {
            let start = self.bits(13, 2) as u8;
            let op = VectorOp::Join(start);
            return (lanes == 4 || start < 2).then_some(Op::Vector { op, lanes, d, n, m, lane: None });
        }
        let double = self.bit(22);
        match self.0 & 0xffff_fc00 {
            0x7e30_d800 => return Some(Op::Vector { op: VectorOp::AddPairs, lanes: 1, d, n, m, lane: None }),
            0x7e70_d800 => return Some(Op::Vector { op: VectorOp::AddPairs, lanes: 1 | LONG, d, n, m, lane: None }),
            0x5ea1_b800 => return Some(Op::Vector { op: VectorOp::ToSigned, lanes: 1, d, n, m, lane: None }),
            0x5e21_d800 | 0x5e61_d800 => return Some(Op::Fp1 { op: Fp1::FromSigned, double, d, n }),
            0x7e21_d800 | 0x7e61_d800 => return Some(Op::Fp1 { op: Fp1::FromUnsigned, double, d, n }),
            _ => {}
        }
        self.is(0xffa0_fc00, 0x7ea0_d400).then_some(Op::Fp2 { op: Fp2::Distance, double, d, n, m })
    }

    fn vector_constant(self) -> Option<u64> {
        let number = u64::from(self.bits(16, 3) << 5 | self.bits(5, 5));
        let is_inverted = self.bit(29);
        let kind = self.bits(12, 4);
        let word = match kind {
            0 | 2 | 4 | 6 => number << (kind * 4),
            8 | 10 => {
                let half = number << ((kind & 2) * 4);
                half | half << 16
            }
            12 => number << 8 | 0xff,
            13 => number << 16 | 0xffff,
            14 if !is_inverted => number * 0x0101_0101,
            14 => return Some((0..8).filter(|b| number >> b & 1 != 0).map(|b| 0xff << (b * 8)).sum()),
            15 if !is_inverted => u64::from((small_float(number as u32) as f32).to_bits()),
            _ => return None,
        };
        let word = if is_inverted { !word & 0xffff_ffff } else { word };
        Some(word << 32 | word)
    }

    fn floating(self) -> Option<Op> {
        let (d, n, m) = (self.v(0), self.v(5), self.v(16));
        if matches!(self.0 & 0xffff_ffe0, 0x2f00_e400 | 0x6f00_e400) {
            return Some(Op::FpZero(d));
        }
        if self.is(0xbfe0_fc00, 0x0ea0_1c00) && n == m {
            return Some(Op::VectorMove { d, n });
        }
        if let Some(op) = self.vector() {
            return Some(op);
        }
        let kind = self.bits(22, 2);
        if kind > 1 {
            return None;
        }
        let double = kind == 1;
        let wide = self.bit(31);
        if self.is(0x7f3e_0000, 0x1e02_0000) {
            let fraction = 64 - self.bits(10, 6) as u8;
            let is_valid = wide || fraction <= 32;
            return is_valid.then(|| Op::IntToFp { wide, signed: !self.bit(16), double, d, n: self.r(5), fraction });
        }
        if self.is(0x7f20_fc00, 0x1e20_0000) {
            let to_int = |signed, round| Some(Op::FpToInt { wide, signed, double, round, d: self.r(0), n });
            return match (self.bits(19, 2), self.bits(16, 3)) {
                (0, 2) => Some(Op::IntToFp { wide, signed: true, double, d, n: self.r(5), fraction: 0 }),
                (0, 3) => Some(Op::IntToFp { wide, signed: false, double, d, n: self.r(5), fraction: 0 }),
                (0, 6) if wide == double => Some(Op::FromFp { wide, d: self.r(0), n }),
                (0, 7) if wide == double => Some(Op::ToFp { wide, d, n: self.r(5) }),
                (3, 0) => to_int(true, None),
                (3, 1) => to_int(false, None),
                (2, 0) => to_int(true, Some(Fp1::Floor)),
                (1, 0) => to_int(true, Some(Fp1::Ceiling)),
                (0, 0) => to_int(true, Some(Fp1::RoundEven)),
                (0, 4) => to_int(true, Some(Fp1::RoundAway)),
                _ => None,
            };
        }
        if self.0 >> 24 == 0x1f {
            let (is_negative, subtract) = (self.bit(21), self.bit(15));
            // FMADD: a + n * m, FMSUB: a - n * m, FNMADD: -a - n * m, FNMSUB: -a + n * m
            return Some(Op::Fp3 { double, negative_product: is_negative != subtract, negative_sum: is_negative, d, n, m, a: self.v(10) });
        }
        if self.0 >> 24 != 0x1e || !self.bit(21) {
            return None;
        }
        let condition = Condition::new(self.bits(12, 4));
        match self.bits(10, 2) {
            2 => {
                let op = match self.bits(12, 4) {
                    0 => Fp2::Multiply,
                    1 => Fp2::Divide,
                    2 => Fp2::Add,
                    3 => Fp2::Subtract,
                    4 | 6 => Fp2::Maximum,
                    5 | 7 => Fp2::Minimum,
                    8 => Fp2::NegativeMultiply,
                    _ => return None,
                };
                return Some(Op::Fp2 { op, double, d, n, m });
            }
            3 => return Some(Op::FpSelect { double, d, n, m, condition }),
            1 => return (!self.bit(4)).then_some(Op::FpCompareIf { double, n, m, flags: self.bits(0, 4) as u8, condition }),
            _ => {}
        }
        if self.bits(10, 5) == 16 {
            let op = match self.bits(15, 6) {
                0 => Fp1::Move,
                1 => Fp1::Absolute,
                2 => Fp1::Negate,
                3 => Fp1::Root,
                4 if double => Fp1::Convert,
                5 if !double => Fp1::Convert,
                8 => Fp1::RoundEven,
                9 => Fp1::Ceiling,
                10 => Fp1::Floor,
                11 => Fp1::Truncate,
                12 => Fp1::RoundAway,
                _ => return None,
            };
            return Some(Op::Fp1 { op, double, d, n });
        }
        if self.bits(10, 4) == 8 {
            let is_valid = self.bits(0, 3) == 0 && self.bits(14, 2) == 0;
            return is_valid.then_some(Op::FpCompare { double, n, m: if self.bit(3) { None } else { Some(m) } });
        }
        (self.bits(10, 3) == 4 && self.bits(5, 5) == 0).then(|| Op::FpSet { double, d, value: small_float(self.bits(13, 8)) })
    }
}

/// The number which is encoded in 8 bits
fn small_float(number: u32) -> f64 {
    let exponent = (number >> 4 & 7 ^ 4) as i32 - 3;
    let value = (1.0 + f64::from(number & 15) / 16.0) * 2f64.powi(exponent);
    if number & 0x80 != 0 { -value } else { value }
}

/// Constants of logical operations are repeated groups of ones, which are rotated.
fn bit_mask(n: u32, last: u32, rotate: u32, wide: bool) -> Option<u64> {
    if !wide && n != 0 {
        return None;
    }
    let length = 31u32.checked_sub((n << 6 | !last & 0x3f).leading_zeros())?;
    if length < 1 {
        return None;
    }
    let size = 1u32 << length;
    let (ones, rotate) = (last & (size - 1), rotate & (size - 1));
    if ones == size - 1 {
        return None;
    }
    let group = u64::MAX >> (63 - ones);
    let mask = u64::MAX >> (64 - size);
    let group = if rotate == 0 { group } else { (group >> rotate | group << (size - rotate)) & mask };
    let result = (0..64 / size).fold(0, |result, i| result | group << (i * size));
    Some(if wide { result } else { result & 0xffff_ffff })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_instructions() {
        let at = |word| decode(word, 0x1000);
        assert_eq!(at(0xd503201f), Op::Nop);
        // stp x29, x30, [sp, #-16]!
        assert_eq!(at(0xa9bf7bfd), Op::Store { size: 8, d: 29, second: Some(30), base: SP, place: Place::Before(-16) });
        // mov x29, sp
        assert_eq!(at(0x910003fd), Op::Alu { op: Alu::Add, wide: true, flags: false, d: 29, n: SP, m: Operand::Number(0) });
        // mov w0, #-1
        assert_eq!(at(0x12800000), Op::Set { d: 0, value: 0xffff_ffff });
        // and w8, w8, #0xff
        assert_eq!(at(0x12001d08), Op::Alu { op: Alu::And, wide: false, flags: false, d: 8, n: 8, m: Operand::Number(0xff) });
        // lsl w8, w8, #3; asr w8, w8, #31; sxtw x8, w8
        assert_eq!(at(0x531d7108), Op::Bits { wide: false, signed: false, d: 8, n: 8, low: 0, count: 29, to: 3 });
        assert_eq!(at(0x131f7d08), Op::Bits { wide: false, signed: true, d: 8, n: 8, low: 31, count: 1, to: 0 });
        assert_eq!(at(0x93407d08), Op::Bits { wide: true, signed: true, d: 8, n: 8, low: 0, count: 32, to: 0 });
        // ldr s0, [x0, w1, sxtw #2]
        let place = Place::Index(Operand::Extended(1, 4, true, 2));
        assert_eq!(at(0xbc61d800), Op::Load { size: 4, signed: None, d: V0, second: None, base: 0, place });
        // cbz x0, +8; b.ne -4
        assert_eq!(at(0xb4000040), Op::BranchZero { wide: true, d: 0, is_zero: true, target: 0x1008 });
        assert_eq!(at(0x54ffffe1), Op::BranchIf(Condition::NotEqual, 0xffc));
        // fmov s0, #1.0; fcmp s0, #0.0
        assert_eq!(at(0x1e2e1000), Op::FpSet { double: false, d: V0, value: 1.0 });
        // `faddp v0.2d, v1.2d, v2.2d`, `fmul d0, d1, v2.d[1]` and `shrn v3.2s, v1.2d, #32`
        let vector = |op, lanes, d, n, m, lane| Op::Vector { op, lanes, d: V0 + d, n: V0 + n, m: V0 + m, lane };
        assert_eq!(at(0x6e62_d420), vector(VectorOp::AddPairs, 2 | LONG, 0, 1, 2, None));
        assert_eq!(at(0x5fc2_9820), vector(VectorOp::Multiply, 1 | LONG, 0, 1, 2, Some(1)));
        assert_eq!(at(0x0f20_8423), vector(VectorOp::NarrowHigh, 2 | LONG, 3, 1, 0, None));
        // `mrs x3, …`, `swp x1, x2, [x3]` and `ld2 { v31, v0 }, [x5], …`
        assert_eq!(at(0xd538_0003), Op::Unknown(1 << 3));
        assert_eq!(at(0xf821_8062), Op::Unknown(1 << 2 | 1 << 1 | 1 << 0));
        assert_eq!(at(0x4cdf_88bf), Op::Unknown(1 << (V0 + 31) | 0b111 << V0 | 1 << 5));
        assert_eq!(at(0x1e202008), Op::FpCompare { double: false, n: V0, m: None });
        // fmadd s0, s1, s2, s3
        let sum = |a, b| Op::Fp3 { double: false, negative_product: a, negative_sum: b, d: V0, n: V0 + 1, m: V0 + 2, a: V0 + 3 };
        assert_eq!((at(0x1f020c20), at(0x1f028c20)), (sum(false, false), sum(true, false)));
    }
}
