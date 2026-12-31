//! Finds the asset bundles which a game loads from a server.
//!
//! Games contain lists of their bundles: the catalogs of Addressables, the manifests of YooAsset, or the `AssetBundleManifest`
//! of Unity itself. Nothing here uses the network. Whoever wants a newer list passes a function which downloads.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use ripper_io::bundle::{ArchiveKind, read_archive};
use ripper_io::cipher::from_base64;
use ripper_io::files::{GameFile, load_parts};
use ripper_io::serialized::SerializedFile;
use ripper_io::{Bytes, Error, Result, UnityVersion, Value, bail};
use serde_json::Value as Json;

use crate::class;
use crate::encrypted::YOO_ASSET;
use crate::game::Game;

/// The variable for the address of a server which is not in the list
pub const SERVER: &str = "server";

/// The values of variables in addresses
pub type Values = BTreeMap<String, String>;

/// Downloads a file.
pub type Fetch<'a> = dyn Fn(&str) -> Result<Bytes> + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Addressables,
    YooAsset,
    AssetBundles,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Addressables => "Addressables",
            Self::YooAsset => "YooAsset",
            Self::AssetBundles => "AssetBundle",
        }
    }
}

/// A bundle which a game can load from a server
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBundle {
    /// The path of the file in the folder with the downloaded files
    pub name: String,
    /// The address, which can have variables such as `{server}`
    pub address: String,
    pub size: Option<u64>,
}

/// A list of bundles
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteList {
    pub kind: Kind,
    /// The path or the address of the list
    pub origin: String,
    /// Where a newer list can be. These are tried in this order.
    pub newer: Vec<String>,
    pub bundles: Vec<RemoteBundle>,
}

/// What a game loads from servers
#[derive(Clone, Debug, Default)]
pub struct Remote {
    pub lists: Vec<RemoteList>,
    /// The variables whose values are known from the game
    pub values: Values,
    /// The ends of the paths of all files which were opened, in lower case
    here: HashSet<String>,
}

impl Remote {
    pub(crate) fn find(game: &mut Game, files: &[(String, Vec<GameFile>)], manifests: &[(String, Bytes)]) -> Self {
        let mut remote = Self { here: names_here(files.iter().map(|(path, _)| path.as_str())), ..Self::default() };
        let mut problems = Vec::new();
        let mut add = |list: Result<RemoteList>, path: &str| match list {
            Ok(list) => remote.lists.push(list),
            Err(error) => problems.push(error.within(path).to_string()),
        };
        let mut newer = Vec::new();
        for (path, parts) in files.iter().filter(|(path, _)| is_catalog_settings(path)) {
            let hash = load_parts(parts).ok().and_then(|data| newer_catalog(&data));
            newer.extend(hash.map(|hash| (folder_of(path), hash)));
        }
        for (path, parts) in files.iter().filter(|(path, _)| is_catalog(path)) {
            let Ok(data) = load_parts(parts) else { continue };
            if !is_catalog_data(&data) {
                continue;
            }
            let hash = newer.iter().find(|(folder, _)| *folder == folder_of(path)).map(|(_, hash)| hash.as_str());
            add(read_catalog(&data, path, hash), path);
        }
        for (path, data) in manifests {
            add(read_yoo_asset(data, path), path);
        }
        let mut others = Vec::new();
        for id in game.assets() {
            let file = game.file(id);
            let Some(bundle) = &file.bundle else { continue };
            match game.class_id(id) {
                class::ASSET_BUNDLE_MANIFEST => {
                    let names = game.read(id).map(|value| bundle_names(&value));
                    others.push((names.map(|names| list_bundles(names, bundle)), bundle.clone()));
                }
                // The catalog can be in a bundle, which makes it smaller.
                class::TEXT_ASSET if is_named(bundle, "catalog", &["bundle"]) => {
                    let Some(text) = game.read(id).ok().and_then(|value| Some(value.get("m_Script")?.as_str()?.to_owned())) else {
                        continue;
                    };
                    if is_catalog_data(text.as_bytes()) {
                        let hash = newer.iter().find(|(folder, _)| *folder == folder_of(bundle)).map(|(_, hash)| hash.as_str());
                        others.push((read_catalog(text.as_bytes(), bundle, hash), bundle.clone()));
                    }
                }
                _ => {}
            }
        }
        others.into_iter().for_each(|(list, path)| add(list, &path));
        game.problems.extend(problems);

        // A catalog which the game has downloaded repeats most of the one in the game.
        let mut known = HashSet::new();
        for list in &mut remote.lists {
            list.bundles.retain(|bundle| known.insert(bundle.address.clone()));
        }
        remote.lists.retain(|list| !list.bundles.is_empty() || !list.newer.is_empty());
        if !remote.lists.is_empty() {
            let settings = game.assets().find(|&id| game.class_id(id) == class::PLAYER_SETTINGS).and_then(|id| game.read(id).ok());
            let version = settings.map(|settings| settings.str("bundleVersion").to_owned()).filter(|version| !version.is_empty());
            remote.values.extend(version.map(|version| ("UnityEngine.Application.version".to_owned(), version)));
            remote.values.insert("UnityEngine.Application.unityVersion".to_owned(), game.version.to_string());
        }
        remote
    }

