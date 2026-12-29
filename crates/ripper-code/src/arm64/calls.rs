//! Calls of methods and of the functions of IL2CPP itself.

use std::sync::Arc;

use super::decoder::*;
use super::layout::{Passing, Shape};
use super::lifter::{Exit, Lift, Lifter, gap};
use super::program::{HEADER, Target, Usage};
use super::structs::{Pieces, describe};
use super::value::*;
use crate::ast::*;
use crate::decompile::flow::assignment;
use crate::decompile::stack::run_single;
use crate::il::{self, field_definition_ref};
use crate::model::*;

/// The type which stands for all types in code which is shared by all of them

/// A variable whose address is passed, and the place in the stack to which it belongs
struct Reload {
    offset: i64,
    size: u32,
    variable: VarId,
    of: Type,
}

/// Which arguments of a call were read already
#[derive(Default)]
struct Cursor {
    integers: usize,
    floats: usize,
    stack: i64,
    reloads: Vec<Reload>,
    /// The address of the function
    target: Option<u64>,
}

impl Lifter<'_, '_> {
    /// Runs a call: of a function of IL2CPP, of a method, or of a function without a name.
    pub fn call(&mut self, target: u64) -> Lift<Option<Exit>> {
        self.flush();
        self.wholes.clear();
        let program = self.program;
        let helpers = &program.helpers;
        let first = self.state.get(0).clone();
        if helpers.load_metadata.contains(&target) {
            // Some versions return the value which was loaded.
            let value = match first {
                Value::Number(address) => program.usage(address as u64).map_or(Value::None, |u| self.usage_value(u)),
                Value::Literal(_, usage) => self.usage_value(usage),
                Value::Behind(text) => Value::Expr(text),
                _ => Value::None,
            };
            self.clear_changed();
            self.state.set(0, value);
            return Ok(None);
        }
        if helpers.init_class.contains(&target) || helpers.write_barrier.contains(&target) {
            self.clear_changed();
            return Ok(None);
        }
        for (functions, name) in [
            (&helpers.raise_null, "NullReferenceException"),
            (&helpers.raise_range, "IndexOutOfRangeException"),
            (&helpers.raise_cast, "InvalidCastException"),
        ] {
            if functions.contains(&target) {
                return self.throw_new(name).map(Some);
            }
        }
        if helpers.raise.contains(&target) {
            if matches!(first, Value::Expr(Expr::Variable(v)) if self.is_uncaught(v)) {
                return Ok(Some(Exit::Rethrow));
            }
            let of = self.context.system_type("Exception");
            let value = self.expect(&first, &of)?;
            return Ok(Some(Exit::Throw(Some(value))));
        }
        if !self.flow.handlers.is_empty()
            && let Some(result) = self.unwinding_call(target, &first)?
        {
            return Ok(result);
        }
        if program.is_barrier(target) {
            return Ok(None);
        }
        if helpers.make_box.contains(&target) {
            let Value::Known(Usage::Class(of)) = first else { return Err(gap("a boxed value of an unknown type")) };
            let address = self.state.get(1).clone();
            let value = match address {
                Value::Stack(offset) => self.take_stack(offset, &of)?,
                address => self.place(&address, &of)?,
            };
            let value = self.keep_as(value, Type::OBJECT);
            self.clear_changed();
            // An empty `Nullable` becomes null.
            let is_known = self.context.code.is_value_type(&of) && !self.context.code.is(&of, "System", "Nullable`1");
            // In a loop, the order has to stay the same.
            if is_known && matches!(value, Expr::Variable(_)) && !self.state.facts.iter().any(|(object, _)| *object == value) {
                self.state.facts.push((value.clone(), of));
            }
            self.state.set(0, Value::Expr(value));
            return Ok(None);
        }
        let is_cast = helpers.cast.contains(&target);
        if is_cast || helpers.is_instance.contains(&target) {
            return self.check_type(is_cast).map(|_| None);
        }
        if helpers.find_interface.contains(&target) {
            let object = self.expect(&first, &Type::OBJECT)?;
            let (Value::Known(Usage::Class(of)), Value::Number(slot)) = (self.state.get(1).clone(), self.state.get(2).clone()) else {
                return Err(gap("a method of an unknown interface"));
            };
            self.clear_changed();
            self.state.set(0, Value::Interface(object, of, slot as u16));
            return Ok(None);
        }
        if helpers.new_object.contains(&target) {
            let Value::Known(Usage::Class(of)) = first else { return Err(gap("a new object of an unknown type")) };
            self.clear_changed();
            self.state.set(0, Value::New(of, self.address));
            return Ok(None);
        }
        if helpers.new_array.contains(&target) {
            let Value::Known(Usage::Class(Type::Array(element))) = first else { return Err(gap("a new array of an unknown type")) };
            let size = self.integer_of(1, false)?;
            let value = self.keep(Expr::NewArray((*element).clone(), vec![size], None));
            self.clear_changed();
            self.state.set(0, Value::Expr(value));
            return Ok(None);
        }
        if helpers.compare_exchange.contains(&target) {
            return self.exchange().map(|_| None);
        }
        if matches!(first, Value::Known(Usage::Class(_)) | Value::Statics(_)) && program.is_class_check(target) {
            self.clear_changed();
            return Ok(None);
        }
        if program.methods_at(target).is_empty() {
            if let Some(found) = self.generic_virtual() {
                self.clear_changed();
                self.state.set(0, found);
                return Ok(None);
            }
            if let Value::Number(name) = first
                && let Some(method) = program.internal_method(name as u64)
            {
                self.clear_changed();
                self.state.set(0, Value::Known(Usage::Method(Arc::new(method))));
                return Ok(None);
            }
            if let Some(name) = program.import(target) {
                return self.native(name).map(|_| None);
            }
            let other = program.follow(target);
            if other != target {
                return self.call(other);
            }
            // A copy of a generic method gets the description of the method like the others.
            for register in 0..8 {
                if let Some(method) = self.passed_info(register)
                    && self.info_register(&method) == register
                    && (!method.arguments.is_empty() || !method.owner.arguments().is_empty())
                {
                    self.emit(method, false)?;
                    return Ok(None);
                }
            }
            self.unnamed.insert(target);
            return Err(gap(super::lifter::UNNAMED));
        }
        let method = self.resolve(target)?;
        self.called = Some(target);
        self.emit(method, false)?;
        Ok(None)
    }

