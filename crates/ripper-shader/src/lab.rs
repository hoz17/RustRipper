//! Writes shaders in ShaderLab, the language for shaders of Unity.

use std::collections::HashMap;
use std::fmt::Write;

use ripper_io::{Error, Result, UnityVersion, Value};

use crate::blob::{Blob, Buffer, Field, Parameters, Program, Texture};
use crate::eval;
use crate::hlsl;
use crate::ir::Function;
use crate::simplify::simplify;

/// The graphics systems whose programs can be read, the best first
const PLATFORMS: [i64; 5] = [VULKAN, DIRECT3D, OPENGL[0], OPENGL[1], OPENGL[2]];
/// OpenGL ES 3, OpenGL for computers, and OpenGL ES 2
const OPENGL: [i64; 3] = [9, 15, 5];
/// Direct3D 11
const DIRECT3D: i64 = 4;
const VULKAN: i64 = 18;

/// Whether each program is run before and after it is made readable, to find mistakes
pub static TESTS_RESULTS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs both forms of a program with several inputs, and says what is different in most of them.
fn compare(before: &Function, after: &Function) -> Option<String> {
    let mut wrong = Vec::new();
    for seed in 1..=9 {
        match (eval::run(before, seed), eval::run(after, seed)) {
            (Ok(a), Ok(b)) if eval::is_same(&a, &b) => {}
            (Ok(a), Ok(b)) => wrong.push(format!("{a:x?} became {b:x?}")),
            (Err(a), _) | (_, Err(a)) => return Some(format!("not tested: {a}")),
        }
    }
    // Rounding can lead to another side of a condition for a few inputs.
    (wrong.len() > 2).then(|| wrong.swap_remove(0))
}

/// The text of a shader, and what is missing in it
pub struct Text {
    pub text: String,
    /// The passes with programs, and those which could be read
    pub passes: usize,
    pub complete: usize,
    pub problems: Vec<String>,
    /// The programs alone, for tests
    pub programs: Vec<String>,
    /// Programs whose results are different after they were made readable, if this was tested
    pub changed: Vec<String>,
}

/// Writes a shader which was compiled by Unity 5.5 or later.
pub fn write(shader: &Value, version: UnityVersion) -> Text {
    let form = shader.at("m_ParsedForm");
    let mut writer = Writer {
        shader,
        version,
        blobs: HashMap::new(),
        text: format!("Shader \"{}\"\n{{\n", form.str("m_Name")),
        result: Text { text: String::new(), passes: 0, complete: 0, problems: Vec::new(), programs: Vec::new(), changed: Vec::new() },
    };
    write_properties(form, &mut writer.text);
    for sub_shader in form.at("m_SubShaders").items() {
        writer.sub_shader(sub_shader);
    }
    for (field, name) in [("m_FallbackName", "Fallback"), ("m_CustomEditorName", "CustomEditor")] {
        let value = form.str(field);
        if !value.is_empty() {
            writer.line(1, &format!("{name} \"{value}\""));
        }
    }
    writer.text.push_str("}\n");
    Text { text: writer.text, ..writer.result }
}

fn number(value: f32) -> String {
    // Unity writes whole numbers without a decimal point.
    if value.fract() == 0.0 && value.abs() < 1e9 { format!("{value:.0}") } else { value.to_string() }
}