    /// Whether the game was opened with this bundle
    pub fn is_here(&self, bundle: &RemoteBundle) -> bool {
        self.here.contains(&bundle.name.to_lowercase())
    }

    /// The bundles of a list which are missing
    pub fn missing<'a>(&'a self, list: &'a RemoteList) -> impl Iterator<Item = &'a RemoteBundle> {
        list.bundles.iter().filter(|bundle| !self.is_here(bundle))
    }
}

impl RemoteList {
    /// The names of the variables in the addresses
    pub fn variables(&self) -> Vec<String> {
        variables(self.newer.iter().chain(self.bundles.iter().map(|bundle| &bundle.address)))
    }

    /// The variables without which no newer list can be looked for
    pub fn needed_for_newer(&self, values: &Values) -> Vec<String> {
        if self.newer.iter().any(|address| fill(address, values).is_some()) {
            return Vec::new();
        }
        let mut names = variables(self.newer.iter());
        names.retain(|name| values.get(name).is_none_or(|value| value.trim().is_empty()));
        names
    }

    pub fn can_be_newer(&self) -> bool {
        !self.newer.is_empty()
    }

    /// Downloads the newest version of the list.
    pub fn newest(&self, values: &Values, fetch: &Fetch) -> Result<Self> {
        let mut problem = Error::new("the address of a newer list is not known");
        for address in &self.newer {
            let Some(address) = fill(address, values) else {
                problem = Error::new(format!("the address {address} is not complete"));
                continue;
            };
            match download(&address, fetch) {
                Ok(list) => return Ok(Self { newer: self.newer.clone(), ..list }),
                Err(error) => problem = error,
            }
        }
        Err(problem)
    }
}

fn variables<'a>(addresses: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut result = Vec::new();
    for address in addresses {
        for name in address.split('{').skip(1).filter_map(|part| part.split_once('}')).map(|(name, _)| name) {
            if !result.iter().any(|known| known == name) {
                result.push(name.to_owned());
            }
        }
    }
    result
}

/// Puts the values into an address. There is no result if a value is missing or empty, or if the address is not one of a
/// server.
pub fn fill(address: &str, values: &Values) -> Option<String> {
    let mut parts = address.split('{');
    let mut result = parts.next()?.to_owned();
    for part in parts {
        let (name, rest) = part.split_once('}')?;
        let mut value = values.get(name)?.trim();
        // The name or the address of a folder can have slashes at its ends or not.
        if rest.starts_with('/') {
            value = value.trim_end_matches('/');
        }
        if result.ends_with('/') {
            value = value.trim_start_matches('/');
        }
        if value.is_empty() {
            return None;
        }
        result += value;
        result += rest;
    }
    is_address(&result).then_some(result)
}

fn is_address(text: &str) -> bool {
    text.strip_prefix("https://").or_else(|| text.strip_prefix("http://")).is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
}

/// Downloads a list from its address. This can be a catalog, a manifest, or the small file with its checksum or version.
/// The address of a folder with asset bundles also works, because Unity gives the manifest the name of the folder.
pub fn download(address: &str, fetch: &Fetch) -> Result<RemoteList> {
    let address = address.trim().trim_end_matches('/');
    if !is_address(address) {
        bail!("the address does not start with https:// or http://");
    }
    if let Some(start) = address.strip_suffix(".hash") {
        let read = |ending: &str| {
            let address = format!("{start}.{ending}");
            read_catalog(&fetch(&address)?, &address, Some(&format!("{start}.hash")))
        };
        // The first error is the better one, because newer versions only use the binary format.
        return read("bin").or_else(|error| read("json").map_err(|_| error));
    }
    if let Some(start) = address.strip_suffix(".version") {
        let version = fetch(address)?;
        let version =
            std::str::from_utf8(&version).map(str::trim).ok().filter(|v| !v.is_empty() && v.len() < 100 && !v.contains(['<', '/']));
        let Some(version) = version else { bail!("{address} is not a version of YooAsset") };
        let address = format!("{start}_{version}.bytes");
        return read_downloaded(&fetch(&address)?, &address);
    }
    let whole = fetch(address).and_then(|data| read_downloaded(&data, address));
    whole.or_else(|error| {
        let address = format!("{address}/{}", file_name(address));
        fetch(&address).and_then(|data| read_downloaded(&data, &address)).map_err(|_| error)
    })
}

