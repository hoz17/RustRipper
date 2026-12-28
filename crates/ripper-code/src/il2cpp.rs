//! Finds the types of a game in the metadata and the program which IL2CPP created.

use std::collections::HashMap;
use std::sync::Arc;

use rayon::prelude::*;
use ripper_io::{Error, Reader, Result, bail};

use crate::binary::Binary;
use crate::metadata::{DefaultRow, Format, Metadata, compressed_i32, compressed_u32, text};
use crate::model::*;

/// The tables in the program
pub struct Il2Cpp {
    pub binary: Binary,
    pub metadata: Metadata,
    /// The addresses of the descriptions of types
    pub type_addresses: Vec<u64>,
    pub types: Vec<Type>,
    by_address: HashMap<u64, u32>,
    /// The code of each method, or 0
    pub method_addresses: Vec<u64>,
    pub modules: Vec<Module>,
    pub code_registration: CodeRegistration,
    pub metadata_registration: MetadataRegistration,
}

/// The code of an assembly
#[derive(Clone, Debug, Default)]
pub struct Module {
    pub name: String,
    pub method_count: u64,
    pub methods: u64,
    pub rgctx_range_count: u64,
    pub rgctx_ranges: u64,
    pub rgctx_count: u64,
    pub rgctxs: u64,
}

/// The table with the addresses of all functions. It has no symbol, so it is searched.
#[derive(Clone, Copy, Debug, Default)]
pub struct CodeRegistration {
    pub method_count: u64,
    pub methods: u64,
    pub generic_method_count: u64,
    pub generic_methods: u64,
    pub invoker_count: u64,
    pub invokers: u64,
    pub attribute_count: u64,
    pub attribute_generators: u64,
    pub module_count: u64,
    pub modules: u64,
}

/// The table with the addresses of all types and of the places of fields. It has no symbol, so it is searched.
#[derive(Clone, Copy, Debug, Default)]
pub struct MetadataRegistration {
    pub generic_class_count: u64,
    pub generic_classes: u64,
    pub generic_instance_count: u64,
    pub generic_instances: u64,
    pub generic_method_count: u64,
    pub generic_methods: u64,
    pub type_count: u64,
    pub types: u64,
    pub method_spec_count: u64,
    pub method_specs: u64,
    pub field_offset_count: u64,
    pub field_offsets: u64,
    pub type_size_count: u64,
    pub type_sizes: u64,
}

struct Words<'a> {
    binary: &'a Binary,
    address: u64,
}

impl Words<'_> {
    fn next(&mut self) -> Result<u64> {
        let value = self.binary.word(self.address)?;
        self.address += self.binary.pointer_size();
        Ok(value)
    }

    /// Numbers of elements have only 32 bits, and the rest is empty.
    fn count(&mut self) -> Result<u64> {
        Ok(self.next()? & 0xffff_ffff)
    }
}

const NO_CODE: &str = "the tables of IL2CPP were not found in the program. It could be protected";

impl CodeRegistration {
    fn size(format: Format) -> u64 {
        // The tables which all versions have
        let mut words = 10;
        for (is_there, count) in [
            (format <= Format(24, 15), 2),
            (Self::has_adjustors(format), 1),
            (format <= Format(24, 50), 2),
            (format >= Format(29, 10) && format != Format(31, 0), 2),
            (format >= Format(24, 30), 2),
            (format >= Format(24, 20), 2),
        ] {
            if is_there {
                words += count;
            }
        }
        words
    }

    fn has_adjustors(format: Format) -> bool {
        format >= Format(24, 50) && format != Format(27, 0)
    }

    fn read(binary: &Binary, address: u64, format: Format) -> Result<Self> {
        let mut r = Words { binary, address };
        let mut result = Self::default();
        if format <= Format(24, 15) {
            (result.method_count, result.methods) = (r.count()?, r.next()?);
        }
        (r.count()?, r.next()?);
        (result.generic_method_count, result.generic_methods) = (r.count()?, r.next()?);
        if Self::has_adjustors(format) {
            r.next()?;
        }
        (result.invoker_count, result.invokers) = (r.count()?, r.next()?);
        if format <= Format(24, 50) {
            (result.attribute_count, result.attribute_generators) = (r.count()?, r.next()?);
        }
        (r.count()?, r.next()?);
        if format >= Format(29, 10) && format != Format(31, 0) {
            (r.next()?, r.next()?);
        }
        (r.count()?, r.next()?);
        if format >= Format(24, 20) {
            if format >= Format(24, 30) {
                (r.count()?, r.next()?);
            }
            (result.module_count, result.modules) = (r.count()?, r.next()?);
        }
        Ok(result)
    }

