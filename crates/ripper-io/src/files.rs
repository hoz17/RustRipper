//! The files of a game, which can be in folders, archives such as APK files, or memory.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use memmap2::Mmap;

use crate::{Error, Result};

/// How many bytes of files can be open at once. Programs with 32 bits have at most 4 GB of addresses for everything.
const MAX_MAPPED: Option<u64> = if cfg!(target_pointer_width = "32") { Some(2_600_000_000) } else { None };
static MAPPED: AtomicU64 = AtomicU64::new(0);
const TOO_LARGE: &str = "the game is too large for this 32-bit program, use the 64-bit version";

/// Fails if a program with 32 bits cannot open all these files together. Without this check, it would open a part of a
/// game and run out of memory later.
pub fn check_size<'a>(files: impl IntoIterator<Item = &'a GameFile>) -> Result<()> {
    let Some(max) = MAX_MAPPED else {
        return Ok(());
    };
    let new = files.into_iter().map(|file| match file.source {
        Source::Disk(_) => file.size,
        // The archive itself is open and counted already.
        Source::Zip { size, is_compressed, .. } => u64::from(is_compressed) * size as u64,
    });
    if MAPPED.load(Ordering::Relaxed) + new.sum::<u64>() > max { Err(Error::new(TOO_LARGE)) } else { Ok(()) }
}

/// An open file, which is counted until it is closed
struct Map(Mmap);

impl AsRef<[u8]> for Map {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        MAPPED.fetch_sub(self.0.len() as u64, Ordering::Relaxed);
    }
}

/// Opens a file without reading all of it.
pub fn map_file(path: &Path) -> Result<Bytes> {
    let open = || -> std::io::Result<Bytes> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        if size == 0 {
            return Ok(Bytes::new());
        }
        if MAX_MAPPED.is_some_and(|max| MAPPED.load(Ordering::Relaxed) + size > max) {
            return Err(std::io::Error::other(TOO_LARGE));
        }
        // SAFETY: the data is only read. If another program shortens the file meanwhile, the access fails, which is accepted for game files.
        let map = unsafe { Mmap::map(&file)? };
        MAPPED.fetch_add(map.len() as u64, Ordering::Relaxed);
        Ok(Bytes::from_owner(Map(map)))
    };
    open().map_err(|e| Error::from(e).within(path.display()))
}

#[derive(Clone)]
enum Source {
    Disk(PathBuf),
    /// The offset of the compressed data and its size.
    Zip {
        archive: Bytes,
        start: usize,
        compressed_size: usize,
        size: usize,
        is_compressed: bool,
    },
}

/// A file which is only loaded if it is needed.
#[derive(Clone)]
pub struct GameFile {
    /// The path relative to the folder or archive, with `/` between the names.
    pub path: String,
    pub size: u64,
    source: Source,
}

impl GameFile {
    /// The name without the folders.
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The whole content. Files in archives are decompressed.
    pub fn load(&self) -> Result<Bytes> {
        match &self.source {
            Source::Disk(path) => map_file(path),
            Source::Zip { archive, start, compressed_size, size, is_compressed } => {
                let data = archive.slice(*start..start + compressed_size);
                if !is_compressed {
                    return Ok(data);
                }
                let mut result = Vec::with_capacity(*size);
                std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(&data[..]), &mut result)
                    .map_err(|e| Error::from(e).within(&self.path))?;
                Ok(result.into())
            }
        }
    }

    /// The path of the file, if it is not in an archive.
    pub fn disk_path(&self) -> Option<&Path> {
        match &self.source {
            Source::Disk(path) => Some(path),
            Source::Zip { .. } => None,
        }
    }
}

