//! Decodes the images of textures and cuts sprites out of them.

use half::f16;
use rayon::prelude::*;
use ripper_io::{Bytes, Error, Result, UnityVersion, Value, bail};

use crate::class;
use crate::game::{AssetId, Game};
use crate::options::ImageFormat;

/// An image with 4 bytes (red, green, blue, alpha) for each pixel. The first row is the top one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Image {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, pixels: vec![0; width * height * 4] }
    }

    pub fn flip_vertically(&mut self) {
        let stride = self.width * 4;
        let (top, bottom) = self.pixels.split_at_mut(self.height / 2 * stride);
        for (a, b) in top.chunks_exact_mut(stride).zip(bottom.rchunks_exact_mut(stride)) {
            a.swap_with_slice(b);
        }
    }

    pub fn flip_horizontally(&mut self) {
        for row in self.pixels.chunks_exact_mut(self.width * 4) {
            let (pixels, _) = row.as_chunks_mut::<4>();
            pixels.reverse();
        }
    }

    /// Swaps rows and columns.
    fn transposed(&self) -> Image {
        let mut result = Image::new(self.height, self.width);
        for y in 0..self.height {
            for x in 0..self.width {
                let (from, to) = ((y * self.width + x) * 4, (x * self.height + y) * 4);
                result.pixels[to..to + 4].copy_from_slice(&self.pixels[from..from + 4]);
            }
        }
        result
    }

    /// A part of the image, whose position is counted from the top left corner. Pixels outside of the image are transparent.
    pub fn cropped(&self, left: i64, top: i64, width: usize, height: usize) -> Image {
        let mut result = Image::new(width, height);
        for y in 0..height as i64 {
            let source_y = top + y;
            if source_y < 0 || source_y >= self.height as i64 {
                continue;
            }
            let first = left.max(0);
            let last = (left + width as i64).min(self.width as i64);
            if first >= last {
                continue;
            }
            let count = (last - first) as usize * 4;
            let from = (source_y as usize * self.width + first as usize) * 4;
            let to = (y as usize * width + (first - left) as usize) * 4;
            result.pixels[to..to + count].copy_from_slice(&self.pixels[from..from + count]);
        }
        result
    }

    /// Whether there is a pixel which is not opaque.
    pub fn has_transparency(&self) -> bool {
        self.pixels.chunks_exact(4).any(|p| p[3] != 255)
    }

    /// The image as a PNG file.
    pub fn to_png(&self) -> Result<Vec<u8>> {
        let mut result = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            &mut result,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        );
        image::ImageEncoder::write_image(encoder, &self.pixels, self.width as u32, self.height as u32, image::ExtendedColorType::Rgba8)
            .map_err(|e| Error::new(format!("PNG: {e}")))?;
        Ok(result)
    }

    /// The image as a file in a chosen format, and the extension for its name.
    pub fn encode(&self, format: ImageFormat) -> Result<(&'static str, Vec<u8>)> {
        use image::{ExtendedColorType, ImageEncoder, codecs};
        let (width, height) = (self.width as u32, self.height as u32);
        let mut result = Vec::new();
        let (extension, written) = match format {
            ImageFormat::Tga => {
                let encoder = codecs::tga::TgaEncoder::new(&mut result);
                ("tga", encoder.write_image(&self.pixels, width, height, ExtendedColorType::Rgba8))
            }
            ImageFormat::Bmp => {
                let encoder = codecs::bmp::BmpEncoder::new(&mut result);
                ("bmp", encoder.write_image(&self.pixels, width, height, ExtendedColorType::Rgba8))
            }
            ImageFormat::Jpeg if !self.has_transparency() => {
                let pixels: Vec<u8> = self.pixels.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
                let encoder = codecs::jpeg::JpegEncoder::new_with_quality(&mut result, 95);
                ("jpg", encoder.write_image(&pixels, width, height, ExtendedColorType::Rgb8))
            }
            ImageFormat::Png | ImageFormat::Jpeg => return Ok(("png", self.to_png()?)),
        };
        written.map_err(|e| Error::new(format!("{extension}: {e}")))?;
        Ok((extension, result))
    }
}

