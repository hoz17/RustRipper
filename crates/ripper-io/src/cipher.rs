//! Opens asset bundles which a game has hidden or encrypted.
//!
//! Unity only reads its own format, so a game with other files decrypts them first. Most ways to do this can be recognized,
//! because the start of every bundle is known: a signature, the version of Unity and the size of the file. What became of
//! these bytes shows the key, or whether a possible key is right. A bundle is only accepted if all of it can be read then.

use std::fmt;

use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use bytes::Bytes;
use md5::{Digest, Md5};
use rayon::prelude::*;
use sha2::Sha256;

use crate::bundle::{ArchiveEntry, ArchiveKind, read_archive, read_file_system};
use crate::serialized::SerializedFile;
use crate::{Reader, Result};

const SIGNATURE: &[u8; 8] = b"UnityFS\0";
/// The version of the player, which is the same in all bundles
const PLAYER: &[u8; 6] = b"5.x.x\0";
/// No bundle is shorter, and the header fits into it.
const SHORTEST: usize = 64;
/// How far behind the start of a file a bundle is searched
const SEARCHED: usize = 1 << 20;
/// The formats of bundles since Unity 5.3
const FORMATS: [u8; 3] = [8, 7, 6];

/// What may help to open a file
#[derive(Clone, Copy, Default)]
pub struct Clues<'a> {
    /// Versions of Unity which the bundle can have, as in its header
    pub versions: &'a [String],
    /// Names of the file. Some games use them as keys.
    pub names: &'a [String],
    pub keys: &'a [Key],
    /// Where the encryption ends in other files of the game
    pub end: Option<usize>,
}

/// A bundle which was opened
pub struct Unlocked {
    pub method: Method,
    pub entries: Vec<ArchiveEntry>,
    /// Where the encryption ends in the file, or `ALL`. The place is not certain, because wrong bytes in images and sounds
    /// are not noticed. Methods which cannot be used for a part of a file have none.
    pub end: Option<usize>,
}

/// The end of the encryption if everything is encrypted
pub const ALL: usize = usize::MAX;

/// How the bytes of a key come from a text
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Text,
    Hexadecimal,
    Base64,
    Md5,
    Sha256,
}

/// A possible key
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    text: String,
    form: Form,
    bytes: Vec<u8>,
}

impl Key {
    /// The keys which a text can mean
    pub fn all_of(text: &str) -> Vec<Key> {
        let mut keys: Vec<Key> = Vec::new();
        let mut add = |form, bytes: Option<Vec<u8>>| {
            if let Some(bytes) = bytes.filter(|b| !b.is_empty()) {
                keys.push(Key { text: text.to_owned(), form, bytes });
            }
        };
        add(Form::Text, Some(text.as_bytes().to_vec()));
        if !text.is_empty() {
            add(Form::Hexadecimal, from_hexadecimal(text));
            add(Form::Base64, from_base64(text));
            add(Form::Md5, Some(Md5::digest(text).to_vec()));
            add(Form::Sha256, Some(Sha256::digest(text).to_vec()));
        }
        keys
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = &self.text;
        match self.form {
            Form::Text => write!(f, "'{text}'"),
            Form::Hexadecimal => write!(f, "'{text}' (hexadecimal)"),
            Form::Base64 => write!(f, "'{text}' (Base64)"),
            Form::Md5 => write!(f, "MD5 of '{text}'"),
            Form::Sha256 => write!(f, "SHA-256 of '{text}'"),
        }
    }
}

fn from_hexadecimal(text: &str) -> Option<Vec<u8>> {
    let text = text.strip_prefix("0x").unwrap_or(text);
    let digits: Vec<u8> =
        text.chars().filter(|c| !matches!(c, ' ' | '-' | ',')).map(|c| Some(c.to_digit(16)? as u8)).collect::<Option<_>>()?;
    let (pairs, rest) = digits.as_chunks::<2>();
    rest.is_empty().then(|| pairs.iter().map(|[high, low]| high << 4 | low).collect())
}

/// Reads Base64, also with the digits for addresses.
pub fn from_base64(text: &str) -> Option<Vec<u8>> {
    let digits = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - digits.len() > 2 {
        return None;
    }
    let mut result = Vec::with_capacity(digits.len() * 3 / 4);
    let (mut value, mut bits) = (0u32, 0);
    for digit in digits.bytes() {
        let digit = match digit {
            b'A'..=b'Z' => digit - b'A',
            b'a'..=b'z' => digit - b'a' + 26,
            b'0'..=b'9' => digit - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        (value, bits) = (value << 6 | u32::from(digit), bits + 6);
        if bits >= 8 {
            bits -= 8;
            result.push((value >> bits) as u8);
        }
    }
    Some(result)
}

/// How each byte is changed with a byte of the key
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Xor,
    /// The key was added.
    Add,
    /// The key was subtracted.
    Subtract,
}