    /// Finds the table by the list of modules, which has a pointer to the module of `mscorlib.dll`.
    fn find(binary: &Binary, metadata: &Metadata) -> Result<Self> {
        let (format, size) = (metadata.format, binary.pointer_size());
        if format <= Format(24, 15) {
            let count = metadata.methods.iter().map(|m| i64::from(m.code) + 1).max().unwrap_or(0) as u64;
            let is_table = |table: &Self| binary.is_code(binary.word(table.methods).unwrap_or(0)) && table.method_count == count;
            let mut candidates = binary.data_words().filter(|&(_, word)| word & 0xffff_ffff == count);
            return candidates
                .find_map(|(address, _)| Self::read(binary, address, format).ok().filter(is_table))
                .ok_or_else(|| Error::new(NO_CODE));
        }
        let mut names = Vec::new();
        for segment in &binary.segments {
            let mut data = &segment.data[..];
            let mut start = segment.address;
            while let Some(at) = data.windows(13).position(|w| w == b"mscorlib.dll\0") {
                names.push(start + at as u64);
                data = &data[at + 1..];
                start += at as u64 + 1;
            }
        }
        let point_to = |targets: &[u64]| -> Vec<u64> { binary.data_words().filter(|(_, w)| targets.contains(w)).map(|(a, _)| a).collect() };
        let modules = point_to(&names);
        let entries = point_to(&modules);
        let count = metadata.images.len() as u64;
        let is_list = |word: u64| entries.iter().any(|&e| e >= word && (e - word).is_multiple_of(size) && (e - word) / size < count);
        for (address, _) in binary.data_words().filter(|&(_, word)| is_list(word)) {
            if binary.word(address - size).is_ok_and(|n| n & 0xffff_ffff <= count && n & 0xffff_ffff > 0) {
                // The pointer to the list is the last word of the table.
                let start = address - (Self::size(format) - 1) * size;
                if let Ok(table) = Self::read(binary, start, format)
                    && table.modules == binary.word(address)?
                {
                    return Ok(table);
                }
            }
        }
        bail!("{NO_CODE}")
    }
}

impl MetadataRegistration {
    fn read(binary: &Binary, address: u64, format: Format) -> Result<Self> {
        let mut r = Words { binary, address };
        let has_methods = format < Format(108, 0);
        let mut result = Self::default();
        (result.generic_class_count, result.generic_classes) = (r.count()?, r.next()?);
        (result.generic_instance_count, result.generic_instances) = (r.count()?, r.next()?);
        if has_methods {
            (result.generic_method_count, result.generic_methods) = (r.count()?, r.next()?);
        }
        (result.type_count, result.types) = (r.count()?, r.next()?);
        if has_methods {
            (result.method_spec_count, result.method_specs) = (r.count()?, r.next()?);
        }
        (result.field_offset_count, result.field_offsets) = (r.count()?, r.next()?);
        (result.type_size_count, result.type_sizes) = (r.count()?, r.next()?);
        Ok(result)
    }

    /// Finds the table by the number of types, which is in it twice.
    fn find(binary: &Binary, metadata: &Metadata) -> Result<Self> {
        let (format, size, count) = (metadata.format, binary.pointer_size(), metadata.types.len() as u64);
        let before = if format < Format(108, 0) { 10 } else { 6 };
        for (address, _) in binary.data_words().filter(|&(_, word)| word & 0xffff_ffff == count) {
            let Ok(table) = Self::read(binary, address.wrapping_sub(before * size), format) else { continue };
            let is_valid = table.field_offset_count == count
                && table.type_size_count == count
                && table.type_count >= count
                && binary.words(table.types, table.type_count as usize).is_ok()
                && binary.words(table.type_sizes, count as usize).is_ok();
            if is_valid {
                return Ok(table);
            }
        }
        bail!("{NO_CODE}")
    }
}

