//! Opens the encrypted asset bundles of a game. `ripper_io::cipher` knows the methods, and this module collects what may be
//! the key: the names of the bundles, the texts in the code of the game, and what the user knows.

use std::collections::HashMap;

use rayon::prelude::*;
use ripper_io::bundle::ArchiveEntry;
use ripper_io::cipher::{ALL, Clues, Key, Unlocked, unlock};
use ripper_io::files::{GameFile, load_parts};
use ripper_io::{Bytes, Error, Result, UnityVersion};

use crate::game::GameCode;
use crate::progress::Progress;

/// Finds all texts in the code of a game.
pub type TextFinder = dyn Fn(&GameCode, UnityVersion) -> Vec<String> + Sync;

/// What may be the key for encrypted files, in addition to what is found without the code
#[derive(Clone, Copy, Default)]
pub struct Keys<'a> {
    /// The key which the user knows
    pub known: Option<&'a str>,
    /// Finds more possible keys. This is only used if bundles cannot be opened otherwise.
    pub texts: Option<&'a TextFinder>,
}

/// A file which could not be read as it is
pub(crate) struct Locked {
    /// The index in the list of files
    pub file: usize,
    /// The problem, if the file looks as if it belongs to Unity
    pub reason: Option<Error>,
}

#[derive(Default)]
pub(crate) struct Opened {
    /// The indexes of the bundles in the list of files, with their content
    pub bundles: Vec<(usize, Vec<ArchiveEntry>)>,
    /// How they were encrypted, with the count of files for each method. The most common one is the first.
    pub methods: Vec<(String, usize)>,
    pub problems: Vec<String>,
}

/// The first bytes of the lists of bundles which YooAsset uses
pub(crate) const YOO_ASSET: &[u8] = b"OOY\0";

/// Finds the names of bundles in a list of YooAsset, for the names of their files. These are usually only checksums.
///
/// The format of the list depends on the version. But in all of them, the checksum follows after the name or after one other number.
fn yoo_asset_names(list: &[u8], names: &mut HashMap<String, String>) {
    const LENGTH: usize = 32;
    let is_checksum = |place: usize| list[place..place + LENGTH].iter().all(u8::is_ascii_hexdigit);
    let mut place = 2;
    while place + LENGTH <= list.len() {
        if list[place - 2..place] != [LENGTH as u8, 0] || !is_checksum(place) {
            place += 1;
            continue;
        }
        let name = [place - 2, place.saturating_sub(6)].into_iter().find_map(|end| {
            // The text has no control characters, but the upper byte of its length is one.
            let start = list[..end].iter().rposition(|&b| b < 0x20)? + 1;
            let length = usize::from(u16::from_le_bytes([*list.get(start.checked_sub(2)?)?, list[start - 1]]));
            if length == 0 || length != end - start { None } else { std::str::from_utf8(&list[start..end]).ok() }
        });
        if let Some(name) = name {
            names.insert(String::from_utf8_lossy(&list[place..place + LENGTH]).to_lowercase(), name.to_owned());
        }
        place += LENGTH;
    }
}

fn without_extension(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(name, _)| name)
}

/// The names which a game may use as the key of a file
fn names_of(path: &str, listed: &HashMap<String, String>) -> Vec<String> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let name = without_extension(file);
    let mut names = Vec::new();
    // The checksum can also follow after the name.
    let checksum = name.rsplit_once('_').map_or(name, |(_, checksum)| checksum);
    if let Some(listed) = listed.get(&checksum.to_lowercase()) {
        names.extend([listed.clone(), without_extension(listed).to_owned()]);
    }
    names.extend([file.to_owned(), name.to_owned()]);
    if let Some((short, checksum)) = name.rsplit_once('_')
        && checksum.len() == 32
    {
        names.extend([short.to_owned(), format!("{short}{}", &file[name.len()..])]);
    }
    names
}