/// Reads a list of any kind, and replaces the variable for the server by the folder with the list.
fn read_downloaded(data: &[u8], address: &str) -> Result<RemoteList> {
    if is_catalog_data(data) {
        return read_catalog(data, address, None);
    }
    let mut list = if data.starts_with(YOO_ASSET) { read_yoo_asset(data, address)? } else { read_manifest_bundle(data, address)? };
    let values = Values::from([(SERVER.to_owned(), folder_of(address).to_owned())]);
    for bundle in &mut list.bundles {
        bundle.address = fill(&bundle.address, &values).unwrap_or_default();
    }
    Ok(list)
}

/// The ends of all paths, which begin after a slash
fn names_here<'a>(paths: impl Iterator<Item = &'a str>) -> HashSet<String> {
    let mut names = HashSet::new();
    for path in paths {
        let path = path.to_lowercase();
        names.extend(path.match_indices('/').map(|(place, _)| path[place + 1..].to_owned()));
        names.insert(path);
    }
    names
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

fn is_named(path: &str, start: &str, extensions: &[&str]) -> bool {
    let name = file_name(path).to_lowercase();
    name.starts_with(start) && name.rsplit_once('.').is_some_and(|(_, extension)| extensions.contains(&extension))
}

fn is_catalog(path: &str) -> bool {
    is_named(path, "catalog", &["json", "bin"])
}

fn is_catalog_settings(path: &str) -> bool {
    file_name(path) == "settings.json"
}

/// The first bytes of a binary catalog
const BINARY_CATALOG: &[u8] = &[0x42, 0x89, 0xE3, 0x0D];

fn is_catalog_data(data: &[u8]) -> bool {
    let is_json = || {
        let start = &data[..data.len().min(4096)];
        start.trim_ascii_start().starts_with(b"{") && contains(data, b"\"m_InternalIds\"")
    };
    data.starts_with(BINARY_CATALOG) || is_json()
}

fn contains(data: &[u8], wanted: &[u8]) -> bool {
    data.windows(wanted.len()).any(|part| part == wanted)
}

/// The address of the checksum of the newest catalog, from the settings of Addressables
fn newer_catalog(settings: &[u8]) -> Option<String> {
    let settings: Json = serde_json::from_slice(settings).ok()?;
    let places = settings["m_CatalogLocations"].as_array()?;
    let is_wanted = |place: &&Json| {
        place["m_Keys"].as_array().is_some_and(|keys| keys.iter().any(|key| key == "AddressablesMainContentCatalogRemoteHash"))
    };
    let address = places.iter().find(is_wanted)?["m_InternalId"].as_str()?;
    remote_address(address)
}

/// The address as it is used here, or nothing if the file is in the game
fn remote_address(id: &str) -> Option<String> {
    let address = id.replace('\\', "/");
    // `{Game.Settings.Server}/file` is only known when the game runs, but the folders of the engine are all on the device.
    let is_variable = address.starts_with('{') && !address.starts_with("{UnityEngine.") && address.contains('}');
    (is_variable || is_address(&address)).then_some(address)
}

struct Location {
    address: String,
    provider: String,
    size: Option<u64>,
}

fn read_catalog(data: &[u8], origin: &str, newer: Option<&str>) -> Result<RemoteList> {
    let locations = if data.starts_with(BINARY_CATALOG) { read_binary_catalog(data)? } else { read_json_catalog(data)? };
    let mut known = HashSet::new();
    let mut bundles = Vec::new();
    for location in locations {
        let Some(address) = remote_address(&location.address) else { continue };
        let path = address.split(['?', '#']).next().unwrap_or(&address);
        // Games can use other classes for loading, but these are usually called similarly.
        if !(location.provider.contains("Bundle") || path.ends_with(".bundle")) || !known.insert(address.clone()) {
            continue;
        }
        bundles.push(RemoteBundle { name: file_name(path).to_owned(), size: location.size, address });
    }
    // Files with the same name keep their folders.
    let mut counts: HashMap<String, usize> = HashMap::new();
    bundles.iter().for_each(|bundle| *counts.entry(bundle.name.to_lowercase()).or_default() += 1);
    for bundle in bundles.iter_mut().filter(|bundle| counts[&bundle.name.to_lowercase()] > 1) {
        let path = bundle.address.split(['?', '#']).next().unwrap_or_default();
        bundle.name = path.split_once("://").map_or(path, |(_, path)| path).to_owned();
    }
    let newer = newer.map(str::to_owned).into_iter().collect();
    Ok(RemoteList { kind: Kind::Addressables, origin: origin.to_owned(), newer, bundles })
}

/// Reads numbers and texts at places of a binary catalog.
struct Places<'a>(&'a [u8]);

/// The number which stands for no value
const NOTHING: u32 = u32::MAX;

