//! Finds the original packages whose code is in a game.
//!
//! Much of the code in a game comes from packages such as the one for user interfaces. A project can use the original
//! packages instead of restored code: Unity downloads them, or has them in the folder of the editor. Assets refer to scripts
//! by the GUIDs in the `.meta` files of a package. The packages in the folder of the editor are read here, and `registry` knows those
//! which Unity downloads.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use ripper_core::assemblies::parse_guid;
use ripper_core::project::Guid;
use ripper_core::yaml::guid_text;
use ripper_io::UnityVersion;
use serde_json::Value;

use crate::model::{Code, TypeDef};
use crate::names::{identifier, short_name};
use crate::registry;
use crate::source::is_generated;
use crate::sources::is_added_by_compiler;

/// Packages which others need, although it may not be possible to find their versions. Unity downloads the ones which are needed.
/// Assets do not refer to them, so it is enough to know the assemblies.
const DOWNLOADED: [(&str, &[&str]); 7] = [
    ("com.unity.burst", &["Unity.Burst", "Unity.Burst.Unsafe"]),
    ("com.unity.collections", &["Unity.Collections", "Unity.Collections.LowLevel.ILSupport"]),
    ("com.unity.mathematics", &["Unity.Mathematics"]),
    ("com.unity.nuget.mono-cecil", &[]),
    ("com.unity.searcher", &[]),
    ("com.unity.test-framework", &[]),
    ("com.unity.test-framework.performance", &[]),
];

/// The packages which a project uses instead of restored code
#[derive(Debug, Default)]
pub struct Packages {
    /// The names and versions of the packages which the project asks for
    pub used: BTreeMap<String, String>,
    /// The packages which are not used although the game has their code, with the reasons
    pub rejected: BTreeMap<String, String>,
    /// The packages which are on OpenUPM instead of the registry of Unity, together with what they need
    pub openupm: BTreeSet<String>,
    /// All assemblies which the packages contain
    assemblies: HashSet<String>,
    /// The GUIDs of scripts by assembly, namespace and class
    scripts: HashMap<(String, String, String), Guid>,
}

/// A package in the folder of the editor or in a registry
struct Package {
    /// Empty if the package has to be downloaded
    folder: PathBuf,
    version: String,
    dependencies: Vec<String>,
    /// The assemblies with the folders of their definitions
    assemblies: HashMap<String, PathBuf>,
}

/// The assemblies, namespaces and classes of scripts
type Scripts = [(String, String, String)];

/// A C# file of a package
struct Source {
    assembly: String,
    /// The name of the file without its extension
    name: String,
    guid: Option<Guid>,
    namespaces: HashSet<String>,
    types: HashSet<String>,
}

impl Packages {
    /// Compares the code of a game with the packages in a folder of an editor and, if `version` is there, with those which this version
    /// of Unity can download. `scripts` are the scripts which assets use.
    pub fn find(folder: Option<&Path>, version: Option<UnityVersion>, code: &Code, scripts: &Scripts) -> Self {
        let mut all = folder.map(read_packages).unwrap_or_default();
        let own: HashMap<&str, usize> = code.assemblies.iter().enumerate().map(|(index, a)| (a.name.as_str(), index)).collect();
        let mut result = Self::default();
        let mut accepted: HashSet<String> = HashSet::new();
        for (name, package) in &all {
            let found: Vec<&str> = package.assemblies.keys().map(String::as_str).filter(|a| own.contains_key(a)).collect();
            if found.is_empty() {
                continue;
            }
            match package.compare(code, &found, &own, scripts) {
                Ok(known) => {
                    accepted.insert(name.clone());
                    result.scripts.extend(known);
                }
                Err(reason) => drop(result.rejected.insert(name.clone(), reason)),
            }
        }
        if let Some(version) = version {
            result.find_downloads(version, code, scripts, &mut all, &mut accepted);
        }
        result.reject_dependent(&all, &mut accepted);
        for name in &accepted {
            result.used.insert(name.clone(), all[name].version.clone());
            for part in with_dependencies(&all, name) {
                // Only Unity itself publishes packages with such names.
                if !part.starts_with("com.unity.") {
                    result.openupm.insert(part.to_owned());
                }
                match all.get(part) {
                    Some(package) => result.assemblies.extend(package.assemblies.keys().cloned()),
                    None => result.assemblies.extend(downloaded(part).unwrap_or_default().iter().map(|a| (*a).to_owned())),
                }
            }
        }
        result.scripts.retain(|(assembly, _, _), _| result.assemblies.contains(assembly));
        result
    }