impl Il2Cpp {
    pub fn new(binary: Binary, metadata: Metadata) -> Result<Self> {
        let code_registration = CodeRegistration::find(&binary, &metadata)?;
        let metadata_registration = MetadataRegistration::find(&binary, &metadata)?;
        let type_addresses = binary.words(metadata_registration.types, metadata_registration.type_count as usize)?;
        let mut result = Self {
            by_address: type_addresses.iter().enumerate().map(|(i, &a)| (a, i as u32)).collect(),
            types: Vec::new(),
            method_addresses: Vec::new(),
            modules: Vec::new(),
            binary,
            metadata,
            type_addresses,
            code_registration,
            metadata_registration,
        };
        result.types = result.type_addresses.par_iter().map(|&a| result.type_at(a, 0).unwrap_or(Type::OBJECT)).collect();
        result.find_methods()?;
        Ok(result)
    }

    fn find_methods(&mut self) -> Result<()> {
        let (binary, metadata, format) = (&self.binary, &self.metadata, self.metadata.format);
        self.method_addresses = vec![0; metadata.methods.len()];
        if format <= Format(24, 15) {
            let addresses = binary.words(self.code_registration.methods, self.code_registration.method_count as usize)?;
            for (address, method) in self.method_addresses.iter_mut().zip(&metadata.methods) {
                *address = usize::try_from(method.code).ok().and_then(|i| addresses.get(i)).copied().unwrap_or(0);
            }
            return Ok(());
        }
        for address in binary.words(self.code_registration.modules, self.code_registration.module_count as usize)? {
            let mut r = Words { binary, address };
            let mut module = Module { name: binary.text(r.next()?).unwrap_or_default().to_owned(), ..Default::default() };
            (module.method_count, module.methods) = (r.count()?, r.next()?);
            if CodeRegistration::has_adjustors(format) {
                (r.next()?, r.next()?);
            }
            if format < Format(108, 0) {
                r.next()?;
            }
            (r.next()?, r.next()?);
            if format < Format(108, 0) {
                (module.rgctx_range_count, module.rgctx_ranges) = (r.count()?, r.next()?);
                (module.rgctx_count, module.rgctxs) = (r.count()?, r.next()?);
            }
            self.modules.push(module);
        }
        for image in &metadata.images {
            let Some(module) = self.modules.iter().find(|m| m.name == image.name) else { continue };
            let addresses = binary.words(module.methods, module.method_count as usize)?;
            let types = metadata.types.iter().skip(image.first_type.max(0) as usize).take(image.type_count as usize);
            for i in types.flat_map(|t| metadata.method_range(t)) {
                let number = metadata.methods[i].token & 0xff_ffff;
                if number > 0 {
                    self.method_addresses[i] = addresses.get(number as usize - 1).copied().unwrap_or(0);
                }
            }
        }
        Ok(())
    }

    /// The type in the table of the program
    pub fn type_of(&self, index: i32) -> Type {
        usize::try_from(index).ok().and_then(|i| self.types.get(i)).cloned().unwrap_or(Type::OBJECT)
    }

    /// The number of the type whose description is at an address.
    pub fn type_index_at(&self, address: u64) -> Option<u32> {
        self.by_address.get(&address).copied()
    }

    /// Reads the description of a type.
    pub fn type_at(&self, address: u64, depth: u32) -> Result<Type> {
        if depth > 50 {
            bail!("a type contains itself");
        }
        let binary = &self.binary;
        let size = binary.pointer_size();
        let data = binary.word(address)?;
        let bits = binary.u32(address + size)?;
        let is_reference = bits >> if self.metadata.format >= Format(27, 20) { 29 } else { 30 } & 1 != 0;
        let number = (bits >> 16) as u8;
        let result = match number {
            0x11 | 0x12 => self.class(data)?,
            0x0f => Type::Pointer(Arc::new(self.type_at(data, depth + 1)?)),
            0x1d => Type::Array(Arc::new(self.type_at(data, depth + 1)?)),
            0x14 => Type::Matrix(Arc::new(self.type_at(binary.word(data)?, depth + 1)?), binary.bytes(data + size, 1)?[0]),
            0x13 | 0x1e => {
                let parameter =
                    self.metadata.generic_parameters.get(data as usize).ok_or_else(|| Error::new("a type parameter is missing"))?;
                if number == 0x13 { Type::TypeParameter(parameter.index) } else { Type::MethodParameter(parameter.index) }
            }
            0x15 => {
                let definition = if self.metadata.format >= Format(27, 0) {
                    self.type_at(binary.word(data)?, depth + 1)?
                } else {
                    self.class(binary.word(data)?)?
                };
                let arguments = self.instance(binary.word(data + size)?, depth + 1)?;
                Type::Generic(Arc::new((definition, arguments)))
            }
            0x1b => Type::FunctionPointer,
            _ => match Primitive::from_element_type(number) {
                Some(primitive) => Type::Primitive(primitive),
                None => bail!("the kind {number:#x} of types is not known"),
            },
        };
        Ok(if is_reference { Type::Reference(Arc::new(result)) } else { result })
    }