    /// Calls a function for exceptions, or one which only the code after exceptions uses.
    fn unwinding_call(&mut self, target: u64, first: &Value) -> Lift<Option<Option<Exit>>> {
        let context = self.flow.blocks[self.block].context;
        let is_method = !self.program.methods_at(target).is_empty();
        if context > 0 && !is_method {
            if let (Value::Known(Usage::Class(of)), Value::ClassOf(Expr::Variable(variable))) = (first, self.state.get(1))
                && self.is_exception(*variable)
            {
                let value = if self.is_uncaught(*variable) {
                    Value::ClauseTest(of.clone())
                } else {
                    Value::Expr(Expr::Is(Box::new(Expr::Variable(*variable)), of.clone(), None))
                };
                self.clear_changed();
                self.state.set(0, value);
                return Ok(Some(None));
            }
            if matches!(first, Value::Expr(Expr::Variable(v)) if self.is_exception(*v)) && self.program.never_returns(target) {
                return Ok(Some(Some(Exit::Rethrow)));
            }
        }
        let result = match self.program.import(target) {
            Some("__cxa_begin_catch") if *first == Value::Unwound => {
                self.begins.insert(context, self.block);
                Value::Wrapper
            }
            Some("__cxa_end_catch") => Value::None,
            Some("__cxa_allocate_exception") => Value::NewWrapper,
            Some("__cxa_throw" | "__cxa_rethrow") if context > 0 => return Ok(Some(Some(Exit::Rethrow))),
            _ => return Ok(None),
        };
        self.clear_changed();
        self.state.set(0, result);
        Ok(Some(None))
    }

    /// The variable for the exception of the current handler
    pub fn exception(&mut self) -> VarId {
        // Behind the test it has another type.
        if let Some(caught) = self.state.caught {
            return caught;
        }
        let context = self.flow.blocks[self.block].context;
        if let Some(known) = self.exceptions.get(&(context, 0)) {
            return *known;
        }
        let variable = self.context.add_variable(self.context.system_type("Exception"));
        self.exceptions.insert((context, 0), variable);
        variable
    }

    /// Whether a variable has the exception of a handler.
    pub fn is_exception(&self, variable: VarId) -> bool {
        self.exceptions.values().any(|v| *v == variable)
    }

    /// Whether a variable has the exception before its type was tested
    fn is_uncaught(&self, variable: VarId) -> bool {
        self.exceptions.iter().any(|((_, address), v)| *address == 0 && *v == variable)
    }

    /// The jump after the test for the type of a `catch`
    pub fn catch(&mut self, of: Type, jumps_if_not: bool) -> Lift<Exit> {
        let [yes, no] = self.flow.blocks[self.block].targets[..] else { return Err(gap("the test for the type of an exception")) };
        let (caught, other) = if jumps_if_not { (no, yes) } else { (yes, no) };
        let old = self.exception();
        let key = (self.flow.blocks[self.block].context, self.address);
        let variable = match self.exceptions.get(&key) {
            Some(known) => *known,
            None => {
                let new = self.context.add_variable(of.clone());
                self.exceptions.insert(key, new);
                new
            }
        };
        let mut state = self.state.clone();
        state.caught = Some(variable);
        state.replace(&mut |value| {
            if *value == Value::Expr(Expr::Variable(old)) {
                *value = Value::Expr(Expr::Variable(variable));
            }
        });
        let caught = self.flow.blocks[caught].outside.unwrap_or(caught);
        self.refined.insert(caught, state);
        Ok(Exit::Catch(of, variable, caught, other))
    }