    /// Finds the packages which Unity can download.
    fn find_downloads(
        &mut self,
        version: UnityVersion,
        code: &Code,
        scripts: &Scripts,
        all: &mut BTreeMap<String, Package>,
        accepted: &mut HashSet<String>,
    ) {
        let own = || code.assemblies.iter().enumerate().filter(|(_, a)| !a.is_engine).map(|(index, a)| (a.name.as_str(), index));
        let mut taken: HashSet<String> = accepted.iter().flat_map(|name| all[name].assemblies.keys().cloned()).collect();
        // Several packages can have the same assembly. Those of Unity are more common.
        let mut known: Vec<_> = registry::read().into_iter().filter(|(name, _)| !all.contains_key(name)).collect();
        known.sort_by_key(|(_, package)| package.is_from_openupm);
        for (name, package) in known {
            let assemblies: HashMap<String, PathBuf> = package.assemblies().map(|a| (a.to_owned(), PathBuf::new())).collect();
            let found: Vec<(&str, usize)> = own().filter(|(assembly, _)| assemblies.contains_key(*assembly)).collect();
            let choice = if found.is_empty() || found.iter().any(|(assembly, _)| taken.contains(*assembly)) {
                // Others can still need it.
                package.newest(version)
            } else {
                match package.choose(code, &found, scripts, version) {
                    Ok(choice) => {
                        accepted.insert(name.clone());
                        taken.extend(assemblies.keys().cloned());
                        Some(choice)
                    }
                    Err(_) if downloaded(&name).is_some() => None,
                    Err(reason) => {
                        self.rejected.insert(name.clone(), reason);
                        None
                    }
                }
            };
            if let Some(choice) = choice {
                self.scripts.extend(choice.scripts);
                all.insert(
                    name,
                    Package { folder: PathBuf::new(), version: choice.version, dependencies: choice.dependencies, assemblies },
                );
            }
        }
    }

    /// An assembly cannot be in the project and in a package. So a package cannot be used if one which it needs is not used,
    /// or is not known here.
    fn reject_dependent(&mut self, all: &BTreeMap<String, Package>, accepted: &mut HashSet<String>) {
        for name in accepted.clone() {
            let problem = with_dependencies(all, &name).into_iter().find_map(|part| {
                if self.rejected.contains_key(part) {
                    Some(format!("it needs {part}, which is different in the game"))
                } else if !all.contains_key(part) && downloaded(part).is_none() {
                    Some(format!("it needs {part}, which is not known"))
                } else {
                    None
                }
            });
            if let Some(problem) = problem {
                accepted.remove(&name);
                self.rejected.insert(name, problem);
            }
        }
    }

    pub fn has_assembly(&self, name: &str) -> bool {
        self.assemblies.contains(name)
    }

    /// The GUID of the file with a script
    pub fn script(&self, assembly: &str, namespace: &str, class: &str) -> Option<Guid> {
        self.scripts.get(&(assembly.to_owned(), namespace.to_owned(), class.to_owned())).copied()
    }
}

fn downloaded(name: &str) -> Option<&'static [&'static str]> {
    DOWNLOADED.iter().find(|(known, _)| *known == name).map(|(_, assemblies)| *assemblies)
}

/// A package and everything that it needs, except for the modules of the engine
fn with_dependencies<'a>(all: &'a BTreeMap<String, Package>, name: &'a str) -> Vec<&'a str> {
    let mut result = vec![name];
    let mut next = 0;
    while let Some(&current) = result.get(next) {
        next += 1;
        for part in all.get(current).into_iter().flat_map(|p| &p.dependencies) {
            if !result.contains(&part.as_str()) {
                result.push(part);
            }
        }
    }
    result
}

fn read_packages(folder: &Path) -> BTreeMap<String, Package> {
    let folders: Vec<PathBuf> = fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).collect();
    folders.into_par_iter().filter_map(Package::read).collect()
}

fn read_json(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
}

fn is_module(name: &str) -> bool {
    name.starts_with("com.unity.modules.")
}

/// All files below a folder which Unity uses. It ignores folders whose names end with `~` or start with a dot.
fn files_below(folder: &Path, result: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.ends_with('~') || name.starts_with('.') {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_below(&entry.path(), result),
            Ok(kind) if kind.is_file() => result.push(entry.path()),
            _ => {}
        }
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().is_some_and(|e| e == extension)
}