impl Places<'_> {
    fn number(&self, place: u32) -> Result<u32> {
        let place = place as usize;
        let bytes = self.0.get(place..place.saturating_add(4)).and_then(|bytes| bytes.first_chunk());
        bytes.map(|bytes| u32::from_le_bytes(*bytes)).ok_or_else(|| Error::new("the catalog ends too early"))
    }

    /// The bytes at a place. Their count is in front of them.
    fn array(&self, place: u32) -> Result<&[u8]> {
        let size = self.number(place.wrapping_sub(4))? as usize;
        self.0.get(place as usize..(place as usize).saturating_add(size)).ok_or_else(|| Error::new("the catalog ends too early"))
    }

    fn numbers(&self, place: u32) -> Result<Vec<u32>> {
        if place == NOTHING {
            return Ok(Vec::new());
        }
        Ok(self.array(place)?.as_chunks::<4>().0.iter().map(|bytes| u32::from_le_bytes(*bytes)).collect())
    }

    fn part(&self, place: u32) -> Result<String> {
        let bytes = self.array(place & 0x3FFF_FFFF)?;
        if place & 0x8000_0000 == 0 {
            return Ok(String::from_utf8_lossy(bytes).into_owned());
        }
        Ok(String::from_utf16_lossy(&bytes.as_chunks::<2>().0.iter().map(|bytes| u16::from_le_bytes(*bytes)).collect::<Vec<_>>()))
    }

    /// Long texts consist of parts, of which the last one comes first.
    fn text(&self, place: u32, separator: &str) -> Result<String> {
        if place == NOTHING {
            return Ok(String::new());
        }
        if place & 0x4000_0000 == 0 {
            return self.part(place);
        }
        let (mut parts, mut next) = (Vec::new(), place);
        while next != NOTHING {
            let place = next & 0x3FFF_FFFF;
            parts.push(self.part(self.number(place)?)?);
            next = self.number(place + 4)?;
            if parts.len() > 1000 {
                bail!("a text of the catalog does not end");
            }
        }
        parts.reverse();
        Ok(parts.join(separator))
    }
}

fn read_binary_catalog(data: &[u8]) -> Result<Vec<Location>> {
    let places = Places(data);
    let keys = places.numbers(places.number(8)?)?;
    let mut waiting = Vec::new();
    for key in keys.as_chunks::<2>().0 {
        waiting.extend(places.numbers(key[1])?);
    }
    let (mut known, mut locations) = (HashSet::new(), Vec::new());
    while let Some(place) = waiting.pop() {
        if !known.insert(place) {
            continue;
        }
        let field = |index: u32| places.number(place.saturating_add(index * 4));
        waiting.extend(places.numbers(field(3)?)?);
        let mut location = Location { address: places.text(field(1)?, "/")?, provider: places.text(field(2)?, ".")?, size: None };
        let options = field(5)?;
        if options != NOTHING {
            let (class, options) = (places.number(options)?, places.number(options + 4)?);
            if places.text(places.number(class + 4)?, ".")?.ends_with("AssetBundleRequestOptions") {
                location.size = Some(places.number(options + 12)?.into());
            }
        }
        locations.push(location);
    }
    locations.sort_by(|a, b| a.address.cmp(&b.address));
    Ok(locations)
}

fn read_json_catalog(data: &[u8]) -> Result<Vec<Location>> {
    let catalog: Json = serde_json::from_slice(data).map_err(|e| Error::new(e.to_string()))?;
    let texts =
        |name: &str| -> Vec<&str> { catalog[name].as_array().into_iter().flatten().map(|t| t.as_str().unwrap_or_default()).collect() };
    let bytes = |name: &str| catalog[name].as_str().and_then(from_base64).unwrap_or_default();
    let (ids, prefixes, providers) = (texts("m_InternalIds"), texts("m_InternalIdPrefixes"), texts("m_ProviderIds"));
    let (entries, options) = (bytes("m_EntryDataString"), bytes("m_ExtraDataString"));
    let mut locations = Vec::new();
    // The count of the entries comes first.
    for entry in entries.get(4..).unwrap_or_default().as_chunks::<28>().0 {
        let field = |index: usize| i32::from_le_bytes([entry[index * 4], entry[index * 4 + 1], entry[index * 4 + 2], entry[index * 4 + 3]]);
        let Some(id) = ids.get(field(0) as usize) else { bail!("the catalog has an entry without an address") };
        let address = match id.split_once('#').and_then(|(number, rest)| Some((prefixes.get(number.parse::<usize>().ok()?)?, rest))) {
            Some((prefix, rest)) => format!("{prefix}{rest}"),
            None => (*id).to_owned(),
        };
        let provider = providers.get(field(1) as usize).copied().unwrap_or_default().to_owned();
        let options = usize::try_from(field(4)).ok().and_then(|place| read_json_object(options.get(place..)?)).unwrap_or_default();
        locations.push(Location { address, provider, size: options["m_BundleSize"].as_u64().filter(|&size| size > 0) });
    }
    if locations.is_empty() && !ids.is_empty() {
        bail!("the entries of the catalog cannot be read");
    }
    Ok(locations)
}

