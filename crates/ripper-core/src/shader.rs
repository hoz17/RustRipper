//! Writes shaders as text.

use ripper_io::{UnityVersion, Value};
use ripper_shader::lab;

/// The source code of a shader, as far as it can be read from the compiled programs
pub fn source(value: &Value, version: UnityVersion) -> String {
    // Before Unity 5.5, shaders were stored as text.
    let script = value.path("m_Script").and_then(Value::as_str).unwrap_or_default();
    if script.is_empty() { lab::write(value, version).text } else { script.to_owned() }
}