impl Package {
    fn read(folder: PathBuf) -> Option<(String, Self)> {
        let description = read_json(&folder.join("package.json"))?;
        let name = description["name"].as_str()?.to_owned();
        if is_module(&name) {
            return None;
        }
        let dependencies = description["dependencies"].as_object();
        let dependencies = dependencies.into_iter().flatten().map(|(name, _)| name.clone()).filter(|n| !is_module(n)).collect();
        let mut files = Vec::new();
        files_below(&folder, &mut files);
        let mut assemblies = HashMap::new();
        for file in files.iter().filter(|f| has_extension(f, "asmdef")) {
            if let (Some(definition), Some(parent)) = (read_json(file), file.parent())
                && let Some(assembly) = definition["name"].as_str()
            {
                assemblies.insert(assembly.to_owned(), parent.to_owned());
            }
        }
        let version = description["version"].as_str()?.to_owned();
        Some((name, Self { folder, version, dependencies, assemblies }))
    }

    /// Which assembly the files of each folder belong to. A folder can also name an assembly of another one.
    fn owners(&self, files: &[PathBuf]) -> HashMap<PathBuf, String> {
        let mut result: HashMap<PathBuf, String> = self.assemblies.iter().map(|(name, folder)| (folder.clone(), name.clone())).collect();
        let definitions = files.iter().filter(|f| has_extension(f, "asmdef"));
        let guids: HashMap<String, String> =
            definitions.filter_map(|f| Some((guid_text(meta_guid(f)?), result.get(f.parent()?)?.clone()))).collect();
        let mut more = Vec::new();
        for file in files.iter().filter(|f| has_extension(f, "asmref")) {
            let Some(reference) = read_json(file).and_then(|r| Some(r["reference"].as_str()?.to_owned())) else { continue };
            let name = match reference.strip_prefix("GUID:") {
                // The parts of other packages are not needed.
                Some(guid) => guids.get(guid).cloned().unwrap_or_default(),
                None => reference,
            };
            more.extend(file.parent().map(|folder| (folder.to_owned(), name)));
        }
        result.extend(more);
        result
    }

    /// Reads the files of some assemblies.
    fn sources(&self, wanted: &[&str]) -> Vec<Source> {
        let mut files = Vec::new();
        files_below(&self.folder, &mut files);
        let owners = self.owners(&files);
        let files: Vec<&PathBuf> = files.iter().filter(|f| has_extension(f, "cs")).collect();
        let read = |file: &&PathBuf| {
            let assembly = file.ancestors().skip(1).find_map(|folder| owners.get(folder))?;
            if !wanted.contains(&assembly.as_str()) {
                return None;
            }
            let bytes = fs::read(file).ok()?;
            let (namespaces, types) = declarations(&String::from_utf8_lossy(&bytes));
            let name = file.file_stem()?.to_str()?.to_owned();
            Some(Source { assembly: assembly.clone(), name, guid: meta_guid(file), namespaces, types })
        };
        files.par_iter().filter_map(read).collect()
    }

    /// Finds the scripts of a game in the package. An error says how the game is different.
    fn compare(
        &self,
        code: &Code,
        found: &[&str],
        own: &HashMap<&str, usize>,
        scripts: &Scripts,
    ) -> Result<HashMap<(String, String, String), Guid>, String> {
        let sources = self.sources(found);
        for name in found {
            let known: HashSet<&str> = sources.iter().filter(|s| s.assembly == *name).flat_map(|s| &s.types).map(String::as_str).collect();
            for id in code.assemblies[own[name]].types.clone() {
                let definition = code.get(id);
                if definition.declaring.is_none() && !is_added(definition) && !known.contains(plain_name(&definition.name).as_str()) {
                    return Err(format!("{name} has a type {} in the game", definition.name));
                }
            }
        }
        let mut result = HashMap::new();
        for script in scripts.iter().filter(|(assembly, _, _)| found.contains(&assembly.as_str())) {
            let (assembly, namespace, class) = script;
            let class = plain_name(class);
            let has_script = |s: &&Source| {
                s.assembly == *assembly && s.types.contains(&class) && (namespace.is_empty() || s.namespaces.contains(namespace))
            };
            // Usually the file has the name of the script.
            let file = sources.iter().filter(has_script).max_by_key(|s| s.name == class);
            let guid = file.and_then(|s| s.guid).ok_or_else(|| format!("the script {namespace}.{class} was not found"))?;
            result.insert(script.clone(), guid);
        }
        Ok(result)
    }
}