/// Writes the block with the properties which materials can change.
pub fn write_properties(form: &Value, text: &mut String) {
    let properties = form.at("m_PropInfo.m_Props").items();
    if properties.is_empty() {
        return;
    }
    text.push_str("\tProperties\n\t{\n");
    for property in properties {
        text.push_str("\t\t");
        for attribute in property.at("m_Attributes").items().iter().filter_map(Value::as_str) {
            let _ = write!(text, "[{attribute}] ");
        }
        let flags = property.int("m_Flags");
        for (bit, name) in [(1, "HideInInspector"), (2, "PerRendererData"), (4, "NoScaleOffset"), (8, "Normal"), (16, "HDR"), (32, "Gamma")]
        {
            if flags & bit != 0 {
                let _ = write!(text, "[{name}] ");
            }
        }
        let value = |index: usize| number(property.float(&format!("m_DefValue[{index}]")));
        let _ = write!(text, "{} (\"{}\", ", property.str("m_Name"), property.str("m_Description"));
        let _ = match property.int("m_Type") {
            0 => writeln!(text, "Color) = ({}, {}, {}, {})", value(0), value(1), value(2), value(3)),
            1 => writeln!(text, "Vector) = ({}, {}, {}, {})", value(0), value(1), value(2), value(3)),
            2 => writeln!(text, "Float) = {}", value(0)),
            3 => writeln!(text, "Range({}, {})) = {}", value(1), value(2), value(0)),
            5 => writeln!(text, "Integer) = {}", value(0)),
            _ => {
                let kind = match property.int("m_DefTexture.m_TexDim") {
                    3 => "3D",
                    4 => "Cube",
                    5 => "2DArray",
                    6 => "CubeArray",
                    _ => "2D",
                };
                writeln!(text, "{kind}) = \"{}\" {{}}", property.str("m_DefTexture.m_DefaultName"))
            }
        };
    }
    text.push_str("\t}\n");
}

/// A value of the state of a pass: a number, or the name of a property of the material in brackets
fn state(value: &Value) -> (f32, Option<String>) {
    let name = value.str("name");
    let is_property = !name.is_empty() && name != "<noninit>";
    (value.float("val"), is_property.then(|| format!("[{name}]")))
}

/// A state which is one of several names
fn named(value: &Value, names: &[&str]) -> String {
    let (number, property) = state(value);
    property.unwrap_or_else(|| names.get(number as usize).map_or_else(|| number.to_string(), |n| (*n).to_owned()))
}

const BLEND: [&str; 11] = [
    "Zero",
    "One",
    "DstColor",
    "SrcColor",
    "OneMinusDstColor",
    "SrcAlpha",
    "OneMinusSrcColor",
    "DstAlpha",
    "OneMinusDstAlpha",
    "SrcAlphaSaturate",
    "OneMinusSrcAlpha",
];
const BLEND_OPERATION: [&str; 21] = [
    "Add",
    "Sub",
    "RevSub",
    "Min",
    "Max",
    "LogicalClear",
    "LogicalSet",
    "LogicalCopy",
    "LogicalCopyInverted",
    "LogicalNoop",
    "LogicalInvert",
    "LogicalAnd",
    "LogicalNand",
    "LogicalOr",
    "LogicalNor",
    "LogicalXor",
    "LogicalEquiv",
    "LogicalAndReverse",
    "LogicalAndInverted",
    "LogicalOrReverse",
    "LogicalOrInverted",
];
const COMPARE: [&str; 9] = ["Disabled", "Never", "Less", "Equal", "LEqual", "Greater", "NotEqual", "GEqual", "Always"];
const STENCIL: [&str; 8] = ["Keep", "Zero", "Replace", "IncrSat", "DecrSat", "Invert", "IncrWrap", "DecrWrap"];
const SWITCH: [&str; 2] = ["Off", "On"];

struct Writer<'a> {
    shader: &'a Value,
    version: UnityVersion,
    blobs: HashMap<usize, Blob>,
    text: String,
    result: Text,
}

