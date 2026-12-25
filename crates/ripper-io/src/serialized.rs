//! Serialized files: `globalgamemanagers`, `level0`, `sharedassets0.assets`, the content of asset bundles and so on.

use std::collections::HashMap;
use std::sync::Arc;

use bytes::Bytes;

use crate::tpk::TypeDatabase;
use crate::types::{FlatNode, TypeNode, build_tree};
use crate::{Error, Reader, Result, UnityVersion, bail};

/// A hash of 128 bits, which identifies the script or the fields of a type.
pub type Hash128 = [u8; 16];

const MONO_BEHAVIOUR: i32 = 114;

/// A type of the objects in a file.
#[derive(Clone, Debug, Default)]
pub struct SerializedType {
    pub class_id: i32,
    pub is_stripped: bool,
    /// The number of the script in [`SerializedFile::scripts`], negative if the type has none.
    pub script_index: i16,
    pub script_id: Hash128,
    pub hash: Hash128,
    pub tree: Option<Arc<TypeNode>>,
    /// The class, namespace and assembly of types which are only used by managed references.
    pub reference: Option<(String, String, String)>,
    /// A type tree in the new format, in which parts can be shared between types.
    subtrees: Option<Subtrees>,
}

#[derive(Clone, Debug)]
struct Subtrees {
    nodes: Vec<(FlatNode, u64)>,
    hashes: Vec<Hash128>,
}

/// Where an object is in a serialized file, and which type it has.
#[derive(Clone, Debug)]
pub struct ObjectInfo {
    pub path_id: i64,
    pub class_id: i32,
    /// The number of the type in [`SerializedFile::types`]. Old files do not have a type for every object.
    pub type_index: Option<usize>,
    pub script_index: i16,
    pub is_stripped: bool,
    pub start: usize,
    pub size: usize,
}

/// A reference to an object of a file by the number of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectIdentifier {
    pub file: i32,
    pub path_id: i64,
}

/// Another file to which this file refers.
#[derive(Clone, Debug)]
pub struct ExternalFile {
    pub guid: [u8; 16],
    pub kind: i32,
    /// The path as it is in the file.
    pub original_path: String,
    /// The name with which the file is found.
    pub name: String,
}

/// A file with objects. The objects are only read when they are needed.
#[derive(Clone, Debug)]
pub struct SerializedFile {
    pub format: u32,
    pub version: UnityVersion,
    pub platform: u32,
    pub big_endian: bool,
    pub has_type_trees: bool,
    pub types: Vec<SerializedType>,
    pub objects: Vec<ObjectInfo>,
    pub scripts: Vec<ObjectIdentifier>,
    pub externals: Vec<ExternalFile>,
    pub reference_types: Vec<SerializedType>,
    data: Bytes,
}

struct Header {
    metadata_size: u64,
    file_size: u64,
    format: u32,
    data_offset: u64,
    big_endian: bool,
}

const LATEST_FORMAT: u32 = 29;

impl Header {
    fn read(reader: &mut Reader) -> Result<Self> {
        let mut metadata_size = reader.u32()?.into();
        let mut file_size = reader.u32()?.into();
        let format = reader.u32()?;
        let mut data_offset = reader.u32()?.into();
        let mut big_endian = false;
        if format >= 23 {
            metadata_size = reader.u64()?;
            file_size = reader.u64()?;
            data_offset = reader.u64()?;
            big_endian = reader.bool()?;
            reader.bytes(7)?;
        } else if format >= 9 {
            big_endian = reader.bool()?;
            reader.bytes(3)?;
            if format >= 22 {
                metadata_size = reader.u32()?.into();
                file_size = reader.u64()?;
                data_offset = reader.u64()?;
                reader.i64()?;
            }
        }
        Ok(Self { metadata_size, file_size, format, data_offset, big_endian })
    }

    fn is_valid(&self, length: usize) -> bool {
        (2..=LATEST_FORMAT).contains(&self.format)
            && self.format != 4
            && self.metadata_size >= 13
            && self.file_size == length as u64
            && self.data_offset <= length as u64
    }
}

impl SerializedFile {
    /// Whether the data looks like a serialized file.
    pub fn is_serialized_file(data: &[u8]) -> bool {
        Header::read(&mut Reader::big(data)).is_ok_and(|header| header.is_valid(data.len()))
    }