    fn class(&self, number: u64) -> Result<Type> {
        let number = number as u32;
        if number as usize >= self.metadata.types.len() {
            bail!("the type {number} does not exist");
        }
        Ok(Type::Class(number))
    }

    /// Reads a list of type arguments.
    pub fn instance(&self, address: u64, depth: u32) -> Result<Vec<Type>> {
        let count = self.binary.word(address)? & 0xffff_ffff;
        let types = self.binary.words(self.binary.word(address + self.binary.pointer_size())?, count as usize)?;
        types.into_iter().map(|t| self.type_at(t, depth)).collect()
    }

    /// Creates the types of the game. Their numbers are the same as in the metadata.
    pub fn to_code(&self) -> Code {
        let metadata = &self.metadata;
        let mut code = Code::default();
        let mut attributes = Attributes { il2cpp: self, ranges: Vec::new() };
        for image in &metadata.images {
            let types =
                image.first_type.max(0) as u32..(image.first_type.max(0) as u32 + image.type_count).min(metadata.types.len() as u32);
            let assembly = metadata.assemblies.get(image.assembly.max(0) as usize).cloned().unwrap_or_default();
            let references = (assembly.reference_start..assembly.reference_start + assembly.reference_count)
                .filter_map(|i| metadata.referenced_assemblies.get(i as usize))
                .filter_map(|&i| Some(metadata.assemblies.get(i as usize)?.name.clone()))
                .collect();
            attributes.ranges.push(attributes.sorted_range(image.attribute_start, image.attribute_count));
            code.assemblies.push(Assembly {
                name: image.name.strip_suffix(".dll").unwrap_or(&image.name).to_owned(),
                types,
                attributes: Vec::new(),
                references,
                is_engine: false,
            });
        }
        let mut image_of = vec![0; metadata.types.len()];
        for (i, assembly) in code.assemblies.iter().enumerate() {
            image_of[assembly.types.start as usize..assembly.types.end as usize].fill(i as u32);
        }
        let defaults = |rows: &[DefaultRow]| -> HashMap<i32, DefaultRow> { rows.iter().map(|d| (d.owner, *d)).collect() };
        let builder = Builder {
            il2cpp: self,
            attributes,
            field_defaults: defaults(&metadata.field_defaults),
            parameter_defaults: defaults(&metadata.parameter_defaults),
            image_of,
        };
        code.types = (0..metadata.types.len()).into_par_iter().map(|i| builder.build_type(i)).collect();
        for i in 0..code.assemblies.len() {
            let token = metadata.assemblies.get(metadata.images[i].assembly.max(0) as usize).map_or((0, -1), |a| (a.token, a.attribute));
            code.assemblies[i].attributes = builder.attributes.read(i as u32, token.0, token.1);
        }
        for id in 0..code.types.len() {
            for nested in code.types[id].nested.clone() {
                if let Some(t) = code.types.get_mut(nested as usize) {
                    t.declaring = Some(id as TypeId);
                }
            }
        }
        // Old versions do not say that a type is a delegate.
        code.index_names();
        let delegate = code.find(None, "System", "MulticastDelegate");
        for definition in &mut code.types {
            if definition.kind == Kind::Class && delegate.is_some() && definition.parent == delegate.map(Type::Class) {
                definition.kind = Kind::Delegate;
            }
        }
        crate::unmanaged::mark(&mut code);
        code
    }
}

struct Builder<'a> {
    il2cpp: &'a Il2Cpp,
    attributes: Attributes<'a>,
    field_defaults: HashMap<i32, DefaultRow>,
    parameter_defaults: HashMap<i32, DefaultRow>,
    image_of: Vec<u32>,
}