    /// Calls a function of the C library.
    fn native(&mut self, name: &str) -> Lift<()> {
        const MAX_COPY: i64 = 4096;
        let count = match *self.state.get(2) {
            Value::Number(count @ 1..=MAX_COPY) => count as u32,
            _ => 0,
        };
        let double = !name.ends_with('f') || name == "modf";
        let size = if double { 8 } else { 4 };
        let (first, second) = (self.state.get(0).clone(), self.state.get(1).clone());
        let mut result = None;
        match name {
            "memset" if count > 0 && second.is_zero() => {
                if let Value::Stack(offset) = first {
                    self.write_stack(offset, count, Value::ZERO);
                } else {
                    self.store_bytes(&first, count, Value::ZERO)?;
                }
            }
            "memcpy" | "memmove" if count > 0 => {
                let value = self.load_bytes(&second, count, None)?;
                self.store_bytes(&first, count, value)?;
                self.flush();
            }
            "sincosf" | "sincos" => {
                let angle = self.float_of(V0, double)?;
                for (address, name) in [(first, "Sin"), (second, "Cos")] {
                    let value = self.math(name, vec![angle.clone()])?;
                    let value = self.keep(value);
                    self.store_bytes(&address, size, Value::Expr(value))?;
                }
            }
            "modf" | "modff" => {
                let value = self.float_of(V0, double)?;
                let whole = self.math("Truncate", vec![value.clone()])?;
                let whole = self.keep(whole);
                self.store_bytes(&first, size, Value::Expr(whole.clone()))?;
                result = Some(self.context.binary(BinaryOp::Subtract, false, value, whole));
            }
            "fmodf" | "fmod" => {
                let (a, b) = (self.float_of(V0, double)?, self.float_of(V0 + 1, double)?);
                result = Some(self.context.binary(BinaryOp::Remainder, false, a, b));
            }
            _ => {
                let (function, count) = match name.trim_end_matches('f') {
                    "sin" => ("Sin", 1),
                    "cos" => ("Cos", 1),
                    "tan" => ("Tan", 1),
                    "asin" => ("Asin", 1),
                    "acos" => ("Acos", 1),
                    "atan" => ("Atan", 1),
                    "atan2" => ("Atan2", 2),
                    "sinh" => ("Sinh", 1),
                    "cosh" => ("Cosh", 1),
                    "tanh" => ("Tanh", 1),
                    "pow" => ("Pow", 2),
                    "exp" => ("Exp", 1),
                    "log" => ("Log", 1),
                    "log10" => ("Log10", 1),
                    _ => return Err(gap(&format!("a call of the function {name}"))),
                };
                let arguments = (0..count).map(|i| self.float_of(V0 + i, double)).collect::<Lift<Vec<_>>>()?;
                result = Some(self.math(function, arguments)?);
            }
        }
        let result = result.map(|r| self.keep(r));
        self.clear_changed();
        if let Some(result) = result {
            self.state.set(V0, Value::Expr(result));
        }
        Ok(())
    }

    /// A jump to another method instead of a call and a return
    pub fn tail_call(&mut self, target: u64) -> Lift<Exit> {
        match self.call(target)? {
            Some(exit) => Ok(exit),
            None => self.leave(),
        }
    }

    fn throw_new(&mut self, name: &str) -> Lift<Exit> {
        let of = self.context.system_type(name);
        let method = self.find_method(&of, ".ctor", 0).ok_or_else(|| gap("an exception"))?;
        Ok(Exit::Throw(Some(Expr::New(method, Vec::new(), Vec::new()))))
    }

    fn check_type(&mut self, is_cast: bool) -> Lift<()> {
        let value = self.state.get(0).clone();
        let class = self.state.get(1).clone();
        if !is_cast && matches!(class, Value::ElementOf(_)) {
            self.clear_changed();
            self.state.set(0, Value::StoreCheck);
            return Ok(());
        }
        let Value::Known(Usage::Class(of)) = class else { return Err(gap("a cast to an unknown type")) };
        let value = self.expect(&value, &Type::OBJECT)?;
        let result = if is_cast { Expr::Cast(of.clone(), Box::new(value)) } else { Expr::As(Box::new(value), of.clone()) };
        // Only the test itself has a value for structures.
        let of = if self.context.code.is_value_type(&of) { Type::OBJECT } else { of };
        let result = self.keep_as(result, of);
        self.clear_changed();
        self.state.set(0, Value::Expr(result));
        Ok(())
    }

    fn exchange(&mut self) -> Lift<()> {
        let address = self.state.get(0).clone();
        let region = self.region(&address)?;
        let of = region.of;
        let place = self.place(&address, &of)?;
        let (value, old) = (self.state.get(1).clone(), self.state.get(2).clone());
        let (value, old) = (self.expect(&value, &of)?, self.expect(&old, &of)?);
        let owner = self.context.code.find(None, "System.Threading", "Interlocked").ok_or_else(|| gap("an exchange of values"))?;
        let methods = &self.context.code.get(owner).methods;
        let index = methods.iter().position(|m| &*m.name == "CompareExchange" && m.generic_parameters.len() == 1);
        let index = index.ok_or_else(|| gap("an exchange of values"))? as u32;
        let method = Arc::new(self.program.instance_method(MethodId { owner, index }, &[], vec![of.clone()]));
        let call = Expr::Call(None, method, vec![Expr::AddressOf(Box::new(place)), value, old]);
        let result = self.keep_as(call, of);
        self.clear_changed();
        self.state.set(0, Value::Expr(result));
        Ok(())
    }

    /// The runtime function which finds the method of an object for a generic method
    fn generic_virtual(&self) -> Option<Value> {
        let Value::Known(Usage::Method(method)) = self.state.get(1) else { return None };
        if method.arguments.is_empty() {
            return None;
        }
        match self.state.get(0) {
            Value::InterfaceMethod(object, _, _, true) | Value::Virtual(object, _, true) => {
                Some(Value::GenericVirtual(object.clone(), method.clone(), false))
            }
            _ => None,
        }
    }

