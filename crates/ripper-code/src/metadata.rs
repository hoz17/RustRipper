//! `global-metadata.dat`, which has the names of all types and members of a game made with IL2CPP.

use ripper_io::{Bytes, Error, Reader, Result, UnityVersion, bail};

const MAGIC: u32 = 0xfab1_1baf;

/// The version of the format. The numbers after the point are not in the file, but follow from the version of Unity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Format(pub u16, pub u16);

impl Format {
    fn find(number: u32, unity: UnityVersion) -> Result<Self> {
        let from = |major, minor, build| unity >= UnityVersion::new(major, minor, build);
        let minor = match number {
            24 if from(2020, 1, 11) => 40,
            24 if from(2020, 1, 0) => 30,
            24 if from(2019, 4, 21) => 50,
            24 if from(2019, 4, 15) => 40,
            24 if from(2019, 3, 7) => 30,
            24 if from(2019, 1, 0) => 20,
            24 if from(2018, 4, 34) => 15,
            24 if from(2018, 3, 0) => 10,
            27 if from(2021, 1, 0) => 20,
            27 if from(2020, 2, 4) => 10,
            29 if from(2022, 1, 0) => 10,
            31 if from(2022, 3, 33) => 10,
            106 | 107 if from(6000, 6, 0) => 10,
            23..=112 => 0,
            other => bail!("version {other} of the metadata is not supported"),
        };
        Ok(Self(if number == 107 { 106 } else { number as u16 }, minor))
    }
}

/// The parts of the file in their order, with the versions which have them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
#[expect(dead_code, reason = "the unused parts are needed for the order")]
enum Section {
    StringLiterals,
    StringLiteralData,
    Strings,
    Events,
    Properties,
    MethodSignatures,
    Methods,
    ParameterDefaults,
    FieldDefaults,
    DefaultData,
    FieldMarshaledSizes,
    Parameters,
    Fields,
    GenericParameters,
    GenericConstraints,
    GenericContainers,
    NestedTypes,
    Interfaces,
    VtableMethods,
    InterfaceOffsets,
    Types,
    TypeInlineArrays,
    TypeExplicitSizes,
    RgctxEntries,
    Images,
    Assemblies,
    UsageLists,
    UsagePairs,
    FieldReferences,
    ReferencedAssemblies,
    AttributeTypeRanges,
    AttributeTypes,
    AttributeData,
    AttributeDataRanges,
    CallParameterTypes,
    CallParameterRanges,
    WindowsTypeNames,
    WindowsStrings,
    ExportedTypes,
    MethodSpecsOnGenericType,
    GenericMethodSpecsOnType,
    MethodSpecs,
    GenericMethodFunctions,
    GenericMethodFunctionsWithAdjustor,
    InvokerIndices,
    RgctxRanges,
    RgctxValues,
    StaticConstructorTypes,
    GeneratedMethodTypes,
    GeneratedMethodTokens,
}

const SECTION_COUNT: usize = Section::GeneratedMethodTokens as usize + 1;