    pub fn read(data: Bytes) -> Result<Self> {
        let mut reader = Reader::big(&data);
        let header = Header::read(&mut reader)?;
        if !header.is_valid(data.len()) {
            bail!("not a serialized file");
        }
        let format = header.format;
        let mut big_endian = header.big_endian;
        if format < 9 {
            // The metadata is at the end of the file.
            reader.seek(usize::try_from(header.file_size - header.metadata_size.min(header.file_size)).unwrap_or(usize::MAX))?;
            big_endian = reader.bool()?;
        }
        reader.big_endian = big_endian;

        let version = if format >= 7 { reader.string_zero()?.parse().unwrap_or_default() } else { UnityVersion::new(2, 6, 0) };
        let platform = if format >= 8 { reader.u32()? } else { 0 };
        let has_type_trees = format < 13 || reader.bool()?;
        let context = Context { format, version, has_type_trees };

        let mut types = context.read_types(&mut reader, false)?;
        let long_ids = format >= 14 || format >= 7 && reader.i32()? != 0;
        let objects = context.read_objects(&mut reader, long_ids, header.data_offset, &types)?;
        let mut scripts = Vec::new();
        if format >= 11 {
            for _ in 0..reader.count(8)? {
                let file = reader.i32()?;
                scripts.push(ObjectIdentifier { file, path_id: context.read_id(&mut reader, format >= 14)? });
            }
        }
        let mut externals = Vec::new();
        for _ in 0..reader.count(1)? {
            externals.push(context.read_external(&mut reader)?);
        }
        let mut reference_types = if format >= 20 { context.read_types(&mut reader, true)? } else { Vec::new() };
        if format >= 26 {
            let mut shared = HashMap::new();
            for _ in 0..reader.count(20)? {
                let (hash, tree) = context.read_blob(&mut reader)?;
                shared.insert(hash, tree);
            }
            for kind in types.iter_mut().chain(&mut reference_types) {
                kind.resolve_subtrees(&shared)?;
            }
        }
        Ok(Self {
            format,
            version,
            platform,
            big_endian,
            has_type_trees,
            types,
            objects,
            scripts,
            externals,
            reference_types,
            data: data.clone(),
        })
    }

    /// The data of an object.
    pub fn object_data(&self, object: &ObjectInfo) -> Result<Bytes> {
        let end = object.start.checked_add(object.size).filter(|&end| end <= self.data.len());
        match end {
            Some(end) => Ok(self.data.slice(object.start..end)),
            None => Err(Error::new(format!("the data of object {} is outside of the file", object.path_id))),
        }
    }

    /// The type of an object, which has the type tree if the file contains one.
    pub fn object_type(&self, object: &ObjectInfo) -> Option<&SerializedType> {
        self.types.get(object.type_index?)
    }

    /// The fields of an object, from the file or from the database. The version can be given if it was removed from the file.
    pub fn type_tree(&self, object: &ObjectInfo, version: UnityVersion) -> Option<Arc<TypeNode>> {
        self.object_type(object)
            .and_then(|t| t.tree.clone())
            .or_else(|| TypeDatabase::get().release_type(object.class_id, if self.version.is_stripped() { version } else { self.version }))
    }
}

impl SerializedType {
    fn resolve_subtrees(&mut self, shared: &HashMap<Hash128, Subtrees>) -> Result<()> {
        fn expand(
            tree: &Subtrees,
            start: usize,
            level: u8,
            depth: usize,
            shared: &HashMap<Hash128, Subtrees>,
            result: &mut Vec<FlatNode>,
        ) -> Result<()> {
            if depth > 32 {
                bail!("a type tree contains itself");
            }
            for (node, reference) in &tree.nodes[start.min(tree.nodes.len())..] {
                let mut node = node.clone();
                node.level = node.level.saturating_add(level);
                let (flags, node_level) = (node.flags, node.level);
                result.push(node);
                if flags & 0x20 != 0 {
                    let subtree =
                        usize::try_from(*reference).ok().and_then(|index| tree.hashes.get(index)).and_then(|hash| shared.get(hash));
                    let Some(subtree) = subtree else { bail!("a shared part of a type tree is missing") };
                    expand(subtree, 1, node_level, depth + 1, shared, result)?;
                }
            }
            Ok(())
        }
        if let Some(tree) = self.subtrees.take() {
            let mut nodes = Vec::new();
            expand(&tree, 0, 0, 0, shared, &mut nodes)?;
            self.tree = build_tree(&nodes);
        }
        Ok(())
    }
}