impl Builder<'_> {
    fn name(&self, offset: i32) -> Arc<str> {
        self.il2cpp.metadata.string(offset).into()
    }

    fn generic_parameters(&self, container: i32) -> Vec<GenericParameter> {
        let metadata = &self.il2cpp.metadata;
        let Some(container) = usize::try_from(container).ok().and_then(|i| metadata.generic_containers.get(i)) else { return Vec::new() };
        let first = container.first.max(0) as usize;
        let rows = metadata.generic_parameters.iter().skip(first).take(container.count as usize);
        rows.map(|row| {
            let constraints =
                metadata.constraints.iter().skip(row.first_constraint.max(0) as usize).take(row.constraint_count.max(0) as usize);
            GenericParameter {
                name: self.name(row.name),
                flags: row.flags,
                constraints: constraints.map(|&t| self.il2cpp.type_of(t)).collect(),
                attributes: Vec::new(),
            }
        })
        .collect()
    }

    fn constant(&self, defaults: &HashMap<i32, DefaultRow>, owner: i32) -> Option<Constant> {
        let row = defaults.get(&owner)?;
        let metadata = &self.il2cpp.metadata;
        if row.data < 0 {
            return Some(Constant::Null);
        }
        let mut reader = Reader::little(metadata.default_data(row.data));
        let primitive = match self.il2cpp.type_of(row.type_index) {
            Type::Primitive(primitive) => primitive,
            Type::Class(id) if metadata.types[id as usize].is_enum() => self.il2cpp.enum_type(id)?,
            // The data of arrays, which is not a constant in the source code
            _ => return None,
        };
        self.il2cpp.read_constant(&mut reader, primitive).ok()
    }

    fn build_type(&self, id: usize) -> TypeDef {
        let (il2cpp, metadata) = (self.il2cpp, &self.il2cpp.metadata);
        let row = &metadata.types[id];
        let image = self.image_of[id];
        let take = |first: i32, count: u16| first.max(0) as usize..first.max(0) as usize + usize::from(count);
        let first_method = row.first_method;
        let local = |method: i32| (method >= 0).then_some(method as u32);
        // The places of fields are only a part of the source code if they were chosen there.
        let offsets = (row.flags & type_flags::EXPLICIT != 0 && row.generic_container < 0)
            .then(|| il2cpp.binary.word(il2cpp.metadata_registration.field_offsets + id as u64 * il2cpp.binary.pointer_size()).ok())
            .flatten()
            .filter(|table| *table != 0);
        let header = if row.is_value_type() { 2 * il2cpp.binary.pointer_size() as u32 } else { 0 };
        let offset = |index: usize, flags: u16| {
            let offset = il2cpp.binary.u32(offsets? + index as u64 * 4).ok()?;
            let is_static = flags & (field_flags::STATIC | field_flags::CONSTANT) != 0;
            offset.checked_sub(header).filter(|_| !is_static)
        };
        let fields = take(row.first_field, row.field_count).filter_map(|i| {
            let field = metadata.fields.get(i)?;
            let address = *il2cpp.type_addresses.get(usize::try_from(field.type_index).ok()?)?;
            let flags = il2cpp.binary.u32(address + il2cpp.binary.pointer_size()).unwrap_or(0) as u16;
            Some(Field {
                name: self.name(field.name),
                flags,
                field_type: il2cpp.type_of(field.type_index),
                is_volatile: false,
                constant: if flags & field_flags::CONSTANT != 0 { self.constant(&self.field_defaults, i as i32) } else { None },
                offset: offset(i - row.first_field.max(0) as usize, flags),
                attributes: self.attributes.read(image, field.token, field.attribute),
            })
        });
        let kind = match row.flags & type_flags::INTERFACE != 0 {
            true => Kind::Interface,
            false if row.is_enum() => Kind::Enum,
            false if row.is_value_type() => Kind::Struct,
            false => Kind::Class,
        };
        TypeDef {
            assembly: image,
            namespace: self.name(row.namespace),
            name: self.name(row.name),
            flags: row.flags,
            kind,
            parent: (row.parent >= 0).then(|| il2cpp.type_of(row.parent)),
            interfaces: take(row.first_interface, row.interface_count)
                .filter_map(|i| Some(il2cpp.type_of(*metadata.interfaces.get(i)?)))
                .collect(),
            generic_parameters: self.generic_parameters(row.generic_container),
            declaring: None,
            nested: take(row.first_nested, row.nested_count).filter_map(|i| Some(*metadata.nested_types.get(i)? as TypeId)).collect(),
            fields: fields.collect(),
            methods: metadata.method_range(row).map(|i| self.build_method(i, first_method, row.method_count, image)).collect(),
            properties: take(row.first_property, row.property_count)
                .filter_map(|i| {
                    let property = metadata.properties.get(i)?;
                    let (getter, setter) = (local(property.getter), local(property.setter));
                    let method = |local: Option<u32>| metadata.methods.get(first_method as usize + local? as usize);
                    let property_type = match (method(getter), method(setter)) {
                        (Some(getter), _) => il2cpp.type_of(getter.return_type),
                        (None, Some(setter)) => {
                            let last = setter.first_parameter + i32::from(setter.parameter_count) - 1;
                            il2cpp.type_of(metadata.parameters.get(last as usize).map_or(-1, |p| p.type_index))
                        }
                        _ => return None,
                    };
                    let attributes = self.attributes.read(image, property.token, property.attribute);
                    Some(Property { name: self.name(property.name), property_type, getter, setter, attributes })
                })
                .collect(),
            events: take(row.first_event, row.event_count)
                .filter_map(|i| {
                    let event = metadata.events.get(i)?;
                    Some(Event {
                        name: self.name(event.name),
                        event_type: il2cpp.type_of(event.type_index),
                        adder: local(event.adder),
                        remover: local(event.remover),
                        attributes: self.attributes.read(image, event.token, event.attribute),
                    })
                })
                .collect(),
            attributes: self.attributes.read(image, row.token, row.attribute),
        }
    }

    fn build_method(&self, id: usize, first: i32, count: u16, image: u32) -> Method {
        let (il2cpp, metadata) = (self.il2cpp, &self.il2cpp.metadata);
        debug_assert!(id >= first.max(0) as usize && id < first.max(0) as usize + usize::from(count));
        let row = &metadata.methods[id];
        let parameters = (0..i32::from(row.parameter_count)).map(|i| {
            let number = row.first_parameter + i;
            let parameter = if row.first_parameter < 0 { None } else { metadata.parameters.get(number as usize) };
            let Some(parameter) = parameter else {
                return Parameter {
                    name: format!("p{i}").into(),
                    flags: 0,
                    parameter_type: Type::OBJECT,
                    default: None,
                    attributes: Vec::new(),
                };
            };
            let address = il2cpp.type_addresses.get(parameter.type_index.max(0) as usize).copied().unwrap_or(0);
            Parameter {
                name: self.name(parameter.name),
                flags: il2cpp.binary.u32(address + il2cpp.binary.pointer_size()).unwrap_or(0) as u16,
                parameter_type: il2cpp.type_of(parameter.type_index),
                default: self.constant(&self.parameter_defaults, number),
                attributes: self.attributes.read(image, parameter.token, parameter.attribute),
            }
        });
        let address = il2cpp.method_addresses[id];
        // The flags for functions of the engine and for methods which are created at runtime, such as those of delegates
        let is_external = row.flags & method_flags::EXTERNAL != 0 || row.implementation & 0x1003 != 0;
        Method {
            name: self.name(row.name),
            flags: row.flags,
            implementation: row.implementation,
            return_type: il2cpp.type_of(row.return_type),
            parameters: parameters.collect(),
            generic_parameters: self.generic_parameters(row.generic_container),
            attributes: self.attributes.read(image, row.token, row.attribute),
            return_attributes: if row.return_token == 0 { Vec::new() } else { self.attributes.read(image, row.return_token, -1) },
            overrides: Vec::new(),
            import: None,
            // Functions of the engine or of other libraries have no code in .NET.
            body: if address == 0 || is_external { Body::None } else { Body::Native(address) },
        }
    }
}