    /// Calls the function whose address is in a register.
    pub fn call_register(&mut self, register: Reg) -> Lift<()> {
        self.flush();
        self.wholes.clear();
        match self.state.get(register).clone() {
            Value::Virtual(object, slot, false) => {
                let of = self.known_type(&object);
                let method = self.find_virtual(&of, slot)?;
                self.emit(method, true)
            }
            Value::InterfaceMethod(_, of, slot, false) => {
                let method = self.interface_method(&of, slot)?;
                self.emit(method, true)
            }
            Value::GenericVirtual(_, method, true) => self.emit(method, true),
            Value::Delegate(object, DelegatePart::Code) => {
                let of = self.context.type_of(&object);
                let method = self.context.invoke_method(&of).ok_or_else(|| gap("a call of an unknown delegate"))?;
                self.state.set(0, Value::Expr(object));
                self.emit(Arc::new(method), true)
            }
            Value::Known(Usage::Method(method)) => self.emit(method, false),
            Value::Number(target) if target > 0 => match self.call(target as u64)? {
                None => Ok(()),
                Some(_) => Err(gap("a call which does not return")),
            },
            other => Err(gap(&format!("a call through {}", describe(&other)))),
        }
    }

    /// The most exact type of an object
    pub fn known_type(&self, object: &Expr) -> Type {
        match self.state.facts.iter().rev().find(|(value, _)| value == object) {
            Some((_, of)) => of.clone(),
            None => self.context.type_of(object),
        }
    }

    /// The method in a slot of the table of virtual methods.
    pub fn find_virtual(&self, of: &Type, slot: u16) -> Lift<Arc<MethodRef>> {
        let code = self.context.code;
        let mut current = Some(of.clone());
        while let Some(of) = current {
            let id = code.definition(&of).ok_or_else(|| gap("a virtual method of an unknown type"))?;
            for index in 0..code.get(id).methods.len() as u32 {
                let method = MethodId { owner: id, index };
                if self.program.slot(method) == Some(slot) && self.program.definition(method).flags & method_flags::VIRTUAL != 0 {
                    return Ok(Arc::new(self.program.instance_method(method, of.arguments(), Vec::new())));
                }
            }
            current = code.parent(&of);
        }
        Err(gap(&format!("the virtual method {slot} of {}", self.name_of(of))))
    }

    /// The method in a slot of an interface.
    pub fn interface_method(&self, of: &Type, slot: u16) -> Lift<Arc<MethodRef>> {
        let id = self.context.code.definition(of).ok_or_else(|| gap("a method of an unknown interface"))?;
        let count = self.context.code.get(id).methods.len() as u32;
        let mut methods = (0..count).map(|index| MethodId { owner: id, index });
        let method = methods.find(|m| self.program.slot(*m) == Some(slot)).ok_or_else(|| gap("a method of an unknown interface"))?;
        Ok(Arc::new(self.program.instance_method(method, of.arguments(), Vec::new())))
    }

    /// The register with the description of a method, which is passed after the arguments. Higher numbers are places in the stack.
    fn info_register(&self, method: &MethodRef) -> usize {
        let mut cursor = Cursor { integers: usize::from(!method.is_static), ..Cursor::default() };
        for of in &method.parameters {
            match self.shape(of) {
                Shape::Float(_) => cursor.floats += 1,
                Shape::Struct => {
                    let Some(layout) = self.layout(of) else { return usize::MAX };
                    match layout.passing() {
                        Passing::Floats(size) => cursor.floats += (layout.size / u32::from(size)) as usize,
                        Passing::Registers => cursor.integers += layout.size.div_ceil(8) as usize,
                        Passing::Address => cursor.integers += 1,
                    }
                }
                _ => cursor.integers += 1,
            }
        }
        cursor.integers
    }

    /// The method description which was passed in a register or in the stack
    fn passed_info(&self, register: usize) -> Option<Arc<MethodRef>> {
        let value = if register < 8 {
            self.state.get(register as Reg).clone()
        } else {
            let Value::Stack(top) = *self.state.get(SP) else { return None };
            self.state.stack.get(&(top + (register.checked_sub(8)? as i64) * 8))?.value.clone()
        };
        match value {
            Value::Known(Usage::Method(method)) => Some(method),
            _ => None,
        }
    }

    /// Finds out which of the methods with the same code is called.
    fn resolve(&mut self, target: u64) -> Lift<Arc<MethodRef>> {
        let program = self.program;
        let code = self.context.code;
        let targets = program.methods_at(target);
        let ids: Vec<MethodId> = targets.iter().map(|t| program.target_id(*t)).collect();
        if let Value::New(of, _) = self.state.get(0)
            && let Some(id) = code.definition(of)
        {
            let found = ids.iter().find(|i| i.owner == id && &*program.definition(**i).name == ".ctor");
            if let Some(&id) = found {
                return Ok(Arc::new(program.instance_method(id, of.arguments(), Vec::new())));
            }
        }
        // The description of the method is passed to generic code.
        for register in 0..16 {
            if let Some(method) = self.passed_info(register)
                && method.id.is_some_and(|id| ids.contains(&id))
                && self.info_register(&method) == register
            {
                self.check_sharing(&method, targets)?;
                return Ok(method);
            }
        }
        // Methods with the same instructions
        for register in 0..8 {
            if let Some(method) = self.passed_info(register)
                && self.info_register(&method) == register
                && method.id.is_some_and(|id| program.compiled(id).iter().any(|(_, address)| *address == target))
            {
                return Ok(method);
            }
        }
        let first = ids[0];
        let is_same = ids.iter().all(|i| *i == first);
        if !is_same {
            return self.choose_method(targets);
        }
        let definition = program.definition(first);
        let is_generic = !code.get(first.owner).generic_parameters.is_empty() || !definition.generic_parameters.is_empty();
        if !is_generic {
            return Ok(Arc::new(program.target_method(targets[0])));
        }
        if definition.flags & method_flags::STATIC == 0
            && definition.generic_parameters.is_empty()
            && let Some(of) = self.instance_type(first.owner)
        {
            let method = program.instance_method(first, of.arguments(), Vec::new());
            self.check_sharing(&method, targets)?;
            return Ok(Arc::new(method));
        }
        if let [Target::Spec(number)] = targets {
            let spec = program.spec(*number);
            let is_shared = spec.of_type.iter().chain(spec.of_method.iter()).any(|t| self.is_shared(t));
            if !is_shared {
                return Ok(Arc::new(program.target_method(targets[0])));
            }
        }
        Err(gap("a call of generic code without its types"))
    }

