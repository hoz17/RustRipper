//! What the registers and the stack of a function can contain.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::decoder::{REGISTER_COUNT, Reg, SP, ZR};
use super::program::Usage;
use crate::ast::*;
use crate::model::*;

/// The parts of a delegate which its method `Invoke` uses
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegatePart {
    Code,
    Target,
    Method,
}

/// The data for generic code of a class or a method
#[derive(Clone, Debug, PartialEq)]
pub enum GenericSource {
    Class(Type),
    Method(Arc<MethodRef>),
}

/// Where the description of the type is in the one of a class
const CLASS_TYPE: i64 = 0x20;

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    /// Nothing is known.
    #[default]
    None,
    /// The bits of a number or an address in the program
    Number(i64),
    /// A value which stays the same: a constant, a variable or a part of one. Structures are always parts.
    Expr(Expr),
    /// Bytes of a structure: the offset and the count
    Part(Arc<(Expr, Type)>, u32, u32),
    /// The address of a text
    Behind(Expr),
    /// Several values next to each other, each with its offset and size
    Parts(Vec<(u32, u32, Value)>),
    /// An address in the stack frame
    Stack(i64),
    /// The address of a variable, field or element
    Place(Expr),
    Address(Box<Address>),
    /// The place where the program keeps a value from the metadata
    Literal(u64, Usage),
    Known(Usage),
    /// The address of the static fields of a class
    Statics(Type),
    /// The class of an object
    ClassOf(Expr),
    /// The class of the elements of an array class
    ElementOf(Box<Value>),
    /// The number of classes from which a class is derived
    Depth(Box<Value>),
    /// The list of the classes from which a class is derived
    Parents(Box<Value>),
    /// The class at the depth of another one in the list of an object
    ParentAt(Box<Value>, Box<Value>),
    /// A row in the table of virtual methods: the object, the number and whether it is the description instead of the code
    Virtual(Expr, u16, bool),
    /// The row for a method of an interface
    Interface(Expr, Type, u16),
    InterfaceMethod(Expr, Type, u16, bool),
    /// The method of an object for a generic method, and whether it is the code
    GenericVirtual(Expr, Arc<MethodRef>, bool),
    Delegate(Expr, DelegatePart),
    Generic(GenericSource),
    /// An object whose constructor was not called yet, and where it was created
    New(Type, u64),
    /// Whether a value can be stored in an array
    StoreCheck,
    ThreadPointer,
    /// A random number which protects the stack
    Guard,
    /// The table with the classes of the most important types
    DefaultClasses,
    /// An exception before the program took it, the object around the one of C#, and a new one of these
    Unwound,
    Wrapper,
    NewWrapper,
    /// Whether the exception has the type of a `catch`
    ClauseTest(Type),
    /// One of two values which cannot be written in C# on their own
    Choice(Box<(Expr, Value, Value)>),
    Product(Box<Product>),
}

/// The upper part of a product with 128 bits, with which compilers divide numbers with 64 bits by a constant:
/// `value * multiplier / 2^shift`, rounded down
#[derive(Clone, Debug, PartialEq)]
pub struct Product {
    pub value: Expr,
    pub multiplier: i128,
    pub shift: u32,
    pub is_signed: bool,
    /// Whether this is only the sign bit of the result
    pub is_sign: bool,
}

/// An address which is not at the start of something
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub base: Value,
    pub offset: i64,
    /// A number and by how much it is multiplied
    pub index: Option<(Expr, i64)>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Flags {
    #[default]
    None,
    Compare {
        wide: bool,
        n: Value,
        m: Value,
    },
    /// The sign of a value and whether it is zero
    Result(bool, Value),
    /// The result of a subtraction and its operands
    Subtract {
        wide: bool,
        result: Value,
        n: Value,
        m: Value,
    },
    Float {
        double: bool,
        n: Value,
        m: Option<Value>,
    },
    /// The flags if a condition is true, and the fixed ones for everything else
    If(Box<Test>, Box<Flags>, u8),
}

/// A condition of a jump
#[derive(Clone, Debug, PartialEq)]
pub enum Test {
    Known(bool),
    Expr(Expr),
}

