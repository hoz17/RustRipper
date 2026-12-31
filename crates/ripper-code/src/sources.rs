//! The source files of the scripts in a project.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::sync::{Arc, Mutex, PoisonError};

use rayon::prelude::*;
use ripper_core::assemblies::{engine_assembly, is_predefined};
use ripper_core::game::ScriptName;
use ripper_core::project::{Guid, ScriptFile, ScriptSources};
use ripper_io::{Result, UnityVersion, bail};

use crate::decompile::{HELPER, HELPER_SOURCE};
use crate::expression::write_string;
use crate::model::*;
use crate::names::{NameIndex, identifier, short_name};
use crate::needs::AllNeeds;
use crate::packages::Packages;
use crate::source::{BodySource, is_generated, write_type_for};

/// IL2CPP adds an assembly for itself.
const GENERATED: &str = "__Generated";

/// Creates the source files of a project when they are asked for.
pub struct Sources {
    code: Arc<Code>,
    index: NameIndex,
    bodies: Option<Arc<dyn BodySource>>,
    version: UnityVersion,
    packages: Packages,
    files: Vec<ScriptFile>,
    types: HashMap<String, TypeId>,
    /// Which assemblies are in the project
    is_written: Vec<bool>,
    needs: AllNeeds,
    /// The assemblies which use the class for hidden members
    hidden: Mutex<HashSet<u32>>,
}

fn folder_name(name: &str) -> String {
    name.chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect()
}

/// The types of an assembly which get their own files, with the paths of these files
fn type_files(code: &Code, assembly: &Assembly) -> Vec<(String, TypeId)> {
    let mut result = Vec::new();
    let mut used = HashSet::new();
    for id in assembly.types.clone() {
        let definition = code.get(id);
        if definition.declaring.is_some()
            // Programs which hide texts put their methods here.
            || is_generated(definition)
                && (&*definition.name != "<Module>" || definition.methods.iter().all(|m| &*m.name == ".cctor"))
            || is_added_by_compiler(definition)
            || code.needless.contains(&id)
        {
            continue;
        }
        let folder: String = definition.namespace.split('.').filter(|p| !p.is_empty()).map(|p| folder_name(p) + "/").collect();
        let folder = format!("Scripts/{}/{folder}", folder_name(&assembly.name));
        let name = identifier(short_name(&definition.name)).trim_start_matches('@').to_owned();
        // The names of files do not depend on the case of letters.
        let mut path = format!("{folder}{name}.cs");
        let mut number = 1;
        while !used.insert(path.to_lowercase()) {
            path = format!("{folder}{name}_{number}.cs");
            number += 1;
        }
        result.push((path, id));
    }
    result
}

/// The file in which an assembly allows others to use its internal members
fn friends_file(code: &Code, assembly: u32, users: impl Iterator<Item = u32>) -> (String, String) {
    let mut text = "using System.Runtime.CompilerServices;\n\n".to_owned();
    for user in users {
        text.push_str(&format!("[assembly: InternalsVisibleTo(\"{}\")]\n", code.assemblies[user as usize].name));
    }
    (format!("Scripts/{}/InternalsVisibleTo.cs", folder_name(&code.assemblies[assembly as usize].name)), text)
}

impl Sources {
    pub fn new(code: Arc<Code>, bodies: Option<Arc<dyn BodySource>>, version: UnityVersion, packages: Packages) -> Self {
        let mut files = Vec::new();
        let mut types = HashMap::new();
        let is_own = |a: &Assembly| engine_assembly(&a.name, version).is_none() && a.name != GENERATED && !packages.has_assembly(&a.name);
        let is_written: Vec<bool> = code.assemblies.iter().map(is_own).collect();
        for (assembly, _) in code.assemblies.iter().zip(&is_written).filter(|(_, is_written)| **is_written) {
            for (path, id) in type_files(&code, assembly) {
                let definition = code.get(id);
                types.insert(path.clone(), id);
                files.push(ScriptFile {
                    path,
                    assembly: assembly.name.clone(),
                    namespace: definition.namespace.to_string(),
                    class: definition.name.to_string(),
                });
            }
        }
        Self {
            index: NameIndex::new(&code),
            code,
            bodies,
            version,
            packages,
            files,
            types,
            is_written,
            needs: AllNeeds::default(),
            hidden: Mutex::default(),
        }
    }
}

impl Sources {
    fn write(&self, id: TypeId) -> String {
        let is_written = |assembly: u32| self.is_written.get(assembly as usize).copied().unwrap_or(false);
        let text = write_type_for(&self.code, &self.index, self.bodies.as_deref(), id, &is_written, &self.needs);
        if text.contains(HELPER) {
            self.hidden.lock().unwrap_or_else(PoisonError::into_inner).insert(self.code.get(id).assembly);
        }
        text
    }
}

/// The compiler adds these types to assemblies which are made for older versions of .NET.
pub(crate) fn is_added_by_compiler(definition: &TypeDef) -> bool {
    match &*definition.namespace {
        "Microsoft.CodeAnalysis" => &*definition.name == "EmbeddedAttribute",
        "System.Runtime.CompilerServices" => matches!(
            &*definition.name,
            "NullableAttribute"
                | "NullableContextAttribute"
                | "NullablePublicOnlyAttribute"
                | "IsReadOnlyAttribute"
                | "IsByRefLikeAttribute"
                | "IsUnmanagedAttribute"
                | "RefSafetyRulesAttribute"
                | "ScopedRefAttribute"
                | "NativeIntegerAttribute"
        ),
        // Unity creates it for each assembly.
        "" => {
            matches!(&*definition.name, "UnitySourceGeneratedAssemblyMonoScriptTypes_v1" | "$BurstDirectCallInitializer")
                || definition.name.starts_with("__JobReflectionRegistrationOutput__")
        }
        _ => false,
    }
}