    fn is_shared(&self, of: &Type) -> bool {
        match of {
            Type::Primitive(_) => false,
            Type::Generic(inner) => inner.1.iter().any(|t| self.is_shared(t)),
            _ if *of == Type::STRING => false,
            _ => {
                let is_enum = self.context.code.name_of(of).is_some_and(|n| n.1.ends_with("Enum"));
                !self.context.code.is_value_type(of) || self.program.is_any_type(of) || is_enum
            }
        }
    }

    /// The type of the object of a call as an instance of a generic type
    fn instance_type(&self, owner: TypeId) -> Option<Type> {
        let mut current = match self.state.get(0) {
            Value::Expr(value) => Some(self.known_type(value)),
            Value::Place(place) => Some(self.context.type_of(place)),
            Value::Stack(offset) => match &self.state.stack.get(offset)?.value {
                Value::Part(source, 0, _) => Some(source.1.clone()),
                _ => None,
            },
            _ => None,
        };
        while let Some(of) = current {
            if self.context.code.definition(&of) == Some(owner) {
                return Some(of);
            }
            current = self.context.code.parent(&of);
        }
        None
    }

    /// Chooses one of several methods with the same instructions by the type of the object.
    fn choose_method(&self, targets: &[Target]) -> Lift<Arc<MethodRef>> {
        let program = self.program;
        let object = match self.state.get(0) {
            Value::Expr(value) => Some(self.known_type(value)),
            Value::Place(place) => Some(self.context.type_of(place)),
            _ => None,
        };
        let mut found = Vec::new();
        for &target in targets {
            let method = program.target_method(target);
            if matches!(target, Target::Spec(_)) || method.owner.has_parameters() {
                continue;
            }
            if !method.is_static && object.as_ref().is_none_or(|o| !self.derives(o, &method.owner)) {
                continue;
            }
            found.push(method);
        }
        // The method of the object itself is better than one of a type from which it is derived.
        if found.len() > 1
            && let Some(object) = &object
        {
            let own: Vec<MethodRef> = found.iter().filter(|m| !m.is_static && m.owner == *object).cloned().collect();
            if own.len() == 1 {
                found = own;
            }
        }
        match <[MethodRef; 1]>::try_from(found) {
            Ok([method]) => Ok(Arc::new(method)),
            Err(_) => Err(gap("a call of one of several methods with the same code")),
        }
    }

    /// Code for all types gets the values of generic parameters by reference.
    fn check_sharing(&self, method: &MethodRef, targets: &[Target]) -> Lift<()> {
        let program = self.program;
        let mut is_full = false;
        for &target in targets {
            let Target::Spec(number) = target else { continue };
            let spec = program.spec(number);
            if Some(spec.id) != method.id {
                continue;
            }
            let has_full = spec.of_type.iter().chain(spec.of_method.iter()).any(|t| program.is_any_type(t));
            if !has_full {
                return Ok(());
            }
            is_full = true;
        }
        if let (true, Some(id)) = (is_full, method.id) {
            let definition = program.definition(id);
            if definition.parameters.iter().any(|p| program.has_any_size(&p.parameter_type))
                || program.has_any_size(&definition.return_type)
            {
                return Err(gap("a call of code for all types"));
            }
        }
        Ok(())
    }

    /// The next argument in the registers or the stack
    fn next_word(&mut self, cursor: &mut Cursor) -> Lift<Value> {
        if cursor.integers < 8 {
            cursor.integers += 1;
            return Ok(self.state.get(cursor.integers as Reg - 1).clone());
        }
        self.next_in_stack(cursor, 8)
    }

    fn next_in_stack(&mut self, cursor: &mut Cursor, size: u32) -> Lift<Value> {
        let Value::Stack(top) = *self.state.get(SP) else { return Err(gap("an argument in the stack")) };
        let value = self.read_stack(&self.state, top + cursor.stack, size);
        cursor.stack += i64::from(size.div_ceil(8) * 8);
        match value {
            Value::None => {
                // Only the used bytes are stored.
                let value = self.state.stack.get(&(top + cursor.stack - 8)).map(|s| s.value.clone());
                value.filter(|v| *v != Value::None).ok_or_else(|| gap("an argument in the stack"))
            }
            value => Ok(value),
        }
    }

    /// Whether the function which is called does not use an argument
    fn is_unused(program: &super::program::Program, cursor: &Cursor, register: Reg) -> bool {
        cursor.target.is_some_and(|t| !program.reads_argument(t, register))
    }

    /// The object for a method which does not use it, so that native code does not set the register.
    /// It is the object of this method, or for state machines the one which created the machine.
    fn unused_object(&self, owner: &Type) -> Option<Expr> {
        if self.method.is_static {
            return None;
        }
        if self.context.owner == *owner {
            return Some(Expr::This);
        }
        let code = self.context.code;
        let machine = code.definition(&self.context.owner)?;
        let index = code.get(machine).fields.iter().position(|f| &*f.name == "<>4__this")?;
        let field = field_definition_ref(code, self.context.owner.clone(), (machine, index as u32));
        (field.field_type == *owner).then(|| Expr::Field(Some(Box::new(Expr::This)), Arc::new(field)))
    }