/// A value on the stack.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub size: u32,
    pub value: Value,
}

/// The first address of the copies which are passed instead of large structures. Each one has its own distance.
pub const FIRST_COPY: i64 = 1 << 40;
pub const COPY_DISTANCE: i64 = 1 << 32;
/// Where the caller wants to have the result
pub const RESULT: i64 = 1 << 39;

/// What is known at one place of a function: the registers, the stack and the result of the last comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub registers: Vec<Value>,
    pub stack: BTreeMap<i64, Slot>,
    pub flags: Flags,
    /// Objects whose type was tested
    pub facts: Vec<(Expr, Type)>,
    /// Objects which have other types on each way to a block, and the block
    pub lost: Vec<(Expr, usize)>,
    /// Places with values which are not known, because they are different at the start of a block
    pub mixed: BTreeMap<Location, usize>,
    /// Whether this is the code of a `catch`, after the test of the type
    pub caught: Option<VarId>,
}

impl Default for State {
    fn default() -> Self {
        let mut registers = vec![Value::None; REGISTER_COUNT];
        registers[SP as usize] = Value::Stack(0);
        registers[ZR as usize] = Value::Number(0);
        Self {
            registers,
            stack: BTreeMap::new(),
            flags: Flags::None,
            facts: Vec::new(),
            lost: Vec::new(),
            mixed: BTreeMap::new(),
            caught: None,
        }
    }
}

/// Where a value is kept
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Location {
    Register(Reg),
    /// Bytes of a register, by their offset
    Piece(Reg, u8),
    Stack(i64),
}

impl State {
    pub fn get(&self, register: Reg) -> &Value {
        &self.registers[register as usize]
    }

    pub fn set(&mut self, register: Reg, value: Value) {
        if register != ZR {
            self.registers[register as usize] = value;
            self.mixed.remove(&Location::Register(register));
        }
    }

    /// Changes all values, also those inside of others.
    pub fn replace(&mut self, action: &mut dyn FnMut(&mut Value)) {
        fn change(value: &mut Value, action: &mut dyn FnMut(&mut Value)) {
            match value {
                Value::Parts(parts) => parts.iter_mut().for_each(|p| change(&mut p.2, action)),
                Value::Address(address) => change(&mut address.base, action),
                _ => {}
            }
            action(value);
        }
        self.registers.iter_mut().chain(self.stack.values_mut().map(|s| &mut s.value)).for_each(|v| change(v, action));
    }
}

impl Value {
    pub const ZERO: Value = Value::Number(0);

    pub fn text(text: &str) -> Self {
        Self::Expr(Expr::Constant(Constant::String(text.into())))
    }

    pub fn is_zero(&self) -> bool {
        match self {
            Self::Number(0) | Self::Expr(Expr::Constant(Constant::Null)) => true,
            Self::Expr(Expr::Constant(Constant::F32(value))) => value.to_bits() == 0,
            Self::Expr(Expr::Constant(Constant::F64(value))) => value.to_bits() == 0,
            Self::Parts(parts) => parts.iter().all(|p| p.2.is_zero()),
            _ => false,
        }
    }

    /// The value with something added to the address
    pub fn moved(&self, by: i64) -> Value {
        match self {
            _ if by == 0 => self.clone(),
            Self::Known(Usage::Class(of)) if by == CLASS_TYPE => Self::Known(Usage::Type(of.clone())),
            Self::Stack(offset) => Self::Stack(offset + by),
            Self::Number(address) => Self::Number(address.wrapping_add(by)),
            Self::Address(address) => {
                let address = Address { offset: address.offset + by, ..(**address).clone() };
                if address.offset == 0 && address.index.is_none() {
                    return address.base;
                }
                Self::Address(Box::new(address))
            }
            Self::None => Self::None,
            other => Self::Address(Box::new(Address { base: other.clone(), offset: by, index: None })),
        }
    }

    /// The base of an address, the distance from it, and the index
    pub fn location(&self) -> (Value, i64, Option<(Expr, i64)>) {
        match self {
            Self::Address(address) => (address.base.clone(), address.offset, address.index.clone()),
            other => (other.clone(), 0, None),
        }
    }
}
