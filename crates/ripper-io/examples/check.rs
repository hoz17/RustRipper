//! Reads all objects of a bundle or serialized file and reports which ones do not match their types.

use std::collections::BTreeMap;

use ripper_io::bundle::{ArchiveKind, read_archive};
use ripper_io::files::map_file;
use ripper_io::serialized::SerializedFile;
use ripper_io::tpk::TypeDatabase;
use ripper_io::{Result, Value};

fn main() -> Result<()> {
    let path = std::env::args().nth(1).expect("the path of a file");
    let data = map_file(path.as_ref())?;
    let start = std::time::Instant::now();
    let entries = match ArchiveKind::detect(&data) {
        Some(kind) => read_archive(kind, &data)?.into_iter().map(|e| (e.path, e.data)).collect(),
        None => vec![(path, data)],
    };
    println!("{} files in {:?}", entries.len(), start.elapsed());
    let mut classes: BTreeMap<i32, (usize, usize, usize, String)> = BTreeMap::new();
    for (path, data) in entries {
        if !SerializedFile::is_serialized_file(&data) {
            println!("{path}: {} bytes", data.len());
            continue;
        }
        let file = SerializedFile::read(data)?;
        println!(
            "{path}: format {}, {}, platform {}, {} types, {} objects, {} externals, type trees: {}",
            file.format,
            file.version,
            file.platform,
            file.types.len(),
            file.objects.len(),
            file.externals.len(),
            file.has_type_trees
        );
        for object in &file.objects {
            let entry = classes.entry(object.class_id).or_default();
            entry.0 += 1;
            let Some(tree) = file.type_tree(object, file.version) else {
                entry.3 = "no type".into();
                continue;
            };
            match Value::read_asset(&file.object_data(object)?, &tree, file.big_endian) {
                Ok((_, 0)) => entry.1 += 1,
                Ok((_, rest)) => {
                    entry.2 += 1;
                    entry.3 = format!("{rest} of {} bytes left", object.size);
                }
                Err(error) => entry.3 = error.to_string(),
            }
        }
    }
    for (id, (count, complete, partial, message)) in classes {
        let name = TypeDatabase::get().class(id, ripper_io::UnityVersion::new(6000, 3, 16)).map_or("?".into(), |c| c.name.clone());
        println!("{id:>10} {name:<28} {count:>6} complete {complete:>6} with rest {partial:>6}  {message}");
    }
    println!("{:?}", start.elapsed());
    Ok(())
}
