//! Knows the assemblies which come with Unity. Projects refer to their scripts instead of containing them.

use std::collections::HashMap;
use std::sync::OnceLock;

use ripper_io::UnityVersion;

use crate::project::Guid;

const UNITY_ENGINE: Guid = [0x1F55_507F, 0xA194_8D44, 0x4080_F528, 0xC176_C90E];

/// An assembly with its own GUID in a range of versions
struct Extension {
    guid: Guid,
    since: UnityVersion,
    until: UnityVersion,
}

static ASSEMBLIES: OnceLock<HashMap<&'static str, Vec<Extension>>> = OnceLock::new();

fn assemblies() -> &'static HashMap<&'static str, Vec<Extension>> {
    ASSEMBLIES.get_or_init(|| {
        let mut result: HashMap<&str, Vec<Extension>> = HashMap::new();
        for line in include_str!("../data/engine_assemblies.txt").lines().filter(|l| !l.starts_with('#')) {
            let mut words = line.split(' ');
            let known = result.entry(words.next().unwrap_or_default()).or_default();
            if let (Some(guid), Some(since), Some(until)) = (words.next(), words.next(), words.next()) {
                known.push(Extension { guid: parse_guid(guid), since: parse_version(since), until: parse_version(until) });
            }
        }
        result
    })
}

/// The first digit is the lowest one of each number.
pub fn parse_guid(text: &str) -> Guid {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(16)).collect();
    std::array::from_fn(|i| digits.iter().skip(i * 8).take(8).rev().fold(0, |all, digit| all << 4 | digit))
}

fn parse_version(text: &str) -> UnityVersion {
    let mut parts = text.split('.').map(|p| p.parse().unwrap_or(0));
    let mut next = || parts.next().unwrap_or(0);
    UnityVersion::new(next(), next(), next())
}

/// The GUID of an assembly if it comes with Unity. The name is without `.dll`.
pub fn engine_assembly(name: &str, version: UnityVersion) -> Option<Guid> {
    let Some(extensions) = assemblies().get(name) else {
        // A module of a newer version
        return (name.starts_with("UnityEngine.") && name.ends_with("Module")).then_some(UNITY_ENGINE);
    };
    let own = extensions.iter().rfind(|e| (e.since..e.until).contains(&version));
    match own {
        Some(extension) => Some(extension.guid),
        // These assemblies were replaced by packages, which are a part of the project.
        None if !extensions.is_empty() && name != "nunit.framework" => None,
        None => Some(UNITY_ENGINE),
    }
}

/// Assemblies which Unity creates from all scripts without an assembly definition.
pub fn is_predefined(name: &str) -> bool {
    matches!(
        name,
        "Assembly-CSharp"
            | "Assembly-CSharp-firstpass"
            | "Assembly-CSharp-Editor"
            | "Assembly-CSharp-Editor-firstpass"
            | "Assembly-UnityScript"
            | "Assembly-UnityScript-firstpass"
    )
}

/// The number with which files refer to a script in an assembly.
pub fn script_number(namespace: &str, class: &str) -> i32 {
    let hash = md4(&[b"s\0\0\0", namespace.as_bytes(), class.as_bytes()].concat());
    i32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]])
}

fn md4(data: &[u8]) -> [u8; 16] {
    const SHIFTS: [[u32; 4]; 3] = [[3, 7, 11, 19], [3, 5, 9, 13], [3, 9, 11, 15]];
    const ORDER: [usize; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];
    let mut padded = data.to_vec();
    padded.push(0x80);
    padded.resize((padded.len() + 8).next_multiple_of(64), 0);
    let end = padded.len() - 8;
    padded[end..].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    let mut state = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
    for block in padded.as_chunks::<64>().0 {
        let words: Vec<u32> = block.as_chunks::<4>().0.iter().map(|&b| u32::from_le_bytes(b)).collect();
        let [mut a, mut b, mut c, mut d] = state;
        for step in 0..48 {
            let round = step / 16;
            let (mix, word, constant) = match round {
                0 => (b & c | !b & d, step, 0),
                1 => (b & c | b & d | c & d, step % 16 / 4 + step % 4 * 4, 0x5A82_7999),
                _ => (b ^ c ^ d, ORDER[step % 16], 0x6ED9_EBA1u32),
            };
            let next = a.wrapping_add(mix).wrapping_add(words[word]).wrapping_add(constant).rotate_left(SHIFTS[round][step % 4]);
            (a, b, c, d) = (d, next, b, c);
        }
        for (part, value) in state.iter_mut().zip([a, b, c, d]) {
            *part = part.wrapping_add(value);
        }
    }
    let mut result = [0; 16];
    for (bytes, part) in result.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = part.to_le_bytes();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::guid_text;

    #[test]
    fn hashes_are_right() {
        let hex = |data: &[u8]| md4(data).iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(b""), "31d6cfe0d16ae931b73c59d7e0c089c0");
        assert_eq!(hex(b"message digest"), "d9130a8164549fe818874806e1c7014b");
        let long = "1234567890".repeat(8);
        assert_eq!(hex(long.as_bytes()), "e33b4ddc9c38f2199c3e7b164fcc0536");
    }

    #[test]
    fn scripts_of_the_engine_have_known_numbers() {
        // The class `Image` in the package for the user interface
        assert_eq!(script_number("UnityEngine.UI", "Image"), -765_806_418);
        assert_eq!(script_number("UnityEngine.UI", "Text"), 708_705_254);
    }

    #[test]
    fn assemblies_depend_on_the_version() {
        let guid = |name: &str, major| engine_assembly(name, UnityVersion::new(major, 1, 0)).map(guid_text);
        assert_eq!(guid("UnityEngine.UI", 2018).unwrap(), "f5f67c52d1564df4a8936ccd202a3bd8");
        assert_eq!(guid("UnityEngine.UI", 2022), None);
        assert_eq!(guid("UnityEngine.CoreModule", 2022).unwrap(), "f70555f144d8491a825f0804e09c671c");
        assert_eq!(guid("Assembly-CSharp", 2022), None);
    }
}
