//! The source files of the scripts in a project.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

use ripper_core::assemblies::{engine_assembly, is_predefined};
use ripper_core::project::{ScriptFile, ScriptSources};
use ripper_io::{Result, UnityVersion, bail};

use crate::expression::write_string;
use crate::model::*;
use crate::names::{NameIndex, identifier, short_name};
use crate::needs::AllNeeds;
use crate::source::{BodySource, is_generated, write_type_for};

/// IL2CPP adds an assembly for itself.
const GENERATED: &str = "__Generated";

/// Creates the source files of a project when they are asked for.
pub struct Sources {
    code: Arc<Code>,
    index: NameIndex,
    bodies: Option<Arc<dyn BodySource>>,
    version: UnityVersion,
    files: Vec<ScriptFile>,
    types: HashMap<String, TypeId>,
    /// Which assemblies are in the project
    is_written: Vec<bool>,
    needs: AllNeeds,
}

fn folder_name(name: &str) -> String {
    name.chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect()
}

impl Sources {
    pub fn new(code: Arc<Code>, bodies: Option<Arc<dyn BodySource>>, version: UnityVersion) -> Self {
        let mut files = Vec::new();
        let mut types = HashMap::new();
        let is_own = |a: &Assembly| engine_assembly(&a.name, version).is_none() && a.name != GENERATED;
        let is_written = code.assemblies.iter().map(is_own).collect();
        for assembly in code.assemblies.iter().filter(|a| is_own(a)) {
            let mut used = HashSet::new();
            for id in assembly.types.clone() {
                let definition = code.get(id);
                if definition.declaring.is_some()
                    || &*definition.name == "<Module>"
                    || is_generated(definition)
                    || is_added_by_compiler(definition)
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
                types.insert(path.clone(), id);
                files.push(ScriptFile {
                    path,
                    assembly: assembly.name.clone(),
                    namespace: definition.namespace.to_string(),
                    class: definition.name.to_string(),
                });
            }
        }
        Self { index: NameIndex::new(&code), code, bodies, version, files, types, is_written, needs: AllNeeds::default() }
    }
}

impl Sources {
    fn write(&self, id: TypeId) -> String {
        let is_written = |assembly: u32| self.is_written.get(assembly as usize).copied().unwrap_or(false);
        write_type_for(&self.code, &self.index, self.bodies.as_deref(), id, &is_written, &self.needs)
    }
}

/// The compiler adds these types to assemblies which are made for older versions of .NET.
fn is_added_by_compiler(definition: &TypeDef) -> bool {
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

    fn source(&self, file: &ScriptFile) -> Result<String> {
        let Some(&id) = self.types.get(&file.path) else { bail!("the type was not found") };
        Ok(self.write(id))
    }

    fn late_files(&self) -> Vec<(String, String)> {
        let outdated: HashSet<TypeId> = self.needs.outdated().into_iter().collect();
        let files = self.types.iter().filter(|(_, id)| outdated.contains(id));
        let mut result: Vec<_> = files.map(|(path, id)| (path.clone(), self.write(*id))).collect();
        let mut friends: BTreeMap<u32, String> = BTreeMap::new();
        for (assembly, user) in self.needs.friends() {
            let text = friends.entry(assembly).or_insert_with(|| "using System.Runtime.CompilerServices;\n\n".to_owned());
            text.push_str(&format!("[assembly: InternalsVisibleTo(\"{}\")]\n", self.code.assemblies[user as usize].name));
        }
        let path = |assembly: u32| format!("Scripts/{}/InternalsVisibleTo.cs", folder_name(&self.code.assemblies[assembly as usize].name));
        result.extend(friends.into_iter().map(|(assembly, text)| (path(assembly), text)));
        result
    }

    /// Each assembly needs a definition, except for the predefined ones.
    fn extra_files(&self) -> Vec<(String, String)> {
        let is_own = |name: &str| engine_assembly(name, self.version).is_none();
        let mut result = Vec::new();
        for assembly in self.code.assemblies.iter().filter(|a| is_own(&a.name) && !is_predefined(&a.name) && a.name != GENERATED) {
            let mut text = String::from("{\n    \"name\": ");
            write_string(&mut text, &assembly.name);
            text.push_str(",\n    \"references\": [");
            let references = assembly.references.iter().filter(|r| is_own(r) && self.code.assemblies.iter().any(|a| a.name == **r));
            for (index, reference) in references.enumerate() {
                let _ = write!(text, "{}\n        ", if index > 0 { "," } else { "" });
                write_string(&mut text, reference);
            }
            if !text.ends_with('[') {
                text.push_str("\n    ");
            }
            text.push_str("],\n    \"allowUnsafeCode\": true\n}\n");
            let name = folder_name(&assembly.name);
            result.push((format!("Scripts/{name}/{name}.asmdef"), text));
        }
        result
    }
}
