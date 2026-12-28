//! The packages which Unity downloads from its own registry and from OpenUPM.
//!
//! Games do not say which packages they were made with. The file `data/packages.json.gz`, which `tools/index_packages.py` writes,
//! has the names in the code of common packages and the versions which have them. A game was made with the version that has all
//! of its names. If no version has them, the package was changed, and the code of the game has to be used.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;

use ripper_core::assemblies::parse_guid;
use ripper_core::project::Guid;
use ripper_io::UnityVersion;
use serde_json::Value;

use crate::model::{Code, Kind, TypeDef};
use crate::source::is_generated;
use crate::sources::is_added_by_compiler;

static DATA: &[u8] = include_bytes!("../data/packages.json.gz");
/// The part of the names which can be missing in the best version. Some names only exist on certain platforms.
const MAX_MISSING: usize = 200;

/// Versions, with one bit for each. The first one is the oldest.
type Versions = u64;

/// What the file says about a package
pub struct Known {
    versions: Vec<String>,
    pub is_from_openupm: bool,
    /// Versions which do not work with older ones than this version of Unity
    unity: Vec<(String, Versions)>,
    dependencies: Vec<(String, Versions)>,
    assemblies: HashMap<String, Contents>,
}

struct Contents {
    versions: Versions,
    types: HashMap<String, Versions>,
    /// The names of members and parameters which are not the name of a type too
    names: HashMap<String, Versions>,
    scripts: Vec<(String, Versions)>,
}

impl Contents {
    /// The GUID of a script in a version. The name has the namespace in front of it.
    fn script(&self, name: &str, version: usize) -> Option<Guid> {
        let find = |is_wanted: &dyn Fn(&str) -> bool| {
            let known = self.scripts.iter().filter(|(_, versions)| *versions >> version & 1 == 1);
            known.filter_map(|(text, _)| text.split_once('=')).find(|(script, _)| is_wanted(script)).map(|(_, guid)| parse_guid(guid))
        };
        // A namespace inside of another one is only known by the inner part of its name.
        let is_inner = |script: &str| name.strip_suffix(script).is_some_and(|outer| outer.ends_with('.'));
        find(&|script| script == name).or_else(|| find(&is_inner))
    }
}

/// The version of a package which a game was made with
#[derive(Debug, PartialEq)]
pub struct Choice {
    pub version: String,
    pub dependencies: Vec<String>,
    /// The GUIDs of scripts by assembly, namespace and class
    pub scripts: HashMap<(String, String, String), Guid>,
}

/// Reads all packages.
pub fn read() -> BTreeMap<String, Known> {
    let mut text = Vec::new();
    let is_read = flate2::read::GzDecoder::new(DATA).read_to_end(&mut text).is_ok();
    let value: Value = if is_read { serde_json::from_slice(&text).unwrap_or_default() } else { Value::Null };
    value.as_object().into_iter().flatten().map(|(name, value)| (name.clone(), Known::read(value))).collect()
}

/// Names are grouped by the versions which have them.
fn groups(value: &Value) -> impl Iterator<Item = (String, Versions)> + '_ {
    value.as_object().into_iter().flatten().flat_map(|(versions, names)| {
        let versions = Versions::from_str_radix(versions, 16).unwrap_or_default();
        names.as_str().unwrap_or_default().split(' ').filter(|n| !n.is_empty()).map(move |name| (name.to_owned(), versions))
    })
}

impl Known {
    fn read(value: &Value) -> Self {
        let assemblies = value["assemblies"].as_object().into_iter().flatten().map(|(name, value)| {
            let contents = Contents {
                versions: value["in"].as_str().and_then(|v| Versions::from_str_radix(v, 16).ok()).unwrap_or_default(),
                types: groups(&value["types"]).collect(),
                names: groups(&value["names"]).collect(),
                scripts: groups(&value["scripts"]).collect(),
            };
            (name.clone(), contents)
        });
        Self {
            versions: value["versions"].as_str().unwrap_or_default().split(' ').map(str::to_owned).collect(),
            is_from_openupm: value["registry"] == "openupm",
            unity: groups(&value["unity"]).collect(),
            dependencies: groups(&value["dependencies"]).collect(),
            assemblies: assemblies.collect(),
        }
    }

    pub fn assemblies(&self) -> impl Iterator<Item = &str> {
        self.assemblies.keys().map(String::as_str)
    }