impl Operation {
    const ALL: [Self; 3] = [Self::Xor, Self::Add, Self::Subtract];

    /// The byte of the key, if the original byte is known
    fn key(self, original: u8, hidden: u8) -> u8 {
        match self {
            Self::Xor => original ^ hidden,
            Self::Add => hidden.wrapping_sub(original),
            Self::Subtract => original.wrapping_sub(hidden),
        }
    }

    fn restore(self, hidden: u8, key: u8) -> u8 {
        match self {
            Self::Xor => hidden ^ key,
            Self::Add => hidden.wrapping_sub(key),
            Self::Subtract => hidden.wrapping_add(key),
        }
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Xor => "XOR",
            Self::Add => "addition",
            Self::Subtract => "subtraction",
        })
    }
}

/// How AES is used for more than one block
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ecb,
    Cbc,
    Ctr,
}

/// How a bundle was hidden
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Method {
    /// There is other data in front of the bundle.
    Offset,
    /// The first bytes were replaced.
    Signature,
    /// The key is the name of the bundle.
    Name(Operation),
    /// The key is known or was found in the game.
    Key(Operation, Key),
    /// The key was calculated from the start of the file.
    Calculated(Operation, Vec<u8>),
    /// The key is a number which changes by the same amount after each byte.
    Counter(Operation),
    Aes(Mode, Key),
    /// The encryption of the Chinese version of Unity
    China(Key),
}

impl Method {
    /// The key, if it has to be known for other files too
    pub fn key(&self) -> Option<&Key> {
        match self {
            Self::Key(_, key) | Self::Aes(_, key) | Self::China(key) => Some(key),
            _ => None,
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offset => write!(f, "other data in front of the bundle"),
            Self::Signature => write!(f, "a changed signature"),
            Self::Name(operation) => write!(f, "{operation} with the name of the bundle"),
            Self::Key(operation, key) => write!(f, "{operation} with the key {key}"),
            Self::Calculated(operation, key) if key.iter().all(|b| b.is_ascii_graphic()) => {
                write!(f, "{operation} with the key '{}'", String::from_utf8_lossy(key))
            }
            Self::Calculated(operation, key) => {
                write!(f, "{operation} with the key 0x")?;
                key.iter().try_for_each(|b| write!(f, "{b:02X}"))
            }
            Self::Counter(operation) => write!(f, "{operation} with a counter"),
            Self::Aes(mode, key) => write!(f, "AES-{} with the key {key}", format!("{mode:?}").to_uppercase()),
            Self::China(key) => write!(f, "encryption of the Chinese version of Unity with the key {key}"),
        }
    }
}

/// Opens a bundle which is not in the format of Unity. Returns nothing if the data is something else, or the method is not known.
pub fn unlock(data: &Bytes, clues: &Clues) -> Option<Unlocked> {
    if data.len() < SHORTEST {
        return None;
    }
    find_bundle(data).or_else(|| open_china(data, clues.keys)).or_else(|| open_stream(data, clues)).or_else(|| open_aes(data, clues))
}

/// Whether data starts with the header of a bundle which is not longer than the file.
fn has_header(start: &[u8], length: usize) -> bool {
    let read = || -> Result<bool> {
        let mut reader = Reader::big(start);
        let is_bundle = reader.array()? == *SIGNATURE;
        reader.u32()?;
        let is_bundle = is_bundle && reader.array()? == *PLAYER;
        reader.string_zero()?;
        let (size, compressed_size, info_size) = (reader.u64()?, reader.u32()?, reader.u32()?);
        Ok(is_bundle && size <= length as u64 && u64::from(compressed_size) < size && info_size < 1 << 30)
    };
    read().unwrap_or(false)
}

/// Reads a bundle completely. Wrong bytes in uncompressed bundles only show in the files.
fn read_bundle(data: &Bytes) -> Option<Vec<ArchiveEntry>> {
    if !has_header(data, data.len()) {
        return None;
    }
    read_archive(ArchiveKind::FileSystem, data).ok().filter(|entries| is_sound(entries))
}

fn is_sound(entries: &[ArchiveEntry]) -> bool {
    let mut files = entries.iter().filter(|e| SerializedFile::is_serialized_file(&e.data)).peekable();
    files.peek().is_some() && files.all(|e| SerializedFile::read(e.data.clone()).is_ok())
}