impl Il2Cpp {
    /// The type of the values of an enumeration
    fn enum_type(&self, id: TypeId) -> Option<Primitive> {
        let row = &self.metadata.types[id as usize];
        let fields = self.metadata.fields.get(row.first_field.max(0) as usize..)?;
        // The only field which is not a constant
        let value = fields.iter().take(row.field_count.into()).find(|f| self.metadata.string(f.name) == "value__")?;
        match self.type_of(value.type_index) {
            Type::Primitive(primitive) => Some(primitive),
            _ => None,
        }
    }

    fn read_constant(&self, r: &mut Reader, primitive: Primitive) -> Result<Constant> {
        let is_compressed = self.metadata.format >= Format(29, 0);
        Ok(match primitive {
            Primitive::Bool => Constant::Bool(r.u8()? != 0),
            Primitive::Char => Constant::Char(r.u16()?),
            Primitive::I8 => Constant::I8(r.i8()?),
            Primitive::U8 => Constant::U8(r.u8()?),
            Primitive::I16 => Constant::I16(r.i16()?),
            Primitive::U16 => Constant::U16(r.u16()?),
            Primitive::I32 if is_compressed => Constant::I32(compressed_i32(r)?),
            Primitive::U32 if is_compressed => Constant::U32(compressed_u32(r)?),
            Primitive::I32 => Constant::I32(r.i32()?),
            Primitive::U32 => Constant::U32(r.u32()?),
            Primitive::I64 => Constant::I64(r.i64()?),
            Primitive::U64 => Constant::U64(r.u64()?),
            Primitive::F32 => Constant::F32(r.f32()?),
            Primitive::F64 => Constant::F64(r.f64()?),
            Primitive::String => {
                let length = if is_compressed { compressed_i32(r)? } else { r.i32()? };
                if length < 0 { Constant::Null } else { Constant::String(text(r, length)?) }
            }
            other => bail!("{other:?} is not the type of a constant"),
        })
    }
}