    /// Reads an argument with a type.
    fn argument(&mut self, of: &Type, is_out: bool, cursor: &mut Cursor) -> Lift<Expr> {
        let register = match self.shape(of) {
            Shape::Float(_) if cursor.floats < 8 => Some((V0 + cursor.floats as Reg, &mut cursor.floats)),
            Shape::Object | Shape::Integer(..) if cursor.integers < 8 => Some((cursor.integers as Reg, &mut cursor.integers)),
            _ => None,
        };
        if let Some((register, count)) = register
            && *self.state.get(register) == Value::None
            && cursor.target.is_some_and(|t| !self.program.reads_argument(t, register))
        {
            *count += 1;
            return Ok(Expr::Default(of.clone()));
        }
        match self.shape(of) {
            Shape::Float(size) => {
                let value = if cursor.floats < 8 {
                    cursor.floats += 1;
                    self.state.get(V0 + cursor.floats as Reg - 1).clone()
                } else {
                    self.next_in_stack(cursor, size.into())?
                };
                self.expect(&value, of)
            }
            Shape::Struct => self.struct_argument(of, cursor),
            Shape::Pointer => {
                let value = self.next_word(cursor)?;
                let element = match of {
                    Type::Reference(inner) | Type::Pointer(inner) => (**inner).clone(),
                    _ => return Err(gap("an address of an unknown type")),
                };
                match value {
                    // The bytes of a larger number, or anything
                    Value::Stack(offset) if let Some(whole) = self.whole_in_stack(offset, &element) => {
                        let place = self.stack_variable(offset, &whole, !is_out, cursor)?;
                        Ok(Expr::Cast(of.clone(), Box::new(Expr::AddressOf(Box::new(place)))))
                    }
                    Value::Stack(offset) if element != Type::VOID => {
                        let place = self.stack_variable(offset, &element, !is_out, cursor)?;
                        Ok(Expr::AddressOf(Box::new(place)))
                    }
                    value => self.expect(&value, of),
                }
            }
            Shape::Void | Shape::Unknown => Err(gap("an argument of an unknown type")),
            _ => {
                let value = self.next_word(cursor)?;
                self.expect(&value, of)
            }
        }
    }

    /// The type of a value in the stack, if a pointer has the address of only a part of it
    fn whole_in_stack(&self, offset: i64, element: &Type) -> Option<Type> {
        let slot = self.state.stack.get(&offset)?;
        let is_number = matches!(self.shape(element), Shape::Integer(..));
        if *element != Type::VOID && !(is_number && self.size_of(element)? < slot.size) {
            return None;
        }
        match &slot.value {
            Value::Part(source, 0, size) if *size == slot.size && self.size_of(&source.1) == Some(*size) => Some(source.1.clone()),
            Value::Expr(value) => Some(self.context.type_of(value)).filter(|of| self.size_of(of) == Some(slot.size)),
            Value::Number(_) => Some(Type::Primitive(match slot.size {
                1 => Primitive::U8,
                2 => Primitive::U16,
                4 => Primitive::I32,
                8 => Primitive::I64,
                _ => return None,
            })),
            _ => None,
        }
    }

    /// Creates a variable for something in the stack, so that its address can be passed.
    fn stack_variable(&mut self, offset: i64, of: &Type, is_read: bool, cursor: &mut Cursor) -> Lift<Expr> {
        let size = self.size_of(of).ok_or_else(|| gap("a reference to an unknown type"))?;
        let value = match if is_read { self.take_stack(offset, of) } else { Err(gap("")) } {
            Ok(value) => Some(value),
            Err(error) if is_read => {
                // Some values are only written by the method.
                if self.read_stack(&self.state, offset, size) != Value::None {
                    return Err(error);
                }
                None
            }
            Err(_) => None,
        };
        let variable = self.variable(of.clone());
        self.context.variables[variable as usize].is_temporary = false;
        match value {
            Some(value) if is_read => self.statements.push(assignment(Expr::Variable(variable), value)),
            None if is_read => self.statements.push(assignment(Expr::Variable(variable), Expr::Default(of.clone()))),
            _ => {}
        }
        cursor.reloads.push(Reload { offset, size, variable, of: of.clone() });
        Ok(Expr::Variable(variable))
    }

    fn struct_argument(&mut self, of: &Type, cursor: &mut Cursor) -> Lift<Expr> {
        let layout = self.layout(of).ok_or_else(|| gap("an argument of an unknown size"))?;
        let mut pieces: Pieces = Vec::new();
        match layout.passing() {
            Passing::Floats(size) => {
                let size = u32::from(size);
                let count = layout.size / size;
                if cursor.floats + count as usize > 8 {
                    cursor.floats = 8;
                    let value = self.next_in_stack(cursor, layout.size)?;
                    return self.build(of, &vec![(0, layout.size, value)]);
                }
                for index in 0..count {
                    pieces.push((index * size, size, self.narrow(self.state.get(V0 + cursor.floats as Reg), 0, size)));
                    cursor.floats += 1;
                }
            }
            Passing::Registers => {
                let count = layout.size.div_ceil(8);
                if cursor.integers + count as usize > 8 {
                    cursor.integers = 8;
                    let value = self.next_in_stack(cursor, layout.size)?;
                    return self.build(of, &vec![(0, layout.size, value)]);
                }
                for index in 0..count {
                    let size = (layout.size - index * 8).min(8);
                    let value = self.next_word(cursor)?;
                    // Handles for `typeof` and the data of arrays
                    if layout.size == 8 {
                        match &value {
                            Value::Known(Usage::Type(of)) => return Ok(Expr::TypeOf(of.clone())),
                            Value::Known(Usage::Field(field)) => return Ok(Expr::Field(None, field.clone())),
                            _ => {}
                        }
                    }
                    pieces.push((index * 8, size, self.narrow(&value, 0, size)));
                }
            }
            Passing::Address => {
                return match self.next_word(cursor)? {
                    Value::Stack(offset) => self.take_stack(offset, of),
                    address => self.place(&address, of),
                };
            }
        }
        self.build(of, &pieces)
    }

