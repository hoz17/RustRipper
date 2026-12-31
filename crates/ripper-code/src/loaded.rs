//! Finds the assemblies which a game loads itself. Games with HybridCLR, ILRuntime and similar libraries have most of their code
//! in such files, so that they can update it without the store. They are texts in asset bundles or loose files, and many games
//! encrypt them.

use std::collections::HashSet;

use rayon::prelude::*;
use ripper_core::Game;
use ripper_core::project::text_asset;
use ripper_io::Bytes;
use ripper_io::cipher::{Clues, Key, unlock_known};

use crate::dotnet::Module;
use crate::shuffled;

/// The number of the class of text files
const TEXT_ASSET: i32 = 49;

/// How every .NET file starts, no matter which program created it
const START: &[u8] = b"MZ\x90\0\x03\0\0\0\x04\0\0\0\xFF\xFF\0\0\xB8\0\0\0\0\0\0\0\x40\0\0\0\0\0\0\0\
\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x80\0\0\0\
\x0E\x1F\xBA\x0E\0\xB4\x09\xCD\x21\xB8\x01\x4C\xCD\x21This program cannot be run in DOS mode.\r\r\n$";

/// The assemblies which were found
#[derive(Default)]
pub struct Loaded {
    pub modules: Vec<Module>,
    /// Files which should be assemblies but could not be read
    pub problems: Vec<String>,
}

/// Finds the assemblies. `texts` gives more possible keys, which are only used if files cannot be opened otherwise.
pub fn find(game: &Game, key: Option<&str>, texts: &dyn Fn() -> Vec<String>) -> Loaded {
    let candidates = candidates(game);
    let mut loaded = Loaded::default();
    let (mut hidden, mut shuffled) = (Vec::new(), Vec::new());
    for (name, data) in candidates {
        match Module::read(data.clone()) {
            Ok(module) => loaded.modules.push(module),
            Err(_) if shuffled::is_shuffled(&data) => shuffled.push(data),
            // Native libraries can have the same extension.
            Err(_) if data.starts_with(b"MZ") => {}
            Err(_) => hidden.push((name, data)),
        }
    }
    let mut keys = key.map(Key::all_of).unwrap_or_default();
    let mut unlock = |hidden: Vec<(String, Bytes)>, keys: &mut Vec<Key>| {
        let mut rest = Vec::new();
        for (name, data) in hidden {
            match unlock(&name, &data, keys) {
                Some((module, key)) => {
                    loaded.modules.push(module);
                    // The other files probably have the same key.
                    if let Some(key) = key {
                        keys.retain(|other| *other != key);
                        keys.insert(0, key);
                    }
                }
                None => rest.push((name, data)),
            }
        }
        rest
    };
    let mut hidden = unlock(hidden, &mut keys);
    if !hidden.is_empty() {
        keys.extend(
            texts().par_iter().filter(|text| (4..=256).contains(&text.len())).flat_map_iter(|text| Key::all_of(text)).collect::<Vec<_>>(),
        );
        hidden = unlock(hidden, &mut keys);
    }
    loaded
        .problems
        .extend(hidden.into_iter().map(|(name, _)| format!("{name}: this may be an assembly, but it is encrypted in an unknown way")));
    let count = shuffled.len();
    let modules = shuffled::read(&shuffled);
    if modules.len() < count {
        loaded.problems.push(format!("{} assemblies have a structure which is not known", count - modules.len()));
    }
    loaded.modules.extend(modules);
    loaded
}

/// The files which can be assemblies, because of their names or their first bytes
fn candidates(game: &Game) -> Vec<(String, Bytes)> {
    // The scripts say which assemblies the game has.
    let known: HashSet<&str> = game.code.assemblies.iter().map(|(name, _)| without_extension(name)).collect();
    let needed: HashSet<&str> = game.assets().filter_map(|id| Some(without_extension(&game.script_name(id)?.assembly))).collect();
    let texts: Vec<_> = game.assets().filter(|&id| game.class_id(id) == TEXT_ASSET).collect();
    let texts = texts.into_par_iter().filter_map(|id| {
        let (name, data) = text_asset(game, id).ok()?;
        let name = String::from_utf8_lossy(&name).into_owned();
        let is_named = name.to_lowercase().contains(".dll") || (needed.contains(&*name) && !known.contains(&*name));
        // Lists of the files have similar names, but they can be read as text.
        let is_hidden = is_named && std::str::from_utf8(&data).is_err();
        (is_hidden || data.starts_with(b"MZ") || data.starts_with(b"CODEPHPY")).then_some((name, data))
    });
    game.code.loaded.iter().cloned().chain(texts.collect::<Vec<_>>()).collect()
}

fn without_extension(name: &str) -> &str {
    name.strip_suffix(".dll").unwrap_or(name)
}

/// Opens an encrypted assembly. The key is returned if other files can have the same one.
fn unlock(name: &str, data: &Bytes, keys: &[Key]) -> Option<(Module, Option<Key>)> {
    let short = name.split(".dll").next().unwrap_or(name);
    let names = [name.to_owned(), format!("{short}.dll"), short.to_owned()];
    let clues = Clues { names: &names, keys, ..Default::default() };
    let (method, data) = unlock_known(data, START, &clues, &|file| Module::read(file.clone()).is_ok_and(|module| !module.name.is_empty()))?;
    Some((Module::read(data).ok()?, method.key().cloned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shuffled::tests::EXAMPLE;

    fn xor(data: &[u8], key: &[u8]) -> Bytes {
        data.iter().zip(key.iter().cycle()).map(|(a, b)| a ^ b).collect::<Vec<_>>().into()
    }

    #[test]
    fn encrypted_assemblies_are_opened() {
        let name = |data: &Bytes, keys: &[Key]| unlock("Example.dll.bytes", data, keys).map(|(module, key)| (module.name, key.is_some()));
        let found = |has_key| Some(("example".to_owned(), has_key));
        assert!(EXAMPLE.starts_with(START));
        // Short keys follow from the start of the file, and long ones have to be known.
        assert_eq!(name(&xor(EXAMPLE, b"secret"), &[]), found(false));
        assert_eq!(name(&xor(EXAMPLE, b"Example"), &[]), found(false));
        let long: Vec<u8> = (0..200).map(|i| b'a' + (i * i % 23) as u8).collect();
        assert_eq!(name(&xor(EXAMPLE, &long), &[]), None);
        assert_eq!(name(&xor(EXAMPLE, &long), &Key::all_of(std::str::from_utf8(&long).unwrap())), found(true));
        assert_eq!(name(&[b"header", EXAMPLE].concat().into(), &[]), found(false));
        assert_eq!(name(&vec![7; 5000].into(), &Key::all_of("secret")), None);
    }

    #[test]
    fn partly_encrypted_assemblies_are_opened() {
        let hidden = [&xor(&EXAMPLE[..1024], b"secret")[..], &EXAMPLE[1024..]].concat();
        let (module, _) = unlock("a.dll", &hidden.into(), &[]).unwrap();
        assert_eq!(&module.data[..], EXAMPLE);
    }
}