impl Writer<'_> {
    fn line(&mut self, level: usize, text: &str) {
        self.text.extend(std::iter::repeat_n('\t', level));
        self.text.push_str(text);
        self.text.push('\n');
    }

    fn tags(&mut self, tags: &Value, level: usize) {
        let tags = tags.at("tags").entries();
        if tags.is_empty() {
            return;
        }
        let text: String =
            tags.iter().map(|(k, v)| format!("\"{}\" = \"{}\" ", k.as_str().unwrap_or_default(), v.as_str().unwrap_or_default())).collect();
        self.line(level, &format!("Tags {{ {text}}}"));
    }

    fn sub_shader(&mut self, sub_shader: &Value) {
        self.line(1, "SubShader");
        self.line(1, "{");
        self.tags(sub_shader.at("m_Tags"), 2);
        let level = sub_shader.int("m_LOD");
        if level != 0 {
            self.line(2, &format!("LOD {level}"));
        }
        for pass in sub_shader.at("m_Passes").items() {
            match pass.int("m_Type") {
                1 => self.line(2, &format!("UsePass \"{}\"", pass.str("m_UseName"))),
                2 => {
                    let name = pass.str("m_TextureName");
                    let name = if name.is_empty() { String::new() } else { format!("\"{name}\" ") };
                    self.line(2, &format!("GrabPass {{ {name}}}"));
                }
                _ => {
                    self.line(2, "Pass");
                    self.line(2, "{");
                    self.state(pass.at("m_State"));
                    self.programs(pass);
                    self.line(2, "}");
                }
            }
        }
        self.line(1, "}");
    }

    fn state(&mut self, value: &Value) {
        let name = value.str("m_Name");
        if !name.is_empty() {
            self.line(3, &format!("Name \"{name}\""));
        }
        self.tags(value.at("m_Tags"), 3);
        let level = value.int("m_LOD");
        if level != 0 {
            self.line(3, &format!("LOD {level}"));
        }
        let is_separate = value.int("rtSeparateBlend") != 0;
        for target in 0..if is_separate { 8 } else { 1 } {
            self.blend(value.at(&format!("rtBlend{target}")), is_separate.then_some(target));
        }
        let mut write = |name: &str, field: &str, names: &[&str], usual: &str| {
            if let Some(field) = value.get(field) {
                let text = named(field, names);
                if text != usual {
                    self.line(3, &format!("{name} {text}"));
                }
            }
        };
        write("AlphaToMask", "alphaToMask", &SWITCH, "Off");
        write("ZClip", "zClip", &["False", "True"], "True");
        write("ZTest", "zTest", &COMPARE, "LEqual");
        write("ZWrite", "zWrite", &SWITCH, "On");
        write("Cull", "culling", &["Off", "Front", "Back"], "Back");
        write("Conservative", "conservative", &["False", "True"], "False");
        let [factor, units] = ["offsetFactor", "offsetUnits"].map(|f| state(value.at(f)));
        if factor != (0.0, None) || units != (0.0, None) {
            let text = |v: (f32, Option<String>)| v.1.unwrap_or_else(|| number(v.0));
            self.line(3, &format!("Offset {}, {}", text(factor), text(units)));
        }
        self.stencil(value);
        self.fog(value);
        if value.int("lighting") != 0 {
            self.line(3, "Lighting On");
        }
    }

    fn blend(&mut self, value: &Value, target: Option<usize>) {
        let target = target.map(|t| format!("{t} ")).unwrap_or_default();
        let [source, destination, source_alpha, destination_alpha] =
            ["srcBlend", "destBlend", "srcBlendAlpha", "destBlendAlpha"].map(|f| named(value.at(f), &BLEND));
        if [&source, &destination, &source_alpha, &destination_alpha] != ["One", "Zero", "One", "Zero"] {
            let alpha = if (&source, &destination) == (&source_alpha, &destination_alpha) {
                String::new()
            } else {
                format!(", {source_alpha} {destination_alpha}")
            };
            self.line(3, &format!("Blend {target}{source} {destination}{alpha}"));
        }
        let [operation, operation_alpha] = ["blendOp", "blendOpAlpha"].map(|f| named(value.at(f), &BLEND_OPERATION));
        if operation != "Add" || operation_alpha != "Add" {
            let alpha = if operation == operation_alpha { String::new() } else { format!(", {operation_alpha}") };
            self.line(3, &format!("BlendOp {target}{operation}{alpha}"));
        }
        let (mask, property) = state(value.at("colMask"));
        if mask != 15.0 || property.is_some() {
            let mask = mask as u32;
            let letters: String = [(8, 'R'), (4, 'G'), (2, 'B'), (1, 'A')].iter().filter(|m| mask & m.0 != 0).map(|m| m.1).collect();
            let text = property.unwrap_or_else(|| if letters.is_empty() { "0".to_owned() } else { letters });
            let target = target.trim_end();
            self.line(3, &format!("ColorMask {text}{}{target}", if target.is_empty() { "" } else { " " }));
        }
    }

    fn stencil(&mut self, value: &Value) {
        let mut lines = Vec::new();
        for (name, field, usual) in
            [("Ref", "stencilRef", 0.0), ("ReadMask", "stencilReadMask", 255.0), ("WriteMask", "stencilWriteMask", 255.0)]
        {
            let (number, property) = state(value.at(field));
            if number != usual || property.is_some() {
                lines.push(format!("{name} {}", property.unwrap_or_else(|| self::number(number))));
            }
        }
        for (suffix, field) in [("", "stencilOp"), ("Front", "stencilOpFront"), ("Back", "stencilOpBack")] {
            let operation = value.at(field);
            let texts =
                [("Comp", "comp", &COMPARE[..]), ("Pass", "pass", &STENCIL), ("Fail", "fail", &STENCIL), ("ZFail", "zFail", &STENCIL)]
                    .map(|(name, field, names)| (name, named(operation.at(field), names)));
            let is_usual =
                texts.iter().all(|(name, text)| if *name == "Comp" { text == "Always" || text == "Disabled" } else { text == "Keep" });
            if !is_usual {
                lines.extend(texts.iter().filter(|(_, text)| text != "Disabled").map(|(name, text)| format!("{name}{suffix} {text}")));
            }
        }
        if !lines.is_empty() {
            self.line(3, "Stencil");
            self.line(3, "{");
            lines.iter().for_each(|line| self.line(4, line));
            self.line(3, "}");
        }
    }

    fn fog(&mut self, value: &Value) {
        let mode = value.int("fogMode");
        if (0..=3).contains(&mode) {
            let text = ["Off", "Linear", "Exp", "Exp2"][mode as usize];
            self.line(3, &format!("Fog {{ Mode {text} }}"));
        }
    }

    fn programs(&mut self, pass: &Value) {
        let mask = pass.int("m_ProgramMask");
        if mask & 6 == 0 {
            return;
        }
        self.result.passes += 1;
        let mut problems = Vec::new();
        let platforms: Vec<i64> = self.shader.at("platforms").items().iter().filter_map(Value::as_i64).collect();
        for platform in PLATFORMS {
            let Some(index) = platforms.iter().position(|&p| p == platform) else { continue };
            match self.program(pass, platform, index) {
                Ok((text, keywords)) => {
                    self.result.complete += 1;
                    self.line(3, "HLSLPROGRAM");
                    self.line(3, "#pragma vertex vert");
                    self.line(3, "#pragma fragment frag");
                    if !keywords.is_empty() {
                        self.line(3, &format!("// This is the variant for: {}", keywords.join(" ")));
                    }
                    self.text.push('\n');
                    for line in text.lines() {
                        if line.is_empty() { self.text.push('\n') } else { self.line(3, line) }
                    }
                    self.line(3, "ENDHLSL");
                    self.result.programs.push(text);
                    return;
                }
                Err(error) => problems.push(error.to_string()),
            }
        }
        if problems.is_empty() {
            problems.push(format!("programs for the graphics systems {platforms:?} cannot be read"));
        }
        for problem in problems {
            self.line(3, &format!("// The program is missing: {problem}"));
            self.result.problems.push(problem);
        }
    }

    /// The text of the simplest variant of the programs of a pass, and its keywords
    fn program(&mut self, pass: &Value, platform: i64, index: usize) -> Result<(String, Vec<String>)> {
        let names = Keywords::new(self.shader, pass);
        // For Vulkan and OpenGL, all programs of a pass are together.
        let variant = choose(pass.at("progVertex"), platform, &names, None).ok_or_else(|| Error::new("there is no variant"))?;
        let (program, mut parameters) = self.read(&variant, index)?;
        add_common(pass.at("progVertex"), pass, &mut parameters);
        let (mut vertex, mut fragment) = match platform {
            VULKAN => crate::vulkan::read(&program, &parameters, self.version)?,
            _ if OPENGL.contains(&platform) => crate::glsl::read(&program.data)?,
            // For Direct3D, each program has variants of its own.
            _ => {
                let variant = choose(pass.at("progFragment"), platform, &names, Some(&variant.keywords));
                let variant = variant.ok_or_else(|| Error::new("there is no variant of the fragment program"))?;
                let (fragment, mut more) = self.read(&variant, index)?;
                add_common(pass.at("progFragment"), pass, &mut more);
                crate::dxbc::read((&program, &parameters), (&fragment, &more))?
            }
        };
        let mut keywords: Vec<String> = variant.keywords.iter().filter_map(|k| names.names.get(k).cloned()).collect();
        if keywords.is_empty() {
            keywords = program.keywords;
        }
        for function in [&mut vertex, &mut fragment] {
            if TESTS_RESULTS.load(std::sync::atomic::Ordering::Relaxed) {
                let before = function.clone();
                simplify(function);
                self.result.changed.extend(compare(&before, function));
            } else {
                simplify(function);
            }
        }
        Ok((hlsl::write_pass(&vertex, &mut fragment), keywords))
    }

    fn read(&mut self, variant: &Variant, index: usize) -> Result<(Program, Parameters)> {
        let blob = match self.blobs.entry(index) {
            std::collections::hash_map::Entry::Occupied(known) => known.into_mut(),
            std::collections::hash_map::Entry::Vacant(place) => place.insert(Blob::read(self.shader, index)?),
        };
        blob.program(variant.entry, variant.parameters)
    }
}