/// Reads an object as Addressables stores it: a 7, the names of the assembly and of the class, and the content as JSON.
fn read_json_object(data: &[u8]) -> Option<Json> {
    let mut rest = data.strip_prefix(&[7])?;
    for _ in 0..2 {
        let (&size, after) = rest.split_first()?;
        rest = after.get(usize::from(size)..)?;
    }
    let (size, rest) = rest.split_first_chunk()?;
    let text = rest.get(..u32::from_le_bytes(*size) as usize)?.as_chunks::<2>().0;
    let text = String::from_utf16_lossy(&text.iter().map(|bytes| u16::from_le_bytes(*bytes)).collect::<Vec<_>>());
    serde_json::from_str(&text).ok()
}

/// The parts of the manifests of YooAsset which depend on the version
#[derive(Clone, Copy)]
struct YooFormat {
    flags: usize,
    numbers: usize,
    /// The name of the pipeline, the name and version of the package, and a note
    texts: usize,
    asset_texts: usize,
    has_asset_dependencies: bool,
    has_text_checksums: bool,
}

/// Reads the manifest from front to back.
struct Front<'a>(&'a [u8]);

impl<'a> Front<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(bytes)
    }

    fn number(&mut self) -> Option<i32> {
        self.bytes(4)?.first_chunk().map(|bytes| i32::from_le_bytes(*bytes))
    }

    fn short(&mut self) -> Option<usize> {
        self.bytes(2)?.first_chunk().map(|bytes| u16::from_le_bytes(*bytes).into())
    }

    fn flag(&mut self) -> Option<bool> {
        match self.bytes(1)? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }

    fn text(&mut self) -> Option<&'a str> {
        let size = self.short()?;
        std::str::from_utf8(self.bytes(size)?).ok().filter(|text| !text.contains('\0'))
    }

    fn texts(&mut self) -> Option<()> {
        (0..self.short()?).try_for_each(|_| self.text().map(|_| ()))
    }

    fn numbers(&mut self) -> Option<()> {
        let count = self.short()?;
        self.bytes(count * 4).map(|_| ())
    }
}

struct YooManifest<'a> {
    version: &'a str,
    style: i32,
    texts: Vec<&'a str>,
    /// Name, checksum and size
    bundles: Vec<(&'a str, &'a str, u64)>,
}

fn read_yoo_format(data: &[u8], format: YooFormat) -> Option<YooManifest<'_>> {
    let mut front = Front(data.get(YOO_ASSET.len()..)?);
    let version = front.text()?;
    (0..format.flags).try_for_each(|_| front.flag().map(|_| ()))?;
    let style = front.number().filter(|style| (0..8).contains(style))?;
    (1..format.numbers).try_for_each(|_| front.number().map(|_| ()))?;
    let texts = (0..format.texts).map(|_| front.text()).collect::<Option<Vec<_>>>()?;
    // Only the note can be empty.
    if texts.iter().take(3).any(|text| text.is_empty()) {
        return None;
    }
    for _ in 0..front.number()? {
        (0..format.asset_texts).try_for_each(|_| front.text().map(|_| ()))?;
        front.texts()?;
        front.number()?;
        if format.has_asset_dependencies {
            front.numbers()?;
        }
    }
    let mut bundles = Vec::new();
    for _ in 0..front.number()? {
        let name = front.text()?;
        front.number()?;
        let hash = front.text()?;
        if format.has_text_checksums {
            front.text()?;
        } else {
            front.number()?;
        }
        let size = u64::from_le_bytes(*front.bytes(8)?.first_chunk()?);
        front.flag()?;
        front.texts()?;
        front.numbers()?;
        bundles.push((name, hash, size));
    }
    // Nothing may be left, so a wrong format is never accepted.
    front.0.is_empty().then_some(YooManifest { version, style, texts, bundles })
}

fn read_yoo_asset(data: &[u8], origin: &str) -> Result<RemoteList> {
    // Each version has other fields at the start, and there are many versions. Only the right combination ends with the file.
    // The flags and numbers of each pair have another size, because the same bytes could be both otherwise.
    let mut formats = Vec::new();
    for (flags, numbers) in [(4, 2), (5, 2), (6, 2), (3, 2), (3, 1), (4, 1), (5, 1), (6, 1), (2, 1), (1, 1)] {
        for (texts, asset_texts) in [2, 3, 4].into_iter().flat_map(|texts| [3, 2].map(|asset_texts| (texts, asset_texts))) {
            for (has_asset_dependencies, has_text_checksums) in [(true, false), (false, true), (true, true), (false, false)] {
                formats.push(YooFormat { flags, numbers, texts, asset_texts, has_asset_dependencies, has_text_checksums });
            }
        }
    }
    let Some(manifest) = formats.into_iter().find_map(|format| read_yoo_format(data, format)) else {
        bail!("the version of this list of YooAsset is not known");
    };
    let is_old = manifest.version.starts_with("1.");
    let bundles = manifest.bundles.iter().map(|&(name, hash, size)| {
        let (start, extension) = name.rsplit_once('.').unwrap_or((name, ""));
        let file = match (is_old, manifest.style) {
            (false, 1) => name.to_owned(),
            (false, 2) | (true, 4) => format!("{start}_{hash}.{extension}"),
            _ => format!("{hash}.{extension}"),
        };
        RemoteBundle { address: format!("{{{SERVER}}}/{file}"), name: file, size: Some(size) }
    });
    // The file with the newest version is called like the manifest, but without its version.
    let name = file_name(origin).rsplit_once('.').map_or(origin, |(name, _)| name);
    let package = manifest.texts.iter().find_map(|text| name.strip_suffix(text)?.strip_suffix('_')).filter(|package| !package.is_empty());
    let newer = package.map(|package| format!("{{{SERVER}}}/{package}.version")).into_iter().collect();
    Ok(RemoteList { kind: Kind::YooAsset, origin: origin.to_owned(), newer, bundles: bundles.collect() })
}

