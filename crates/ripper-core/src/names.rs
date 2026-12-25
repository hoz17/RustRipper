//! Names of files which are valid on all systems and unique in their folder.

use std::collections::{HashMap, HashSet};

/// Replaces characters which files cannot have in their names.
pub fn fix_file_name(name: &str) -> String {
    fix(name, false)
}

/// Replaces invalid characters in all parts of a path.
pub fn fix_path(path: &str) -> String {
    path.split(['/', '\\']).map(|part| fix(part.trim(), true)).filter(|part| !part.is_empty()).collect::<Vec<_>>().join("/")
}

fn fix(name: &str, is_folder: bool) -> String {
    let mut result: String = name.chars().map(|c| if c.is_control() || "\"<>|:*?\\/,[]".contains(c) { '_' } else { c }).collect();
    let stem = result.split('.').next().unwrap_or_default().trim().to_lowercase();
    let is_reserved = matches!(stem.as_str(), "aux" | "con" | "nul" | "prn")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.ends_with(|c: char| ('1'..='9').contains(&c)));
    if is_reserved {
        let end = result.find('.').unwrap_or(result.len());
        result.insert(end, '_');
    }
    // Windows removes these characters at the end.
    if is_folder {
        let end = result.trim_end_matches(['.', ' ']).len();
        if end < result.len() && result != "." {
            result.replace_range(end.., "_");
        }
    }
    result
}

/// Removes what Unity adds to the names of copies.
pub fn without_copy_suffix(name: &str) -> &str {
    let mut name = name.trim();
    loop {
        let shorter = name.strip_suffix("(Clone)").or_else(|| name.strip_suffix("(Instance)")).map(str::trim_end);
        match shorter {
            Some(shorter) if !shorter.is_empty() => name = shorter,
            _ => return name,
        }
    }
}

/// Finds names which no other file has. Large and small letters are not distinguished.
#[derive(Default)]
pub struct UniqueNames {
    used: HashSet<String>,
    next: HashMap<String, u32>,
}

const MAXIMUM_LENGTH: usize = 120;

impl UniqueNames {
    /// Returns `folder/name.extension`, with a number if there already is such a file.
    pub fn add(&mut self, folder: &str, name: &str, extension: &str) -> String {
        let mut stem = name.trim_end_matches([' ', '.']);
        if stem.len() > MAXIMUM_LENGTH {
            let end = (0..=MAXIMUM_LENGTH).rev().find(|&i| stem.is_char_boundary(i)).unwrap_or(0);
            stem = &stem[..end];
        }
        let extension = if extension.is_empty() { String::new() } else { format!(".{extension}") };
        let first = format!("{folder}/{stem}{extension}");
        let key = first.to_lowercase();
        if self.used.insert(key.clone()) {
            return first;
        }
        let number = self.next.entry(key).or_insert(0);
        loop {
            let path = format!("{folder}/{stem}_{number}{extension}");
            *number += 1;
            if self.used.insert(path.to_lowercase()) {
                return path;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_names_are_changed() {
        assert_eq!(fix_file_name("a/b:c"), "a_b_c");
        assert_eq!(fix_file_name("con"), "con_");
        assert_eq!(fix_file_name("Aux.txt"), "Aux_.txt");
        assert_eq!(fix_file_name("com"), "com");
        assert_eq!(fix_path("Assets/ a /b."), "Assets/a/b_");
        assert_eq!(without_copy_suffix("Cube (Clone)(Clone)"), "Cube");
    }

    #[test]
    fn names_are_unique_without_regard_to_case() {
        let mut names = UniqueNames::default();
        assert_eq!(names.add("A", "x", "png"), "A/x.png");
        assert_eq!(names.add("A", "X", "png"), "A/X_0.png");
        assert_eq!(names.add("A", "x", "png"), "A/x_1.png");
        assert_eq!(names.add("B", "x", "png"), "B/x.png");
    }
}