/// The names of the keywords which choose between the variants of a program
struct Keywords {
    names: HashMap<i64, String>,
}

impl Keywords {
    fn new(shader: &Value, pass: &Value) -> Self {
        let mut names = HashMap::new();
        for (name, index) in pass.at("m_NameIndices").entries() {
            if let (Some(name), Some(index)) = (name.as_str(), index.as_i64()) {
                names.insert(index, name.to_owned());
            }
        }
        // Since Unity 2021.2, the shader has one list for all passes.
        let all = shader.at("m_ParsedForm.m_KeywordNames").items();
        if !all.is_empty() {
            names = all.iter().enumerate().filter_map(|(i, n)| Some((i as i64, n.as_str()?.to_owned()))).collect();
        }
        Self { names }
    }

    fn find(&self, name: &str) -> Option<i64> {
        self.names.iter().find(|(_, n)| *n == name).map(|(i, _)| *i)
    }
}

/// One of the compiled forms of a program, for a set of keywords
#[derive(Clone)]
struct Variant {
    entry: usize,
    parameters: Option<usize>,
    keywords: Vec<i64>,
}

/// The graphics system for the kind of a program
fn platform_of(kind: i64) -> i64 {
    match kind {
        5 => 5,
        1..=4 => 9,
        6..=8 => 15,
        9..=12 => 2,
        13..=22 => 4,
        23 | 24 => 14,
        25 => VULKAN,
        _ => -1,
    }
}