struct Attributes<'a> {
    il2cpp: &'a Il2Cpp,
    /// The attributes of each assembly, sorted by token: `(token, index)`
    ranges: Vec<Vec<(u32, u32)>>,
}

impl Attributes<'_> {
    fn sorted_range(&self, start: i32, count: u32) -> Vec<(u32, u32)> {
        if self.il2cpp.metadata.format <= Format(24, 0) {
            return Vec::new();
        }
        let rows = self.il2cpp.metadata.attribute_ranges.iter().enumerate().skip(start.max(0) as usize).take(count as usize);
        let mut result: Vec<_> = rows.map(|(i, row)| (row.0, i as u32)).collect();
        result.sort_unstable();
        result
    }

    fn read(&self, image: u32, token: u32, number: i32) -> Vec<Attribute> {
        let metadata = &self.il2cpp.metadata;
        let index = if metadata.format <= Format(24, 0) {
            usize::try_from(number).ok()
        } else {
            let range = self.ranges.get(image as usize).map_or(&[][..], |r| r);
            range.binary_search_by_key(&token, |r| r.0).ok().map(|i| range[i].1 as usize)
        };
        let Some(row) = index.and_then(|i| metadata.attribute_ranges.get(i)) else { return Vec::new() };
        if metadata.format < Format(29, 0) {
            let types = metadata.attribute_types.iter().skip(row.1 as usize).take(row.2 as usize);
            return types
                .map(|&t| Attribute {
                    attribute_type: self.il2cpp.type_of(t),
                    arguments: Vec::new(),
                    named: Vec::new(),
                    // Without arguments it is complete only if there is a constructor without parameters.
                    is_complete: self.has_simple_constructor(t),
                })
                .collect();
        }
        let end = index.and_then(|i| metadata.attribute_ranges.get(i + 1)).map_or(u32::MAX, |r| r.1);
        let mut result = Vec::new();
        // Whatever was read before an error is still right.
        let _ = self.read_data(metadata.attribute_data(row.1, end), &mut result);
        result
    }

    fn has_simple_constructor(&self, index: i32) -> bool {
        let metadata = &self.il2cpp.metadata;
        let Type::Class(id) = self.il2cpp.type_of(index) else { return false };
        let mut constructors = metadata
            .method_range(&metadata.types[id as usize])
            .map(|i| &metadata.methods[i])
            .filter(|m| metadata.string(m.name) == ".ctor");
        constructors.all(|m| m.parameter_count == 0)
    }

    fn read_data(&self, data: &[u8], result: &mut Vec<Attribute>) -> Result<()> {
        let metadata = &self.il2cpp.metadata;
        let mut r = Reader::little(data);
        let count = compressed_u32(&mut r)? as usize;
        let constructors = (0..count.min(data.len() / 4)).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        for constructor in constructors {
            // New versions have the kind of the number in the upper bits.
            let method = if metadata.format >= Format(104, 0) { (constructor & 0x1fff_ffff) >> 1 } else { constructor };
            let declaring =
                metadata.methods.get(method as usize).map(|m| m.declaring).ok_or_else(|| Error::new("a constructor is missing"))?;
            let (arguments, fields, properties) = (compressed_u32(&mut r)?, compressed_u32(&mut r)?, compressed_u32(&mut r)?);
            let mut attribute =
                Attribute { attribute_type: Type::Class(declaring as TypeId), arguments: Vec::new(), named: Vec::new(), is_complete: true };
            for _ in 0..arguments {
                attribute.arguments.push(self.read_argument(&mut r)?);
            }
            for i in 0..fields.saturating_add(properties) {
                let value = self.read_argument(&mut r)?;
                let mut member = compressed_i32(&mut r)?;
                let mut owner = declaring;
                if member < 0 {
                    member = -(member + 1);
                    let number = compressed_u32(&mut r)?;
                    owner = match self.il2cpp.types.get(number as usize) {
                        Some(Type::Class(id)) if metadata.format >= Format(104, 0) => *id as i32,
                        _ => number as i32,
                    };
                }
                let owner = metadata.types.get(owner as usize).ok_or_else(|| Error::new("the type of a member is missing"))?;
                let name = if i < fields {
                    metadata.fields.get((owner.first_field + member) as usize).map(|f| f.name)
                } else {
                    metadata.properties.get((owner.first_property + member) as usize).map(|p| p.name)
                };
                attribute.named.push((metadata.string(name.unwrap_or(0)).into(), value));
            }
            result.push(attribute);
        }
        Ok(())
    }

    fn read_argument(&self, r: &mut Reader) -> Result<Argument> {
        let kind = r.u8()?;
        self.read_argument_of(r, kind, None)
    }

    fn read_argument_of(&self, r: &mut Reader, kind: u8, enum_type: Option<(Type, Primitive)>) -> Result<Argument> {
        if let Some((enumeration, primitive)) = enum_type {
            return Ok(Argument::Enum(enumeration, self.il2cpp.read_constant(r, primitive)?));
        }
        Ok(match kind {
            0x55 => {
                let (enumeration, primitive) = self.read_enum(r)?;
                Argument::Enum(enumeration, self.il2cpp.read_constant(r, primitive)?)
            }
            0x1d => {
                let count = compressed_i32(r)?;
                if count == -1 {
                    return Ok(Argument::Constant(Constant::Null));
                }
                let kind = r.u8()?;
                let enumeration = if kind == 0x55 { Some(self.read_enum(r)?) } else { None };
                let has_kinds = r.u8()? != 0;
                let mut items = Vec::new();
                for _ in 0..count {
                    let kind = if has_kinds { r.u8()? } else { kind };
                    items.push(self.read_argument_of(r, kind, enumeration.clone())?);
                }
                let element = match (enumeration, kind) {
                    (Some((enumeration, _)), _) => Some(enumeration),
                    (None, 0xff) => None,
                    (None, kind) => Primitive::from_element_type(kind).map(Type::Primitive),
                };
                Argument::Array(element, items)
            }
            0xff => match compressed_i32(r)? {
                -1 => Argument::Constant(Constant::Null),
                index => Argument::Type(self.il2cpp.type_of(index)),
            },
            kind => match Primitive::from_element_type(kind) {
                Some(primitive) => Argument::Constant(self.il2cpp.read_constant(r, primitive)?),
                None => bail!("the kind {kind:#x} of arguments is not known"),
            },
        })
    }

    fn read_enum(&self, r: &mut Reader) -> Result<(Type, Primitive)> {
        let enumeration = self.il2cpp.type_of(compressed_i32(r)?);
        let Type::Class(id) = enumeration else { bail!("an enumeration is missing") };
        let primitive = self.il2cpp.enum_type(id).ok_or_else(|| Error::new("an enumeration has no type"))?;
        Ok((enumeration, primitive))
    }
}