struct Context {
    format: u32,
    version: UnityVersion,
    has_type_trees: bool,
}

impl Context {
    fn read_types(&self, reader: &mut Reader, is_reference: bool) -> Result<Vec<SerializedType>> {
        (0..reader.count(4)?).map(|_| self.read_type(reader, is_reference)).collect()
    }

    fn read_type(&self, reader: &mut Reader, is_reference: bool) -> Result<SerializedType> {
        let mut result = SerializedType { class_id: reader.i32()?, script_index: -1, ..Default::default() };
        if self.format >= 16 {
            result.is_stripped = reader.bool()?;
        }
        if self.format >= 17 {
            result.script_index = reader.i16()?;
        }
        if self.format >= 13 {
            let ignores_script_index =
                !is_reference && !self.version.is_stripped() && self.version < UnityVersion { number: 1, ..UnityVersion::first(2018, 3) };
            let is_script = if self.format < 16 { result.class_id < 0 } else { result.class_id == -1 } || result.class_id == MONO_BEHAVIOUR;
            if is_script || !ignores_script_index && result.script_index >= 0 {
                result.script_id = reader.array()?;
            }
            result.hash = reader.array()?;
        }
        if self.has_type_trees {
            if self.format >= 23 {
                let (_, tree) = self.read_blob(reader)?;
                if tree.hashes.is_empty() {
                    result.tree = build_tree(&tree.nodes.into_iter().map(|(node, _)| node).collect::<Vec<_>>());
                } else {
                    result.subtrees = Some(tree);
                }
            } else if self.format == 10 || self.format >= 12 {
                result.tree = build_tree(&self.read_nodes(reader)?.into_iter().map(|(node, _)| node).collect::<Vec<_>>());
            } else {
                let mut nodes = Vec::new();
                self.read_old_node(reader, 0, &mut nodes)?;
                result.tree = build_tree(&nodes);
            }
            if self.format >= 21 {
                if is_reference {
                    result.reference = Some((reader.string_zero()?, reader.string_zero()?, reader.string_zero()?));
                } else {
                    let count = reader.count(4)?;
                    reader.bytes(count * 4)?;
                }
            }
        }
        Ok(result)
    }

    /// Since Unity 6000.5, type trees are blocks which are identified by a hash and can also be in other files.
    fn read_blob(&self, reader: &mut Reader) -> Result<(Hash128, Subtrees)> {
        let hash = reader.array()?;
        let size = reader.u32()? as usize;
        let mut tree = Subtrees { nodes: Vec::new(), hashes: Vec::new() };
        if size == 0 {
            return Ok((hash, tree));
        }
        let end = reader.position() + size;
        if reader.u32()? != 0x7474686D {
            bail!("invalid type tree");
        }
        let blob_version = reader.u32()?;
        tree.nodes = self.read_nodes(reader)?;
        if blob_version >= 33 {
            tree.hashes = (0..reader.count(16)?).map(|_| reader.array()).collect::<Result<_>>()?;
        }
        if reader.position() != end {
            bail!("a type tree has {size} bytes, but it ends at another place");
        }
        Ok((hash, tree))
    }

    fn read_nodes(&self, reader: &mut Reader) -> Result<Vec<(FlatNode, u64)>> {
        let node_size = if self.format >= 19 { 32 } else { 24 };
        let count = reader.count(node_size)?;
        let strings_size = reader.i32()? as usize;
        let mut nodes = reader.clone();
        reader.bytes(count * node_size)?;
        let strings = reader.bytes(strings_size)?;
        let mut names: HashMap<u32, Arc<str>> = HashMap::new();
        let mut string = |offset: u32| -> Result<Arc<str>> {
            if let Some(name) = names.get(&offset) {
                return Ok(name.clone());
            }
            let name: Arc<str> = if offset & 0x8000_0000 != 0 {
                TypeDatabase::get()
                    .common_string(offset & 0x7FFF_FFFF)
                    .ok_or_else(|| Error::new(format!("unknown type name {offset:x}")))?
            } else {
                let mut text = Reader::little(strings);
                text.seek(offset as usize)?;
                text.string_zero()?.into()
            };
            names.insert(offset, name.clone());
            Ok(name)
        };
        (0..count)
            .map(|_| {
                let version = nodes.u16()?.into();
                let level = nodes.u8()?;
                let flags = nodes.u8()?;
                let type_name = string(nodes.u32()?)?;
                let name = string(nodes.u32()?)?;
                let byte_size = nodes.i32()?;
                nodes.i32()?; // index
                let meta = nodes.u32()?;
                let reference = if self.format >= 19 { nodes.u64()? } else { 0 };
                Ok((FlatNode { level, type_name, name, byte_size, version, flags, meta }, reference))
            })
            .collect()
    }