/// Selects the variant with the wanted keywords or the fewest ones, but one with light if there are any.
fn choose(program: &Value, platform: i64, names: &Keywords, wanted: Option<&[i64]>) -> Option<Variant> {
    let mut variants = Vec::new();
    let players = program.at("m_PlayerSubPrograms").items();
    if players.is_empty() {
        for variant in program.at("m_SubPrograms").items() {
            if platform_of(variant.int("m_GpuProgramType")) == platform {
                let keywords = ["m_KeywordIndices", "m_GlobalKeywordIndices", "m_LocalKeywordIndices"];
                let keywords = keywords.iter().flat_map(|f| variant.at(f).items()).filter_map(Value::as_i64).collect();
                variants.push(Variant { entry: variant.int("m_BlobIndex") as usize, parameters: None, keywords });
            }
        }
    }
    for (tier, list) in players.iter().enumerate() {
        let parameters = program.at("m_ParameterBlobIndices").items().get(tier);
        for (index, variant) in list.items().iter().enumerate() {
            if platform_of(variant.int("m_GpuProgramType")) == platform {
                let parameters = parameters.and_then(|p| p.items().get(index)).and_then(Value::as_i64).map(|p| p as usize);
                let keywords = variant.at("m_KeywordIndices").items().iter().filter_map(Value::as_i64).collect();
                variants.push(Variant { entry: variant.int("m_BlobIndex") as usize, parameters, keywords });
            }
        }
    }
    let [instancing, stereo, directional, point] =
        ["INSTANCING_ON", "UNITY_SINGLE_PASS_STEREO", "DIRECTIONAL", "POINT"].map(|name| names.find(name));
    let has = |variant: &Variant, keyword: Option<i64>| keyword.is_some_and(|k| variant.keywords.contains(&k));
    let needs_light = directional.is_some() || point.is_some();
    let rank = |v: &Variant| {
        let is_special = has(v, instancing) || has(v, stereo);
        let is_other = wanted.is_some_and(|w| w != &v.keywords[..]);
        (is_other, is_special, needs_light && !has(v, directional) && !has(v, point), v.keywords.len())
    };
    variants.into_iter().min_by_key(rank)
}

