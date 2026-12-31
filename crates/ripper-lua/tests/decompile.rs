//! Decompiles `data/source.lua`, which was compiled with `luac` of all versions, and again with `-s` for files without the
//! names of variables.

use std::fs;
use std::path::PathBuf;

use ripper_lua::Compiled;

const VERSIONS: [&str; 4] = ["5.1", "5.2", "5.3", "5.4"];

fn read(name: &str) -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
}

/// Git can change the ends of lines.
fn read_text(name: &str) -> String {
    String::from_utf8(read(name)).unwrap().replace("\r\n", "\n")
}

fn source_of(name: &str) -> String {
    let data = read(name);
    let source = Compiled::open(&data).expect("the file is compiled").source();
    assert_eq!((source.failed, source.first_error), (0, None), "{name}");
    source.text
}

#[test]
fn source_code_is_restored() {
    let expected = read_text("expected.lua");
    for version in VERSIONS {
        assert_eq!(source_of(&format!("{version}.luac")), expected, "{version}");
    }
}

#[test]
fn variables_are_found_without_their_names() {
    let expected = read_text("expected-stripped.lua");
    for version in VERSIONS {
        assert_eq!(source_of(&format!("{version}-stripped.luac")), expected, "{version}");
    }
}

/// Files from games can be damaged in every way.
#[test]
fn damaged_files_are_only_errors() {
    for version in VERSIONS {
        for name in [format!("{version}.luac"), format!("{version}-stripped.luac")] {
            let data = read(&name);
            for position in 0..data.len() {
                let mut damaged = data.clone();
                damaged[position] ^= [1, 0x80, 0xFF][position % 3];
                if let Some(compiled) = Compiled::open(&damaged) {
                    compiled.source();
                }
            }
        }
    }
}