    /// Values which their methods cannot change
    fn is_immutable(&self, of: &Type) -> bool {
        matches!(of, Type::Primitive(_))
            || self.context.code.enum_type(of).is_some()
            || self.context.code.name_of(of).is_some_and(|n| n.0 == "System" && matches!(n.1, "DateTime" | "TimeSpan" | "Guid" | "Decimal"))
    }

    /// Writes a call with the values in the registers, and puts its result there.
    pub fn emit(&mut self, mut method: Arc<MethodRef>, is_virtual: bool) -> Lift<()> {
        let mut cursor = Cursor { target: self.called.take(), ..Cursor::default() };
        let mut values = Vec::new();
        let mut created: Option<Value> = None;
        let mut created_in_stack: Option<i64> = None;
        let is_constructor = &*method.name == ".ctor";
        let owner = method.owner.clone();
        if !method.is_static {
            let object = self.next_word(&mut cursor)?;
            if self.context.code.is_value_type(&owner) {
                let place = match object {
                    Value::Stack(offset) if is_constructor => {
                        created_in_stack = Some(offset);
                        None
                    }
                    Value::Stack(offset) if self.is_immutable(&owner) => Some(self.take_stack(offset, &owner)?),
                    Value::Stack(offset) => Some(self.stack_variable(offset, &owner, true, &mut cursor)?),
                    address => Some(self.place(&address, &owner)?),
                };
                values.extend(place.map(|p| Expr::AddressOf(Box::new(p))));
            } else if &*method.name == "CreateString" && object.is_zero() && owner == Type::STRING {
                method = self.string_constructor(&method).ok_or_else(|| gap("a new text"))?;
                return self.finish_call(&method, Vec::new(), cursor, Some(Value::None), None, false);
            } else {
                match object {
                    Value::None | Value::Number(0) | Value::Expr(Expr::NULL)
                        if Self::is_unused(self.program, &cursor, 0)
                            && let Some(object) = self.unused_object(&owner) =>
                    {
                        values.push(object);
                    }
                    // An old value of the register
                    Value::Expr(ref old)
                        if Self::is_unused(self.program, &cursor, 0)
                            && let of = self.known_type(old)
                            && !self.derives(&of, &owner)
                            && !self.derives(&owner, &of)
                            && let Some(object) = self.unused_object(&owner) =>
                    {
                        values.push(object);
                    }
                    Value::New(ref of, _) if is_constructor => {
                        if *of != owner {
                            // The constructor of the object was inlined, only the one of its base is called.
                            self.finish_new(&object)?;
                            self.clear_changed();
                            return Ok(());
                        }
                        created = Some(object);
                    }
                    // A value which is only an object for this call
                    Value::Stack(offset) => {
                        let of = match self.state.stack.get(&offset) {
                            Some(Slot { value: Value::Known(Usage::Class(of)), .. }) => of.clone(),
                            _ => return Err(gap("an object in the stack")),
                        };
                        values.push(self.take_stack(offset + i64::from(HEADER), &of)?);
                    }
                    object => {
                        let object = self.expect(&object, &owner)?;
                        if is_constructor && object != Expr::This {
                            let of = self.known_type(&object);
                            if of != owner && self.derives(&of, &owner) {
                                // The same after the inlined constructor has set fields. `new` already does all of it.
                                self.clear_changed();
                                return Ok(());
                            }
                            return Err(gap("a constructor for an existing object"));
                        }
                        values.push(object);
                    }
                }
            }
        }
        self.finish_call(&method, values, cursor, created, created_in_stack, is_virtual)
    }

    fn string_constructor(&self, method: &MethodRef) -> Option<Arc<MethodRef>> {
        let id = self.context.code.definition(&Type::STRING)?;
        let methods = &self.context.code.get(id).methods;
        let index = methods.iter().position(|m| {
            &*m.name == ".ctor"
                && m.parameters.len() == method.parameters.len()
                && m.parameters.iter().zip(&method.parameters).all(|(a, b)| a.parameter_type == *b)
        })?;
        Some(Arc::new(self.program.instance_method(MethodId { owner: id, index: index as u32 }, &[], Vec::new())))
    }

    /// The address of a method for a delegate
    fn function(&mut self, value: &Value) -> Lift<Expr> {
        let method = match value {
            Value::Known(Usage::Method(method)) | Value::GenericVirtual(_, method, _) => method.clone(),
            Value::Virtual(object, slot, true) => self.find_virtual(&self.known_type(object), *slot)?,
            Value::InterfaceMethod(_, of, slot, true) => self.interface_method(of, *slot)?,
            _ => return Err(gap("a delegate for an unknown method")),
        };
        Ok(Expr::Delegate(Type::FunctionPointer, None, method))
    }