/// The name of a type without the number of its type parameters
fn plain_name(name: &str) -> String {
    identifier(short_name(name)).trim_start_matches('@').to_owned()
}

/// Whether a compiler or Unity added the type to the assembly
fn is_added(definition: &TypeDef) -> bool {
    is_generated(definition) || is_added_by_compiler(definition)
}

/// The GUID in the `.meta` file of a file
fn meta_guid(file: &Path) -> Option<Guid> {
    let mut path = file.as_os_str().to_owned();
    path.push(".meta");
    let text = fs::read_to_string(path).ok()?;
    let digits = text.lines().find_map(|line| line.strip_prefix("guid:"))?.trim();
    (digits.len() == 32 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then(|| parse_guid(digits))
}

/// The namespaces and the names of the types which a C# file declares. Code which is switched off counts too, because the
/// symbols of the game are not known. So this can find too much, for example words in comments, but never too little.
fn declarations(text: &str) -> (HashSet<String>, HashSet<String>) {
    let (mut namespaces, mut types) = (HashSet::new(), HashSet::new());
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = text;
    while let Some(start) = rest.find(is_part) {
        rest = &rest[start..];
        let end = rest.find(|c| !is_part(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        rest = after;
        let next = after.trim_start().trim_start_matches('@');
        match word {
            "class" | "struct" | "enum" | "interface" | "record" => {
                let name = &next[..next.find(|c| !is_part(c)).unwrap_or(next.len())];
                if !name.is_empty() {
                    types.insert(name.to_owned());
                }
            }
            "namespace" => {
                let name = &next[..next.find(|c| !is_part(c) && c != '.').unwrap_or(next.len())];
                namespaces.insert(name.to_owned());
            }
            // The name comes before the parameters: `delegate Task<int> Name<T>(T value)`
            "delegate" => {
                let head = next.split(['(', ';', '{']).next().unwrap_or_default().trim_end();
                let head = if head.ends_with('>') { head.rsplit_once('<').map_or(head, |(head, _)| head.trim_end()) } else { head };
                let name = head.rsplit(|c| !is_part(c)).next().unwrap_or_default();
                if !name.is_empty() {
                    types.insert(name.to_owned());
                }
            }
            _ => {}
        }
    }
    (namespaces, types)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_are_found() {
        let text = "namespace A.B\n{\n    public partial class First<T> : Other where T : struct\n    {\n    }\n    enum @Second { A }\n    public delegate Task<int> Third<in T>(T value);\n    delegate void Fourth();\n    readonly struct Fifth{}\n}";
        let (namespaces, types) = declarations(text);
        assert_eq!(namespaces, HashSet::from(["A.B".to_owned()]));
        for name in ["First", "Second", "Third", "Fourth", "Fifth"] {
            assert!(types.contains(name), "{name} in {types:?}");
        }
        assert!(!types.contains("Other") && !types.contains("Task"));
    }

    #[test]
    fn packages_need_their_dependencies() {
        let package = |dependencies: &[&str], assembly: &str| Package {
            folder: PathBuf::new(),
            version: "1.0.0".to_owned(),
            dependencies: dependencies.iter().map(|d| (*d).to_owned()).collect(),
            assemblies: HashMap::from([(assembly.to_owned(), PathBuf::new())]),
        };
        let all = BTreeMap::from([
            ("top".to_owned(), package(&["middle"], "Top")),
            ("middle".to_owned(), package(&["bottom", "com.unity.burst"], "Middle")),
            ("bottom".to_owned(), package(&["middle"], "Bottom")),
            ("strange".to_owned(), package(&["missing"], "Strange")),
        ]);
        assert_eq!(with_dependencies(&all, "top"), ["top", "middle", "bottom", "com.unity.burst"]);
        let mut packages = Packages::default();
        let names = |names: &[&str]| -> HashSet<String> { names.iter().map(|n| (*n).to_owned()).collect() };
        let mut accepted = names(&["top", "middle", "bottom", "strange"]);
        packages.reject_dependent(&all, &mut accepted);
        assert_eq!(accepted, names(&["top", "middle", "bottom"]));
        packages.rejected.insert("bottom".to_owned(), String::new());
        accepted.remove("bottom");
        packages.reject_dependent(&all, &mut accepted);
        assert!(accepted.is_empty(), "{accepted:?}");
    }
}