/// All files of a folder and its subfolders.
pub fn list_folder(root: &Path) -> Result<Vec<GameFile>> {
    fn list(folder: &Path, prefix: &str, files: &mut Vec<GameFile>) -> std::io::Result<()> {
        let mut entries = std::fs::read_dir(folder)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                list(&entry.path(), &format!("{path}/"), files)?;
            } else if metadata.is_file() {
                files.push(GameFile { path, size: metadata.len(), source: Source::Disk(entry.path()) });
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    list(root, "", &mut files).map_err(|e| Error::from(e).within(root.display()))?;
    Ok(files)
}

/// A single file.
pub fn single_file(path: &Path) -> Result<GameFile> {
    let size = std::fs::metadata(path).map_err(|e| Error::from(e).within(path.display()))?.len();
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Ok(GameFile { path: name, size, source: Source::Disk(path.to_owned()) })
}

/// Whether data starts like a ZIP archive, which APK, XAPK, OBB and IPA files are.
pub fn is_zip(data: &[u8]) -> bool {
    data.starts_with(b"PK\x03\x04")
}

/// The files of a ZIP archive, such as an APK, XAPK, OBB or IPA file.
pub fn list_zip(archive: &Bytes) -> Result<Vec<GameFile>> {
    let error = |e: zip::result::ZipError| Error::new(format!("ZIP: {e}"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive.clone())).map_err(error)?;
    let mut files = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let entry = zip.by_index_raw(index).map_err(error)?;
        if entry.is_dir() || entry.encrypted() {
            continue;
        }
        let is_compressed = match entry.compression() {
            zip::CompressionMethod::Stored => false,
            zip::CompressionMethod::Deflated => true,
            _ => continue,
        };
        let Some(start) = entry.data_start() else {
            continue;
        };
        let (start, compressed_size) = (start as usize, entry.compressed_size() as usize);
        if start.saturating_add(compressed_size) > archive.len() {
            continue;
        }
        let path = entry.name().map_err(error)?.replace('\\', "/");
        let size = entry.size();
        files.push(GameFile {
            path,
            size,
            source: Source::Zip { archive: archive.clone(), start, compressed_size, size: size as usize, is_compressed },
        });
    }
    Ok(files)
}

/// Unity splits large files of Android games into parts with names like `data.unity3d.split0`.
/// Returns the files with the parts replaced by one entry for each complete file.
pub fn group_split_files(files: Vec<GameFile>) -> Vec<(String, Vec<GameFile>)> {
    let mut result: Vec<(String, Vec<GameFile>)> = Vec::new();
    let mut groups: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for file in files {
        let whole = file
            .path
            .rfind(".split")
            .filter(|&i| file.path.len() > i + 6 && file.path[i + 6..].bytes().all(|b| b.is_ascii_digit()))
            .map(|i| file.path[..i].to_owned());
        match whole {
            Some(name) => match groups.get(&name) {
                Some(&index) => result[index].1.push(file),
                None => {
                    groups.insert(name.clone(), result.len());
                    result.push((name, vec![file]));
                }
            },
            None => result.push((file.path.clone(), vec![file])),
        }
    }
    for (_, parts) in &mut result {
        parts.sort_by_key(|p| p.path.rsplit_once(".split").and_then(|(_, n)| n.parse::<u32>().ok()));
    }
    result
}

/// Loads a file which can consist of several parts.
pub fn load_parts(parts: &[GameFile]) -> Result<Bytes> {
    if let [file] = parts {
        return file.load();
    }
    let mut result = Vec::with_capacity(parts.iter().map(|p| p.size as usize).sum());
    for part in parts {
        result.extend_from_slice(&part.load()?);
    }
    Ok(result.into())
}

/// Shares the list of files between threads.
pub type FileList = Arc<Vec<GameFile>>;

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> GameFile {
        GameFile { path: path.into(), size: 0, source: Source::Disk(path.into()) }
    }

    #[test]
    fn large_games_need_64_bits() {
        let part = GameFile { size: 1_000_000_000, ..file("a") };
        let is_small = cfg!(target_pointer_width = "32");
        assert!(check_size([&part, &part]).is_ok());
        assert_eq!(check_size([&part, &part, &part]).is_err(), is_small);
    }

    #[test]
    fn parts_are_sorted_by_number() {
        let files = ["a.split10", "a.split2", "b", "a.split1", "c.splitter"].map(file).into();
        let groups = group_split_files(files);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].0, "a");
        assert_eq!(groups[0].1.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(), ["a.split1", "a.split2", "a.split10"]);
    }
}