/// Finds a bundle behind other data, also if its signature was replaced.
fn find_bundle(data: &Bytes) -> Option<Unlocked> {
    let searched = &data[..data.len().min(SEARCHED)];
    let places = searched.windows(PLAYER.len()).enumerate().filter(|(_, w)| w == PLAYER).map(|(i, _)| i);
    places.filter_map(|place| place.checked_sub(12)).find_map(|start| {
        let bundle = data.slice(start..);
        if bundle.starts_with(SIGNATURE) {
            // Without other data in front, the file would have been opened already.
            return if start > 0 { Some(Unlocked { method: Method::Offset, entries: read_bundle(&bundle)?, end: None }) } else { None };
        }
        FORMATS.iter().find_map(|&format| {
            let mut head = bundle[..bundle.len().min(SHORTEST)].to_vec();
            head[..12].copy_from_slice(&[&SIGNATURE[..], &[0, 0, 0, format]].concat());
            if !has_header(&head, bundle.len()) {
                return None;
            }
            head.extend(&bundle[head.len()..]);
            Some(Unlocked { method: Method::Signature, entries: read_bundle(&head.into())?, end: None })
        })
    })
}

fn open_china(data: &Bytes, keys: &[Key]) -> Option<Unlocked> {
    if !has_header(data, data.len()) {
        return None;
    }
    let mut found = None;
    let entries = read_file_system(data, |lock| {
        let (key, decryptor) = keys.par_iter().find_map_first(|key| Some((key, lock.open(key.bytes.as_slice().try_into().ok()?)?)))?;
        found = Some(key.clone());
        Some(decryptor)
    });
    Some(Unlocked { method: Method::China(found?), entries: entries.ok()?, end: None })
}

/// Where the encrypted data can start. Some games put unused bytes in front of it.
fn starts(data: &[u8]) -> Vec<usize> {
    let run = data.iter().take(SEARCHED).take_while(|&&b| b == data[0]).count();
    let mut starts = vec![0];
    if run >= 4 {
        // The encrypted data can begin with the same byte by chance.
        starts.extend([run, run & !7, run & !15]);
    }
    starts.extend((2..=10).map(|n| 1 << n));
    let mut seen = std::collections::HashSet::new();
    starts.retain(|&start| start + SHORTEST <= data.len() && seen.insert(start));
    starts
}

/// The bytes at the start of a bundle, as far as they are the same in all bundles of a game
fn known_start(version: Option<&str>, format: Option<u8>, size: usize) -> Vec<Option<u8>> {
    let mut known: Vec<Option<u8>> = SIGNATURE.iter().copied().map(Some).collect();
    known.extend([Some(0), Some(0), Some(0), format]);
    known.extend(PLAYER.map(Some));
    if let Some(version) = version {
        known.extend(version.bytes().chain([0]).chain((size as u64).to_be_bytes()).map(Some));
        // The list of files has less than 16 MB, before and after the decompression.
        known.extend([Some(0), None, None, None, Some(0)]);
    }
    known
}

/// Tries what changes each byte on its own.
fn open_stream(data: &Bytes, clues: &Clues) -> Option<Unlocked> {
    let versions: Vec<Option<&str>> = clues.versions.iter().map(|v| Some(v.as_str())).chain([None]).collect();
    for start in starts(data) {
        for version in &versions {
            for format in [None].into_iter().chain(FORMATS.map(Some)) {
                let known = known_start(*version, format, data.len() - start);
                // Some games only encrypt the first bytes.
                let lengths = [known.len(), 32, 16];
                let lengths = lengths.iter().enumerate().filter(|&(i, &length)| i == 0 || length < known.len());
                for (_, &length) in lengths {
                    let read = |plain: &[u8], method| read_part(data, start, plain, method, clues.end);
                    if let Some(unlocked) = open_known_stream(data, start, &known[..length], clues, format.is_none(), &read) {
                        return Some(unlocked);
                    }
                }
            }
        }
    }
    None
}