/// Whether a file is a bundle according to its name
fn is_named_like_bundle(path: &str, listed: &HashMap<String, String>) -> bool {
    let file = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let (name, extension) = file.rsplit_once('.').unwrap_or((&file, ""));
    matches!(extension, "bundle" | "ab" | "assetbundle" | "unity3d") || listed.contains_key(name)
}

/// Where the encryption ends in most files, for the size of each file and the end which was found for it.
///
/// If a file is shorter, all of it is encrypted, which says nothing about the others.
fn common_end(ends: &[(usize, usize)]) -> usize {
    let votes = |end: usize| ends.iter().filter(|(_, e)| *e == end).count();
    let best = ends.iter().map(|(_, end)| *end).filter(|&end| end != ALL).max_by_key(|&end| (votes(end), end));
    best.filter(|&end| votes(end) * 2 > ends.iter().filter(|(size, _)| *size > end).count()).unwrap_or(ALL)
}

/// Opens as many of the files as possible.
pub(crate) fn open(
    files: &[(String, Vec<GameFile>)],
    locked: Vec<Locked>,
    lists: &[(String, Bytes)],
    code: &GameCode,
    version: Option<UnityVersion>,
    keys: &Keys,
    progress: &Progress,
) -> Result<Opened> {
    let mut opened = Opened::default();
    if locked.is_empty() {
        return Ok(opened);
    }
    let mut names = HashMap::new();
    lists.iter().for_each(|(_, list)| yoo_asset_names(list, &mut names));
    // The Chinese version of Unity adds something to the version, which `UnityVersion` does not keep.
    let versions: Vec<String> = version.iter().flat_map(|v| [v.to_string(), format!("{v}c1")]).collect();
    let try_file = |file: usize, keys: &[Key], end: Option<usize>| -> Option<Unlocked> {
        let (path, parts) = &files[file];
        unlock(&load_parts(parts).ok()?, &Clues { versions: &versions, names: &names_of(path, &names), keys, end })
    };
    let mut bundles: Vec<(usize, Unlocked)> = Vec::new();
    // Returns the files which are still locked.
    let mut try_all = |locked: Vec<Locked>, keys: &[Key]| -> Result<Vec<Locked>> {
        progress.start("Opening encrypted files", locked.len());
        let results: Vec<_> = locked
            .into_par_iter()
            .map(|locked| {
                let unlocked = if progress.is_cancelled() { None } else { try_file(locked.file, keys, None) };
                progress.advance();
                (locked, unlocked)
            })
            .collect();
        progress.check()?;
        let mut rest = Vec::new();
        for (locked, unlocked) in results {
            match unlocked {
                Some(unlocked) => bundles.push((locked.file, unlocked)),
                None => rest.push(locked),
            }
        }
        Ok(rest)
    };
    let locked = try_all(locked, &keys.known.map(Key::all_of).unwrap_or_default())?;
    // All other files are nothing for Unity, such as the settings of a library.
    let mut locked: Vec<Locked> =
        locked.into_iter().filter(|l| l.reason.is_some() || is_named_like_bundle(&files[l.file].0, &names)).collect();
    if let Some(texts) = keys.texts
        && !locked.is_empty()
    {
        progress.start("Searching for the key of encrypted files", 0);
        let texts = texts(code, version.unwrap_or_default());
        let possible: Vec<Key> = texts.par_iter().filter(|t| (4..=256).contains(&t.len())).flat_map_iter(|t| Key::all_of(t)).collect();
        // A game has many texts, so only a few files are tried with all of them. The others are opened with the keys which were right.
        locked.sort_by_key(|l| files[l.file].1.iter().map(|part| part.size).sum::<u64>());
        let mut samples = vec![0, locked.len() / 2, locked.len() - 1];
        samples.dedup();
        let mut found: Vec<Key> = Vec::new();
        for sample in samples {
            progress.check()?;
            let key = try_file(locked[sample].file, &possible, None).and_then(|unlocked| unlocked.method.key().cloned());
            found.extend(key.filter(|key| !found.contains(key)));
        }
        if !found.is_empty() {
            locked = try_all(locked, &found)?;
        }
    }
    // All files of a game are encrypted in the same way, so the ones for which another end was found are opened again.
    let size = |file: usize| files[file].1.iter().map(|part| part.size as usize).sum::<usize>();
    let ends: Vec<(usize, usize)> = bundles.iter().filter_map(|(file, unlocked)| Some((size(*file), unlocked.end?))).collect();
    let end = common_end(&ends);
    bundles.par_iter_mut().filter(|(file, unlocked)| unlocked.end.is_some_and(|e| e != end && size(*file) > end.min(e))).for_each(
        |(file, unlocked)| {
            let keys: Vec<Key> = unlocked.method.key().cloned().into_iter().collect();
            if let Some(better) = try_file(*file, &keys, Some(end)) {
                *unlocked = better;
            }
        },
    );
    let mut counts: HashMap<String, usize> = HashMap::new();
    bundles.iter().for_each(|(_, unlocked)| *counts.entry(unlocked.method.to_string()).or_default() += 1);
    opened.bundles = bundles.into_iter().map(|(file, unlocked)| (file, unlocked.entries)).collect();
    opened.methods = counts.into_iter().collect();
    opened.methods.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    locked.sort_by_key(|l| l.file);
    let (known, unknown): (Vec<_>, Vec<_>) = locked.into_iter().partition(|l| l.reason.is_some());
    if let Some(first) = unknown.first() {
        let path = &files[first.file].0;
        opened.problems.push(match unknown.len() {
            1 => format!("{path}: this seems to be an asset bundle, but it is encrypted in an unknown way or damaged"),
            count => format!("{count} files seem to be asset bundles, but are encrypted in an unknown way or damaged, for example {path}"),
        });
    }
    let problems = known.into_iter().filter_map(|l| Some(l.reason?.within(&files[l.file].0).to_string()));
    opened.problems.extend(problems);
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKSUM: &str = "00b93e054c0cf5837c1fdc7d4bade07f";

    #[test]
    fn names_are_found_in_lists_of_yoo_asset() {
        let text = |text: &str| [&(text.len() as u16).to_le_bytes(), text.as_bytes()].concat();
        let name = "package_assets_a.bundle";
        // Version 2 has a number between both texts, version 1 has not.
        for number in [&[0x15, 0x6e, 0x51, 0xcf][..], &[]] {
            let list = [YOO_ASSET, &text("2025.8.28"), &text(name), number, &text(CHECKSUM), &[0; 20]].concat();
            let mut names = HashMap::new();
            yoo_asset_names(&list, &mut names);
            assert_eq!(names.get(CHECKSUM).map(String::as_str), Some(name));
            let possible = names_of(&format!("yoo/{CHECKSUM}.bundle"), &names);
            assert_eq!(possible[..2], [name, "package_assets_a"]);
        }
        let mut names = HashMap::new();
        yoo_asset_names(text(CHECKSUM).as_slice(), &mut names);
        yoo_asset_names(&[32, 0], &mut names);
        assert!(names.is_empty());
    }

    #[test]
    fn most_files_decide_about_the_end() {
        assert_eq!(common_end(&[]), ALL);
        assert_eq!(common_end(&[(500, ALL), (600, ALL), (700, ALL), (9000, 1024), (8000, 1024), (7000, 2048)]), 1024);
        assert_eq!(common_end(&[(9000, ALL), (8000, ALL), (7000, 2048)]), ALL);
    }

    #[test]
    fn checksums_are_removed_from_names() {
        let names = names_of(&format!("aa/Android/music_{CHECKSUM}.bundle"), &HashMap::new());
        assert!(names.iter().any(|n| n == "music") && names.iter().any(|n| n == "music.bundle"));
        assert_eq!(names_of("a/b.ab", &HashMap::new()), ["b.ab", "b"]);
    }
}
