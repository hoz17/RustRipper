//! Restores compiled files which a game has changed so that other programs cannot read them.
//!
//! The first bytes of every compiled file are known: a signature, the sizes of numbers and two numbers as an example. What
//! became of them shows most kinds of keys. A file is only accepted if all of it can be read then.

use std::borrow::Cow;
use std::io::Read;

use crate::chunk::{self, Chunk, SIGNATURE};

/// The bytes after the sizes and the format, which show whether a program has damaged the file. Lua 5.1 does not have them.
const CHECK: &[u8] = b"\x19\x93\r\n\x1a\n";

/// Larger files than this are not decompressed.
const MAX_SIZE: u64 = 256 << 20;

/// A compiled file which was found in some data
pub struct Found<'a> {
    pub data: Cow<'a, [u8]>,
    pub chunk: Chunk,
    /// Whether a few bytes of the file were changed
    pub is_repaired: bool,
}

impl<'a> Found<'a> {
    fn new(data: impl Into<Cow<'a, [u8]>>, chunk: Chunk) -> Self {
        Self { data: data.into(), chunk, is_repaired: false }
    }
}

/// Finds the compiled file in some data. A few changed bytes can look right, for example in a number. So it helps to know
/// whether other files of the game are changed like this.
pub fn unlock(data: &[u8], are_others_repaired: bool) -> Option<Found<'_>> {
    if let Some(plain) = decompress(data) {
        let found = unlock_plain(&plain, are_others_repaired)?;
        return Some(Found { data: Cow::Owned(found.data.into_owned()), ..found });
    }
    unlock_plain(data, are_others_repaired)
}

fn read(data: &[u8]) -> Option<Chunk> {
    if data.starts_with(SIGNATURE) { chunk::read(data).ok() } else { None }
}

fn decompress(data: &[u8]) -> Option<Vec<u8>> {
    let mut result = Vec::new();
    match data {
        [0x1F, 0x8B, ..] => flate2::read::GzDecoder::new(data).take(MAX_SIZE).read_to_end(&mut result).ok()?,
        [0x78, 0x01 | 0x5E | 0x9C | 0xDA, ..] => flate2::read::ZlibDecoder::new(data).take(MAX_SIZE).read_to_end(&mut result).ok()?,
        _ => return None,
    };
    Some(result)
}

fn unlock_plain(data: &[u8], are_others_repaired: bool) -> Option<Found<'_>> {
    if data.starts_with(SIGNATURE) {
        // Files with a few changed bytes can often still be read, but then they have strange instructions.
        let plain = read(data).map(|chunk| Found::new(data, chunk));
        let strange = plain.as_ref().map_or(usize::MAX, |found| found.chunk.strange);
        let is_better = |other: usize| other < strange || (are_others_repaired && other == strange);
        let restored = if strange > 0 || are_others_repaired { restore_few_bytes(data) } else { None };
        let restored = restored.filter(|found| is_better(found.chunk.strange));
        return restored.or(plain);
    }
    // Something is before the file.
    for start in data.windows(SIGNATURE.len()).take(1024).enumerate().filter(|(_, w)| *w == SIGNATURE).map(|(i, _)| i) {
        if let Some(chunk) = read(&data[start..]) {
            return Some(Found::new(&data[start..], chunk));
        }
    }
    restore_start(data).or_else(|| find_key(data))
}

/// Eight bytes, which are spread evenly over the file after the known start, are changed with numbers that depend on the size.
fn restore_few_bytes(data: &[u8]) -> Option<Found<'_>> {
    const START: usize = 31;
    const COUNT: usize = 8;
    let size = data.len().checked_sub(START).filter(|&size| size >= COUNT)?;
    let mut plain = data.to_vec();
    for i in 0..COUNT {
        plain[START + i * size / COUNT] ^= ((size + 29 * i) % 255 + 1) as u8;
    }
    let chunk = read(&plain)?;
    Some(Found { is_repaired: true, ..Found::new(plain, chunk) })
}

/// Only the signature or the version is different.
fn restore_start(data: &[u8]) -> Option<Found<'_>> {
    for known in starts() {
        let version_end = SIGNATURE.len() + 2;
        if known.len() > version_end && data.len() > known.len() && data[version_end..known.len()] == known[version_end..] {
            let mut plain = data.to_vec();
            plain[..known.len()].copy_from_slice(&known);
            if let Some(chunk) = read(&plain) {
                return Some(Found::new(plain, chunk));
            }
        }
    }
    None
}

