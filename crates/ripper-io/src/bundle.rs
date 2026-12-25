//! Asset bundles and other archives of Unity.

use bytes::Bytes;
use rayon::prelude::*;

use crate::{Error, Reader, Result, bail};

/// A file in an archive.
#[derive(Clone, Debug)]
pub struct ArchiveEntry {
    pub path: String,
    pub data: Bytes,
}

/// The format of an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKind {
    /// `UnityFS`, all bundles since Unity 5.3 and `data.unity3d`.
    FileSystem,
    /// `UnityRaw` and `UnityWeb`, the older formats.
    Old,
    /// `UnityWebData`, the files of WebGL games.
    WebData,
    GZip,
    Brotli,
}

impl ArchiveKind {
    pub fn detect(data: &[u8]) -> Option<Self> {
        if data.starts_with(b"UnityFS\0") {
            Some(Self::FileSystem)
        } else if data.starts_with(b"UnityRaw\0") || data.starts_with(b"UnityWeb\0") {
            Some(Self::Old)
        } else if data.starts_with(b"UnityWebData1.0\0") || data.starts_with(b"TuanjieWebData1.0\0") {
            Some(Self::WebData)
        } else if data.starts_with(&[0x1F, 0x8B, 8]) {
            Some(Self::GZip)
        } else if data.get(4..).is_some_and(|rest| rest.starts_with(b"UnityWeb Compressed Content (brotli)")) {
            Some(Self::Brotli)
        } else {
            None
        }
    }
}

/// The files of an archive. A compressed file has one entry without a path.
pub fn read_archive(kind: ArchiveKind, data: &Bytes) -> Result<Vec<ArchiveEntry>> {
    match kind {
        ArchiveKind::FileSystem => read_file_system(data),
        ArchiveKind::Old => read_old(data),
        ArchiveKind::WebData => read_web_data(data),
        ArchiveKind::GZip => {
            let mut result = Vec::new();
            std::io::Read::read_to_end(&mut flate2::read::MultiGzDecoder::new(&data[..]), &mut result)?;
            Ok(vec![ArchiveEntry { path: String::new(), data: result.into() }])
        }
        ArchiveKind::Brotli => {
            let mut result = Vec::new();
            brotli::BrotliDecompress(&mut &data[..], &mut result)?;
            Ok(vec![ArchiveEntry { path: String::new(), data: result.into() }])
        }
    }
}

/// Decompresses a block with the method of bundles: 0 none, 1 LZMA, 2 and 3 LZ4, and others in changed versions of Unity.
fn decompress(method: u32, compressed: &[u8], output: &mut [u8]) -> Result<()> {
    let size = output.len();
    let written = match method {
        0 => {
            if compressed.len() != size {
                bail!("a block has {} bytes instead of {size}", compressed.len());
            }
            output.copy_from_slice(compressed);
            size
        }
        1 => decompress_lzma(compressed, output)?,
        2 | 3 => lz4_flex::block::decompress_into(compressed, output).map_err(|e| Error::new(format!("LZ4: {e}")))?,
        4 => bail!("LZHAM compression is not supported"),
        _ if compressed.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) => {
            let mut decoder = ruzstd::decoding::FrameDecoder::new();
            decoder.decode_all(compressed, output).map_err(|e| Error::new(format!("Zstandard: {e}")))?
        }
        _ => bail!("compression method {method} is not supported. The bundle may be encrypted"),
    };
    if written != size {
        bail!("a block has {written} bytes instead of {size}");
    }
    Ok(())
}

/// The data starts with the 5 bytes of properties, but has no size like LZMA files.
fn decompress_lzma(compressed: &[u8], output: &mut [u8]) -> Result<usize> {
    let options = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(output.len() as u64)),
        ..Default::default()
    };
    let size = output.len();
    let mut writer = &mut output[..];
    lzma_rs::lzma_decompress_with_options(&mut &compressed[..], &mut writer, &options).map_err(|e| Error::new(format!("LZMA: {e:?}")))?;
    Ok(size - writer.len())
}

struct Block {
    size: usize,
    compressed_size: usize,
    method: u32,
}