    fn finish_call(
        &mut self,
        method: &Arc<MethodRef>,
        mut values: Vec<Expr>,
        mut cursor: Cursor,
        created: Option<Value>,
        created_in_stack: Option<i64>,
        is_virtual: bool,
    ) -> Lift<()> {
        let is_delegate = created.is_some() && self.context.code.inherits(&method.owner, "System", "MulticastDelegate");
        for (index, of) in method.parameters.iter().enumerate() {
            if is_delegate && index == 1 {
                let value = self.next_word(&mut cursor)?;
                values.push(self.function(&value)?);
                continue;
            }
            let is_out = method
                .id
                .is_some_and(|id| self.program.definition(id).parameters.get(index).is_some_and(|p| p.flags & parameter_flags::OUT != 0));
            values.push(self.argument(of, is_out, &mut cursor)?);
        }
        let result = method.result.clone();
        let mut buffer = 0;
        let layout = match self.shape(&result) {
            Shape::Struct => {
                let layout = self.layout(&result).ok_or_else(|| gap("a result of an unknown size"))?;
                if layout.passing() == Passing::Address {
                    let Value::Stack(offset) = *self.state.get(8) else { return Err(gap("the place for a result")) };
                    buffer = offset;
                }
                Some(layout)
            }
            Shape::Unknown => return Err(gap("a result of an unknown type")),
            _ => None,
        };
        let is_new = created.is_some() || created_in_stack.is_some();
        let op = if is_new { il::Op::NewObject(method.clone()) } else { il::Op::Call(method.clone(), is_virtual, None) };
        let value = run_single(self.context, self.data, &mut self.statements, &op, values).map_err(|e| gap(&e.to_string()))?;
        self.clear_changed();
        if is_new {
            let value = value.ok_or_else(|| gap("a new object"))?;
            let value = self.keep_as(value, method.owner.clone());
            match (created, created_in_stack) {
                (_, Some(offset)) => {
                    let size = self.size_of(&method.owner).ok_or_else(|| gap("a structure of an unknown size"))?;
                    let value = self.stored(value, &method.owner);
                    self.write_stack(offset, size, value);
                }
                (Some(Value::None), _) => self.state.set(0, Value::Expr(value)),
                (Some(old), _) => self.replace_new(&old, &value),
                _ => {}
            }
            self.reload(cursor);
            return Ok(());
        }
        let value = match value {
            Some(value) => Some(self.keep_as(value, result.clone())),
            None => None,
        };
        self.reload(cursor);
        let Some(value) = value else { return Ok(()) };
        if let Some(layout) = layout {
            let source = Arc::new((value, result));
            match layout.passing() {
                Passing::Floats(size) => {
                    let size = u32::from(size);
                    for index in 0..layout.size / size {
                        let part = self.part(&source, index * size, size);
                        self.state.set(V0 + index as Reg, part);
                    }
                }
                Passing::Registers => {
                    for index in 0..layout.size.div_ceil(8) {
                        let part = self.part(&source, index * 8, (layout.size - index * 8).min(8));
                        self.state.set(index as Reg, part);
                    }
                }
                Passing::Address => {
                    let size = layout.size;
                    self.write_stack(buffer, size, Value::Part(source, 0, size));
                }
            }
            return Ok(());
        }
        match self.shape(&result) {
            Shape::Float(_) => self.state.set(V0, Value::Expr(value)),
            Shape::Pointer => {
                let value = self.pointer(value, &result);
                self.state.set(0, value);
            }
            _ => self.state.set(0, Value::Expr(value)),
        }
        Ok(())
    }

    /// An expression as a value in the stack
    fn stored(&self, value: Expr, of: &Type) -> Value {
        match self.shape(of) {
            Shape::Struct => self.whole(value, of),
            Shape::Pointer => self.pointer(value, of),
            _ => Value::Expr(value),
        }
    }

    /// The stack contains what the method has written into the variables.
    fn reload(&mut self, cursor: Cursor) {
        for Reload { offset, size, variable, of } in cursor.reloads {
            let value = self.stored(Expr::Variable(variable), &of);
            self.write_stack(offset, size, value);
        }
    }

    /// Uses a variable instead of an object without a constructor.
    fn replace_new(&mut self, old: &Value, object: &Expr) {
        self.state.replace(&mut |value| {
            if value == old {
                *value = Value::Expr(object.clone());
            }
        });
    }

    /// Creates an object whose constructor was inlined.
    pub fn finish_new(&mut self, value: &Value) -> Lift<Expr> {
        let Value::New(of, _) = value else { return Err(gap("a new object")) };
        let (method, arguments) = match self.find_method(of, ".ctor", 0) {
            Some(method) => (method, Vec::new()),
            // The number of the start is also written into its field.
            None => match self.find_method(of, ".ctor", 1).filter(|m| m.parameters[0] == Type::Primitive(Primitive::I32)) {
                Some(method) if is_iterator(self.context.code, of) => (method, vec![Expr::int(0)]),
                _ => return Err(gap(&format!("an inlined constructor of {}", self.name_of(of)))),
            },
        };
        let object = self.keep_as(Expr::New(method, arguments, Vec::new()), of.clone());
        self.replace_new(value, &object);
        Ok(object)
    }
}

/// Whether objects of a class run a method with `yield`
pub fn is_iterator(code: &Code, of: &Type) -> bool {
    code.definition(of).is_some_and(|id| code.get(id).name.contains(">d__"))
}