/// Every byte is changed with a key which repeats.
fn find_key(data: &[u8]) -> Option<Found<'_>> {
    type Change = fn(u8, u8) -> u8;
    let changes: [(Change, Change); 2] = [(|a, b| a ^ b, |a, b| a ^ b), (|a, b| a.wrapping_sub(b), |a, b| a.wrapping_sub(b))];
    for known in starts() {
        let Some(start) = data.get(..known.len()) else { continue };
        for (find, undo) in changes {
            let stream: Vec<u8> = start.iter().zip(&known).map(|(&c, &p)| find(c, p)).collect();
            // At least two bytes must confirm the key.
            let Some(size) = (1..stream.len() - 1).find(|&size| stream.iter().skip(size).zip(&stream).all(|(a, b)| a == b)) else {
                continue;
            };
            let plain: Vec<u8> = data.iter().zip(stream[..size].iter().cycle()).map(|(&c, &k)| undo(c, k)).collect();
            if let Some(chunk) = read(&plain) {
                return Some(Found::new(plain, chunk));
            }
        }
    }
    None
}

/// The first bytes of files of all versions, for programs with 64 and with 32 bits
fn starts() -> Vec<Vec<u8>> {
    let mut result = Vec::new();
    let integer = 0x5678_u64.to_le_bytes();
    let number = 370.5_f64.to_le_bytes();
    result.push([SIGNATURE, b"\x54\0", CHECK, &[4, 8, 8], &integer, &number].concat());
    for pointer in [8, 4] {
        result.push([SIGNATURE, b"\x53\0", CHECK, &[4, pointer, 4, 8, 8], &integer, &number].concat());
        result.push([SIGNATURE, b"\x52\0", &[1, 4, pointer, 4, 8, 0], CHECK].concat());
        result.push([SIGNATURE, b"\x51\0", &[1, 4, pointer, 4, 8, 0]].concat());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `return` compiled with Lua 5.4
    fn plain() -> Vec<u8> {
        let mut data = starts().swap_remove(0);
        // One captured variable; then the function: no name, lines, parameters, two registers, and three instructions.
        data.extend_from_slice(&[1, 0x80, 0x80, 0x80, 0, 1, 2, 0x83]);
        for word in [0x51_u32, 0x0001_0046, 0x0101_0046] {
            data.extend_from_slice(&word.to_le_bytes());
        }
        // No constants, one captured variable, no functions, and no names
        data.extend_from_slice(&[0x80, 0x81, 1, 0, 0, 0x80, 0x80, 0x80, 0x80, 0x80]);
        data
    }

    fn is_restored(data: &[u8]) -> bool {
        unlock(data, false).is_some_and(|found| *found.data == *plain())
    }

    #[test]
    fn plain_files_stay_the_same() {
        assert!(matches!(unlock(&plain(), false), Some(Found { data: Cow::Borrowed(_), .. })));
        assert!(unlock(b"print('hello')", false).is_none());
        assert!(unlock(&[], false).is_none());
        assert!(unlock(SIGNATURE, false).is_none());
    }

    #[test]
    fn keys_are_found() {
        let encrypt = |key: &[u8]| -> Vec<u8> { plain().iter().zip(key.iter().cycle()).map(|(a, b)| a ^ b).collect() };
        for key in [&b"k"[..], b"secret", b"0123456789abcdef", b"a key with 28 characters ..."] {
            assert!(is_restored(&encrypt(key)), "{key:?}");
        }
        let added: Vec<u8> = plain().iter().zip([7_u8, 200, 13].iter().cycle()).map(|(a, b)| a.wrapping_add(*b)).collect();
        assert!(is_restored(&added));
        // With another number of instructions, the rest does not fit.
        let mut damaged = encrypt(b"secret");
        damaged[38] ^= 1;
        assert!(unlock(&damaged, false).is_none());
    }

    #[test]
    fn changed_and_hidden_files_are_restored() {
        assert!(is_restored(&[b"GAME\x01\0\0\0", plain().as_slice()].concat()));
        let mut signature = plain();
        signature[..4].copy_from_slice(b"ABCD");
        assert!(is_restored(&signature));
        let mut few = plain();
        let size = few.len() - 31;
        for i in 0..8 {
            few[31 + i * size / 8] ^= ((size + 29 * i) % 255 + 1) as u8;
        }
        assert!(is_restored(&few));
        // Only the number of registers is different, which is not strange.
        let mut hidden = plain();
        hidden[37] ^= 1;
        assert!(!unlock(&hidden, false).unwrap().is_repaired);
    }

    #[test]
    fn compressed_files_are_opened() {
        let mut packed = Vec::new();
        flate2::read::GzEncoder::new(plain().as_slice(), flate2::Compression::fast()).read_to_end(&mut packed).unwrap();
        assert!(is_restored(&packed));
    }
}
