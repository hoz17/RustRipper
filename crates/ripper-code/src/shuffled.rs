//! Reads .NET files with another structure, which games for HybridCLR use so that tools cannot read their code. The header
//! is a different one, and the tables of the metadata have their columns in another order. This order is a secret of each game,
//! but it is the same in all of its files.
//!
//! Nothing here is made for the files of one game. The parts are found by the names of the streams, and the order of the
//! columns follows from the values: a column with places of texts only fits to one with places of texts.

use std::collections::HashSet;
use std::ops::Range;

use rayon::prelude::*;
use ripper_io::{Bytes, Reader};

use crate::dotnet::table::*;
use crate::dotnet::{Column, Module, NONE, TABLE_COUNT, columns, compressed, decode};

/// How well the values fit on average at least, if the order of the columns is right
const GOOD: f64 = 0.8;

/// For each table, the columns of the standard in the order in which the file has them
type Order = Vec<Vec<usize>>;

/// A file whose columns are not in order yet
struct File {
    module: Module,
    /// The places where blobs start
    blobs: HashSet<u32>,
}

/// Whether data is a .NET file with a changed structure.
pub fn is_shuffled(data: &Bytes) -> bool {
    !data.starts_with(b"MZ") && open(data).is_some()
}

/// Reads all files of a game together, because small ones do not have enough values to find the order of the columns.
/// Files which cannot be read are left out.
pub fn read(files: &[Bytes]) -> Vec<Module> {
    let files: Vec<File> = files.par_iter().filter(|data| !data.starts_with(b"MZ")).filter_map(open).collect();
    let Some(order) = find_order(&files) else { return Vec::new() };
    files.into_iter().map(|file| in_order(file.module, &order)).collect()
}

fn in_order(mut module: Module, order: &Order) -> Module {
    for (table, order) in module.tables.iter_mut().zip(order) {
        let mut offset = 0;
        for &column in order {
            table.columns[column].0 = offset;
            offset += table.columns[column].1;
        }
    }
    module.find_name();
    module
}

/// Finds the streams and the tables of a file.
fn open(data: &Bytes) -> Option<File> {
    const LONGEST_HEADER: usize = 64;
    let number = |place: usize| Some(u32::from_le_bytes(*data.get(place..)?.first_chunk()?) as usize);
    let find = |range: Range<usize>, name: &[u8]| Some(range.start + data.get(range)?.windows(name.len()).position(|w| w == name)?);
    // The names of the streams are next to each other. The place and size of each one are in front of its name.
    let middle = find(0..data.len(), b"#Strings\0")?;
    let around = middle.saturating_sub(100)..(middle + 100).min(data.len());
    let mut names = Vec::new();
    for name in ["#~", "#Strings", "#US", "#Blob"] {
        let place = find(around.clone(), format!("{name}\0").as_bytes())?.checked_sub(8)?;
        names.push((name, place, number(place)?, number(place + 4)?));
    }
    let first = names.iter().map(|n| n.1).min()?;
    // The places count from the start of the metadata, which is a bit before the names. The header of the file or the usual
    // signature says where.
    let nearby = first.saturating_sub(LONGEST_HEADER)..first;
    let signature = find(nearby.clone(), b"BSJB");
    let roots = (0..LONGEST_HEADER).filter_map(number).filter(|root| nearby.contains(root)).chain(signature);
    roots.into_iter().find_map(|root| {
        let mut module = Module::new(data.clone(), vec![(0, 0, data.len() as u32)]);
        for &(name, _, offset, size) in &names {
            let start = root.checked_add(offset)?;
            let range = start..start.checked_add(size)?;
            // All streams except for the tables start with an empty value.
            if range.end > data.len() || (name != "#~" && data.get(start) != Some(&0)) {
                return None;
            }
            module.streams.add(name, range);
        }
        module.streams.are_wide = [module.streams.strings.len() > 0xffff, false, module.streams.blobs.len() > 0xffff];
        find_tables(&mut module)?;
        let blobs = blobs(&data[module.streams.blobs.clone()]);
        Some(File { module, blobs })
    })
}