/// Finds a key which gives the known bytes. `read` checks the decrypted data after the start.
fn open_known_stream<T>(
    data: &Bytes,
    start: usize,
    known: &[Option<u8>],
    clues: &Clues,
    has_keys: bool,
    read: &dyn Fn(&[u8], Method) -> Option<T>,
) -> Option<T> {
    let hidden = &data[start..];
    Operation::ALL.iter().find_map(|&operation| {
        let stream: Vec<_> = known.iter().zip(hidden).map(|(known, &hidden)| known.map(|known| operation.key(known, hidden))).collect();
        if stream.iter().flatten().all(|&b| b == 0) {
            return None;
        }
        let read = |method: Method, key: &dyn Fn(usize) -> u8| {
            let plain: Vec<u8> = hidden.iter().enumerate().map(|(i, &b)| operation.restore(b, key(i))).collect();
            read(&plain, method)
        };
        // The key begins at the start of the file or at the one of the bundle.
        let place = |key: &[u8]| {
            let fits = |shift: usize| stream.iter().enumerate().all(|(i, byte)| byte.is_none_or(|b| b == key[(shift + i) % key.len()]));
            if key.is_empty() { None } else { [start, 0].into_iter().find(|&shift| fits(shift)) }
        };
        let with_key = |method: Method, key: &[u8]| {
            let shift = place(key)?;
            read(method, &|i| key[(shift + i) % key.len()])
        };
        if has_keys {
            let names = || clues.names.iter().find_map(|name| with_key(Method::Name(operation), name.as_bytes()));
            let keys = || {
                let key = clues.keys.iter().filter(|key| place(&key.bytes).is_some());
                key.into_iter().find_map(|key| with_key(Method::Key(operation, key.clone()), &key.bytes))
            };
            if let Some(unlocked) = names().or_else(keys) {
                return Some(unlocked);
            }
        }
        // A subtraction is the same as an addition of another key.
        if operation == Operation::Subtract {
            return None;
        }
        let counted = || {
            let (first, step) = counter(&stream)?;
            read(Method::Counter(operation), &|i| first.wrapping_add(step.wrapping_mul(i as u8)))
        };
        let repeated = || {
            let key = repeated_key(&stream)?;
            read(Method::Calculated(operation, key.clone()), &|i| key[i % key.len()])
        };
        counted().or_else(repeated)
    })
}

/// The first number and the step, if the key is counted
fn counter(stream: &[Option<u8>]) -> Option<(u8, u8)> {
    let first = (*stream.first()?)?;
    let step = (*stream.get(1)?)?.wrapping_sub(first);
    let is_counter = |(i, byte): (usize, &Option<u8>)| byte.is_none_or(|b| b == first.wrapping_add(step.wrapping_mul(i as u8)));
    (step != 0 && stream.iter().enumerate().all(is_counter)).then_some((first, step))
}

/// The shortest key which repeats itself. At least four other bytes have to confirm it.
fn repeated_key(stream: &[Option<u8>]) -> Option<Vec<u8>> {
    (1..=stream.len().saturating_sub(4)).find_map(|length| {
        let mut key = vec![None; length];
        let mut confirmed = 0;
        for (i, &byte) in stream.iter().enumerate().filter(|(_, byte)| byte.is_some()) {
            match key[i % length] {
                None => key[i % length] = byte,
                old if old != byte => return None,
                _ => confirmed += 1,
            }
        }
        if confirmed < 4 { None } else { key.into_iter().collect() }
    })
}

/// Where the encryption may end, if it is not used for the whole file. The most likely places come first.
fn likely_ends(hidden: &[u8], plain: &[u8], start: usize) -> Vec<usize> {
    let sizes = (4..=20).map(|n| 1 << n).chain((2..=6).map(|n| 10usize.pow(n)));
    let mut ends: Vec<usize> =
        sizes.flat_map(|size: usize| [Some(size), size.checked_sub(start)]).flatten().chain([hidden.len()]).collect();
    ends.retain(|&end| end >= 12 && end <= hidden.len());
    ends.sort_unstable();
    ends.dedup();
    // Zero is the most common byte in bundles, also in compressed ones. So the right end gives the most of them.
    let (mut score, mut position) = (0i64, 0);
    let mut scored: Vec<(i64, usize)> = Vec::with_capacity(ends.len());
    for end in ends {
        let count = |data: &[u8]| data[position..end].iter().filter(|&&b| b == 0).count() as i64;
        score += count(plain) - count(hidden);
        position = end;
        scored.push((score, end));
    }
    scored.sort_unstable_by(|a, b| b.cmp(a));
    scored.into_iter().map(|(_, end)| end).collect()
}

/// Reads a bundle of which only the first part may be encrypted. `plain` is everything after the start, decrypted.
fn read_part(data: &Bytes, start: usize, plain: &[u8], method: Method, expected: Option<usize>) -> Option<Unlocked> {
    let hidden = &data[start..];
    let expected = expected.and_then(|end| end.min(data.len()).checked_sub(start));
    let ends = expected.into_iter().chain(likely_ends(hidden, plain, start));
    let (entries, end) = ends.into_iter().find_map(|end| {
        let mut head = hidden[..SHORTEST].to_vec();
        let count = end.min(SHORTEST);
        head[..count].copy_from_slice(&plain[..count]);
        if !has_header(&head, hidden.len()) {
            return None;
        }
        Some((read_bundle(&[&plain[..end], &hidden[end..]].concat().into())?, end))
    })?;
    Some(Unlocked { method, entries, end: Some(if end == hidden.len() { ALL } else { start + end }) })
}

