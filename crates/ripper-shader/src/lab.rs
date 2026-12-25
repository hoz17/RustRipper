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
const PLATFORMS: [i64; 6] = [VULKAN, DIRECT3D, METAL, OPENGL[0], OPENGL[1], OPENGL[2]];
/// OpenGL ES 3, OpenGL for computers, and OpenGL ES 2
const OPENGL: [i64; 3] = [9, 15, 5];
/// Keywords of Unity for drawing many objects at once or for both eyes. The code for them needs macros of Unity.
const SPECIAL_KEYWORDS: [&str; 7] = [
    "INSTANCING_ON",
    "PROCEDURAL_INSTANCING_ON",
    "DOTS_INSTANCING_ON",
    "UNITY_SINGLE_PASS_STEREO",
    "STEREO_INSTANCING_ON",
    "STEREO_MULTIVIEW_ON",
    "STEREO_CUBEMAP_RENDER_ON",
];
const METAL: i64 = 14;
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
    /// If this was tested, the vertex and fragment programs of each variant, with the number of the pass and the keywords
    pub functions: Vec<(String, [Function; 2])>,
}

/// How many of the compiled forms of each program are written
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variants {
    /// Only the simplest one
    One,
    /// One for each keyword
    #[default]
    Keywords,
    All,
}