/// The names in an asset of the type `AssetBundleManifest`
fn bundle_names(manifest: &Value) -> Vec<String> {
    manifest.at("AssetBundleNames").entries().iter().filter_map(|(_, name)| name.as_str().map(str::to_owned)).collect()
}

/// `origin` is the bundle with the manifest, which is in the main folder of all bundles.
fn list_bundles(names: Vec<String>, origin: &str) -> RemoteList {
    let bundles = names.into_iter().map(|name| RemoteBundle { address: format!("{{{SERVER}}}/{name}"), name, size: None });
    let newer = vec![format!("{{{SERVER}}}/{}", file_name(origin))];
    RemoteList { kind: Kind::AssetBundles, origin: origin.to_owned(), newer, bundles: bundles.collect() }
}

fn read_manifest_bundle(data: &[u8], origin: &str) -> Result<RemoteList> {
    let data = Bytes::copy_from_slice(data);
    let Some(kind) = ArchiveKind::detect(&data) else { bail!("this is not a list of asset bundles") };
    for entry in read_archive(kind, &data)? {
        if !SerializedFile::is_serialized_file(&entry.data) {
            continue;
        }
        let file = SerializedFile::read(entry.data)?;
        let Some(object) = file.objects.iter().find(|object| object.class_id == class::ASSET_BUNDLE_MANIFEST) else { continue };
        let version = if file.version.is_stripped() { UnityVersion::new(2022, 3, 0) } else { file.version };
        let Some(tree) = file.type_tree(object, version) else { continue };
        let (manifest, _) = Value::read_asset(&file.object_data(object)?, &tree, file.big_endian)?;
        return Ok(list_bundles(bundle_names(&manifest), origin));
    }
    bail!("this bundle has no list of other bundles")
}