type Block = [u8; 16];

enum Aes {
    Short(Box<Aes128>),
    Middle(Box<Aes192>),
    Long(Box<Aes256>),
}

impl Aes {
    fn new(key: &[u8]) -> Option<Self> {
        Some(match key.len() {
            16 => Self::Short(Box::new(Aes128::new_from_slice(key).ok()?)),
            24 => Self::Middle(Box::new(Aes192::new_from_slice(key).ok()?)),
            32 => Self::Long(Box::new(Aes256::new_from_slice(key).ok()?)),
            _ => return None,
        })
    }

    fn decrypt(&self, block: &Block) -> Block {
        let mut block = (*block).into();
        match self {
            Self::Short(aes) => aes.decrypt_block(&mut block),
            Self::Middle(aes) => aes.decrypt_block(&mut block),
            Self::Long(aes) => aes.decrypt_block(&mut block),
        }
        block.into()
    }

    fn encrypt(&self, block: &Block) -> Block {
        let mut block = (*block).into();
        match self {
            Self::Short(aes) => aes.encrypt_block(&mut block),
            Self::Middle(aes) => aes.encrypt_block(&mut block),
            Self::Long(aes) => aes.encrypt_block(&mut block),
        }
        block.into()
    }

    /// Changes all complete blocks. An incomplete one at the end stays as it is.
    fn each_block(data: &[u8], mut change: impl FnMut(usize, &Block) -> Block) -> Vec<u8> {
        let mut result = data.to_vec();
        for (i, block) in result.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            *block = change(i, block);
        }
        result
    }

    /// Encrypts a counter for each block, also for the incomplete one at the end.
    fn count(&self, data: &[u8], first: u128, is_little: bool) -> Vec<u8> {
        let mut result = data.to_vec();
        for (i, block) in result.chunks_mut(16).enumerate() {
            let number = first.wrapping_add(i as u128);
            let key = self.encrypt(&if is_little { number.to_le_bytes() } else { number.to_be_bytes() });
            block.iter_mut().zip(key).for_each(|(byte, key)| *byte ^= key);
        }
        result
    }
}

fn xor(a: &Block, b: &Block) -> Block {
    std::array::from_fn(|i| a[i] ^ b[i])
}

/// Whether bytes are what is known about them
fn fits(bytes: &[u8], known: &[Option<u8>]) -> bool {
    bytes.iter().zip(known).all(|(&byte, known)| known.is_none_or(|known| known == byte))
}

/// Whether bytes can be the start of a version of Unity. A short one can be followed by the size of the file.
fn is_version(bytes: &[u8]) -> bool {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    end >= 5 && bytes[0].is_ascii_digit() && bytes[..end].iter().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || *b == b'.')
}

/// Tries AES with all keys. Its other input, the initialization vector, can be calculated if the key is right.
fn open_aes(data: &Bytes, clues: &Clues) -> Option<Unlocked> {
    let versions: Vec<Option<&str>> =
        if clues.versions.is_empty() { vec![None] } else { clues.versions.iter().map(|v| Some(v.as_str())).collect() };
    let starts: Vec<(usize, Vec<Vec<Option<u8>>>)> = starts(data)
        .into_iter()
        .map(|start| (start, versions.iter().map(|version| known_start(*version, None, data.len() - start)).collect()))
        .collect();
    clues.keys.par_iter().find_map_first(|key| {
        let aes = Aes::new(&key.bytes)?;
        starts.iter().find_map(|(start, versions)| {
            let hidden = &data[*start..];
            let [first, second] = [0, 1].map(|i| hidden.as_chunks::<16>().0[i]);
            let decrypted = [aes.decrypt(&first), aes.decrypt(&second)];
            let read = |mode, plain: Vec<u8>| read_part(data, *start, &plain, Method::Aes(mode, key.clone()), clues.end);
            let with_format = |known: &[Option<u8>], format| -> Block { std::array::from_fn(|i| known[i].unwrap_or(format)) };
            versions.iter().find_map(|known| {
                let ecb = || {
                    if !fits(&decrypted[0], known) {
                        return None;
                    }
                    read(Mode::Ecb, Aes::each_block(hidden, |_, block| aes.decrypt(block)))
                };
                let cbc = || {
                    let block = xor(&decrypted[1], &first);
                    if !fits(&block, &known[16..]) || !is_version(&block[2..]) {
                        return None;
                    }
                    FORMATS.iter().find_map(|&format| {
                        let mut last = xor(&decrypted[0], &with_format(known, format));
                        let plain = Aes::each_block(hidden, |_, block| {
                            let plain = xor(&aes.decrypt(block), &last);
                            last = *block;
                            plain
                        });
                        read(Mode::Cbc, plain)
                    })
                };
                let ctr = || {
                    let known_second: Vec<u8> = known.get(16..32)?.iter().copied().collect::<Option<_>>()?;
                    let next = aes.decrypt(&xor(&second, known_second.as_slice().try_into().ok()?));
                    FORMATS.iter().find_map(|&format| {
                        let counter = aes.decrypt(&xor(&first, &with_format(known, format)));
                        let numbers = [(u128::from_be_bytes as fn(Block) -> u128, false), (u128::from_le_bytes, true)];
                        numbers.into_iter().find_map(|(number, is_little)| {
                            let first = number(counter);
                            let is_next = first.wrapping_add(1) == number(next);
                            if is_next { read(Mode::Ctr, aes.count(hidden, first, is_little)) } else { None }
                        })
                    })
                };
                ecb().or_else(cbc).or_else(ctr)
            })
        })
    })
}