/// How the pixels of a texture are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Bytes per channel and the channels in their order, `r`, `g`, `b`, `a`, or `x` for unused ones.
    Plain(Number, &'static [u8]),
    /// 16 bits per pixel. The numbers are the positions and sizes of red, green, blue and alpha.
    Packed16([(u8, u8); 4]),
    Packed1010102,
    SharedExponent,
    R11G11B10,
    Yuy2,
    Dxt1,
    Dxt3,
    Dxt5,
    Bc4,
    Bc5,
    Bc6 {
        signed: bool,
    },
    Bc7,
    Etc1,
    Etc2,
    Etc2A1,
    Etc2A8,
    EacR {
        signed: bool,
    },
    EacRg {
        signed: bool,
    },
    Atc4,
    Atc8,
    Pvrtc2,
    Pvrtc4,
    Astc(u8),
    Crunched(CrunchedAs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrunchedAs {
    Dxt1,
    Dxt5,
    Etc1,
    Etc2A8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Number {
    U8,
    I8,
    U16,
    I16,
    F16,
    F32,
}

impl Number {
    fn size(self) -> usize {
        match self {
            Number::U8 | Number::I8 => 1,
            Number::U16 | Number::I16 | Number::F16 => 2,
            Number::F32 => 4,
        }
    }

    fn read(self, data: &[u8]) -> u8 {
        let from_float = |value: f32| (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        match self {
            Number::U8 => data[0],
            Number::I8 => ((i32::from(data[0] as i8).max(0) * 255 + 63) / 127) as u8,
            Number::U16 => ((u32::from(u16::from_le_bytes([data[0], data[1]])) * 255 + 32767) / 65535) as u8,
            Number::I16 => ((i32::from(i16::from_le_bytes([data[0], data[1]])).max(0) * 255 + 16383) / 32767) as u8,
            Number::F16 => from_float(f16::from_le_bytes([data[0], data[1]]).to_f32()),
            Number::F32 => from_float(f32::from_le_bytes([data[0], data[1], data[2], data[3]])),
        }
    }
}

const RGB565: Format = Format::Packed16([(11, 5), (5, 6), (0, 5), (0, 0)]);

impl Format {
    /// The format with a number of the enum `TextureFormat`.
    pub fn from_texture_format(format: i64) -> Option<Format> {
        use Number::*;
        Some(match format {
            1 => Format::Plain(U8, b"a"),
            2 => Format::Packed16([(8, 4), (4, 4), (0, 4), (12, 4)]),
            3 => Format::Plain(U8, b"rgb"),
            4 => Format::Plain(U8, b"rgba"),
            5 => Format::Plain(U8, b"argb"),
            6 => Format::Plain(F32, b"argb"),
            7 => RGB565,
            8 => Format::Plain(U8, b"bgr"),
            9 => Format::Plain(U16, b"r"),
            10 => Format::Dxt1,
            11 => Format::Dxt3,
            12 => Format::Dxt5,
            13 => Format::Packed16([(12, 4), (8, 4), (4, 4), (0, 4)]),
            14 | 37 => Format::Plain(U8, b"bgra"),
            15 => Format::Plain(F16, b"r"),
            16 => Format::Plain(F16, b"rg"),
            17 => Format::Plain(F16, b"rgba"),
            18 => Format::Plain(F32, b"r"),
            19 => Format::Plain(F32, b"rg"),
            20 => Format::Plain(F32, b"rgba"),
            21 => Format::Yuy2,
            22 => Format::SharedExponent,
            24 => Format::Bc6 { signed: false },
            25 => Format::Bc7,
            26 => Format::Bc4,
            27 => Format::Bc5,
            28 => Format::Crunched(CrunchedAs::Dxt1),
            29 => Format::Crunched(CrunchedAs::Dxt5),
            30 | 31 => Format::Pvrtc2,
            32 | 33 => Format::Pvrtc4,
            34 | 60 => Format::Etc1,
            35 => Format::Atc4,
            36 => Format::Atc8,
            41 => Format::EacR { signed: false },
            42 => Format::EacR { signed: true },
            43 => Format::EacRg { signed: false },
            44 => Format::EacRg { signed: true },
            45 => Format::Etc2,
            46 => Format::Etc2A1,
            47 | 61 => Format::Etc2A8,
            48..=53 => Format::Astc([4, 5, 6, 8, 10, 12][format as usize - 48]),
            54..=59 => Format::Astc([4, 5, 6, 8, 10, 12][format as usize - 54]),
            62 => Format::Plain(U8, b"rg"),
            63 => Format::Plain(U8, b"r"),
            64 => Format::Crunched(CrunchedAs::Etc1),
            65 => Format::Crunched(CrunchedAs::Etc2A8),
            66..=71 => Format::Astc([4, 5, 6, 8, 10, 12][format as usize - 66]),
            72 => Format::Plain(U16, b"rg"),
            73 => Format::Plain(U16, b"rgb"),
            74 => Format::Plain(U16, b"rgba"),
            75 => Format::Plain(I8, b"r"),
            76 => Format::Plain(I8, b"rg"),
            77 => Format::Plain(I8, b"rgb"),
            78 => Format::Plain(I8, b"rgba"),
            79 => Format::Plain(I16, b"r"),
            80 => Format::Plain(I16, b"rg"),
            81 => Format::Plain(I16, b"rgb"),
            82 => Format::Plain(I16, b"rgba"),
            _ => return None,
        })
    }

    /// The format with a number of the enum `GraphicsFormat`, which newer versions use for arrays and volumes.
    pub fn from_graphics_format(format: i64) -> Option<Format> {
        use Number::*;
        let channels = |first: i64| [&b"r"[..], b"rg", b"rgb", b"rgba"][(format - first) as usize];
        Some(match format {
            1..=4 => Format::Plain(U8, channels(1)),
            5..=8 => Format::Plain(U8, channels(5)),
            9..=12 => Format::Plain(I8, channels(9)),
            13..=16 => Format::Plain(U8, channels(13)),
            17..=20 => Format::Plain(I8, channels(17)),
            21..=24 => Format::Plain(U16, channels(21)),
            25..=28 => Format::Plain(I16, channels(25)),
            29..=32 => Format::Plain(U16, channels(29)),
            33..=36 => Format::Plain(I16, channels(33)),
            45..=48 => Format::Plain(F16, channels(45)),
            49..=52 => Format::Plain(F32, channels(49)),
            56 | 58 => Format::Plain(U8, b"bgr"),
            57 | 59 => Format::Plain(U8, b"bgra"),
            66 => Format::Packed16([(12, 4), (8, 4), (4, 4), (0, 4)]),
            67 => Format::Packed16([(4, 4), (8, 4), (12, 4), (0, 4)]),
            68 => RGB565,
            69 => Format::Packed16([(0, 5), (5, 6), (11, 5), (0, 0)]),
            70 => Format::Packed16([(11, 5), (6, 5), (1, 5), (0, 1)]),
            71 => Format::Packed16([(1, 5), (6, 5), (11, 5), (0, 1)]),
            72 => Format::Packed16([(10, 5), (5, 5), (0, 5), (15, 1)]),
            73 => Format::SharedExponent,
            74 => Format::R11G11B10,
            75..=77 => Format::Packed1010102,
            96 | 97 => Format::Dxt1,
            98 | 99 => Format::Dxt3,
            100 | 101 => Format::Dxt5,
            102 | 103 => Format::Bc4,
            104 | 105 => Format::Bc5,
            106 => Format::Bc6 { signed: false },
            107 => Format::Bc6 { signed: true },
            108 | 109 => Format::Bc7,
            110 | 111 | 114 | 115 => Format::Pvrtc2,
            112 | 113 | 116 | 117 => Format::Pvrtc4,
            118 => Format::Etc1,
            119 | 120 => Format::Etc2,
            121 | 122 => Format::Etc2A1,
            123 | 124 => Format::Etc2A8,
            125 => Format::EacR { signed: false },
            126 => Format::EacR { signed: true },
            127 => Format::EacRg { signed: false },
            128 => Format::EacRg { signed: true },
            129..=140 => Format::Astc([4, 5, 6, 8, 10, 12][(format as usize - 129) / 2]),
            141 => Format::Yuy2,
            145..=150 => Format::Astc([4, 5, 6, 8, 10, 12][format as usize - 145]),
            _ => return None,
        })
    }

    /// The size of the largest image without its smaller copies. Crunched data has no fixed size.
    fn data_size(self, width: usize, height: usize) -> usize {
        let blocks = |size: usize, bytes: usize| width.div_ceil(size) * height.div_ceil(size) * bytes;
        match self {
            Format::Plain(number, channels) => width * height * number.size() * channels.len(),
            Format::Packed16(_) | Format::Yuy2 => width * height * 2,
            Format::Packed1010102 | Format::SharedExponent | Format::R11G11B10 => width * height * 4,
            Format::Dxt1 | Format::Bc4 | Format::Etc1 | Format::Etc2 | Format::Etc2A1 | Format::EacR { .. } | Format::Atc4 => blocks(4, 8),
            Format::Dxt3
            | Format::Dxt5
            | Format::Bc5
            | Format::Bc6 { .. }
            | Format::Bc7
            | Format::Etc2A8
            | Format::EacRg { .. }
            | Format::Atc8 => blocks(4, 16),
            Format::Pvrtc2 => width.max(16) * height.max(8) / 4,
            Format::Pvrtc4 => width.max(8) * height.max(8) / 2,
            Format::Astc(size) => blocks(size.into(), 16),
            Format::Crunched(_) => 0,
        }
    }
}

/// Decodes one image. The rows keep their order, so textures of Unity have to be flipped.
pub fn decode(format: Format, data: &[u8], width: usize, height: usize) -> Result<Image> {
    if width == 0 || height == 0 || width > 32768 || height > 32768 {
        bail!("an image cannot have {width}x{height} pixels");
    }
    let size = format.data_size(width, height);
    if data.len() < size {
        bail!("the image has {} of {size} bytes", data.len());
    }
    let mut image = Image::new(width, height);
    let output = image.pixels.as_chunks_mut::<4>().0;
    let float = |value: f32| (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let u32_at = |pixel: &[u8]| u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
    match format {
        Format::Plain(Number::U8, b"rgba") => image.pixels.copy_from_slice(&data[..size]),
        Format::Plain(number, channels) => {
            let step = number.size();
            for (pixel, source) in output.iter_mut().zip(data.chunks_exact(step * channels.len())) {
                *pixel = [0, 0, 0, 255];
                for (channel, value) in channels.iter().zip(source.chunks_exact(step)) {
                    let index = match channel {
                        b'r' => 0,
                        b'g' => 1,
                        b'b' => 2,
                        _ => 3,
                    };
                    pixel[index] = number.read(value);
                }
            }
        }
        Format::Packed16(channels) => {
            for (pixel, source) in output.iter_mut().zip(data.chunks_exact(2)) {
                let value = u32::from(u16::from_le_bytes([source[0], source[1]]));
                for (channel, (shift, bits)) in pixel.iter_mut().zip(channels) {
                    let maximum = (1 << bits) - 1;
                    *channel = if bits == 0 { 255 } else { (((value >> shift) & maximum) * 255 / maximum) as u8 };
                }
            }
        }
        Format::Packed1010102 => {
            for (pixel, source) in output.iter_mut().zip(data.chunks_exact(4)) {
                let value = u32_at(source);
                *pixel = [(value >> 2) as u8, (value >> 12) as u8, (value >> 22) as u8, (value >> 30) as u8 * 85];
            }
        }
        Format::SharedExponent => {
            for (pixel, source) in output.iter_mut().zip(data.chunks_exact(4)) {
                let value = u32_at(source);
                let scale = 2f32.powi((value >> 27) as i32 - 24);
                *pixel = [
                    float((value & 511) as f32 * scale),
                    float((value >> 9 & 511) as f32 * scale),
                    float((value >> 18 & 511) as f32 * scale),
                    255,
                ];
            }
        }
        Format::R11G11B10 => {
            let unpack = |value: u32, mantissa: u32| {
                let exponent = (value >> mantissa) as i32;
                let fraction = (value & ((1 << mantissa) - 1)) as f32 / (1 << mantissa) as f32;
                if exponent == 0 { fraction * 2f32.powi(-14) } else { (1.0 + fraction) * 2f32.powi(exponent - 15) }
            };
            for (pixel, source) in output.iter_mut().zip(data.chunks_exact(4)) {
                let value = u32_at(source);
                *pixel = [float(unpack(value & 2047, 6)), float(unpack(value >> 11 & 2047, 6)), float(unpack(value >> 22, 5)), 255];
            }
        }
        Format::Yuy2 => {
            for (pixels, source) in output.chunks_mut(2).zip(data.chunks_exact(4)) {
                for (pixel, y) in pixels.iter_mut().zip([source[0], source[2]]) {
                    let (y, u, v) = ((f32::from(y) - 16.0) * 1.164, f32::from(source[1]) - 128.0, f32::from(source[3]) - 128.0);
                    *pixel =
                        [float((y + 1.596 * v) / 255.0), float((y - 0.391 * u - 0.813 * v) / 255.0), float((y + 2.018 * u) / 255.0), 255];
                }
            }
        }
        _ => return decode_blocks(format, data, width, height),
    }
    Ok(image)
}

fn decode_blocks(format: Format, data: &[u8], width: usize, height: usize) -> Result<Image> {
    use texture2ddecoder as decoder;
    type Decode = fn(&[u8], usize, usize, &mut [u32]) -> std::result::Result<(), &'static str>;
    let (decode, block, bytes): (Decode, usize, usize) = match format {
        Format::Dxt1 => (decoder::decode_bc1a, 4, 8),
        Format::Dxt3 => (decoder::decode_bc2, 4, 16),
        Format::Dxt5 => (decoder::decode_bc3, 4, 16),
        Format::Bc4 => (decoder::decode_bc4, 4, 8),
        Format::Bc5 => (decoder::decode_bc5, 4, 16),
        Format::Bc6 { signed: false } => (decoder::decode_bc6_unsigned, 4, 16),
        Format::Bc6 { signed: true } => (decoder::decode_bc6_signed, 4, 16),
        Format::Bc7 => (decoder::decode_bc7, 4, 16),
        Format::Etc1 => (decoder::decode_etc1, 4, 8),
        Format::Etc2 => (decoder::decode_etc2_rgb, 4, 8),
        Format::Etc2A1 => (decoder::decode_etc2_rgba1, 4, 8),
        Format::Etc2A8 => (decoder::decode_etc2_rgba8, 4, 16),
        Format::EacR { signed: false } => (decoder::decode_eacr, 4, 8),
        Format::EacR { signed: true } => (decoder::decode_eacr_signed, 4, 8),
        Format::EacRg { signed: false } => (decoder::decode_eacrg, 4, 16),
        Format::EacRg { signed: true } => (decoder::decode_eacrg_signed, 4, 16),
        Format::Atc4 => (decoder::decode_atc_rgb4, 4, 8),
        Format::Atc8 => (decoder::decode_atc_rgba8, 4, 16),
        Format::Astc(4) => (|d, w, h, o| decoder::decode_astc(d, w, h, 4, 4, o), 4, 16),
        Format::Astc(5) => (|d, w, h, o| decoder::decode_astc(d, w, h, 5, 5, o), 5, 16),
        Format::Astc(6) => (|d, w, h, o| decoder::decode_astc(d, w, h, 6, 6, o), 6, 16),
        Format::Astc(8) => (|d, w, h, o| decoder::decode_astc(d, w, h, 8, 8, o), 8, 16),
        Format::Astc(10) => (|d, w, h, o| decoder::decode_astc(d, w, h, 10, 10, o), 10, 16),
        Format::Astc(12) => (|d, w, h, o| decoder::decode_astc(d, w, h, 12, 12, o), 12, 16),
        Format::Pvrtc2 => (|d, w, h, o| decoder::decode_pvrtc_2bpp(d, w, h, o), height.max(1), 0),
        Format::Pvrtc4 => (|d, w, h, o| decoder::decode_pvrtc_4bpp(d, w, h, o), height.max(1), 0),
        Format::Crunched(_) => (decoder::decode_unity_crunch, height.max(1), 0),
        _ => bail!("the format {format:?} has no blocks"),
    };
    let mut pixels = vec![0u32; width * height];
    let error = |e: &str| Error::new(format!("{format:?}: {e}"));
    if bytes == 0 {
        decode(data, width, height, &mut pixels).map_err(error)?;
    } else {
        // Rows of blocks do not depend on each other. Several of them make up the work of a thread.
        let rows = block * (256 / block).max(1);
        let row_bytes = width.div_ceil(block) * bytes * (rows / block);
        pixels
            .par_chunks_mut(width * rows)
            .zip(data.par_chunks(row_bytes))
            .try_for_each(|(output, input)| decode(input, width, output.len() / width, output).map_err(error))?;
    }
    let mut image = Image::new(width, height);
    for (pixel, value) in image.pixels.as_chunks_mut::<4>().0.iter_mut().zip(pixels) {
        // The library writes blue first.
        let [b, g, r, a] = value.to_le_bytes();
        *pixel = [r, g, b, a];
    }
    Ok(image)
}

/// The images of a texture: one, or several for cube maps, arrays and volumes.
pub fn read_texture(game: &Game, id: AssetId) -> Result<Vec<Image>> {
    let value = game.read(id)?;
    let class_id = game.class_id(id);
    decode_texture(game, &value, class_id, game.version_of(id))
}

/// The raw data of a texture, a mesh and so on, which can be in the object or in another file.
pub fn streamed_data(game: &Game, value: &Value, inline: &str) -> Result<Bytes> {
    let stream = value.at("m_StreamData");
    if stream.int("size") > 0 && !stream.str("path").is_empty() {
        return game.resource(stream.str("path"), stream.int("offset") as u64, stream.int("size") as u64);
    }
    Ok(value.at(inline).as_bytes().cloned().unwrap_or_default())
}

/// All images of a texture: one, the six sides of a cubemap, or the layers of an array.
pub fn decode_texture(game: &Game, value: &Value, class_id: i32, version: UnityVersion) -> Result<Vec<Image>> {
    let width = value.int("m_Width") as usize;
    let is_graphics_format = value.path("m_TextureFormat").is_none() && version >= UnityVersion::new(2019, 1, 0);
    let height = if value.get("m_Height").is_some() { value.int("m_Height") as usize } else { width };
    let number = if value.get("m_TextureFormat").is_some() { value.int("m_TextureFormat") } else { value.int("m_Format") };
    let format = if is_graphics_format { Format::from_graphics_format(number) } else { Format::from_texture_format(number) };
    let Some(format) = format else { bail!("the texture format {number} is not supported") };
    let layers = match class_id {
        class::CUBEMAP => 6,
        class::TEXTURE_2D => value.int("m_ImageCount").max(1) as usize,
        class::CUBEMAP_ARRAY => value.int("m_CubemapCount").max(1) as usize * 6,
        _ => value.int("m_Depth").max(1) as usize,
    };
    let data = streamed_data(game, value, "image data")?;
    if data.is_empty() {
        bail!("the texture has no data");
    }
    let is_normal_map = value.int("m_LightmapFormat") == 3;
    let finish = |mut image: Image| {
        if class_id != class::CUBEMAP {
            image.flip_vertically();
        }
        if is_normal_map {
            unpack_normals(&mut image);
        }
        image
    };
    if let Format::Crunched(_) = format {
        // Crunched images of an array would need the offsets of the layers. Unity only uses this format for single images.
        return Ok(vec![finish(decode(format, &data, width, height)?)]);
    }
    // The images of an array are followed by their smaller copies.
    let size = format.data_size(width, height);
    let step = if class_id == class::TEXTURE_3D { size } else { (data.len() / layers).max(size) };
    (0..layers)
        .map(|layer| {
            data.get(layer * step..)
                .ok_or_else(|| Error::new("the texture ends too early"))
                .and_then(|data| decode(format, data, width, height))
                .map(finish)
        })
        .collect()
}

/// Normal maps are stored with red in the alpha channel and without blue.
fn unpack_normals(image: &mut Image) {
    for pixel in image.pixels.as_chunks_mut::<4>().0 {
        let [alpha, g, _, r] = *pixel;
        let (x, y) = (f32::from(r) * 2.0 - 255.0, f32::from(g) * 2.0 - 255.0);
        let z = (255.0f32 * 255.0 - (x * x + y * y)).max(0.0).sqrt();
        *pixel = [r, g, ((z + 255.0) / 2.0 + 0.5) as u8, alpha];
    }
}

/// Puts all images below each other.
pub fn combine(images: Vec<Image>) -> Image {
    let mut images = images.into_iter();
    let Some(mut result) = images.next() else {
        return Image::new(0, 0);
    };
    for image in images.filter(|i| i.width == result.width).collect::<Vec<_>>() {
        result.height += image.height;
        result.pixels.extend(image.pixels);
    }
    result
}

/// Cuts a sprite out of its texture or atlas.
pub fn read_sprite(game: &Game, id: AssetId, load: &dyn Fn(AssetId) -> Result<std::sync::Arc<Image>>) -> Result<Image> {
    let sprite = game.read(id)?;
    let atlas =
        game.resolve(id.file, sprite.pointer("m_SpriteAtlas")).map(|atlas| game.read(atlas).map(|value| (atlas, value))).transpose()?;
    let from_atlas = atlas.as_ref().and_then(|(atlas, value)| Some((*atlas, atlas_entry(value, &sprite)?)));
    let (owner, data) = from_atlas.unwrap_or((id, sprite.at("m_RD")));
    let Some(texture) = game.resolve(owner.file, data.pointer("texture")) else { bail!("the texture of the sprite is missing") };
    let texture = load(texture)?;
    let rect = |name: &str| ["x", "y", "width", "height"].map(|field| data.at(name).float(field));
    let [x, y, width, height] = rect("textureRect");
    if width < 1.0 || height < 1.0 {
        bail!("the sprite is empty");
    }
    let (pixel_width, pixel_height) = (width.round() as usize, height.round() as usize);
    if pixel_width > 32768 || pixel_height > 32768 {
        bail!("the sprite has a wrong size");
    }
    let top = texture.height as i64 - y.round() as i64 - pixel_height as i64;
    let mut image = texture.cropped(x.round() as i64, top, pixel_width, pixel_height);
    let settings = data.int("settingsRaw");
    if settings & 1 != 0 {
        match settings >> 2 & 15 {
            1 => image.flip_horizontally(),
            2 => image.flip_vertically(),
            3 => {
                image.flip_horizontally();
                image.flip_vertically();
            }
            4 => {
                image = image.transposed();
                image.flip_vertically();
            }
            _ => {}
        }
    }
    // Atlases leave transparent borders out, which belong to the size of the sprite.
    let (full_width, full_height) = (sprite.float("m_Rect.width").round() as usize, sprite.float("m_Rect.height").round() as usize);
    if (full_width, full_height) != (image.width, image.height)
        && full_width >= image.width
        && full_height >= image.height
        && full_width <= 16384
        && full_height <= 16384
    {
        let (left, bottom) = (data.float("textureRectOffset.x").round() as i64, data.float("textureRectOffset.y").round() as i64);
        let top = full_height as i64 - bottom - image.height as i64;
        image = image.cropped(-left, -top, full_width, full_height);
    }
    Ok(image)
}

/// What an atlas knows about a sprite in it.
pub fn atlas_entry<'a>(atlas: &'a Value, sprite: &Value) -> Option<&'a Value> {
    let key = sprite.get("m_RenderDataKey")?;
    atlas.at("m_RenderDataMap").entries().iter().find(|(k, _)| same_key(k, key)).map(|(_, data)| data)
}

/// The types of the keys have different names in the classes, so only the values are compared.
fn same_key(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(_, a), Value::Object(_, b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_key(a, b)),
        _ => a == b || a.as_i64().is_some() && a.as_i64() == b.as_i64(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_formats_put_channels_in_order() {
        let read = |format, data: &[u8]| decode(Format::from_texture_format(format).unwrap(), data, 1, 1).unwrap().pixels;
        assert_eq!(read(1, &[7]), [0, 0, 0, 7]);
        assert_eq!(read(3, &[1, 2, 3]), [1, 2, 3, 255]);
        assert_eq!(read(5, &[4, 1, 2, 3]), [1, 2, 3, 4]);
        assert_eq!(read(14, &[3, 2, 1, 4]), [1, 2, 3, 4]);
        assert_eq!(read(7, &[0x1F, 0xF8]), [255, 0, 255, 255]);
        assert_eq!(read(13, &[0x4F, 0x12]), [17, 34, 68, 255]);
        assert_eq!(read(9, &[0xFF, 0xFF]), [255, 0, 0, 255]);
        assert_eq!(read(20, &[0, 0, 0, 0x3F, 0, 0, 0x80, 0x3F, 0, 0, 0, 0, 0, 0, 0x80, 0x40]), [128, 255, 0, 255]);
    }

    #[test]
    fn blocks_are_decoded_in_red_green_blue_order() {
        // A block of DXT1 whose first color is pure red.
        let image = decode(Format::Dxt1, &[0x00, 0xF8, 0, 0, 0, 0, 0, 0], 4, 4).unwrap();
        assert_eq!(image.pixels[..4], [255, 0, 0, 255]);
        assert!(decode(Format::Dxt1, &[0; 7], 4, 4).is_err());
    }

    /// The channels which have blocks of their own, compared with the formulas of the specifications.
    #[test]
    fn blocks_of_one_channel_are_decoded() {
        const EAC: [[i32; 4]; 16] = [
            [3, 6, 9, 15],
            [3, 7, 10, 13],
            [2, 5, 8, 13],
            [2, 4, 6, 13],
            [3, 6, 8, 12],
            [3, 7, 9, 11],
            [4, 7, 8, 11],
            [3, 5, 8, 11],
            [2, 6, 8, 10],
            [2, 5, 8, 10],
            [2, 4, 8, 10],
            [2, 5, 7, 10],
            [3, 4, 7, 10],
            [1, 2, 3, 10],
            [4, 6, 8, 9],
            [3, 5, 7, 9],
        ];
        // The first point of an EAC block is in the highest bits, and the second one is below it in the image.
        let eac = |block: &[u8], x: usize, y: usize| {
            let bits = block[2..8].iter().fold(0u64, |bits, &byte| bits << 8 | u64::from(byte));
            let index = (bits >> (45 - 3 * (x * 4 + y)) & 7) as usize;
            let value = EAC[usize::from(block[1] & 15)][index & 3];
            (if index < 4 { -value } else { value - 1 }, i32::from(block[1] >> 4))
        };
        let alpha = |block: &[u8], x, y| {
            let (modifier, multiplier) = eac(block, x, y);
            (i32::from(block[0]) + modifier * multiplier).clamp(0, 255) as u8
        };
        let eleven_bits = |block: &[u8], x, y, signed: bool| {
            let (modifier, multiplier) = eac(block, x, y);
            let change = if multiplier == 0 { modifier } else { modifier * multiplier * 8 };
            let start = if signed { i32::from(block[0] as i8) * 8 + 1023 } else { i32::from(block[0]) * 8 + 4 };
            ((start + change).clamp(0, 2047) >> 3) as u8
        };
        let bc4 = |block: &[u8], x: usize, y: usize| {
            let bits = block[2..8].iter().rev().fold(0u64, |bits, &byte| bits << 8 | u64::from(byte));
            let (a, b) = (u32::from(block[0]), u32::from(block[1]));
            let value = match (bits >> (3 * (y * 4 + x)) & 7) as u32 {
                0 => a,
                1 => b,
                index if a > b => (a * (8 - index) + b * (index - 1)) / 7,
                6 => 0,
                7 => 255,
                index => (a * (6 - index) + b * (index - 1)) / 5,
            };
            value as u8
        };
        let mut state = 1u64;
        for _ in 0..500 {
            let data: [u8; 16] = std::array::from_fn(|_| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (state >> 56) as u8
            });
            let read = |format: Format, size: usize| decode(format, &data[..size], 4, 4).unwrap().pixels;
            let etc = read(Format::Etc2A8, 16);
            let dxt = read(Format::Dxt5, 16);
            let (one, two) = (read(Format::Bc4, 8), read(Format::Bc5, 16));
            let eacs = [false, true].map(|signed| (signed, read(Format::EacR { signed }, 8), read(Format::EacRg { signed }, 16)));
            for (x, y) in (0..16).map(|i| (i % 4, i / 4)) {
                let at = (y * 4 + x) * 4;
                assert_eq!((etc[at + 3], dxt[at + 3]), (alpha(&data, x, y), bc4(&data, x, y)), "{data:?} {x} {y}");
                assert_eq!(
                    (one[at], two[at], two[at + 1]),
                    (bc4(&data, x, y), bc4(&data, x, y), bc4(&data[8..], x, y)),
                    "{data:?} {x} {y}"
                );
                for (signed, r, rg) in &eacs {
                    let (first, second) = (eleven_bits(&data, x, y, *signed), eleven_bits(&data[8..], x, y, *signed));
                    assert_eq!((r[at], rg[at], rg[at + 1]), (first, first, second), "{data:?} {x} {y} {signed}");
                }
            }
        }
    }

    #[test]
    fn images_with_many_rows_are_split() {
        let blocks = 300usize.div_ceil(4) * 5;
        let mut data = vec![0u8; blocks * 8];
        data[(blocks - 1) * 8..(blocks - 1) * 8 + 2].copy_from_slice(&[0xE0, 0x07]);
        let image = decode(Format::Dxt1, &data, 20, 300).unwrap();
        assert_eq!(image.pixels[(299 * 20 + 19) * 4..], [0, 255, 0, 255]);
    }

    #[test]
    fn parts_outside_of_an_image_are_transparent() {
        let mut image = Image::new(2, 2);
        image.pixels.fill(9);
        let part = image.cropped(-1, 1, 3, 2);
        assert_eq!(part.pixels.iter().filter(|&&p| p == 9).count(), 8);
        assert_eq!(part.pixels[4..12], [9; 8]);
    }

    #[test]
    fn images_are_written_in_every_format() {
        let mut picture = Image { width: 8, height: 8, pixels: [200, 100, 50, 255].repeat(64) };
        let formats = [(ImageFormat::Png, "png"), (ImageFormat::Tga, "tga"), (ImageFormat::Bmp, "bmp"), (ImageFormat::Jpeg, "jpg")];
        for (format, extension) in formats {
            let (written, data) = picture.encode(format).unwrap();
            assert_eq!(written, extension);
            let read =
                image::load_from_memory_with_format(&data, image::ImageFormat::from_extension(extension).unwrap()).unwrap().to_rgba8();
            assert_eq!(read.dimensions(), (8, 8));
            assert!(read.iter().zip(&picture.pixels).all(|(a, b)| a.abs_diff(*b) < 4), "{extension}");
        }
        picture.pixels[3] = 0;
        assert_eq!(picture.encode(ImageFormat::Jpeg).unwrap().0, "png");
    }
}