/// Finds the numbers of rows, which follow somewhere after a bit for each table that exists. The size of all tables shows
/// whether these are the right numbers.
fn find_tables(module: &mut Module) -> Option<()> {
    const LONGEST_HEADER: usize = 48;
    let range = module.streams.tables.clone()?;
    let data = module.data.slice(range.clone());
    for place in 0..LONGEST_HEADER {
        let valid = u64::from_le_bytes(*data.get(place..)?.first_chunk()?);
        let has = |table: usize| valid >> table & 1 != 0;
        if valid >> TABLE_COUNT != 0 || !has(MODULE) || !has(TYPE_DEF) || (0..TABLE_COUNT).any(|t| has(t) && columns(t).is_empty()) {
            continue;
        }
        for start in place + 8..place + 24 {
            let mut numbers = data.get(start..).unwrap_or_default().as_chunks::<4>().0.iter().map(|&bytes| u32::from_le_bytes(bytes));
            let counts: [u32; 64] = std::array::from_fn(|table| if has(table) { numbers.next().unwrap_or(u32::MAX) } else { 0 });
            let rows = start + valid.count_ones() as usize * 4;
            if counts[MODULE] != 1
                || counts.iter().any(|&count| count > 0xff_ffff)
                || module.set_tables(&counts, range.start + rows).is_err()
            {
                continue;
            }
            let size: usize = module.tables.iter().map(|t| t.row_size * t.count as usize).sum();
            // The size is a multiple of four, and some compilers add four more bytes.
            if (0..8).contains(&(data.len() as isize - (rows + size) as isize)) {
                return Some(());
            }
        }
    }
    None
}

fn blobs(data: &[u8]) -> HashSet<u32> {
    let mut places = HashSet::new();
    let mut reader = Reader::little(data);
    while reader.remaining() > 0 {
        let place = reader.position() as u32;
        let Ok(size) = compressed(&mut reader) else { break };
        if reader.bytes(size as usize).is_err() {
            break;
        }
        places.insert(place);
    }
    places
}

/// Finds the order of the columns in which the values fit best.
fn find_order(files: &[File]) -> Option<Order> {
    let found: Vec<(Vec<usize>, f64, f64)> = (0..TABLE_COUNT).into_par_iter().map(|table| order_of(files, table)).collect();
    // Without the right order in the most important tables, nothing is useful.
    if files.is_empty() || [TYPE_REF, TYPE_DEF, FIELD, METHOD, MEMBER_REF].iter().any(|&table| found[table].1 < GOOD * found[table].2) {
        return None;
    }
    let mut order: Order = found.into_iter().map(|(order, ..)| order).collect();
    if are_implementations_swapped(files, &order) {
        order[METHOD_IMPL].iter_mut().for_each(|column| *column = [0, 2, 1][*column]);
    }
    Some(order)
}

