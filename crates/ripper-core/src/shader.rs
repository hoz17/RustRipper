//! Writes shaders as text.

use std::fmt::Write;

use ripper_io::Value;

use crate::project::shader_name;
use crate::yaml::float_text;

/// A shader with the properties of the original and a simple program.
pub fn placeholder(value: &Value) -> String {
    let script = value.path("m_Script").and_then(Value::as_str).unwrap_or_default();
    if !script.is_empty() {
        return script.to_owned();
    }
    let form = value.at("m_ParsedForm");
    let mut text = format!("Shader \"{}\" {{\n", shader_name(value));
    write_properties(form, &mut text);
    text.push_str(
        "\t// The program of the shader is not included.\n\tSubShader {\n\t\tTags { \"RenderType\" = \"Opaque\" }\n\t\tPass { }\n\t}\n",
    );
    let fallback = form.str("m_FallbackName");
    if !fallback.is_empty() {
        let _ = writeln!(text, "\tFallback \"{fallback}\"");
    }
    text.push_str("}\n");
    text
}

/// Writes the block with the properties which materials can change.
pub fn write_properties(form: &Value, text: &mut String) {
    text.push_str("\tProperties {\n");
    for property in form.at("m_PropInfo.m_Props").items() {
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
        let number = |index: usize| float_text(property.float(&format!("m_DefValue[{index}]")));
        let _ = write!(text, "{} (\"{}\", ", property.str("m_Name"), property.str("m_Description"));
        let _ = match property.int("m_Type") {
            0 => writeln!(text, "Color) = ({}, {}, {}, {})", number(0), number(1), number(2), number(3)),
            1 => writeln!(text, "Vector) = ({}, {}, {}, {})", number(0), number(1), number(2), number(3)),
            2 => writeln!(text, "Float) = {}", number(0)),
            3 => writeln!(text, "Range({}, {})) = {}", number(1), number(2), number(0)),
            5 => writeln!(text, "Integer) = {}", number(0)),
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