/// Adds the parameters which are the same for all variants. The shader has them only once.
fn add_common(program: &Value, pass: &Value, parameters: &mut Parameters) {
    let names: HashMap<i64, &str> =
        pass.at("m_NameIndices").entries().iter().filter_map(|(name, index)| Some((index.as_i64()?, name.as_str()?))).collect();
    for buffer in program.at("m_CommonParameters.m_ConstantBuffers").items() {
        let Some(name) = names.get(&buffer.int("m_NameIndex")) else { continue };
        let mut fields = Vec::new();
        read_common_fields(buffer, &names, &mut fields);
        for structure in buffer.at("m_StructParams").items() {
            let mut inner = Vec::new();
            read_common_fields(structure, &names, &mut inner);
            fields.push(Field {
                name: names.get(&structure.int("m_NameIndex")).copied().unwrap_or_default().to_owned(),
                offset: structure.int("m_Index") as i32,
                count: structure.int("m_ArraySize") as i32,
                size: structure.int("m_StructSize") as i32,
                fields: inner,
                ..Default::default()
            });
        }
        match parameters.buffers.iter_mut().find(|b| b.name == *name) {
            Some(known) => known.fields.extend(fields),
            None => parameters.buffers.push(Buffer { name: (*name).to_owned(), size: buffer.int("m_Size") as i32, fields }),
        }
    }
    let common = program.at("m_CommonParameters");
    let slots = |list: &str| -> Vec<(String, i32)> {
        let named = common.at(list).items().iter();
        named.filter_map(|p| Some(((*names.get(&p.int("m_NameIndex"))?).to_owned(), p.int("m_Index") as i32))).collect()
    };
    parameters.buffer_slots.extend(slots("m_ConstantBufferBindings"));
    parameters.structured.extend(slots("m_BufferParams"));
    parameters.writable.extend(slots("m_UAVParams"));
    for sampler in common.at("m_Samplers").items() {
        parameters.samplers.push((sampler.int("m_Sampler") as u32, sampler.int("m_BindPoint") as i32));
    }
    for texture in common.at("m_TextureParams").items() {
        let Some(name) = names.get(&texture.int("m_NameIndex")) else { continue };
        parameters.textures.push(Texture {
            name: (*name).to_owned(),
            slot: texture.int("m_Index") as i32,
            sampler: texture.int("m_SamplerIndex") as i32,
            dimension: texture.int("m_Dim") as u8,
            is_multisampled: matches!(texture.at("m_MultiSampled"), Value::Bool(true)),
        });
    }
}

fn read_common_fields(value: &Value, names: &HashMap<i64, &str>, fields: &mut Vec<Field>) {
    for (list, is_matrix) in [("m_MatrixParams", true), ("m_VectorParams", false)] {
        for parameter in value.at(list).items() {
            let Some(name) = names.get(&parameter.int("m_NameIndex")) else { continue };
            fields.push(Field {
                name: (*name).to_owned(),
                kind: parameter.int("m_Type") as i32,
                rows: if is_matrix { parameter.int("m_RowCount") as i32 } else { 1 },
                columns: if is_matrix { 4 } else { parameter.int("m_Dim") as i32 },
                is_matrix,
                count: parameter.int("m_ArraySize") as i32,
                offset: parameter.int("m_Index") as i32,
                ..Default::default()
            });
        }
    }
}