fn read_file_system(data: &Bytes) -> Result<Vec<ArchiveEntry>> {
    let mut reader = Reader::big(data);
    reader.string_zero()?;
    let version = reader.u32()?;
    reader.string_zero()?;
    reader.string_zero()?;
    let file_size = reader.u64()? as usize;
    let compressed_size = reader.u32()? as usize;
    let size = reader.u32()? as usize;
    let flags = reader.u32()?;
    if version >= 7 {
        reader.align(16)?;
    }
    let header_end = reader.position();
    if flags & 0x80 != 0 {
        reader.seek(file_size.min(data.len()).saturating_sub(compressed_size))?;
    }
    let compressed = reader.bytes(compressed_size)?;
    if size > 1 << 30 {
        bail!("invalid size of the list of files. The bundle may be encrypted");
    }
    let mut info = vec![0; size];
    decompress(flags & 0x3F, compressed, &mut info).map_err(|e| e.within("list of files"))?;
    if flags & 0x80 != 0 {
        reader.seek(header_end)?;
    }
    if flags & 0x200 != 0 {
        reader.align(16)?;
    }
    let data_start = reader.position();

    let mut info = Reader::big(&info);
    info.bytes(16)?; // hash
    let mut blocks = Vec::new();
    for _ in 0..info.count(10)? {
        blocks.push(Block { size: info.u32()? as usize, compressed_size: info.u32()? as usize, method: u32::from(info.u16()?) & 0x3F });
    }
    let content = decompress_blocks(data, data_start, &blocks)?;
    let mut entries = Vec::new();
    for _ in 0..info.count(21)? {
        let offset = info.u64()? as usize;
        let size = info.u64()? as usize;
        info.u32()?; // flags
        let path = info.string_zero()?;
        match offset.checked_add(size) {
            Some(end) if end <= content.len() => entries.push(ArchiveEntry { path, data: content.slice(offset..end) }),
            _ => bail!("the file {path} is outside of the bundle"),
        }
    }
    Ok(entries)
}

fn decompress_blocks(data: &Bytes, start: usize, blocks: &[Block]) -> Result<Bytes> {
    let compressed_size: usize = blocks.iter().map(|b| b.compressed_size).sum();
    if start.saturating_add(compressed_size) > data.len() {
        bail!("the bundle ends after {} of {} bytes", data.len(), start.saturating_add(compressed_size));
    }
    if blocks.iter().all(|b| b.method == 0) {
        return Ok(data.slice(start..start + compressed_size));
    }
    let size = blocks.iter().map(|b| b.size).sum();
    let mut content = vec![0; size];
    let mut parts = Vec::with_capacity(blocks.len());
    let mut rest = &mut content[..];
    let mut position = start;
    for block in blocks {
        let (output, next) = rest.split_at_mut(block.size);
        rest = next;
        parts.push((block.method, &data[position..position + block.compressed_size], output));
        position += block.compressed_size;
    }
    parts.into_par_iter().try_for_each(|(method, compressed, output)| decompress(method, compressed, output))?;
    Ok(content.into())
}

fn read_old(data: &Bytes) -> Result<Vec<ArchiveEntry>> {
    let mut reader = Reader::big(data);
    let is_compressed = reader.string_zero()? == "UnityWeb";
    let version = reader.u32()?;
    reader.string_zero()?;
    reader.string_zero()?;
    if version >= 4 {
        reader.bytes(16)?; // hash
        reader.u32()?; // checksum
    }
    reader.u32()?; // minimum streamed bytes
    let header_size = reader.u32()? as usize;
    reader.u32()?; // number of scenes to download before streaming
    let scene_count = reader.count(8)?;
    let mut scenes = Vec::new();
    for _ in 0..scene_count {
        scenes.push((reader.u32()? as usize, reader.u32()? as usize));
    }
    let Some(&(compressed_size, size)) = scenes.last() else {
        return Ok(Vec::new());
    };
    reader.seek(header_size)?;
    let start = reader.position();
    let compressed = reader.bytes(compressed_size.min(reader.remaining()))?;
    let content = if is_compressed {
        // This LZMA data has a complete header.
        let mut output = Vec::with_capacity(size);
        lzma_rs::lzma_decompress(&mut &compressed[..], &mut output).map_err(|e| Error::new(format!("LZMA: {e:?}")))?;
        Bytes::from(output)
    } else {
        data.slice(start..start + compressed.len())
    };
    let mut reader = Reader::big(&content);
    let mut entries = Vec::new();
    for _ in 0..reader.count(9)? {
        let path = reader.string_zero()?;
        let offset = reader.u32()? as usize;
        let size = reader.u32()? as usize;
        if offset.saturating_add(size) > content.len() {
            bail!("the file {path} is outside of the bundle");
        }
        entries.push(ArchiveEntry { path, data: content.slice(offset..offset + size) });
    }
    Ok(entries)
}