/// Writes a shader which was compiled by Unity 5.5 or later.
pub fn write(shader: &Value, version: UnityVersion, how_many: Variants) -> Text {
    let form = shader.at("m_ParsedForm");
    let mut writer = Writer {
        shader,
        version,
        how_many,
        blobs: HashMap::new(),
        text: format!("Shader \"{}\"\n{{\n", form.str("m_Name")),
        result: Text {
            text: String::new(),
            passes: 0,
            complete: 0,
            problems: Vec::new(),
            programs: Vec::new(),
            changed: Vec::new(),
            functions: Vec::new(),
        },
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
const COMPARE: [&str; 9] = ["Off", "Never", "Less", "Equal", "LEqual", "Greater", "NotEqual", "GEqual", "Always"];
const STENCIL: [&str; 8] = ["Keep", "Zero", "Replace", "IncrSat", "DecrSat", "Invert", "IncrWrap", "DecrWrap"];
const SWITCH: [&str; 2] = ["Off", "On"];

struct Writer<'a> {
    shader: &'a Value,
    version: UnityVersion,
    how_many: Variants,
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
        if sub_shader.at("m_Passes").items().is_empty() {
            // Unity does not accept this in source code.
            self.line(1, "// A SubShader without passes is left out. The game does not contain its programs.");
            return;
        }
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
                texts.iter().all(|(name, text)| if *name == "Comp" { text == "Always" || text == "Off" } else { text == "Keep" });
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
            match self.variants(pass, platform, index) {
                Ok(written) => {
                    self.result.complete += 1;
                    self.write_variants(&written);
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

    /// The texts of the chosen variants of a pass. The simplest one is the last.
    fn variants(&mut self, pass: &Value, platform: i64, index: usize) -> Result<Written> {
        let names = Keywords::new(self.shader, pass);
        // For Vulkan and OpenGL, all programs of a pass are together. For the others, each program has variants of its own.
        let stages: &[&str] = if matches!(platform, DIRECT3D | METAL) { &["progVertex", "progFragment"] } else { &["progVertex"] };
        let stages: Vec<Vec<Variant>> = stages.iter().map(|stage| variants_of(pass.at(stage), platform)).collect();
        let simplest = choose(&stages[0], &names, None).ok_or_else(|| Error::new("there is no variant"))?.keywords.clone();
        let (text, keywords) = self.program(pass, platform, index, &names, &stages, &simplest)?;
        let mut all: Vec<&[i64]> = stages.iter().flatten().map(|v| &v.keywords[..]).collect();
        all.sort_by_key(|keywords| (keywords.len(), *keywords));
        all.dedup();
        let special: Vec<i64> = SPECIAL_KEYWORDS.iter().filter_map(|name| names.find(name)).collect();
        all.retain(|keywords| !keywords.iter().any(|k| special.contains(k)));
        let mut chosen: Vec<&[i64]> = Vec::new();
        let mut covered: Vec<i64> = simplest.clone();
        for &keywords in all.iter().filter(|k| ***k != simplest[..]) {
            let is_new = keywords.iter().any(|k| !covered.contains(k));
            if self.how_many == Variants::All || self.how_many == Variants::Keywords && is_new {
                covered.extend(keywords);
                chosen.push(keywords);
            }
        }
        let most = if self.how_many == Variants::All { 128 } else { 32 };
        let mut result = Written {
            groups: Vec::new(),
            variants: Vec::new(),
            left_out: 0,
            missing: Vec::new(),
            is_modern: stages.iter().flatten().any(|v| v.is_modern),
        };
        chosen.truncate(most);
        result.left_out = all.iter().filter(|k| ***k != simplest[..] && !chosen.contains(k)).count();
        // The first condition which is true counts, so those with the most keywords have to be the first.
        for keywords in chosen.iter().rev() {
            let name = |k: &i64| names.names.get(k).cloned().unwrap_or_else(|| format!("KEYWORD_{k}"));
            let list: Vec<String> = keywords.iter().map(name).collect();
            match self.program(pass, platform, index, &names, &stages, keywords) {
                Ok((text, _)) => result.variants.push((list, text)),
                Err(error) => result.missing.push(format!("{}: {error}", list.join(" "))),
            }
        }
        result.variants.push((keywords, text));
        result.remove_needless();
        let used: Vec<i64> = {
            let is_used = |k: &i64| names.names.get(k).is_some_and(|name| result.variants.iter().any(|v| v.0.contains(name)));
            let mut used: Vec<i64> = covered.iter().copied().filter(is_used).collect();
            used.sort_unstable();
            used.dedup();
            used
        };
        if result.variants.len() > 1 {
            result.groups = exclusive_groups(&used, &all)
                .into_iter()
                .map(|(group, is_optional)| {
                    let names = group.iter().filter_map(|k| names.names.get(k).cloned());
                    is_optional.then(|| "_".to_owned()).into_iter().chain(names).collect()
                })
                .collect();
        }
        Ok(result)
    }

    fn write_variants(&mut self, written: &Written) {
        self.line(3, "HLSLPROGRAM");
        self.line(3, "#pragma vertex vert");
        self.line(3, "#pragma fragment frag");
        const MODERN: [&str; 5] = ["RWTexture", "RWStructured", "Texture2DMS", "StructuredBuffer", ".Gather"];
        if written.is_modern || written.variants.iter().any(|(_, text)| MODERN.iter().any(|word| text.contains(word))) {
            self.line(3, "#pragma target 5.0");
        }
        for group in &written.groups {
            self.line(3, &format!("#pragma multi_compile {}", group.join(" ")));
        }
        let Some(((keywords, simplest), others)) = written.variants.split_last() else { return };
        if others.is_empty() && !keywords.is_empty() {
            self.line(3, &format!("// This is the variant for: {}", keywords.join(" ")));
        }
        if written.left_out > 0 {
            let count = written.left_out;
            self.line(3, &format!("// The game has {count} more variants of this pass, for other keywords or combinations of them."));
        }
        for problem in &written.missing {
            self.line(3, &format!("// A variant is missing: {problem}"));
            self.result.problems.push(problem.clone());
        }
        self.text.push('\n');
        let mut index = 0;
        while index < others.len() {
            // Variants with the same code one after the other
            let text = &others[index].1;
            let count = others[index..].iter().take_while(|v| v.1 == *text).count();
            let conditions: Vec<String> = others[index..index + count]
                .iter()
                .map(|(keywords, _)| {
                    let all = keywords.iter().map(|k| format!("defined({k})")).collect::<Vec<_>>().join(" && ");
                    if count > 1 && keywords.len() > 1 { format!("({all})") } else { all }
                })
                .collect();
            self.line(3, &format!("#{} {}", if index == 0 { "if" } else { "elif" }, conditions.join(" || ")));
            self.program_text(text);
            index += count;
        }
        if !others.is_empty() {
            self.line(3, "#else");
        }
        self.program_text(simplest);
        if !others.is_empty() {
            self.line(3, "#endif");
        }
        self.line(3, "ENDHLSL");
    }

    fn program_text(&mut self, text: &str) {
        for line in text.lines() {
            if line.is_empty() { self.text.push('\n') } else { self.line(3, line) }
        }
        self.result.programs.push(text.to_owned());
    }

    /// The text of the programs of a pass for some keywords, and the names of them
    fn program(
        &mut self,
        pass: &Value,
        platform: i64,
        index: usize,
        names: &Keywords,
        stages: &[Vec<Variant>],
        wanted: &[i64],
    ) -> Result<(String, Vec<String>)> {
        let variant = choose(&stages[0], names, Some(wanted)).ok_or_else(|| Error::new("there is no variant"))?;
        let (program, mut parameters) = self.read(variant, index)?;
        add_common(pass.at("progVertex"), pass, &mut parameters);
        let (mut vertex, mut fragment) = match platform {
            VULKAN => crate::vulkan::read(&program, &parameters, self.version)?,
            _ if OPENGL.contains(&platform) => crate::glsl::read(&program.data)?,
            _ => {
                let variant = stages.get(1).and_then(|variants| choose(variants, names, Some(wanted)));
                let variant = variant.ok_or_else(|| Error::new("there is no variant of the fragment program"))?;
                let (fragment, mut more) = self.read(variant, index)?;
                add_common(pass.at("progFragment"), pass, &mut more);
                if platform == METAL {
                    crate::glsl::read_metal(&program.data, &fragment.data)?
                } else {
                    crate::dxbc::read((&program, &parameters), (&fragment, &more))?
                }
            }
        };
        let mut keywords: Vec<String> = wanted.iter().filter_map(|k| names.names.get(k).cloned()).collect();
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
        let text = hlsl::write_pass(&vertex, &mut fragment);
        if TESTS_RESULTS.load(std::sync::atomic::Ordering::Relaxed) {
            let mut sorted: Vec<&str> = wanted.iter().filter_map(|k| Some(names.names.get(k)?.as_str())).collect();
            sorted.sort_unstable();
            self.result.functions.push((format!("{} {}", self.result.passes, sorted.join(" ")), [vertex, fragment]));
        }
        Ok((text, keywords))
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
    /// Whether it was compiled for shader model 5
    is_modern: bool,
}

/// The kinds of programs for Direct3D 11 with shader model 5
const MODERN_KINDS: [i64; 5] = [16, 18, 20, 21, 22];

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

/// All compiled forms of a program for a graphics system
fn variants_of(program: &Value, platform: i64) -> Vec<Variant> {
    let mut variants = Vec::new();
    let players = program.at("m_PlayerSubPrograms").items();
    if players.is_empty() {
        for variant in program.at("m_SubPrograms").items() {
            if platform_of(variant.int("m_GpuProgramType")) == platform {
                let keywords = ["m_KeywordIndices", "m_GlobalKeywordIndices", "m_LocalKeywordIndices"];
                let keywords = keywords.iter().flat_map(|f| variant.at(f).items()).filter_map(Value::as_i64).collect();
                variants.push(Variant {
                    entry: variant.int("m_BlobIndex") as usize,
                    parameters: None,
                    keywords,
                    is_modern: MODERN_KINDS.contains(&variant.int("m_GpuProgramType")),
                });
            }
        }
    }
    for (tier, list) in players.iter().enumerate() {
        let parameters = program.at("m_ParameterBlobIndices").items().get(tier);
        for (index, variant) in list.items().iter().enumerate() {
            if platform_of(variant.int("m_GpuProgramType")) == platform {
                let parameters = parameters.and_then(|p| p.items().get(index)).and_then(Value::as_i64).map(|p| p as usize);
                let keywords = variant.at("m_KeywordIndices").items().iter().filter_map(Value::as_i64).collect();
                variants.push(Variant {
                    entry: variant.int("m_BlobIndex") as usize,
                    parameters,
                    keywords,
                    is_modern: MODERN_KINDS.contains(&variant.int("m_GpuProgramType")),
                });
            }
        }
    }
    variants
}

/// Selects the variant which the game would use for the wanted keywords. Not every program of a pass depends on all of them.
/// Without wanted ones, it is the variant with the fewest, but one with light if there are any.
fn choose<'v>(variants: &'v [Variant], names: &Keywords, wanted: Option<&[i64]>) -> Option<&'v Variant> {
    let [instancing, stereo, directional, point] =
        ["INSTANCING_ON", "UNITY_SINGLE_PASS_STEREO", "DIRECTIONAL", "POINT"].map(|name| names.find(name));
    let has = |variant: &Variant, keyword: Option<i64>| keyword.is_some_and(|k| variant.keywords.contains(&k));
    let needs_light = directional.is_some() || point.is_some();
    let rank = |v: &Variant| {
        let is_special = has(v, instancing) || has(v, stereo);
        let more = wanted.map_or(0, |wanted| v.keywords.iter().filter(|k| !wanted.contains(k)).count());
        let less = wanted.map_or(0, |wanted| wanted.iter().filter(|k| !v.keywords.contains(k)).count());
        (more, less, is_special, needs_light && !has(v, directional) && !has(v, point), v.keywords.len())
    };
    variants.iter().min_by_key(|v| rank(v))
}

/// The variants of a pass which are written
struct Written {
    /// The keywords for each `#pragma multi_compile`
    groups: Vec<Vec<String>>,
    /// The keywords and the text of each variant. The last one is for all other keywords.
    variants: Vec<(Vec<String>, String)>,
    left_out: usize,
    missing: Vec<String>,
    is_modern: bool,
}

impl Written {
    /// Removes variants which do not differ from the last one, if no other condition would be true for them.
    fn remove_needless(&mut self) {
        let Some((_, simplest)) = self.variants.last().cloned() else { return };
        let mut index = self.variants.len() - 1;
        while index > 0 {
            index -= 1;
            let (keywords, text) = &self.variants[index];
            let others = &self.variants[index + 1..self.variants.len() - 1];
            if *text == simplest && !others.iter().any(|other| other.0.iter().all(|k| keywords.contains(k))) {
                self.variants.remove(index);
            }
        }
    }
}

/// Puts keywords which are never used together into the same group, and says whether there are variants without all of them.
fn exclusive_groups(used: &[i64], variants: &[&[i64]]) -> Vec<(Vec<i64>, bool)> {
    let mut groups: Vec<Vec<i64>> = Vec::new();
    for &keyword in used {
        let is_together = |other: &i64| variants.iter().any(|v| v.contains(&keyword) && v.contains(other));
        match groups.iter_mut().find(|group| !group.iter().any(is_together)) {
            Some(group) => group.push(keyword),
            None => groups.push(vec![keyword]),
        }
    }
    let is_optional = |group: &Vec<i64>| variants.iter().any(|v| !v.iter().any(|k| group.contains(k)));
    groups.into_iter().map(|group| (group.clone(), is_optional(&group))).collect()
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
        parameters.samplers.push((sampler.int("sampler") as u32, sampler.int("bindPoint") as i32));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_which_exclude_each_other_are_one_group() {
        let variants: [&[i64]; 5] = [&[], &[1], &[2], &[1, 3], &[2, 3]];
        assert_eq!(exclusive_groups(&[1, 2, 3], &variants), [(vec![1, 2], true), (vec![3], true)]);
        // One of them is always used.
        assert_eq!(exclusive_groups(&[1, 2], &variants[1..]), [(vec![1, 2], false)]);
    }

    #[test]
    fn variants_like_the_last_one_are_removed() {
        let variant = |keywords: &[&str], text: &str| (keywords.iter().map(|k| (*k).to_owned()).collect(), text.to_owned());
        let variants = vec![
            // Without this one, the variant for `B` would be used.
            variant(&["A", "B"], "x"),
            variant(&["C"], "x"),
            variant(&["B"], "y"),
            variant(&[], "x"),
        ];
        let mut written = Written { groups: Vec::new(), variants, left_out: 0, missing: Vec::new(), is_modern: false };
        written.remove_needless();
        let left: Vec<String> = written.variants.iter().map(|v| v.0.join(" ")).collect();
        assert_eq!(left, ["A B", "B", ""]);
    }
}