/// The best order of the columns of a table, how well the values fit, and the largest number for this
fn order_of(files: &[File], table: usize) -> (Vec<usize>, f64, f64) {
    let count = columns(table).len();
    let files: Vec<&File> = files.iter().filter(|file| file.module.count(table) > 0).collect();
    if files.is_empty() || count < 2 {
        return ((0..count).collect(), 0.0, 0.0);
    }
    let weights: Vec<f64> = files.iter().map(|file| f64::from(file.module.count(table).min(400)).sqrt()).collect();
    // The place of a column only depends on which columns are in front of it, but not on their order. So the best order for
    // each set of columns is enough, starting with the empty one.
    let mut best: Vec<(f64, usize)> = vec![(0.0, NONE); 1 << count];
    let mut known = std::collections::HashMap::new();
    for set in 1..1usize << count {
        best[set] = (0..count)
            .filter(|column| set >> column & 1 != 0)
            .map(|column| {
                let before = set & !(1 << column);
                let fit: f64 = files
                    .iter()
                    .zip(&weights)
                    .enumerate()
                    .map(|(i, (file, weight))| {
                        let sizes = &file.module.tables[table].columns;
                        let offset: usize = (0..count).filter(|c| before >> c & 1 != 0).map(|c| sizes[c].1).sum();
                        let size = sizes[column].1;
                        weight
                            * *known
                                .entry((i, offset, column))
                                .or_insert_with(|| fit(file, table, column, &values(file, table, offset, size)))
                    })
                    .sum();
                // If two orders are equally good, the usual one is more likely.
                let is_usual = before.count_ones() as usize == column;
                (best[before].0 + fit + if is_usual { 1e-6 } else { 0.0 }, column)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .expect("a set has columns");
    }
    let mut set = (1 << count) - 1;
    let mut order = Vec::new();
    while set != 0 {
        order.push(best[set].1);
        set &= !(1 << best[set].1);
    }
    order.reverse();
    (order, best[(1 << count) - 1].0, weights.iter().sum::<f64>() * count as f64)
}

/// The values in a part of all rows
fn values(file: &File, table: usize, offset: usize, size: usize) -> Vec<u32> {
    let table = &file.module.tables[table];
    let rows = &file.module.data[table.start..table.start + table.row_size * table.count as usize];
    let value = |row: &[u8]| row[offset..offset + size].iter().rev().fold(0, |value, &byte| value << 8 | u32::from(byte));
    rows.chunks_exact(table.row_size).map(value).collect()
}

/// By which column a table is sorted, so that its rows can be found quickly
fn key(table: usize) -> Option<usize> {
    Some(match table {
        INTERFACE_IMPL | CUSTOM_ATTRIBUTE | 0x0d | EVENT_MAP | PROPERTY_MAP | METHOD_IMPL | NESTED_CLASS | GENERIC_CONSTRAINT => 0,
        CONSTANT | 0x0e | FIELD_LAYOUT | IMPL_MAP | FIELD_RVA => 1,
        0x0f | METHOD_SEMANTICS | GENERIC_PARAM => 2,
        _ => return None,
    })
}

/// How well values fit to a column. 1 means that all of them are possible, and a bit more is for something typical.
fn fit(file: &File, table: usize, column: usize, values: &[u32]) -> f64 {
    let module = &file.module;
    let count = values.len() as f64;
    let part = |is_right: &dyn Fn(u32) -> bool| values.iter().filter(|&&v| is_right(v)).count() as f64 / count;
    let zeros = part(&|v| v == 0);
    let is_optional = matches!(
        (table, column),
        (TYPE_REF | TYPE_DEF, 2)
            | (TYPE_DEF, 3)
            | (TYPE_REF, 0)
            | (PARAM, 2)
            | (CUSTOM_ATTRIBUTE, 2)
            | (ASSEMBLY, 6 | 8)
            | (ASSEMBLY_REF, 5 | 7 | 8)
            | (EXPORTED_TYPE | MANIFEST_RESOURCE, 3)
            | (MODULE, 3 | 4)
    );
    let values_fit = match columns(table)[column] {
        Column::Text => {
            let data = &module.data[module.streams.strings.clone()];
            let place = |v: u32| {
                let Some(&[before, first]) = (v as usize).checked_sub(1).and_then(|start| data.get(start..start + 2)) else { return 0.0 };
                // A text can also be the end of another one.
                let is_assembly = matches!((table, column), (ASSEMBLY, 7) | (ASSEMBLY_REF, 6));
                if first == 0 || (before != 0 && before < b' ') || (is_assembly && !first.is_ascii_alphanumeric()) {
                    0.0
                } else if before == 0 {
                    1.0
                } else {
                    0.7
                }
            };
            let sum: f64 = values.iter().map(|&v| if v == 0 { f64::from(u8::from(is_optional)) } else { place(v) }).sum();
            let different = values.iter().collect::<HashSet<_>>().len() as f64 / count;
            let typical = match (table, column) {
                // Only few assemblies are for one language.
                (ASSEMBLY, 8) | (ASSEMBLY_REF, 7) => zeros * 0.1,
                _ if is_optional => 0.0,
                _ => different * 0.2,
            };
            sum / count + typical
        }
        Column::Guid if is_optional => zeros,
        Column::Guid => part(&|v| (1..4).contains(&v)),
        Column::Blob => {
            let data = &module.data[module.streams.blobs.clone()];
            let is_right = |v: u32| {
                let mut reader = Reader::little(&data[(v as usize).min(data.len())..]);
                let size = compressed(&mut reader).unwrap_or(0);
                let kind = reader.u8().ok().filter(|_| size > 0);
                let is_kind = match (table, kind) {
                    (FIELD, Some(kind)) => kind == 6,
                    (METHOD, Some(kind)) => matches!(kind & 0xf, 0 | 5),
                    (MEMBER_REF, Some(kind)) => matches!(kind & 0xf, 0 | 5 | 6),
                    (PROPERTY, Some(kind)) => kind & 0xf == 8,
                    (METHOD_SPEC, Some(kind)) => kind == 0xa,
                    (CUSTOM_ATTRIBUTE, Some(kind)) => kind == 1,
                    // A short or a complete key, and a checksum
                    (ASSEMBLY_REF, _) => {
                        if column == 5 {
                            size == 8 || size >= 100
                        } else {
                            size >= 16
                        }
                    }
                    _ => true,
                };
                is_kind && file.blobs.contains(&v)
            };
            // Without this, a key could also be missing and its place be the one of a text.
            let keys = if (table, column) == (ASSEMBLY_REF, 5) { (1.0 - zeros) * 0.1 } else { 0.0 };
            part(&|v| if v == 0 { is_optional } else { is_right(v) }) + keys
        }
        Column::Row(other) if is_list(table, column) => {
            let end = module.count(other) + 1;
            let is_rising = values.is_sorted() && values.first() == Some(&1);
            // The last list ends near the end of the table, but the last types can have no members.
            let last = f64::from(values.last().copied().unwrap_or(0).min(end)) / f64::from(end);
            part(&|v| (1..=end).contains(&v)) * 0.4 + if is_rising { 0.4 + last * 0.2 } else { 0.0 }
        }
        Column::Row(other) => part(&|v| (1..=module.count(other)).contains(&v)),
        Column::Coded(coded) => part(&|v| {
            let token = decode(coded, v);
            if v == 0 { is_optional } else { token.table != NONE && (1..=module.count(token.table)).contains(&token.row) }
        }),
        Column::U16 | Column::U32 => match (table, column) {
            (METHOD, 0) => part(&|v| v == 0 || is_body(&module.data, v as usize)),
            (METHOD, 1) => part(&|v| v & !0x17ff == 0) * 0.8 + zeros * 0.2,
            (METHOD, 2) => part(&|v| (1..7).contains(&(v & 7))),
            (FIELD, 0) => part(&|v| (1..7).contains(&(v & 7)) && v & !0xb7f7 == 0),
            (TYPE_DEF, 0) => part(&|v| v & !0x11_7fff == 0),
            (PARAM, 0) => part(&|v| v & !0x3013 == 0) + zeros * 0.1,
            (PARAM, 1) | (GENERIC_PARAM, 0) => {
                let before = std::iter::once(&0).chain(values);
                let counted = values.iter().zip(before).filter(|&(&v, &before)| v <= 1 || v == before + 1).count();
                counted as f64 / count + if zeros < 1.0 { 0.1 } else { 0.0 }
            }
            (GENERIC_PARAM, 1) => part(&|v| v & !0x3f == 0) + zeros * 0.1,
            (CONSTANT, 0) => part(&|v| (2..=0xe).contains(&v) || v == 0x12),
            (EVENT, 0) => part(&|v| v & !0x600 == 0) + zeros * 0.1,
            (PROPERTY, 0) => part(&|v| v & !0x1600 == 0) + zeros * 0.1,
            (METHOD_SEMANTICS, 0) => part(&|v| v.is_power_of_two() && v <= 0x20),
            (0x0f, 0) => part(&|v| v == 0 || (v.is_power_of_two() && v <= 128)),
            (FIELD_RVA, 0) => part(&|v| v > 0 && (v as usize) < module.data.len()),
            (IMPL_MAP, 0) => part(&|v| v & 0x700 != 0 && v & !0x3777 == 0),
            (MODULE, 0) => zeros,
            (ASSEMBLY, 0) => part(&|v| v == 0 || v & !0xf == 0x8000),
            (ASSEMBLY, 5) | (ASSEMBLY_REF, 4) => part(&|v| v & !0xc1f1 == 0),
            // Most of these are versions.
            _ => 0.5 + part(&|v| v < 100) * 0.2,
        },
    };
    let is_sorted = || if table == NESTED_CLASS { values.is_sorted_by(|a, b| a < b) } else { values.is_sorted() };
    if key(table) == Some(column) { values_fit * 0.7 + if is_sorted() { 0.3 } else { 0.0 } } else { values_fit }
}

/// Whether a column says where the rows of another table begin which belong to a row
fn is_list(table: usize, column: usize) -> bool {
    matches!((table, column), (TYPE_DEF, 4 | 5) | (METHOD, 5) | (EVENT_MAP | PROPERTY_MAP, 1))
}

/// Whether the code of a method can start at a place in a file.
fn is_body(data: &[u8], place: usize) -> bool {
    let Some(&[first, second]) = data.get(place..).and_then(|rest| rest.first_chunk()) else { return false };
    match first & 3 {
        2 => first > 3,
        3 => second >> 4 == 3,
        _ => false,
    }
}

/// Both methods in this table can look the same. But the first one belongs to the type in the same row.
fn are_implementations_swapped(files: &[File], order: &Order) -> bool {
    let (mut right, mut wrong) = (0, 0);
    for file in files {
        let column = |table: usize, column: usize| {
            let sizes = &file.module.tables[table].columns;
            let offset = order[table].iter().take_while(|&&c| c != column).map(|&c| sizes[c].1).sum();
            values(file, table, offset, sizes[column].1)
        };
        if file.module.count(METHOD_IMPL) == 0 || file.module.count(TYPE_DEF) == 0 {
            continue;
        }
        let first_methods = column(TYPE_DEF, 5);
        let Column::Coded(coded) = columns(METHOD_IMPL)[1] else { continue };
        let is_own = |owner: u32, method: u32| {
            let token = decode(coded, method);
            token.table == METHOD && first_methods.partition_point(|&first| first <= token.row) == owner as usize
        };
        for ((owner, body), declaration) in column(METHOD_IMPL, 0).into_iter().zip(column(METHOD_IMPL, 1)).zip(column(METHOD_IMPL, 2)) {
            right += usize::from(is_own(owner, body));
            wrong += usize::from(is_own(owner, declaration));
        }
    }
    wrong > right
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::dotnet::DotNet;
    use crate::model::{Body, TypeDef};

    pub const EXAMPLE: &[u8] = include_bytes!("../tests/data/example.dll");
    const HEADER: usize = 64;

    /// Gives a file another header, and other places to the columns of its tables.
    fn shuffle(data: &[u8], mut number: usize) -> Bytes {
        let module = Module::read(Bytes::copy_from_slice(data)).unwrap();
        let mut result = [&[0; HEADER], data].concat();
        for (table, content) in module.tables.iter().enumerate() {
            let mut order: Vec<usize> = (0..content.columns.len()).collect();
            for i in (1..order.len()).rev() {
                number = number.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) % (1 << 32);
                order.swap(i, (number >> 16) % (i + 1));
            }
            for row in 0..content.count {
                let mut place = HEADER + content.start + row as usize * content.row_size;
                for &column in &order {
                    let mut value = module.cell(table, row + 1, column);
                    if matches!((table, column), (METHOD | FIELD_RVA, 0)) && value != 0 {
                        value = (module.offset(value).unwrap() + HEADER) as u32;
                    }
                    let size = content.columns[column].1;
                    result[place..place + size].copy_from_slice(&value.to_le_bytes()[..size]);
                    place += size;
                }
            }
        }
        // The old header is not used any more, and the new one says where the metadata starts.
        result[HEADER..HEADER + 0x200].fill(0);
        let root = result.windows(4).position(|w| w == b"BSJB").unwrap();
        result[..12].copy_from_slice(b"CODEPHPY\x01\0\0\0");
        result[20..24].copy_from_slice(&(root as u32).to_le_bytes());
        result[root..root + 4].copy_from_slice(b"\x01\0\x0C\0");
        result.into()
    }

    /// All types, with places of code as in the original file
    fn types(module: Module, moved: usize) -> Vec<TypeDef> {
        let mut types = DotNet::new(vec![module]).to_code().types;
        for method in types.iter_mut().flat_map(|t| &mut t.methods) {
            if let Body::Managed(place) = &mut method.body {
                *place -= moved as u32;
            }
        }
        types
    }

    #[test]
    fn the_order_of_columns_is_found() {
        let expected = format!("{:#?}", types(Module::read(Bytes::from_static(EXAMPLE)).unwrap(), 0));
        assert!(!is_shuffled(&Bytes::from_static(EXAMPLE)));
        for number in 0..200 {
            let data = shuffle(EXAMPLE, number);
            assert!(Module::read(data.clone()).is_err() && is_shuffled(&data));
            let module = read(&[data]).pop().expect("the file can be read");
            assert_eq!(module.name, "example");
            let found = format!("{:#?}", types(module, HEADER));
            let difference = expected.lines().zip(found.lines()).find(|(a, b)| a != b);
            assert!(expected == found, "{number}: {difference:?}");
        }
    }

    #[test]
    fn other_files_are_not_read() {
        let mut damaged = shuffle(EXAMPLE, 1).to_vec();
        let strings = damaged.windows(9).position(|w| w == b"#Strings\0").unwrap();
        damaged[strings - 5] ^= 0x40;
        for data in [Vec::new(), b"#Strings\0".to_vec(), damaged] {
            assert!(!is_shuffled(&data.clone().into()) && read(&[data.into()]).is_empty());
        }
    }
}