    /// The versions which work with a version of Unity
    fn usable(&self, version: UnityVersion) -> Versions {
        let too_new = self.unity.iter().filter(|(needed, _)| {
            let mut parts = needed.split('.').map(|p| p.parse::<u16>().unwrap_or_default());
            let needed = UnityVersion::first(parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
            needed > version
        });
        let all = Versions::MAX >> (Versions::BITS - (self.versions.len() as u32).clamp(1, Versions::BITS));
        all & !too_new.fold(0, |all, (_, versions)| all | versions)
    }

    fn dependencies_of(&self, index: usize) -> Vec<String> {
        self.dependencies.iter().filter(|(_, versions)| versions >> index & 1 == 1).map(|(name, _)| name.clone()).collect()
    }

    /// The newest version, for a package which others need but whose code is not in the game
    pub fn newest(&self, version: UnityVersion) -> Option<Choice> {
        let index = self.usable(version).checked_ilog2()? as usize;
        Some(Choice { version: self.versions.get(index)?.clone(), dependencies: self.dependencies_of(index), scripts: HashMap::new() })
    }

    /// Finds the version which a game was made with. An error says why it is none of them.
    pub fn choose(
        &self,
        code: &Code,
        found: &[(&str, usize)],
        scripts: &[(String, String, String)],
        version: UnityVersion,
    ) -> Result<Choice, String> {
        let mut own = Vec::new();
        for (name, assembly) in found {
            own.push((*name, names_of(code, *assembly)));
        }
        let index = self.best(&own, self.usable(version))?;
        let mut guids = HashMap::new();
        for script in scripts {
            let (assembly, namespace, class) = script;
            let Some(contents) = found.iter().find(|(name, _)| name == assembly).map(|_| &self.assemblies[assembly]) else { continue };
            let name = format!("{namespace}.{}", class.split('`').next().unwrap_or_default());
            let guid = contents.script(&name, index);
            guids.insert(script.clone(), guid.ok_or_else(|| format!("the script {name} was not found"))?);
        }
        Ok(Choice { version: self.versions[index].clone(), dependencies: self.dependencies_of(index), scripts: guids })
    }

    /// The number of the version which has the names in the assemblies of a game
    fn best(&self, own: &[(&str, Names)], usable: Versions) -> Result<usize, String> {
        let mut usable = usable;
        let mut missing = vec![0usize; self.versions.len()];
        let mut extra = vec![0usize; self.versions.len()];
        let mut count = 0;
        let each = |versions: Versions, counts: &mut [usize]| {
            counts.iter_mut().enumerate().for_each(|(index, count)| *count += usize::from(versions >> index & 1 == 1));
        };
        for (assembly, names) in own {
            let contents = &self.assemblies[*assembly];
            usable &= contents.versions;
            if let Some(name) = names.types.iter().find(|name| !contents.types.contains_key(**name)) {
                return Err(format!("{assembly} has a type {name} in the game"));
            }
            for (name, place) in &names.members {
                let versions = [&contents.names, &contents.types].iter().filter_map(|names| names.get(*name)).fold(0, |all, v| all | v);
                if versions == 0 {
                    return Err(format!("{assembly} has a member {place}.{name} in the game"));
                }
                each(!versions, &mut missing);
            }
            names.types.iter().for_each(|name| each(!contents.types[*name], &mut missing));
            count += names.members.len() + names.types.len();
            // Games do not have everything that a package has, but names which come later make a version less likely.
            for (name, versions) in contents.names.iter().chain(&contents.types) {
                if *versions != contents.versions && !names.members.contains_key(name.as_str()) && !names.types.contains(name.as_str()) {
                    each(*versions, &mut extra);
                }
            }
        }
        let possible = |index: &usize| usable >> index & 1 == 1;
        let best = (0..self.versions.len()).filter(possible).min_by_key(|&i| (missing[i], extra[i], std::cmp::Reverse(i)));
        let best = best.ok_or("no version of it works with this version of Unity")?;
        if missing[best] * MAX_MISSING > count {
            return Err(format!("even version {} does not have {} of the names in the game", self.versions[best], missing[best]));
        }
        // Later corrections of the same version can only differ in the code of methods.
        let series = |index: usize| self.versions[index].rsplit_once('.').map(|(series, _)| series);
        let last = (best..self.versions.len()).rev().filter(possible).find(|&i| series(i) == series(best) && missing[i] == missing[best]);
        Ok(last.unwrap_or(best))
    }
}

/// The names in the code of an assembly which its source code must have too
#[derive(Default)]
struct Names<'a> {
    types: HashSet<&'a str>,
    /// Members and parameters, with a type which has them
    members: HashMap<&'a str, &'a str>,
}