/// Where a downloaded file is stored in its folder. The names come from the game or a server, so they cannot leave the folder.
pub fn safe_path(name: &str) -> PathBuf {
    let is_reserved = |part: &str| {
        let start = part.split('.').next().unwrap_or(part).to_uppercase();
        let is_numbered = |name: &str| start.strip_prefix(name).is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit());
        matches!(start.as_str(), "CON" | "PRN" | "AUX" | "NUL") || is_numbered("COM") || is_numbered("LPT")
    };
    let mut path = PathBuf::new();
    for part in name.split(['/', '\\']) {
        let clean: String = part.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
        // Windows ignores these at the end of a name. This also removes `.` and `..`.
        let clean = clean.trim_end_matches(['.', ' ']);
        if !clean.is_empty() {
            path.push(if is_reserved(clean) { format!("_{clean}") } else { clean.to_owned() });
        }
    }
    if path.as_os_str().is_empty() { PathBuf::from("_") } else { path }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(name: &str, value: &str) -> Values {
        Values::from([(name.to_owned(), value.to_owned())])
    }

    fn short_text(text: &str) -> Vec<u8> {
        [&(text.len() as u16).to_le_bytes()[..], text.as_bytes()].concat()
    }

    /// A manifest with two bundles
    fn manifest(version: &str, format: YooFormat, style: i32) -> Vec<u8> {
        let mut data = [YOO_ASSET, &short_text(version)].concat();
        data.extend((0..format.flags).map(|flag| (flag % 2) as u8));
        data.extend(style.to_le_bytes());
        data.extend(vec![2; (format.numbers - 1) * 4]);
        let texts = ["Pipeline", "Main", "1.5", ""];
        texts[usize::from(format.texts < 3)..][..format.texts].iter().for_each(|text| data.extend(short_text(text)));
        data.extend(1i32.to_le_bytes());
        ["hero", "Assets/Hero.prefab", "guid"][..format.asset_texts].iter().for_each(|text| data.extend(short_text(text)));
        data.extend([1, 0]);
        data.extend(short_text("tag"));
        data.extend(1i32.to_le_bytes());
        if format.has_asset_dependencies {
            data.extend([1, 0, 0, 0, 0, 0]);
        }
        data.extend(2i32.to_le_bytes());
        for (name, hash) in [("a.bundle", "0a"), ("b/c.bundle", "0b")] {
            data.extend(short_text(name));
            data.extend(7u32.to_le_bytes());
            data.extend(short_text(hash));
            if format.has_text_checksums {
                data.extend(short_text("12345678"));
            } else {
                data.extend(8u32.to_le_bytes());
            }
            data.extend(1000u64.to_le_bytes());
            data.extend([1, 0, 0, 0, 0]);
        }
        data
    }

    const NEW: YooFormat =
        YooFormat { flags: 4, numbers: 2, texts: 4, asset_texts: 3, has_asset_dependencies: true, has_text_checksums: false };
    const OLD: YooFormat =
        YooFormat { flags: 3, numbers: 1, texts: 3, asset_texts: 3, has_asset_dependencies: false, has_text_checksums: true };

    fn names(list: &RemoteList) -> Vec<&str> {
        list.bundles.iter().map(|bundle| bundle.name.as_str()).collect()
    }

    #[test]
    fn manifests_of_several_versions_are_read() {
        let list = read_yoo_asset(&manifest("2025.8.28", NEW, 0), "yoo/Main/Main_1.5.bytes").unwrap();
        assert_eq!(names(&list), ["0a.bundle", "0b.bundle"]);
        assert_eq!((list.newer.as_slice(), list.bundles[0].size), (&["{server}/Main.version".to_owned()][..], Some(1000)));
        assert_eq!(list.variables(), [SERVER]);
        let list = read_yoo_asset(&manifest("2.0.0", OLD, 2), "PackageManifest_Main_1.5.bytes").unwrap();
        assert_eq!(names(&list), ["a_0a.bundle", "b/c_0b.bundle"]);
        assert_eq!(list.newer, ["{server}/PackageManifest_Main.version"]);
        assert_eq!(names(&read_yoo_asset(&manifest("1.4.17", OLD, 1), "x").unwrap()), ["0a.bundle", "0b.bundle"]);
        // All formats give the same bundles for each style, so none is mistaken for another one.
        for (flags, numbers) in [(1, 1), (2, 1), (3, 1), (3, 2), (4, 2), (5, 2), (6, 2)] {
            for texts in 3..=4 {
                let data = manifest("2.1.0", YooFormat { flags, numbers, texts, ..OLD }, 0);
                assert_eq!(names(&read_yoo_asset(&data, "x").unwrap()), ["0a.bundle", "0b.bundle"], "{flags} {numbers} {texts}");
                let data = manifest("2.1.0", YooFormat { flags, numbers, texts, ..NEW }, 1);
                assert_eq!(names(&read_yoo_asset(&data, "x").unwrap()), ["a.bundle", "b/c.bundle"], "{flags} {numbers} {texts}");
            }
        }
        let damaged = manifest("2.0.0", OLD, 1);
        assert!(read_yoo_asset(&damaged[..damaged.len() - 1], "x").is_err());
    }

    /// The options as Addressables stores them
    fn json_object(text: &str) -> Vec<u8> {
        let content: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        [&[7, 1, b'A', 1, b'B'][..], &(content.len() as u32).to_le_bytes(), &content].concat()
    }

    fn base64(data: &[u8]) -> String {
        const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let digits = |part: &[u8]| {
            let number = part.iter().chain(&[0; 2]).take(3).fold(0, |number, &byte| number << 8 | usize::from(byte));
            (0..4).map(|i| if i > part.len() { '=' } else { DIGITS[number >> (18 - 6 * i) & 63].into() }).collect::<String>()
        };
        data.chunks(3).map(digits).collect()
    }

    fn catalog(ids: &[&str]) -> Vec<u8> {
        let options = json_object(r#"{"m_BundleSize":300}"#);
        let mut entries = (ids.len() as i32).to_le_bytes().to_vec();
        for index in 0..ids.len() as i32 {
            entries.extend([index, 0, -1, 0, 0, 0, 0].iter().flat_map(|field: &i32| field.to_le_bytes()));
        }
        let catalog = serde_json::json!({
            "m_InternalIds": ids,
            "m_InternalIdPrefixes": ["https://cdn.example/x"],
            "m_ProviderIds": ["UnityEngine.ResourceManagement.ResourceProviders.AssetBundleProvider"],
            "m_EntryDataString": base64(&entries),
            "m_ExtraDataString": base64(&options),
        });
        catalog.to_string().into_bytes()
    }

    #[test]
    fn only_remote_bundles_of_catalogs_are_listed() {
        let ids =
            ["0#/a.bundle", "{UnityEngine.AddressableAssets.Addressables.RuntimePath}\\b.bundle", "{Game.Cdn.Url}/c.bundle", "0#/a.bundle"];
        let list = read_catalog(&catalog(&ids), "aa/catalog.json", Some("https://cdn.example/catalog_1.hash")).unwrap();
        assert_eq!(names(&list), ["a.bundle", "c.bundle"]);
        assert_eq!((list.bundles[0].address.as_str(), list.bundles[0].size), ("https://cdn.example/x/a.bundle", Some(300)));
        assert_eq!(list.variables(), ["Game.Cdn.Url"]);
        let list = read_catalog(&catalog(&["0#/1/a.bundle", "0#/2/a.bundle?v=1"]), "", None).unwrap();
        assert_eq!(names(&list), ["cdn.example/x/1/a.bundle", "cdn.example/x/2/a.bundle"]);
    }

    #[test]
    fn damaged_binary_catalogs_are_errors() {
        let mut data = BINARY_CATALOG.to_vec();
        assert!(read_binary_catalog(&data).is_err());
        data.extend([2, 0, 0, 0, 255, 0, 0, 0]);
        assert!(read_binary_catalog(&data).is_err());
        // The text refers to itself.
        let text = [4u32, 1 << 30 | 4, 1, 4].iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>();
        assert!(Places(&text).text(1 << 30 | 8, "/").is_err());
    }

    #[test]
    fn addresses_need_all_values() {
        let server = values(SERVER, " https://a.b/c/ ");
        assert_eq!(fill("{server}/d.bundle", &server).as_deref(), Some("https://a.b/c/d.bundle"));
        assert_eq!(fill("https://a.b/{Other}/d", &server), None);
        assert_eq!(fill("{server}/d", &values(SERVER, "file:///c")), None);
        assert_eq!(fill("{server}/d", &values(SERVER, "")), None);
        for (value, result) in [("prod", Some("https://a.b/prod/d")), ("/prod/ ", Some("https://a.b/prod/d")), (" ", None), ("/", None)] {
            assert_eq!(fill("https://a.b/{Channel}/d", &values("Channel", value)).as_deref(), result);
        }
    }

    #[test]
    fn newer_lists_need_values() {
        let address = "https://a.b/{UnityEngine.Application.version}/{Channel}/catalog_1.hash";
        let list = read_catalog(&catalog(&["{Other}/a.bundle"]), "catalog.json", Some(address)).unwrap();
        let mut values = values("UnityEngine.Application.version", "2");
        assert_eq!(list.needed_for_newer(&values), ["Channel"]);
        values.insert("Channel".into(), " ".into());
        assert_eq!(list.needed_for_newer(&values), ["Channel"]);
        values.insert("Channel".into(), "prod".into());
        assert!(list.needed_for_newer(&values).is_empty());
    }

    #[test]
    fn newer_lists_are_downloaded() {
        let fetch = |address: &str| match address {
            "https://a.b/Main.version" => Ok(Bytes::from_static(b"1.5\n")),
            "https://a.b/Main_1.5.bytes" => Ok(manifest("2.0.0", OLD, 0).into()),
            "https://a.b/catalog_1.json" => Ok(catalog(&["0#/new.bundle"]).into()),
            _ => Err(Error::new(format!("{address} is missing"))),
        };
        let list = read_yoo_asset(&manifest("2025.8.28", NEW, 0), "Main_1.5.bytes").unwrap();
        let newest = list.newest(&values(SERVER, "https://a.b"), &fetch).unwrap();
        assert_eq!(newest.bundles[1].address, "https://a.b/0b.bundle");
        assert_eq!(newest.newer, list.newer);
        assert!(list.newest(&Values::new(), &fetch).is_err());
        assert_eq!(names(&download("https://a.b/catalog_1.hash", &fetch).unwrap()), ["new.bundle"]);
        assert!(download("https://a.b/catalog_2.hash", &fetch).unwrap_err().to_string().contains("catalog_2.bin"));
        assert!(download("file:///c/catalog_1.json", &fetch).is_err());
    }

    #[test]
    fn opened_bundles_are_here() {
        let remote = Remote { here: names_here(["assets/yoo/A.bundle", "bundles/ui/icons"].into_iter()), ..Remote::default() };
        let is_here = |name: &str| remote.is_here(&RemoteBundle { name: name.into(), address: String::new(), size: None });
        assert!(is_here("a.bundle") && is_here("ui/icons"));
        assert!(!is_here("b.bundle") && !is_here("cons"));
    }

    #[test]
    fn names_cannot_leave_the_folder() {
        assert_eq!(safe_path("../../a/./b?.bundle"), PathBuf::from("a").join("b_.bundle"));
        assert_eq!(safe_path("C:\\Windows\\nul.txt"), PathBuf::from("C_").join("Windows").join("_nul.txt"));
        assert_eq!(safe_path("com1/console"), PathBuf::from("_com1").join("console"));
        assert_eq!(safe_path("../"), PathBuf::from("_"));
    }
}