/// Opens a file of another kind, whose first bytes are always the same. At least 32 of them have to be known. `is_right`
/// looks at the whole file.
pub fn unlock_known(data: &Bytes, known: &[u8], clues: &Clues, is_right: &(dyn Fn(&Bytes) -> bool + Sync)) -> Option<(Method, Bytes)> {
    let [first, second] = *known.as_chunks::<16>().0.first_chunk()?;
    if data.len() < known.len() + 16 {
        return None;
    }
    let read = |start: usize, plain: &[u8], method: Method| {
        let hidden = &data[start..];
        let whole = |end: usize| Bytes::from([&plain[..end], &hidden[end..]].concat());
        likely_ends(hidden, plain, start).into_iter().map(whole).find(|file| is_right(file)).map(|file| (method, file))
    };
    let searched = &data[..data.len().min(SEARCHED)];
    if let Some(start) = searched.windows(known.len()).position(|w| w == known) {
        let file = data.slice(start..);
        return is_right(&file).then_some((Method::Offset, file));
    }
    let known: Vec<Option<u8>> = known.iter().copied().map(Some).collect();
    for length in [known.len(), 32, 16] {
        let read = |plain: &[u8], method| read(0, plain, method);
        if let Some(found) = open_known_stream(data, 0, &known[..length], clues, true, &read) {
            return Some(found);
        }
    }
    clues.keys.par_iter().find_map_first(|key| {
        let aes = Aes::new(&key.bytes)?;
        // The initial value is often in front of the data.
        [0, 16].into_iter().find_map(|start| {
            let hidden = &data[start..];
            let blocks = hidden.as_chunks::<16>().0;
            let decrypted = [aes.decrypt(&blocks[0]), aes.decrypt(&blocks[1])];
            let read = |mode, plain: Vec<u8>| read(start, &plain, Method::Aes(mode, key.clone()));
            if decrypted == [first, second] {
                return read(Mode::Ecb, Aes::each_block(hidden, |_, block| aes.decrypt(block)));
            }
            if xor(&decrypted[1], &blocks[0]) == second {
                let mut last = xor(&decrypted[0], &first);
                let plain = Aes::each_block(hidden, |_, block| {
                    let plain = xor(&aes.decrypt(block), &last);
                    last = *block;
                    plain
                });
                return read(Mode::Cbc, plain);
            }
            let [counter, next] = [(0, first), (1, second)].map(|(i, known)| aes.decrypt(&xor(&blocks[i], &known)));
            let numbers = [(u128::from_be_bytes as fn(Block) -> u128, false), (u128::from_le_bytes, true)];
            numbers.into_iter().find_map(|(number, is_little)| {
                let is_next = number(counter).wrapping_add(1) == number(next);
                if is_next { read(Mode::Ctr, aes.count(hidden, number(counter), is_little)) } else { None }
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::tests::pack;

    /// A bundle with a serialized file without objects, and a file with other data.
    fn bundle(size: usize) -> Vec<u8> {
        let mut metadata = b"2022.3.1f1\0".to_vec();
        metadata.extend(19u32.to_le_bytes());
        metadata.push(0);
        // Types, objects, scripts, other files, types of references and a text
        metadata.extend([0; 21]);
        let length = 48 + metadata.len();
        let mut file = [0u32, 0, 22, 0, 0, metadata.len() as u32].iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<_>>();
        file.extend([length as u64, length as u64, 0].iter().flat_map(|n| n.to_be_bytes()));
        file.extend(metadata);
        let mut number = 1u32;
        let other: Vec<u8> = (0..size)
            .map(|_| {
                number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if number >> 30 == 0 { 0 } else { (number >> 20) as u8 }
            })
            .collect();
        pack(&[("CAB-1", &file), ("CAB-1.resS", &other)], 4096, 0)
    }

    /// Opens a file and compares its content with the original bundle.
    fn opened(hidden: Vec<u8>, original: &[u8], names: &[&str], keys: &[&str]) -> Option<Method> {
        let versions = ["2022.3.1f1".to_owned()];
        let names: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        let keys: Vec<Key> = keys.iter().flat_map(|k| Key::all_of(k)).collect();
        let unlocked = unlock(&hidden.into(), &Clues { versions: &versions, names: &names, keys: &keys, end: None })?;
        let expected = read_archive(ArchiveKind::FileSystem, &original.to_vec().into()).unwrap();
        assert_eq!(unlocked.entries.len(), expected.len());
        for (entry, expected) in unlocked.entries.iter().zip(&expected) {
            assert!(entry.path == expected.path && entry.data == expected.data, "{} has other data", entry.path);
        }
        Some(unlocked.method)
    }

    fn changed(data: &[u8], range: std::ops::Range<usize>, change: impl Fn(usize, u8) -> u8) -> Vec<u8> {
        data.iter().enumerate().map(|(i, &b)| if range.contains(&i) { change(i, b) } else { b }).collect()
    }

    #[test]
    fn bundles_behind_other_data_are_found() {
        let original = bundle(20_000);
        assert_eq!(opened([&[7; 33], &original[..]].concat(), &original, &[], &[]), Some(Method::Offset));
        // Another header in front is a common trap for programs like this one.
        assert_eq!(opened([&original[..60], &original[..]].concat(), &original, &[], &[]), Some(Method::Offset));
        assert_eq!(opened(changed(&original, 0..12, |_, _| 0), &original, &[], &[]), Some(Method::Signature));
    }

    #[test]
    fn repeated_keys_are_calculated() {
        let original = bundle(50_000);
        for key in [&b"\x5a"[..], b"abc", b"0123456789abcdef", b"d41d8cd98f00b204e9800998ecf8427e"] {
            for end in [original.len(), 1024, 32] {
                let hidden = changed(&original, 0..end, |i, b| b ^ key[i % key.len()]);
                let method = opened(hidden, &original, &[], &[]);
                // The first 32 bytes do not show a key which is as long.
                assert!(method == Some(Method::Calculated(Operation::Xor, key.to_vec())) || end == key.len(), "{key:?} {end} {method:?}");
            }
        }
        let hidden = changed(&original, 0..original.len(), |i, b| b.wrapping_add(b"key"[i % 3]));
        assert_eq!(opened(hidden, &original, &[], &[]), Some(Method::Calculated(Operation::Add, b"key".to_vec())));
        let hidden = changed(&original, 0..original.len(), |i, b| b ^ (i as u8).wrapping_mul(3));
        assert_eq!(opened(hidden, &original, &[], &[]), Some(Method::Counter(Operation::Xor)));
    }

    #[test]
    fn names_and_texts_can_be_keys() {
        let original = bundle(50_000);
        let name = "defaultpackage_assets_a_name_which_is_longer_than_the_known_start.bundle";
        // This is how a published game does it: unused bytes, and a key which starts at the beginning of the file.
        let hidden = [&[0; 64], &original[..]].concat();
        let hidden = changed(&hidden, 64..1024, |i, b| b ^ name.as_bytes()[i % name.len()]);
        assert_eq!(opened(hidden.clone(), &original, &["other", name], &[]), Some(Method::Name(Operation::Xor)));
        assert_eq!(opened(hidden.clone(), &original, &[], &[]), None);
        let method = opened(hidden, &original, &[], &["wrong", name]).unwrap();
        assert_eq!(method.to_string(), format!("XOR with the key '{name}'"));
        let hidden = changed(&original, 0..original.len(), |i, b| b.wrapping_sub(name.as_bytes()[i % name.len()]));
        assert_eq!(opened(hidden, &original, &[name], &[]), Some(Method::Name(Operation::Subtract)));
    }

    #[test]
    fn aes_needs_only_the_key() {
        let original = bundle(50_000);
        let mut padded = original.clone();
        padded.resize((original.len() + 1).next_multiple_of(16), 5);
        for (text, form) in [("a key of 16 byte", Form::Text), ("password", Form::Md5), ("password", Form::Sha256)] {
            let key = Key::all_of(text).into_iter().find(|k| k.form == form).unwrap();
            let aes = Aes::new(&key.bytes).unwrap();
            let method = |hidden| opened(hidden, &original, &[], &["wrong", text]);
            assert_eq!(method(Aes::each_block(&padded, |_, b| aes.encrypt(b))), Some(Method::Aes(Mode::Ecb, key.clone())));
            let mut last = *b"any other vector";
            let hidden = Aes::each_block(&padded, |_, b| {
                last = aes.encrypt(&xor(b, &last));
                last
            });
            assert_eq!(method(hidden.clone()), Some(Method::Aes(Mode::Cbc, key.clone())));
            // The vector is often written in front of the data.
            assert_eq!(method([&b"any other vector"[..], &hidden].concat()), Some(Method::Aes(Mode::Cbc, key.clone())));
            for is_little in [false, true] {
                assert_eq!(method(aes.count(&original, 0xff, is_little)), Some(Method::Aes(Mode::Ctr, key.clone())));
            }
            assert_eq!(opened(hidden, &original, &[], &["wrong"]), None);
        }
    }

    #[test]
    fn other_files_with_a_known_start_are_opened() {
        let known: Vec<u8> = (0..64).map(|i| i * 3 + 1).collect();
        let original = [&known[..], &[0; 200], b"the end of the file", &[1; 101]].concat();
        let key = Key::all_of("a key of 16 byte").remove(0);
        let keys = [Key::all_of("wrong key 16byte").remove(0), key.clone()];
        let method = |hidden: Vec<u8>| {
            let clues = Clues { keys: &keys, ..Default::default() };
            let (method, file) = unlock_known(&hidden.into(), &known, &clues, &|file| file.windows(7).any(|w| w == b"the end"))?;
            assert!(file.starts_with(&original[..350]));
            Some(method)
        };
        let aes = Aes::new(&key.bytes).unwrap();
        assert_eq!(method(Aes::each_block(&original, |_, b| aes.encrypt(b))), Some(Method::Aes(Mode::Ecb, key.clone())));
        let mut last = *b"any other vector";
        let hidden = Aes::each_block(&original, |_, b| {
            last = aes.encrypt(&xor(b, &last));
            last
        });
        assert_eq!(method([&b"any other vector"[..], &hidden].concat()), Some(Method::Aes(Mode::Cbc, key.clone())));
        assert_eq!(method(hidden), Some(Method::Aes(Mode::Cbc, key.clone())));
        assert_eq!(method(aes.count(&original, 0xff, false)), Some(Method::Aes(Mode::Ctr, key.clone())));
        assert_eq!(method([&[9; 10], &original[..]].concat()), Some(Method::Offset));
        assert_eq!(method(vec![9; 500]), None);
        assert_eq!(method(known[..40].to_vec()), None);
    }

    #[test]
    fn aes_gives_the_values_of_the_standard() {
        let key: Vec<u8> = (0..16).collect();
        let block: Block = std::array::from_fn(|i| i as u8 * 0x11);
        let expected = from_hexadecimal("69c4e0d86a7b0430d8cdb78070b4c55a").unwrap();
        let aes = Aes::new(&key).unwrap();
        assert_eq!(aes.encrypt(&block)[..], expected);
        assert_eq!(aes.decrypt(&aes.encrypt(&block)), block);
    }

    #[test]
    fn texts_have_several_forms() {
        let bytes = |text: &str, form| Key::all_of(text).into_iter().find(|k| k.form == form).map(|k| k.bytes);
        assert_eq!(bytes("0x00-ff", Form::Hexadecimal), Some(vec![0, 255]));
        assert_eq!(bytes("abc", Form::Hexadecimal), None);
        assert_eq!(bytes("aGVsbG8=", Form::Base64), Some(b"hello".to_vec()));
        assert_eq!(bytes("aGVsbG8", Form::Base64), None);
        assert_eq!(bytes("", Form::Text), None);
    }

    #[test]
    fn other_files_are_not_bundles() {
        let clues = Clues::default();
        assert!(unlock(&Bytes::from_static(b"short"), &clues).is_none());
        assert!(unlock(&vec![0; 5000].into(), &clues).is_none());
        assert!(unlock(&(0..5000u32).map(|i| (i * i >> 3) as u8).collect::<Vec<_>>().into(), &clues).is_none());
        // Bundles which are damaged do not become valid with a key of zeros.
        let original = bundle(20_000);
        assert!(unlock(&original[..original.len() - 100].to_vec().into(), &clues).is_none());
    }
}