fn read_web_data(data: &Bytes) -> Result<Vec<ArchiveEntry>> {
    let mut reader = Reader::little(data);
    reader.string_zero()?;
    let end = reader.i32()? as usize;
    let mut entries = Vec::new();
    while reader.position() < end {
        let offset = reader.u32()? as usize;
        let size = reader.u32()? as usize;
        let length = reader.count(1)?;
        let path = String::from_utf8_lossy(reader.bytes(length)?).into_owned();
        if offset.saturating_add(size) > data.len() {
            bail!("the file {path} is outside of the archive");
        }
        entries.push(ArchiveEntry { path, data: data.slice(offset..offset + size) });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bundle with two files in two LZ4 blocks.
    fn sample(flags: u32) -> Bytes {
        let content: Vec<u8> = (0..100u8).chain([7; 100]).collect();
        let blocks: Vec<Vec<u8>> = content.chunks(120).map(lz4_flex::block::compress).collect();
        let mut info = vec![0; 16];
        info.extend(2u32.to_be_bytes());
        for (block, original) in blocks.iter().zip(content.chunks(120)) {
            info.extend((original.len() as u32).to_be_bytes());
            info.extend((block.len() as u32).to_be_bytes());
            info.extend(3u16.to_be_bytes());
        }
        info.extend(2u32.to_be_bytes());
        for (offset, size, path) in [(0u64, 100u64, "first\0"), (100, 100, "second\0")] {
            info.extend(offset.to_be_bytes());
            info.extend(size.to_be_bytes());
            info.extend(4u32.to_be_bytes());
            info.extend(path.as_bytes());
        }
        let compressed = lz4_flex::block::compress(&info);
        let mut file = b"UnityFS\0\0\0\0\x085.x.x\x002022.3.1f1\0".to_vec();
        let size_position = file.len();
        file.extend([0; 8]);
        file.extend((compressed.len() as u32).to_be_bytes());
        file.extend((info.len() as u32).to_be_bytes());
        file.extend((flags | 0x43).to_be_bytes());
        file.resize(file.len().next_multiple_of(16), 0);
        if flags & 0x80 == 0 {
            file.extend(&compressed);
        }
        if flags & 0x200 != 0 {
            file.resize(file.len().next_multiple_of(16), 0);
        }
        blocks.iter().for_each(|b| file.extend(b));
        if flags & 0x80 != 0 {
            file.extend(&compressed);
        }
        let size = file.len() as u64;
        file[size_position..size_position + 8].copy_from_slice(&size.to_be_bytes());
        file.into()
    }

    #[test]
    fn files_can_cross_blocks() {
        for flags in [0, 0x80, 0x200, 0x280] {
            let bundle = sample(flags);
            assert_eq!(ArchiveKind::detect(&bundle), Some(ArchiveKind::FileSystem));
            let entries = read_archive(ArchiveKind::FileSystem, &bundle).unwrap();
            assert_eq!(entries[0].path, "first");
            assert_eq!(entries[0].data[..], (0..100).collect::<Vec<u8>>());
            assert_eq!(entries[1].data[..], [7; 100]);
        }
    }

    #[test]
    fn damaged_bundles_are_errors() {
        let bundle = sample(0);
        assert!(read_archive(ArchiveKind::FileSystem, &bundle.slice(..bundle.len() - 10)).is_err());
        assert!(read_archive(ArchiveKind::FileSystem, &bundle.slice(..30)).is_err());
    }
}
