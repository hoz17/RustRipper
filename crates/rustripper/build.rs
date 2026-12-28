//! Puts the logo into the programs for Windows, where the explorer shows it.
//!
//! This is usually done with a resource compiler, which comes with the tools for C. The object file is small, so it is written
//! here instead.

use std::path::Path;
use std::{env, fs};

const ICON: &str = "../../assets/logo.ico";
/// Types of resources
const IMAGE: u32 = 3;
const GROUP: u32 = 14;
const ENGLISH: u32 = 1033;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // The number of the processor, and of the kind of relocation for an address in the loaded program
    let (machine, relocation) = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => (0x8664, 3),
        Ok("x86") => (0x14c, 7),
        Ok("aarch64") => (0xaa64, 2),
        _ => return,
    };
    let icon = fs::read(ICON).expect("the icon can be read");
    let file = Path::new(&env::var_os("OUT_DIR").expect("cargo sets the folder")).join("icon.o");
    fs::write(&file, object(&resources(&icon), machine, relocation)).expect("the object file can be written");
    println!("cargo:rustc-link-arg-bins={}", file.display());
}

struct Resource {
    kind: u32,
    id: u32,
    data: Vec<u8>,
}

/// Splits an icon file in its images and the list of them, in which numbers of resources replace the offsets.
fn resources(icon: &[u8]) -> Vec<Resource> {
    let number = |at: usize| u32::from_le_bytes(icon[at..at + 4].try_into().unwrap()) as usize;
    let count = usize::from(icon[4]);
    let mut group = icon[..6].to_vec();
    let mut result = Vec::new();
    for index in 0..count {
        let entry = 6 + index * 16;
        let (size, offset) = (number(entry + 8), number(entry + 12));
        let id = index as u32 + 1;
        group.extend(&icon[entry..entry + 12]);
        group.extend((id as u16).to_le_bytes());
        result.push(Resource { kind: IMAGE, id, data: icon[offset..offset + size].to_vec() });
    }
    result.push(Resource { kind: GROUP, id: 1, data: group });
    result
}

/// The section with a tree of three levels, which are the type, the number and the language, and the places of addresses in it
fn section(resources: &[Resource]) -> (Vec<u8>, Vec<u32>) {
    const HEADER: usize = 16;
    const ENTRY: usize = 8;
    const LEAF: usize = 16;
    const FOLDER: u32 = 1 << 31;
    let kinds = [IMAGE, GROUP].map(|kind| resources.iter().filter(|r| r.kind == kind).collect::<Vec<_>>());
    let numbers = HEADER + kinds.len() * ENTRY;
    let languages = numbers + kinds.len() * HEADER + resources.len() * ENTRY;
    let leaves = languages + resources.len() * (HEADER + ENTRY);
    let mut place = leaves + resources.len() * LEAF;

    fn header(section: &mut Vec<u8>, count: usize) {
        section.extend([0; 14]);
        section.extend((count as u16).to_le_bytes());
    }
    fn words(section: &mut Vec<u8>, words: &[u32]) {
        words.iter().for_each(|word| section.extend(word.to_le_bytes()));
    }
    let mut result = Vec::new();
    header(&mut result, kinds.len());
    let mut start = numbers;
    for (kind, members) in [IMAGE, GROUP].iter().zip(&kinds) {
        words(&mut result, &[*kind, start as u32 | FOLDER]);
        start += HEADER + members.len() * ENTRY;
    }
    let mut index = 0;
    for members in &kinds {
        header(&mut result, members.len());
        for member in members {
            words(&mut result, &[member.id, (languages + index * (HEADER + ENTRY)) as u32 | FOLDER]);
            index += 1;
        }
    }
    for index in 0..resources.len() {
        header(&mut result, 1);
        words(&mut result, &[ENGLISH, (leaves + index * LEAF) as u32]);
    }
    let mut addresses = Vec::new();
    for resource in kinds.iter().flatten() {
        addresses.push(result.len() as u32);
        words(&mut result, &[place as u32, resource.data.len() as u32, 0, 0]);
        place += resource.data.len().next_multiple_of(8);
    }
    for resource in kinds.iter().flatten() {
        result.extend(&resource.data);
        result.resize(result.len().next_multiple_of(8), 0);
    }
    (result, addresses)
}

/// An object file (COFF) with one section and one symbol for its start
fn object(resources: &[Resource], machine: u16, relocation: u16) -> Vec<u8> {
    const HEADERS: usize = 20 + 40;
    let (section, addresses) = section(resources);
    let relocations = HEADERS + section.len();
    let symbols = relocations + addresses.len() * 10;
    let mut file = Vec::new();
    file.extend(machine.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend([0; 4]);
    file.extend((symbols as u32).to_le_bytes());
    file.extend(1u32.to_le_bytes());
    file.extend([0; 4]);

    file.extend(b".rsrc\0\0\0");
    file.extend([0; 8]);
    for value in [section.len(), HEADERS, relocations, 0] {
        file.extend((value as u32).to_le_bytes());
    }
    file.extend((addresses.len() as u16).to_le_bytes());
    file.extend([0; 2]);
    // Initialized data, which can be read, aligned to 8 bytes
    file.extend(0x4040_0040_u32.to_le_bytes());

    file.extend(&section);
    for address in addresses {
        file.extend(address.to_le_bytes());
        file.extend(0u32.to_le_bytes());
        file.extend(relocation.to_le_bytes());
    }
    file.extend(b".rsrc\0\0\0");
    file.extend(0u32.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(0u16.to_le_bytes());
    // A static symbol without further entries
    file.extend([3, 0]);
    // The size of the empty list of long names
    file.extend(4u32.to_le_bytes());
    file
}
