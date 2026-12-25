//! The fields of all classes in all versions of Unity, for files which do not describe their types.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, OnceLock};

use crate::types::TypeNode;
use crate::{Error, Reader, Result, UnityVersion, bail};

static DATABASE: LazyLock<TypeDatabase> =
    LazyLock::new(|| TypeDatabase::read(include_bytes!("../data/type_tree.tpk")).expect("the included database is valid"));

/// The types of a class since a version.
#[derive(Clone, Debug)]
pub struct ClassTypes {
    pub name: Arc<str>,
    pub base: Arc<str>,
    pub is_abstract: bool,
    editor: Option<u16>,
    release: Option<u16>,
}

struct PackedNode {
    type_name: u16,
    name: u16,
    byte_size: i32,
    version: i16,
    flags: u8,
    meta: u32,
    children: Vec<u16>,
}

/// The type trees of all classes in all versions of Unity. They are put together when they are needed.
pub struct TypeDatabase {
    versions: Vec<UnityVersion>,
    classes: HashMap<i32, Vec<(UnityVersion, Option<ClassTypes>)>>,
    common_strings: HashMap<u32, Arc<str>>,
    nodes: Vec<PackedNode>,
    strings: Vec<Arc<str>>,
    built: Vec<OnceLock<Arc<TypeNode>>>,
}

impl TypeDatabase {
    /// The database which is included in the program.
    pub fn get() -> &'static TypeDatabase {
        &DATABASE
    }

    fn read(file: &[u8]) -> Result<Self> {
        let mut header = Reader::little(file);
        if header.bytes(4)? != b"TPK*" || header.u8()? != 2 {
            bail!("not a type database");
        }
        let compression = header.u8()?;
        let data_type = header.u8()?;
        if compression != 3 || data_type != 0 {
            bail!("unsupported type database");
        }
        header.bytes(5)?;
        let compressed_size = header.u32()? as usize;
        let size = header.u32()? as usize;
        let mut data = Vec::with_capacity(size);
        brotli::BrotliDecompress(&mut header.bytes(compressed_size)?, &mut data)?;

        let mut reader = Reader::little(&data);
        reader.i64()?; // creation time
        let version = |reader: &mut Reader| Ok::<_, Error>(UnityVersion::from_bits(reader.u64()?));
        let versions = (0..reader.count(8)?).map(|_| version(&mut reader)).collect::<Result<_>>()?;

        // The strings follow at the end, so names are kept as numbers first.
        let mut packed_classes = Vec::new();
        for _ in 0..reader.count(8)? {
            let id = reader.i32()?;
            let mut types = Vec::new();
            for _ in 0..reader.count(9)? {
                let since = version(&mut reader)?;
                let class = if reader.bool()? {
                    let name = reader.u16()?;
                    let base = reader.u16()?;
                    let flags = reader.u8()?;
                    let editor = if flags & 0x40 != 0 { Some(reader.u16()?) } else { None };
                    let release = if flags & 0x80 != 0 { Some(reader.u16()?) } else { None };
                    Some((name, base, flags, editor, release))
                } else {
                    None
                };
                types.push((since, class));
            }
            packed_classes.push((id, types));
        }
        let mut packed_strings = HashMap::new();
        for _ in 0..reader.count(12)? {
            version(&mut reader)?;
            for _ in 0..reader.count(4)? {
                packed_strings.insert(u32::from(reader.u16()?), reader.u16()?);
            }
        }
        let mut nodes = Vec::new();
        for _ in 0..reader.count(17)? {
            nodes.push(PackedNode {
                type_name: reader.u16()?,
                name: reader.u16()?,
                byte_size: reader.i32()?,
                version: reader.i16()?,
                flags: reader.u8()?,
                meta: reader.u32()?,
                children: (0..reader.u16()?).map(|_| reader.u16()).collect::<Result<_>>()?,
            });
        }
        let strings: Vec<Arc<str>> = (0..reader.count(1)?).map(|_| reader.string_net().map(Into::into)).collect::<Result<_>>()?;
        let string = |index: u16| strings.get(usize::from(index)).cloned().ok_or_else(|| Error::new("invalid string index"));

        let mut classes = HashMap::new();
        for (id, types) in packed_classes {
            let mut list = Vec::with_capacity(types.len());
            for (since, class) in types {
                let class = match class {
                    Some((name, base, flags, editor, release)) => {
                        Some(ClassTypes { name: string(name)?, base: string(base)?, is_abstract: flags & 1 != 0, editor, release })
                    }
                    None => None,
                };
                list.push((since, class));
            }
            classes.insert(id, list);
        }
        let common_strings = packed_strings.into_iter().map(|(offset, index)| Ok((offset, string(index)?))).collect::<Result<_>>()?;
        let built = nodes.iter().map(|_| OnceLock::new()).collect();
        Ok(Self { versions, classes, common_strings, nodes, strings, built })
    }

    /// All versions in the database, from the oldest to the newest.
    pub fn versions(&self) -> &[UnityVersion] {
        &self.versions
    }

    /// The numbers of all classes in the database.
    pub fn class_ids(&self) -> impl Iterator<Item = i32> {
        self.classes.keys().copied()
    }

    /// The class with an id in a version of Unity.
    pub fn class(&self, id: i32, version: UnityVersion) -> Option<&ClassTypes> {
        let types = self.classes.get(&id)?;
        let next = types.partition_point(|(since, _)| *since <= version);
        // Older versions than those of the database have at least similar classes.
        types.get(next.saturating_sub(1))?.1.as_ref()
    }

    /// The fields of a class in the files of a game.
    pub fn release_type(&self, id: i32, version: UnityVersion) -> Option<Arc<TypeNode>> {
        self.class(id, version)?.release.map(|index| self.build(index))
    }

    /// The fields of a class in the files of the editor.
    pub fn editor_type(&self, id: i32, version: UnityVersion) -> Option<Arc<TypeNode>> {
        self.class(id, version)?.editor.map(|index| self.build(index))
    }

    /// A name which serialized files only refer to.
    pub fn common_string(&self, offset: u32) -> Option<Arc<str>> {
        self.common_strings.get(&offset).cloned()
    }

    fn build(&self, index: u16) -> Arc<TypeNode> {
        let index = usize::from(index);
        // The nodes of a tree are never their own children, so this does not wait for itself.
        self.built[index]
            .get_or_init(|| {
                let node = &self.nodes[index];
                let string = |index: u16| self.strings[usize::from(index)].clone();
                let children = node.children.iter().map(|&child| self.build(child)).collect();
                let mut result = TypeNode::new(string(node.type_name), string(node.name), node.meta, children);
                result.byte_size = node.byte_size;
                result.version = node.version.into();
                result.flags = node.flags;
                Arc::new(result)
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_has_the_types_of_all_versions() {
        let database = TypeDatabase::get();
        assert!(database.versions().len() > 100);
        assert!(database.versions().is_sorted());
        for version in [UnityVersion::new(4, 7, 2), UnityVersion::new(2019, 4, 1), UnityVersion::new(6000, 3, 16)] {
            let class = database.class(28, version).unwrap();
            assert_eq!(&*class.name, "Texture2D");
            let fields = database.release_type(28, version).unwrap();
            assert!(fields.child("m_Width").is_some(), "{version}");
        }
    }

    #[test]
    fn all_types_can_be_built() {
        let database = TypeDatabase::get();
        for index in 0..database.nodes.len() {
            database.build(index as u16);
        }
        assert_eq!(database.common_string(0).as_deref(), Some("AABB"));
    }
}