impl Section {
    fn is_in(index: usize, format: Format) -> bool {
        let at = |section: Section| index == section as usize;
        if at(Section::MethodSignatures) || at(Section::TypeExplicitSizes) || index >= Section::GeneratedMethodTypes as usize {
            format >= Format(112, 0)
        } else if at(Section::TypeInlineArrays) {
            format >= Format(104, 0)
        } else if at(Section::RgctxEntries) {
            format <= Format(24, 15)
        } else if at(Section::UsageLists) || at(Section::UsagePairs) {
            format < Format(27, 0)
        } else if at(Section::AttributeTypeRanges) || at(Section::AttributeTypes) {
            format < Format(29, 0)
        } else if at(Section::AttributeData) || at(Section::AttributeDataRanges) {
            format >= Format(29, 0)
        } else if at(Section::WindowsStrings) {
            format >= Format(27, 0)
        } else if at(Section::ExportedTypes) {
            format >= Format(24, 0)
        } else if index >= Section::MethodSpecsOnGenericType as usize {
            format >= Format(108, 0)
        } else {
            true
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Area {
    offset: usize,
    size: usize,
    count: usize,
}

/// New versions store numbers of elements with as few bytes as possible.
#[derive(Clone, Copy, Debug)]
struct Widths {
    type_index: usize,
    type_definition: usize,
    generic_container: usize,
    parameter: usize,
    interface_offset: usize,
    event: usize,
    property: usize,
    nested_type: usize,
    method: usize,
    generic_parameter: usize,
    field: usize,
    default_data: usize,
    generic_instance: usize,
    method_spec: usize,
    generic_method_pointer: usize,
    invoker: usize,
}

/// The content of the file. The order and size of its tables depend on the version.
pub struct Metadata {
    pub format: Format,
    data: Bytes,
    areas: [Area; SECTION_COUNT],
    widths: Widths,
    pub images: Vec<ImageDef>,
    pub assemblies: Vec<AssemblyDef>,
    pub types: Vec<TypeRow>,
    pub methods: Vec<MethodRow>,
    pub parameters: Vec<ParameterRow>,
    pub fields: Vec<FieldRow>,
    pub properties: Vec<PropertyRow>,
    pub events: Vec<EventRow>,
    pub generic_containers: Vec<GenericContainerRow>,
    pub generic_parameters: Vec<GenericParameterRow>,
    pub field_defaults: Vec<DefaultRow>,
    pub parameter_defaults: Vec<DefaultRow>,
    pub nested_types: Vec<i32>,
    /// Numbers of types in the table of the program
    pub interfaces: Vec<i32>,
    pub constraints: Vec<i32>,
    pub referenced_assemblies: Vec<i32>,
    /// `(token, start)`, or `(token, start, count)` before version 29
    pub attribute_ranges: Vec<(u32, u32, u32)>,
    pub attribute_types: Vec<i32>,
    /// The method for each place in the tables of virtual methods
    pub vtable: Vec<u32>,
    pub interface_offsets: Vec<(i32, i32)>,
    /// The fields which the code uses as a whole: the number of the type in the program and that of the field in the type
    pub field_references: Vec<(i32, i32)>,
}

#[derive(Clone, Debug, Default)]
pub struct ImageDef {
    pub name: String,
    pub assembly: i32,
    pub first_type: i32,
    pub type_count: u32,
    pub attribute_start: i32,
    pub attribute_count: u32,
    pub rgctx_start: i32,
    pub rgctx_count: u32,
    field_start: i32,
    property_start: i32,
    event_start: i32,
    method_start: i32,
}

#[derive(Clone, Debug, Default)]
pub struct AssemblyDef {
    pub name: String,
    pub image: i32,
    pub token: u32,
    pub attribute: i32,
    pub reference_start: i32,
    pub reference_count: i32,
    pub version: [i32; 4],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TypeRow {
    pub name: i32,
    pub namespace: i32,
    pub attribute: i32,
    pub by_value_type: i32,
    pub declaring: i32,
    pub parent: i32,
    /// The type of the values of an enumeration, only before version 35
    pub element: i32,
    pub generic_container: i32,
    pub flags: u32,
    pub first_field: i32,
    pub first_method: i32,
    pub first_event: i32,
    pub first_property: i32,
    pub first_nested: i32,
    pub first_interface: i32,
    pub first_vtable: i32,
    pub first_interface_offset: i32,
    pub method_count: u16,
    pub property_count: u16,
    pub field_count: u16,
    pub event_count: u16,
    pub nested_count: u16,
    pub vtable_count: u16,
    pub interface_count: u16,
    pub interface_offset_count: u16,
    pub bits: u32,
    pub token: u32,
}

impl TypeRow {
    pub fn is_value_type(&self) -> bool {
        self.bits & 1 != 0
    }

    pub fn is_enum(&self) -> bool {
        self.bits & 2 != 0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MethodRow {
    pub name: i32,
    pub declaring: i32,
    pub return_type: i32,
    pub return_token: u32,
    pub first_parameter: i32,
    pub attribute: i32,
    pub generic_container: i32,
    /// The number of the code, only before version 24.2
    pub code: i32,
    pub rgctx_start: i32,
    pub rgctx_count: i32,
    pub token: u32,
    pub flags: u16,
    pub implementation: u16,
    pub slot: u16,
    pub parameter_count: u16,
    signature: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ParameterRow {
    pub name: i32,
    pub token: u32,
    pub attribute: i32,
    pub type_index: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FieldRow {
    pub name: i32,
    pub type_index: i32,
    pub attribute: i32,
    pub token: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PropertyRow {
    pub name: i32,
    pub getter: i32,
    pub setter: i32,
    pub attribute: i32,
    pub token: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EventRow {
    pub name: i32,
    pub type_index: i32,
    pub adder: i32,
    pub remover: i32,
    pub attribute: i32,
    pub token: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GenericContainerRow {
    pub owner: i32,
    pub count: u32,
    pub is_method: bool,
    pub first: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GenericParameterRow {
    pub container: i32,
    pub name: i32,
    pub first_constraint: i16,
    pub constraint_count: i16,
    pub index: u16,
    pub flags: u16,
}

/// The value of a constant or an optional parameter
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultRow {
    pub owner: i32,
    pub type_index: i32,
    pub data: i32,
}

fn index_width(count: usize) -> usize {
    match count {
        0..=0xff => 1,
        0x100..=0xffff => 2,
        _ => 4,
    }
}

/// Reads the number of an element. -1 means that there is none.
fn index(reader: &mut Reader, width: usize) -> Result<i32> {
    Ok(match width {
        1 => match reader.u8()? {
            u8::MAX => -1,
            value => value.into(),
        },
        2 => match reader.u16()? {
            u16::MAX => -1,
            value => value.into(),
        },
        _ => reader.i32()?,
    })
}

impl Metadata {
    pub fn read(data: Bytes, unity: UnityVersion) -> Result<Self> {
        let mut reader = Reader::little(&data);
        if reader.u32()? != MAGIC {
            bail!("the metadata is encrypted or damaged");
        }
        let format = Format::find(reader.u32()?, unity)?;
        let mut areas = [Area::default(); SECTION_COUNT];
        for (i, area) in areas.iter_mut().enumerate() {
            if Section::is_in(i, format) {
                area.offset = reader.i32()?.max(0) as usize;
                area.size = reader.i32()?.max(0) as usize;
                if format >= Format(38, 0) {
                    area.count = reader.i32()?.max(0) as usize;
                }
                if area.offset + area.size > data.len() {
                    bail!("the metadata is encrypted or damaged");
                }
            }
        }
        let widths = Self::find_widths(&areas, format);
        let mut result = Self {
            format,
            data: data.clone(),
            areas,
            widths,
            images: Vec::new(),
            assemblies: Vec::new(),
            types: Vec::new(),
            methods: Vec::new(),
            parameters: Vec::new(),
            fields: Vec::new(),
            properties: Vec::new(),
            events: Vec::new(),
            generic_containers: Vec::new(),
            generic_parameters: Vec::new(),
            field_defaults: Vec::new(),
            parameter_defaults: Vec::new(),
            nested_types: Vec::new(),
            interfaces: Vec::new(),
            constraints: Vec::new(),
            referenced_assemblies: Vec::new(),
            attribute_ranges: Vec::new(),
            attribute_types: Vec::new(),
            vtable: Vec::new(),
            interface_offsets: Vec::new(),
            field_references: Vec::new(),
        };
        result.read_tables()?;
        // Some games only encrypt what follows after the header.
        let count = result.types.len() as i64;
        let is_valid = |image: &ImageDef| {
            image.type_count == 0 || image.first_type >= 0 && i64::from(image.first_type) + i64::from(image.type_count) <= count
        };
        if !result.images.iter().all(is_valid) {
            bail!("global-metadata.dat is encrypted or damaged");
        }
        Ok(result)
    }

    fn find_widths(areas: &[Area; SECTION_COUNT], format: Format) -> Widths {
        let area = |section: Section| areas[section as usize];
        let since = |version: u16, section: Section| if format.0 >= version { index_width(area(section).count) } else { 4 };
        let element = |section: Section| area(section).size.checked_div(area(section).count).unwrap_or(0);
        let mut widths = Widths {
            type_index: 4,
            type_definition: since(38, Section::Types),
            generic_container: since(38, Section::GenericContainers),
            parameter: since(39, Section::Parameters),
            interface_offset: since(104, Section::InterfaceOffsets),
            event: since(104, Section::Events),
            property: since(104, Section::Properties),
            nested_type: since(104, Section::NestedTypes),
            method: since(105, Section::Methods),
            generic_parameter: since(106, Section::GenericParameters),
            field: since(106, Section::Fields),
            default_data: since(106, Section::DefaultData),
            generic_instance: 4,
            method_spec: 4,
            generic_method_pointer: 4,
            invoker: 4,
        };
        if format.0 >= 38 {
            // The number of types is only in the program, but this table has pairs of a type and four bytes.
            widths.type_index = element(Section::InterfaceOffsets).saturating_sub(4).clamp(1, 4);
        }
        if format.0 >= 108 {
            let [on_type, on_method, both] = [Section::MethodSpecsOnGenericType, Section::GenericMethodSpecsOnType, Section::MethodSpecs]
                .map(|s| (area(s).count, element(s)));
            widths.generic_instance = match (on_type, on_method, both) {
                ((1.., size), ..) | (_, (1.., size), _) => size.saturating_sub(widths.method),
                (.., (1.., size)) => size.saturating_sub(widths.method) / 2,
                _ => 4,
            };
            widths.method_spec = index_width(on_type.0 + on_method.0 + both.0);
            if area(Section::InvokerIndices).count > 0 {
                widths.invoker = element(Section::InvokerIndices);
            }
            if area(Section::GenericMethodFunctions).count > 0 {
                widths.generic_method_pointer =
                    element(Section::GenericMethodFunctions).saturating_sub(widths.method_spec + widths.invoker);
            }
        }
        widths
    }

    fn table<T>(&self, section: Section, mut read: impl FnMut(&mut Reader) -> Result<T>) -> Result<Vec<T>> {
        let area = self.areas[section as usize];
        let data = &self.data[area.offset..area.offset + area.size];
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let mut reader = Reader::little(data);
        let first = read(&mut reader).map_err(|e| e.within(format!("{section:?}")))?;
        let size = reader.position();
        if size == 0 {
            return Ok(Vec::new());
        }
        let count = data.len() / size;
        if area.count != 0 && area.count != count {
            bail!("the table {section:?} has {} elements, but its size is for {count}", area.count);
        }
        let mut result = Vec::with_capacity(count);
        result.push(first);
        for _ in 1..count {
            result.push(read(&mut reader)?);
        }
        Ok(result)
    }

    /// Reads a table which has only numbers of elements.
    fn index_table(&self, section: Section) -> Result<Vec<i32>> {
        let area = self.areas[section as usize];
        let width = area.size.checked_div(area.count).unwrap_or(4);
        self.table(section, |r| index(r, width))
    }

    fn read_tables(&mut self) -> Result<()> {
        let (format, w) = (self.format, self.widths);
        let has_attributes = format <= Format(24, 0);
        let has_tokens = format < Format(112, 0);
        let attribute = |r: &mut Reader| if has_attributes { r.i32() } else { Ok(-1) };
        let token = |r: &mut Reader| if has_tokens { r.u32() } else { Ok(0) };
        let mut images = self.table(Section::Images, |r| {
            let name = r.i32()?;
            let mut image =
                ImageDef { assembly: r.i32()?, first_type: index(r, w.type_definition)?, type_count: r.u32()?, ..Default::default() };
            if format >= Format(24, 0) {
                index(r, w.type_definition)?;
                r.u32()?;
            }
            index(r, w.method)?;
            r.u32()?;
            if format >= Format(24, 10) {
                (image.attribute_start, image.attribute_count) = (r.i32()?, r.u32()?);
            }
            if format >= Format(108, 0) {
                r.i32()?;
                (image.rgctx_start, image.rgctx_count) = (r.i32()?, r.u32()?);
                index(r, w.type_definition)?;
                r.u32()?;
            }
            if format >= Format(112, 0) {
                (image.field_start, image.property_start, image.event_start) = (r.i32()?, r.i32()?, r.i32()?);
                image.method_start = index(r, w.method)?;
            }
            Ok((name, image))
        })?;
        for (name, image) in &mut images {
            image.name = self.string(*name);
        }
        self.images = images.into_iter().map(|(_, image)| image).collect();
        let mut assemblies = self.table(Section::Assemblies, |r| {
            let mut assembly = AssemblyDef { image: r.i32()?, attribute: -1, ..Default::default() };
            if format >= Format(24, 10) {
                assembly.token = r.u32()?;
            }
            if format >= Format(38, 0) {
                r.u32()?;
            }
            if has_attributes {
                assembly.attribute = r.i32()?;
            }
            (assembly.reference_start, assembly.reference_count) = (r.i32()?, r.i32()?);
            let name = r.i32()?;
            r.i32()?;
            if format <= Format(24, 30) && format != Format(24, 15) {
                r.i32()?;
            }
            // The public key, the algorithm and length of its hash and the flags
            for _ in 0..4 {
                r.i32()?;
            }
            for part in &mut assembly.version {
                *part = r.i32()?;
            }
            r.u64()?;
            Ok((name, assembly))
        })?;
        for (name, assembly) in &mut assemblies {
            assembly.name = self.string(*name);
        }
        self.assemblies = assemblies.into_iter().map(|(_, assembly)| assembly).collect();
        self.types = self.table(Section::Types, |r| {
            let mut t = TypeRow { name: r.i32()?, namespace: r.i32()?, attribute: attribute(r)?, element: -1, ..Default::default() };
            t.by_value_type = index(r, w.type_index)?;
            if format < Format(27, 0) {
                r.i32()?;
            }
            t.declaring = index(r, w.type_index)?;
            t.parent = index(r, w.type_index)?;
            if format < Format(35, 0) {
                t.element = r.i32()?;
            }
            if format <= Format(24, 15) {
                r.u64()?;
            }
            t.generic_container = index(r, w.generic_container)?;
            t.flags = r.u32()?;
            t.first_field = index(r, w.field)?;
            t.first_method = index(r, w.method)?;
            t.first_event = index(r, w.event)?;
            t.first_property = index(r, w.property)?;
            t.first_nested = index(r, w.nested_type)?;
            t.first_interface = index(r, w.interface_offset)?;
            t.first_vtable = r.i32()?;
            t.first_interface_offset = index(r, w.interface_offset)?;
            for count in [
                &mut t.method_count,
                &mut t.property_count,
                &mut t.field_count,
                &mut t.event_count,
                &mut t.nested_count,
                &mut t.vtable_count,
                &mut t.interface_count,
                &mut t.interface_offset_count,
            ] {
                *count = r.u16()?;
            }
            t.bits = r.u32()?;
            t.token = token(r)?;
            Ok(t)
        })?;
        self.methods = self.table(Section::Methods, |r| {
            let mut m =
                MethodRow { name: r.i32()?, declaring: index(r, w.type_definition)?, return_type: -1, code: -1, ..Default::default() };
            if has_tokens {
                m.return_type = index(r, w.type_index)?;
                if format >= Format(31, 0) {
                    m.return_token = r.u32()?;
                }
            }
            m.first_parameter = index(r, w.parameter)?;
            m.attribute = attribute(r)?;
            m.generic_container = index(r, w.generic_container)?;
            if format <= Format(24, 15) {
                m.code = r.i32()?;
                r.u64()?;
                (m.rgctx_start, m.rgctx_count) = (r.i32()?, r.i32()?);
            }
            m.token = token(r)?;
            (m.flags, m.implementation, m.slot) = (r.u16()?, r.u16()?, r.u16()?);
            if has_tokens {
                m.parameter_count = r.u16()?;
            } else {
                m.signature = r.i32()?;
            }
            Ok(m)
        })?;
        self.parameters = self.table(Section::Parameters, |r| {
            let name = r.i32()?;
            if !has_tokens {
                return Ok(ParameterRow { name, token: 0, attribute: -1, type_index: -1 });
            }
            Ok(ParameterRow { name, token: r.u32()?, attribute: attribute(r)?, type_index: index(r, w.type_index)? })
        })?;
        self.fields = self.table(Section::Fields, |r| {
            Ok(FieldRow { name: r.i32()?, type_index: index(r, w.type_index)?, attribute: attribute(r)?, token: token(r)? })
        })?;
        self.properties = self.table(Section::Properties, |r| {
            let (name, getter, setter) = (r.i32()?, index(r, w.method)?, index(r, w.method)?);
            r.u32()?;
            Ok(PropertyRow { name, getter, setter, attribute: attribute(r)?, token: token(r)? })
        })?;
        self.events = self.table(Section::Events, |r| {
            let (name, type_index) = (r.i32()?, index(r, w.type_index)?);
            let (adder, remover) = (index(r, w.method)?, index(r, w.method)?);
            index(r, w.method)?;
            Ok(EventRow { name, type_index, adder, remover, attribute: attribute(r)?, token: token(r)? })
        })?;
        self.generic_containers = self.table(Section::GenericContainers, |r| {
            let owner = r.i32()?;
            let (count, is_method) = if format >= Format(106, 0) { (r.u16()?.into(), r.u8()? != 0) } else { (r.u32()?, r.i32()? != 0) };
            Ok(GenericContainerRow { owner, count, is_method, first: index(r, w.generic_parameter)? })
        })?;
        self.generic_parameters = self.table(Section::GenericParameters, |r| {
            Ok(GenericParameterRow {
                container: index(r, w.generic_container)?,
                name: r.i32()?,
                first_constraint: r.i16()?,
                constraint_count: r.i16()?,
                index: r.u16()?,
                flags: r.u16()?,
            })
        })?;
        self.field_defaults = self.table(Section::FieldDefaults, |r| {
            Ok(DefaultRow { owner: index(r, w.field)?, type_index: index(r, w.type_index)?, data: index(r, w.default_data)? })
        })?;
        self.parameter_defaults = self.table(Section::ParameterDefaults, |r| {
            Ok(DefaultRow { owner: index(r, w.parameter)?, type_index: index(r, w.type_index)?, data: index(r, w.default_data)? })
        })?;
        self.nested_types = self.index_table(Section::NestedTypes)?;
        self.interfaces = self.index_table(Section::Interfaces)?;
        self.constraints = self.index_table(Section::GenericConstraints)?;
        self.referenced_assemblies = self.table(Section::ReferencedAssemblies, |r| r.i32())?;
        self.vtable = self.table(Section::VtableMethods, |r| r.u32())?;
        self.interface_offsets = self.table(Section::InterfaceOffsets, |r| Ok((index(r, w.type_index)?, r.i32()?)))?;
        self.field_references = self.table(Section::FieldReferences, |r| Ok((index(r, w.type_index)?, r.i32()?)))?;
        self.attribute_ranges = if format >= Format(29, 0) {
            self.table(Section::AttributeDataRanges, |r| Ok((r.u32()?, r.u32()?, 0)))?
        } else {
            self.table(Section::AttributeTypeRanges, |r| Ok((if format >= Format(24, 10) { r.u32()? } else { 0 }, r.u32()?, r.u32()?)))?
        };
        self.attribute_types = self.table(Section::AttributeTypes, |r| r.i32())?;
        if !has_tokens {
            self.rebuild_members()?;
        }
        Ok(())
    }

    /// Since version 112 the tokens and signatures have to be found out from the order of the members.
    fn rebuild_members(&mut self) -> Result<()> {
        let w = self.widths;
        let generated_tokens = self.table(Section::GeneratedMethodTokens, |r| r.u32())?;
        let generated: std::collections::HashMap<i32, (i32, u32)> =
            self.table(Section::GeneratedMethodTypes, |r| Ok((r.i32()?, (r.i32()?, r.u32()?))))?.into_iter().collect();
        let generated_start = self.methods.len().saturating_sub(generated_tokens.len()) as i32;
        let signatures = self.areas[Section::MethodSignatures as usize];
        let data = self.data.clone();
        let mut reader = Reader::little(&data);
        for image in &self.images {
            for type_index in image.first_type..image.first_type + image.type_count as i32 {
                let Some(t) = self.types.get_mut(type_index as usize) else { bail!("a type is missing") };
                t.token = 0x0200_0000 | (type_index - image.first_type + 1) as u32;
                let t = *t;
                for i in t.first_field..t.first_field + i32::from(t.field_count) {
                    if let Some(field) = self.fields.get_mut(i as usize) {
                        field.token = 0x0400_0000 | (i - image.field_start + 1) as u32;
                    }
                }
                for i in t.first_property..t.first_property + i32::from(t.property_count) {
                    if let Some(property) = self.properties.get_mut(i as usize) {
                        property.token = 0x1700_0000 | (i - image.property_start + 1) as u32;
                    }
                }
                for i in t.first_event..t.first_event + i32::from(t.event_count) {
                    if let Some(event) = self.events.get_mut(i as usize) {
                        event.token = 0x1400_0000 | (i - image.event_start + 1) as u32;
                    }
                }
                let (generated_first, generated_count) = generated.get(&type_index).copied().unwrap_or_default();
                let original = i32::from(t.method_count) - generated_count as i32;
                for local in 0..i32::from(t.method_count) {
                    let is_generated = local >= original;
                    let number = if is_generated { generated_first + local - original } else { t.first_method + local };
                    let Some(method) = self.methods.get_mut(number as usize) else { bail!("a method is missing") };
                    method.token = if is_generated {
                        generated_tokens.get((number - generated_start) as usize).copied().unwrap_or(0)
                    } else {
                        0x0600_0000 | (number - image.method_start + 1) as u32
                    };
                    reader.seek(signatures.offset + method.signature as usize)?;
                    method.return_type = index(&mut reader, w.type_index)?;
                    method.parameter_count = compressed_u32(&mut reader)? as u16;
                    for i in 0..i32::from(method.parameter_count) {
                        let type_index = index(&mut reader, w.type_index)?;
                        if method.first_parameter >= 0
                            && let Some(parameter) = self.parameters.get_mut((method.first_parameter + i) as usize)
                        {
                            parameter.type_index = type_index;
                            parameter.token = 0x0800_0000 | (method.first_parameter + i + 1) as u32;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The numbers of the methods of a type
    pub fn method_range(&self, t: &TypeRow) -> std::ops::Range<usize> {
        let first = t.first_method.max(0) as usize;
        first..(first + usize::from(t.method_count)).min(self.methods.len())
    }

    /// A name
    pub fn string(&self, offset: i32) -> String {
        let area = self.areas[Section::Strings as usize];
        let data = self.data[area.offset..area.offset + area.size].get(offset.max(0) as usize..).unwrap_or_default();
        let end = data.iter().position(|&b| b == 0).unwrap_or(0);
        String::from_utf8_lossy(&data[..end]).into_owned()
    }

    pub fn literal_count(&self) -> usize {
        self.areas[Section::StringLiterals as usize].size / if self.format < Format(35, 0) { 8 } else { 4 }
    }

    /// A text in the code
    pub fn literal(&self, number: usize) -> Option<String> {
        let area = self.areas[Section::StringLiterals as usize];
        let table = &self.data[area.offset..area.offset + area.size];
        let word = |at: usize| table.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        let (start, length) = if self.format < Format(35, 0) {
            (word(number * 8 + 4)?, word(number * 8)?)
        } else {
            let start = word(number * 4)?;
            (start, word(number * 4 + 4)?.checked_sub(start)?)
        };
        let area = self.areas[Section::StringLiteralData as usize];
        let data = self.data[area.offset..area.offset + area.size].get(start..start + length)?;
        Some(String::from_utf8_lossy(data).into_owned())
    }

    /// The data of a constant
    pub fn default_data(&self, offset: i32) -> &[u8] {
        self.data_of(Section::DefaultData, offset)
    }

    /// The arguments of attributes, since version 29
    pub fn attribute_data(&self, start: u32, end: u32) -> &[u8] {
        let data = self.data_of(Section::AttributeData, start as i32);
        &data[..data.len().min(end.saturating_sub(start) as usize)]
    }

    fn data_of(&self, section: Section, offset: i32) -> &[u8] {
        let area = self.areas[section as usize];
        self.data[area.offset..area.offset + area.size].get(offset.max(0) as usize..).unwrap_or_default()
    }
}

/// Reads a number with one to five bytes.
pub fn compressed_u32(reader: &mut Reader) -> Result<u32> {
    let first = u32::from(reader.u8()?);
    Ok(match first {
        0..0x80 => first,
        0xf0 => reader.u32()?,
        0xfe => u32::MAX - 1,
        0xff => u32::MAX,
        _ if first & 0xc0 == 0xc0 => {
            let rest = reader.bytes(3)?;
            (first & 0x3f) << 24 | u32::from(rest[0]) << 16 | u32::from(rest[1]) << 8 | u32::from(rest[2])
        }
        _ => (first & 0x7f) << 8 | u32::from(reader.u8()?),
    })
}

/// A signed number with 1 to 5 bytes, whose lowest bit is the sign.
pub fn compressed_i32(reader: &mut Reader) -> Result<i32> {
    let value = compressed_u32(reader)?;
    if value == u32::MAX {
        return Ok(i32::MIN);
    }
    let half = (value >> 1) as i32;
    Ok(if value & 1 != 0 { -half - 1 } else { half })
}

/// Reads bytes as text.
pub fn text(reader: &mut Reader, length: i32) -> Result<String> {
    let length = usize::try_from(length).map_err(|_| Error::new("a text has a negative length"))?;
    Ok(String::from_utf8_lossy(reader.bytes(length)?).into_owned())
}