/// Whether a name can come from source code
fn is_written(name: &str) -> bool {
    // Tools which change compiled code give names with two underscores to what they add.
    !name.starts_with("__")
        && name.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn names_of(code: &Code, assembly: usize) -> Names<'_> {
    let mut result = Names::default();
    for id in code.assemblies[assembly].types.clone() {
        let definition = code.get(id);
        let plain = definition.name.split('`').next().unwrap_or_default();
        let is_hidden = |definition: &TypeDef| {
            is_generated(definition)
                || is_added_by_compiler(definition)
                || !is_written(definition.name.split('`').next().unwrap_or_default())
        };
        let mut around = Some(definition);
        let mut is_known = true;
        while let Some(part) = around {
            is_known &= !is_hidden(part);
            around = part.declaring.map(|id| code.get(id));
        }
        if !is_known {
            continue;
        }
        if definition.declaring.is_none() {
            result.types.insert(plain);
        } else {
            result.members.insert(plain, plain);
        }
        // The compiler writes the members of delegates and many of those of records.
        let is_record = definition.methods.iter().any(|m| &*m.name == "PrintMembers");
        if definition.kind == Kind::Delegate {
            continue;
        }
        let fields = definition.fields.iter().map(|f| &*f.name).filter(|name| *name != "value__");
        let properties = definition.properties.iter().map(|p| &*p.name).filter(|name| !matches!(*name, "Item" | "EqualityContract"));
        let events = definition.events.iter().map(|e| &*e.name);
        for name in fields.chain(properties).chain(events).filter(|name| is_written(name)) {
            result.members.insert(name, plain);
        }
        let accessors = definition.properties.iter().flat_map(|p| [p.getter, p.setter]);
        let accessors: HashSet<u32> = accessors.chain(definition.events.iter().flat_map(|e| [e.adder, e.remover])).flatten().collect();
        for (index, method) in definition.methods.iter().enumerate() {
            let is_special = method.name.starts_with("op_") || matches!(&*method.name, "Finalize" | "Main");
            if is_record || is_special || !is_written(&method.name) || accessors.contains(&(index as u32)) {
                continue;
            }
            result.members.insert(&method.name, plain);
            result.members.extend(method.parameters.iter().map(|p| &*p.name).filter(|name| is_written(name)).map(|name| (name, plain)));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_found_by_names() {
        let value = serde_json::json!({
            "registry": "openupm",
            "versions": "1.0.0 1.1.0 1.1.1 2.0.0",
            "unity": { "7": "2019.4", "8": "6000.0" },
            "dependencies": { "f": "com.unity.ugui", "8": "com.unity.new" },
            "assemblies": { "Effects": {
                "in": "f",
                "types": { "f": "Effect", "8": "NewEffect" },
                "names": { "f": "strength", "e": "color", "8": "speed", "1": "tint" },
                "scripts": { "f": "Effects.Effect=0123456789abcdef0123456789abcdef" },
            } },
        });
        let known = Known::read(&value);
        let best = |types: &[&'static str], members: &[&'static str], unity: &str| {
            let names = Names { types: types.iter().copied().collect(), members: members.iter().map(|m| (*m, "Effect")).collect() };
            known.best(&[("Effects", names)], known.usable(unity.parse().unwrap())).map(|index| known.versions[index].clone())
        };
        assert_eq!(best(&["Effect"], &["strength", "tint"], "2022.3.1f1").unwrap(), "1.0.0");
        // Corrections do not change names, so the last one is as good as the others.
        assert_eq!(best(&["Effect"], &["strength", "color"], "2022.3.1f1").unwrap(), "1.1.1");
        assert_eq!(best(&["Effect", "NewEffect"], &["color"], "6000.0.1f1").unwrap(), "2.0.0");
        assert!(best(&["Effect", "NewEffect"], &["color"], "2022.3.1f1").is_err());
        // The game has its own additions.
        assert!(best(&["Effect"], &["strength", "ownColor"], "2022.3.1f1").unwrap_err().contains("ownColor"));
        assert!(best(&["OwnEffect"], &[], "2022.3.1f1").unwrap_err().contains("OwnEffect"));
        assert_eq!(known.newest("2022.3.1f1".parse().unwrap()).unwrap().dependencies, ["com.unity.ugui"]);
        assert!(known.is_from_openupm);
        let script = |name: &str| known.assemblies["Effects"].script(name, 0);
        assert!(script("Effects.Effect").is_some());
        assert_eq!(script("Company.Effects.Effect"), script("Effects.Effect"));
        assert!(script("SideEffects.Effect").is_none());
    }

    #[test]
    fn all_packages_can_be_read() {
        let all = read();
        assert!(all.len() > 100);
        assert!(all.values().all(|known| known.versions.len() <= Versions::BITS as usize && !known.versions[0].is_empty()));
        assert!(all["com.unity.inputsystem"].assemblies().any(|name| name == "Unity.InputSystem"));
        assert!(all["com.cysharp.unitask"].is_from_openupm);
    }
}