    fn read_old_node(&self, reader: &mut Reader, level: u8, nodes: &mut Vec<FlatNode>) -> Result<()> {
        if level > 100 {
            bail!("a type tree is too deep");
        }
        let type_name = reader.string_zero()?.into();
        let name = reader.string_zero()?.into();
        let byte_size = reader.i32()?;
        reader.i32()?; // index
        let flags = reader.i32()? as u8;
        let version = reader.i32()?;
        let meta = reader.u32()?;
        nodes.push(FlatNode { level, type_name, name, byte_size, version, flags, meta });
        for _ in 0..reader.count(30)? {
            self.read_old_node(reader, level + 1, nodes)?;
        }
        Ok(())
    }

    fn read_id(&self, reader: &mut Reader, is_long: bool) -> Result<i64> {
        if self.format >= 14 {
            reader.align(4)?;
        }
        if is_long { reader.i64() } else { Ok(reader.i32()?.into()) }
    }

    fn read_objects(&self, reader: &mut Reader, long_ids: bool, data_offset: u64, types: &[SerializedType]) -> Result<Vec<ObjectInfo>> {
        let mut objects = Vec::new();
        for _ in 0..reader.count(12)? {
            let path_id = self.read_id(reader, long_ids)?;
            let offset = if self.format >= 22 { reader.u64()? } else { reader.u32()?.into() };
            let size = reader.u32()? as usize;
            let type_id = reader.i32()?;
            let mut object =
                ObjectInfo { path_id, class_id: type_id, type_index: None, script_index: -1, is_stripped: false, start: 0, size };
            object.start = usize::try_from(data_offset.saturating_add(offset)).unwrap_or(usize::MAX);
            if self.format >= 17 {
                let index = usize::try_from(type_id).ok().filter(|&index| index < types.len());
                let Some(index) = index else { bail!("object {path_id} has an invalid type") };
                object.type_index = Some(index);
                object.class_id = types[index].class_id;
                object.script_index = types[index].script_index;
                object.is_stripped = types[index].is_stripped;
            } else {
                if self.format < 16 {
                    object.class_id = reader.i16()?.into();
                }
                // Before version 11, the number says whether the object was destroyed.
                let script_index = reader.i16()?;
                if self.format >= 11 {
                    object.script_index = script_index;
                }
                let stripped = if self.format >= 15 { Some(reader.bool()?) } else { None };
                object.is_stripped = stripped.unwrap_or_default();
                object.type_index = types.iter().position(|t| t.class_id == type_id && stripped.is_none_or(|s| s == t.is_stripped));
            }
            objects.push(object);
        }
        Ok(objects)
    }

    fn read_external(&self, reader: &mut Reader) -> Result<ExternalFile> {
        if self.format >= 6 {
            reader.string_zero()?;
        }
        let (mut guid, mut kind) = ([0; 16], 0);
        if self.format >= 5 {
            guid = reader.array()?;
            kind = reader.i32()?;
        }
        let original_path = reader.string_zero()?;
        Ok(ExternalFile { guid, kind, name: fix_file_name(&original_path), original_path })
    }
}

/// The name by which files refer to each other: without folders which only exist in the editor or in bundles, and in lower case.
pub fn fix_file_name(path: &str) -> String {
    let name = path.to_lowercase();
    let name = name.strip_prefix("library/").or_else(|| name.strip_prefix("resources/")).unwrap_or(&name);
    let name = if name.starts_with("archive:/") { name.rsplit('/').next().unwrap_or(name) } else { name };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_files_are_unified() {
        assert_eq!(fix_file_name("Library/unity default resources"), "unity default resources");
        assert_eq!(fix_file_name("archive:/CAB-0123/CAB-0123.resS"), "cab-0123.ress");
        assert_eq!(fix_file_name("sharedassets0.assets"), "sharedassets0.assets");
    }

    #[test]
    fn other_data_is_not_a_serialized_file() {
        assert!(!SerializedFile::is_serialized_file(b"UnityFS\0 and more data which is long enough for a header"));
        assert!(!SerializedFile::is_serialized_file(&[]));
    }
}