impl ScriptSources for Sources {
    fn files(&self) -> Vec<ScriptFile> {
        self.files.clone()
    }

    fn assemblies(&self) -> Vec<String> {
        self.code.assemblies.iter().map(|a| a.name.clone()).collect()
    }

    fn source(&self, file: &ScriptFile) -> Result<String> {
        let Some(&id) = self.types.get(&file.path) else { bail!("the type was not found") };
        Ok(self.write(id))
    }

    fn late_files(&self) -> Vec<(String, String)> {
        // Types which are only written now can need others.
        let mut changed: BTreeMap<String, String> = BTreeMap::new();
        for _ in 0..5 {
            let outdated: HashSet<TypeId> = self.needs.outdated().into_iter().collect();
            let new = self.needs.new_files(&self.code);
            if outdated.is_empty() && new.is_empty() {
                break;
            }
            for id in new {
                let definition = self.code.get(id);
                let folder = folder_name(&self.code.assemblies[definition.assembly as usize].name);
                changed.insert(format!("Scripts/{folder}/{}.cs", identifier(&definition.name)), self.write(id));
            }
            let files = self.types.iter().filter(|(_, id)| outdated.contains(id));
            changed.extend(files.map(|(path, id)| (path.clone(), self.write(*id))));
        }
        let mut result: Vec<_> = changed.into_iter().collect();
        let mut friends: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        let mut all = self.needs.friends();
        // The attributes of the assemblies themselves are not written.
        all.extend(self.code.friends().iter().filter(|(assembly, _)| self.is_written[*assembly as usize]));
        for (assembly, user) in all {
            friends.entry(assembly).or_default().push(user);
        }
        result.extend(friends.into_iter().map(|(assembly, users)| friends_file(&self.code, assembly, users.into_iter())));
        let hidden = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        if !hidden.is_empty() {
            let folder = format!("Scripts/{HELPER}/{HELPER}");
            result.push((format!("{folder}.cs"), HELPER_SOURCE.to_owned()));
            // Otherwise Unity adds a reference to `UnityEngine.UI`, which can need the helper itself.
            let text = format!("{{\n    \"name\": \"{HELPER}\",\n    \"noEngineReferences\": true\n}}\n");
            result.push((format!("{folder}.asmdef"), text));
        }
        for &index in hidden.iter() {
            let assembly = &self.code.assemblies[index as usize];
            if !is_predefined(&assembly.name) {
                result.push(self.definition(assembly, true));
            }
        }
        result
    }

    /// Each assembly needs a definition, except for the predefined ones.
    fn extra_files(&self) -> Vec<(String, String)> {
        let all = self.code.assemblies.iter().zip(&self.is_written);
        all.filter(|(a, is_written)| **is_written && !is_predefined(&a.name)).map(|(a, _)| self.definition(a, false)).collect()
    }

    fn packages(&self) -> Vec<(String, String)> {
        self.packages.used.iter().map(|(name, version)| (name.clone(), version.clone())).collect()
    }

    fn openupm_packages(&self) -> Vec<String> {
        self.packages.openupm.iter().cloned().collect()
    }

    fn package_script(&self, script: &ScriptName) -> Option<Guid> {
        self.packages.script(&script.assembly, &script.namespace, &script.class)
    }

    fn package_files(&self) -> Vec<(String, String)> {
        let mut result = Vec::new();
        for (index, assembly) in self.code.assemblies.iter().enumerate().filter(|(_, a)| self.packages.has_assembly(&a.name)) {
            let types = type_files(&self.code, assembly);
            result.par_extend(types.into_par_iter().map(|(path, id)| {
                let text = write_type_for(&self.code, &self.index, None, id, &|_| false, &AllNeeds::default());
                (path, text)
            }));
            result.push(self.definition(assembly, false));
            let index = index as u32;
            let mut users: Vec<u32> = self.code.friends().iter().filter(|(owner, _)| *owner == index).map(|(_, user)| *user).collect();
            users.sort_unstable();
            result.push(friends_file(&self.code, index, users.into_iter()));
        }
        result
    }
}

impl Sources {
    /// The file which makes an assembly of a folder
    fn definition(&self, assembly: &Assembly, uses_hidden: bool) -> (String, String) {
        let is_own = |name: &str| engine_assembly(name, self.version).is_none();
        let mut text = String::from("{\n    \"name\": ");
        write_string(&mut text, &assembly.name);
        text.push_str(",\n    \"references\": [");
        // The compiler also needs the assemblies which the types of the others come from.
        let mut references: Vec<&str> = if uses_hidden { vec![HELPER] } else { Vec::new() };
        let mut next: Vec<&Assembly> = vec![assembly];
        while let Some(current) = next.pop() {
            for reference in current.references.iter().filter(|r| is_own(r) && **r != assembly.name && !is_predefined(r)) {
                if let Some(found) = self.code.assemblies.iter().find(|a| a.name == *reference)
                    && !references.contains(&&**reference)
                {
                    references.push(reference);
                    next.push(found);
                }
            }
        }
        references.sort();
        for (index, reference) in references.into_iter().enumerate() {
            let _ = write!(text, "{}\n        ", if index > 0 { "," } else { "" });
            write_string(&mut text, reference);
        }
        if !text.ends_with('[') {
            text.push_str("\n    ");
        }
        text.push_str("],\n    \"allowUnsafeCode\": true\n}\n");
        let name = folder_name(&assembly.name);
        (format!("Scripts/{name}/{name}.asmdef"), text)
    }
}
