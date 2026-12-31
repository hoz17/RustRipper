//! Converts the sounds of a game to files which other programs can play.

use std::collections::HashMap;
use std::sync::LazyLock;

use ripper_io::{Bytes, Error, Reader, Result, Value, bail};

use crate::game::{AssetId, Game};

/// A sound file and the extension for its name.
#[derive(Clone, Debug)]
pub struct Sound {
    pub extension: &'static str,
    pub data: Bytes,
    /// The number of samples of each channel, if the game knows it. Packets have a fixed size, so the last one can contain more.
    length: Option<usize>,
}

/// Reads the sound of an audio clip.
pub fn read_audio_clip(game: &Game, id: AssetId) -> Result<Sound> {
    decode(clip_data(game, &game.read(id)?)?)
}

fn clip_data(game: &Game, clip: &Value) -> Result<Bytes> {
    let data = if let Some(resource) = clip.get("m_Resource") {
        game.resource(resource.str("m_Source"), resource.int("m_Offset") as u64, resource.int("m_Size") as u64)?
    } else if let Some(data) = clip.get("m_AudioData").and_then(Value::as_bytes).filter(|d| !d.is_empty()) {
        data.clone()
    } else {
        // Unity 4 stores streamed sounds beside the file in a file with the same name.
        let source = clip.str("m_StreamData.path");
        game.resource(source, clip.int("m_StreamData.offset") as u64, clip.int("m_StreamData.size") as u64)?
    };
    if data.is_empty() {
        bail!("the audio clip has no data");
    }
    Ok(data)
}

/// Converts a sound to a WAV file. Formats which cannot be decoded, such as those of trackers, stay as they are.
pub fn to_wave(sound: Sound) -> Result<Sound> {
    if !["ogg", "mp3", "m4a"].contains(&sound.extension) {
        return Ok(sound);
    }
    let length = sound.length.or_else(|| ogg_length(&sound.data));
    let Decoded { mut samples, channels, sample_rate } = decode_file(sound.extension, sound.data, length.is_some())?;
    samples.truncate(length.unwrap_or(usize::MAX).saturating_mul(channels));
    Ok(Sound { extension: "wav", data: wave_file(1, 16, channels, sample_rate, &wave_samples(&samples)).into(), length })
}

/// The samples of all channels one after the other
struct Decoded {
    samples: Vec<i16>,
    channels: usize,
    sample_rate: u32,
}

/// Decodes a sound file. The end is only cut off if the length is not known, because it is estimated for MP3 files.
fn decode_file(extension: &str, data: Bytes, is_length_known: bool) -> Result<Decoded> {
    use symphonia::core::{audio::SampleBuffer, errors::Error as DecodeError, formats::FormatOptions, io::MediaSourceStream, probe::Hint};
    let failed = |error: DecodeError| Error::new(format!("{extension}: {error}"));
    let source = MediaSourceStream::new(Box::new(std::io::Cursor::new(data)), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(extension);
    let options = FormatOptions { enable_gapless: !is_length_known, ..Default::default() };
    let mut format = symphonia::default::get_probe().format(&hint, source, &options, &Default::default()).map_err(failed)?.format;
    let track = format.default_track().ok_or_else(|| Error::new("the sound has no track"))?;
    let id = track.id;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &Default::default()).map_err(failed)?;
    let mut samples: Vec<i16> = Vec::new();
    let (mut channels, mut sample_rate) = (0, 0);
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            // This is how the end of the file is reported.
            Err(DecodeError::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(failed(error)),
        };
        if packet.track_id() != id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(part) => {
                (channels, sample_rate) = (part.spec().channels.count(), part.spec().rate);
                let mut buffer = SampleBuffer::<i16>::new(part.capacity() as u64, *part.spec());
                buffer.copy_interleaved_ref(part);
                samples.extend(buffer.samples());
            }
            // A damaged part does not make the others useless.
            Err(DecodeError::DecodeError(_)) => {}
            Err(error) => return Err(failed(error)),
        }
    }
    if channels == 0 {
        bail!("the sound is empty");
    }
    Ok(Decoded { samples, channels, sample_rate })
}

/// The number of samples in an Ogg file, which its last page has
fn ogg_length(data: &[u8]) -> Option<usize> {
    let start = data.windows(4).rposition(|part| part == b"OggS").filter(|_| data.starts_with(b"OggS"))?;
    let length = u64::from_le_bytes(data.get(start + 6..start + 14)?.try_into().ok()?);
    usize::try_from(length).ok().filter(|&length| length > 0)
}

fn wave_samples(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A WAV file with samples of all channels one after the other.
fn wave_file(format: u16, bits: u16, channels: usize, sample_rate: u32, data: &[u8]) -> Vec<u8> {
    let frame = channels as u16 * (bits / 8);
    let mut file = Vec::with_capacity(data.len() + 44);
    file.extend(b"RIFF");
    file.extend((data.len() as u32 + 36).to_le_bytes());
    file.extend(b"WAVEfmt \x10\0\0\0");
    file.extend(format.to_le_bytes());
    file.extend((channels as u16).to_le_bytes());
    file.extend(sample_rate.to_le_bytes());
    file.extend((sample_rate * u32::from(frame)).to_le_bytes());
    file.extend(frame.to_le_bytes());
    file.extend(bits.to_le_bytes());
    file.extend(b"data");
    file.extend((data.len() as u32).to_le_bytes());
    file.extend(data);
    file
}

/// Detects the format of a sound and converts it if other programs cannot open it.
pub fn decode(data: Bytes) -> Result<Sound> {
    let extension = match data.as_ref() {
        [b'F', b'S', b'B', b'5', ..] => return decode_sound_bank(&data),
        [b'O', b'g', b'g', b'S', ..] => "ogg",
        [b'R', b'I', b'F', b'F', ..] => "wav",
        [b'I', b'D', b'3', ..] | [0xFF, 0xE0..=0xFF, ..] => "mp3",
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => "m4a",
        [b'F', b'O', b'R', b'M', ..] => "aif",
        [b'I', b'M', b'P', b'M', ..] => "it",
        [b'E', b'x', b't', b'e', b'n', b'd', b'e', b'd', b' ', b'M', ..] => "xm",
        data if data.get(44..48) == Some(b"SCRM") => "s3m",
        data if data.get(1080..1084) == Some(b"M.K.") => "mod",
        _ => bail!("unknown audio format"),
    };
    Ok(Sound { extension, data, length: None })
}

struct Stream {
    sample_rate: u32,
    channels: usize,
    samples: usize,
    vorbis_setup: Option<u32>,
    /// Sixteen numbers per channel for the format of GameCube and its successors.
    coefficients: Vec<i16>,
}

/// Reads the first sound of a bank of FMOD.
fn decode_sound_bank(data: &[u8]) -> Result<Sound> {
    let mut reader = Reader::little(data);
    reader.bytes(4)?;
    let version = reader.u32()?;
    let count = reader.u32()?;
    let headers_size = reader.u32()? as usize;
    let names_size = reader.u32()? as usize;
    let data_size = reader.u32()? as usize;
    let format = reader.u32()?;
    let start = match version {
        0 => 64,
        1 => 60,
        _ => bail!("version {version} of FMOD sound banks is not supported"),
    };
    if count == 0 {
        bail!("the sound bank is empty");
    }
    reader.seek(start)?;
    let raw = reader.u64()?;
    let rates = [4000, 8000, 11000, 11025, 16000, 22050, 24000, 32000, 44100, 48000, 96000];
    let mut stream = Stream {
        sample_rate: rates.get((raw >> 1 & 15) as usize).copied().unwrap_or(44100),
        channels: [1, 2, 6, 8][(raw >> 5 & 3) as usize],
        samples: (raw >> 34) as usize,
        vorbis_setup: None,
        coefficients: Vec::new(),
    };
    let offset = (raw >> 7 & 0x7FF_FFFF) as usize * 32;
    let mut has_chunks = raw & 1 != 0;
    while has_chunks {
        let chunk = reader.u32()?;
        has_chunks = chunk & 1 != 0;
        let next = reader.position() + (chunk >> 1 & 0xFF_FFFF) as usize;
        match chunk >> 25 {
            1 => stream.channels = reader.u8()?.max(1).into(),
            2 => stream.sample_rate = reader.u32()?,
            7 => {
                for _ in 0..stream.channels {
                    for _ in 0..16 {
                        stream.coefficients.push(reader.i16()?.swap_bytes());
                    }
                    reader.bytes(14)?;
                }
            }
            11 => stream.vorbis_setup = Some(reader.u32()?),
            14 => stream.channels *= reader.u32()?.clamp(1, 8) as usize,
            _ => {}
        }
        reader.seek(next)?;
    }
    let mut size = data_size.saturating_sub(offset);
    if count > 1 {
        size = size.min((reader.u64()? >> 7 & 0x7FF_FFFF) as usize * 32);
    }
    reader.seek(start + headers_size + names_size + offset)?;
    let data = reader.bytes(size.min(reader.remaining()))?;
    let length = Some(stream.samples).filter(|&samples| samples > 0);
    let sound = |extension, data: Vec<u8>| Ok(Sound { extension, data: data.into(), length });
    match format {
        1 => sound("wav", stream.wave(1, 8, data)),
        2 => sound("wav", stream.wave(1, 16, data)),
        3 => sound("wav", stream.wave(1, 24, data)),
        4 => sound("wav", stream.wave(1, 32, data)),
        5 => sound("wav", stream.wave(3, 32, data)),
        6 => sound("wav", stream.wave_16(&stream.decode_gamecube(data)?)),
        7 => sound("wav", stream.wave_16(&stream.decode_ima(data))),
        // MP3 files have no more than two channels, and the channels of Vorbis files have another order.
        11 if stream.channels > 2 => sound("wav", stream.wave_16(&stream.decode_mpeg(data)?)),
        11 => sound("mp3", mpeg_frames(data)?.concat()),
        15 if stream.channels > 2 => sound("wav", stream.wave_16(&stream.decode_vorbis(data)?)),
        15 => sound("ogg", stream.vorbis_file(data)?),
        16 => sound("wav", stream.wave_16(&stream.decode_fadpcm(data))),
        _ => bail!(
            "the format {} is not supported",
            ["none", "", "", "", "", "", "", "", "VAG", "HEVAG", "XMA", "", "CELT", "ATRAC9", "xWMA", "", "", "Opus"]
                .get(format as usize)
                .unwrap_or(&"?")
        ),
    }
}

impl Stream {
    fn wave(&self, format: u16, bits: u16, data: &[u8]) -> Vec<u8> {
        // The data is padded to a multiple of 32 bytes.
        let length = data.len().min(self.samples * self.channels * usize::from(bits / 8));
        wave_file(format, bits, self.channels, self.sample_rate, &data[..length])
    }

    fn wave_16(&self, samples: &[i16]) -> Vec<u8> {
        self.wave(1, 16, &wave_samples(samples))
    }

    /// Every channel has blocks of 36 bytes, which contain 64 samples.
    fn decode_ima(&self, data: &[u8]) -> Vec<i16> {
        const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
        const STEPS: [i32; 89] = [
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
            143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282,
            1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
            10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
        ];
        let channels = self.channels;
        let mut result = vec![0i16; data.len().div_ceil(36 * channels) * 64 * channels];
        // Up to two channels alternate every four bytes, more channels every two bytes.
        let run = if channels > 2 { 2 } else { 4 };
        for (block, output) in data.chunks_exact(36 * channels).zip(result.chunks_exact_mut(64 * channels)) {
            for channel in 0..channels {
                let byte = |i: usize| block[(i / run * channels + channel) * run + i % run];
                let mut sample = i32::from(i16::from_le_bytes([byte(0), byte(1)]));
                let mut index = i32::from(byte(2)).clamp(0, 88);
                output[channel] = sample as i16;
                for i in 0..63 {
                    let value = byte(4 + i / 2);
                    let nibble = i32::from(if i % 2 == 0 { value & 15 } else { value >> 4 });
                    let step = STEPS[index as usize];
                    let mut delta = step >> 3;
                    for bit in 0..3 {
                        if nibble & 4 >> bit != 0 {
                            delta += step >> bit;
                        }
                    }
                    sample = (sample + if nibble & 8 != 0 { -delta } else { delta }).clamp(-32768, 32767);
                    index = (index + INDEX[(nibble & 7) as usize]).clamp(0, 88);
                    output[(i + 1) * channels + channel] = sample as i16;
                }
            }
        }
        result
    }

    /// Frames of 140 bytes for each channel, which contain 256 samples.
    fn decode_fadpcm(&self, data: &[u8]) -> Vec<i16> {
        const COEFFICIENTS: [(i32, i32); 8] = [(0, 0), (60, 0), (122, 60), (115, 52), (98, 55), (0, 0), (0, 0), (0, 0)];
        let channels = self.channels;
        let u32_at = |data: &[u8], at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
        let mut result = vec![0i16; data.len() / (140 * channels) * 256 * channels];
        for (index, frame) in data.as_chunks::<140>().0.iter().enumerate() {
            let channel = index % channels;
            let start = index / channels * 256 * channels + channel;
            if start + 255 * channels >= result.len() {
                break;
            }
            let (indices, shifts) = (u32_at(frame, 0), u32_at(frame, 4));
            let mut last = i32::from(i16::from_le_bytes([frame[8], frame[9]]));
            let mut before = i32::from(i16::from_le_bytes([frame[10], frame[11]]));
            for i in 0..256 {
                let group = i / 32;
                let (first, second) = COEFFICIENTS[(indices >> (group * 4) & 15) as usize % 7];
                let shift = 22 - (shifts >> (group * 4) & 15);
                let nibble = u32_at(frame, 12 + i / 8 * 4) >> (i % 8 * 4) & 15;
                let sample = (((nibble << 28) as i32 >> shift) - before * second + last * first) >> 6;
                before = last;
                last = sample.clamp(-32768, 32767);
                result[start + i * channels] = last as i16;
            }
        }
        result
    }

    /// Frames of 8 bytes with 14 samples. The channels alternate every two bytes.
    fn decode_gamecube(&self, data: &[u8]) -> Result<Vec<i16>> {
        let channels = self.channels;
        if self.coefficients.len() < channels * 16 {
            bail!("the coefficients of the sound are missing");
        }
        let mut result = vec![0i16; data.len() / (8 * channels) * 14 * channels];
        for channel in 0..channels {
            let (mut last, mut before) = (0i32, 0i32);
            for (block, output) in data.chunks_exact(8 * channels).zip(result.chunks_exact_mut(14 * channels)) {
                let byte = |i: usize| block[i / 2 * 2 * channels + channel * 2 + i % 2];
                let header = byte(0);
                let table = usize::from(header >> 4 & 7) * 2 + channel * 16;
                let (first, second) = (i32::from(self.coefficients[table]), i32::from(self.coefficients[table + 1]));
                for i in 0..14 {
                    let value = byte(1 + i / 2);
                    let nibble = if i % 2 == 0 { value >> 4 } else { value & 15 };
                    let delta = i32::from((nibble << 4) as i8 >> 4) * (1 << (header & 15));
                    let sample = ((delta << 11) + 1024 + first * last + second * before) >> 11;
                    before = last;
                    last = sample.clamp(-32768, 32767);
                    output[i * channels + channel] = last as i16;
                }
            }
        }
        Ok(result)
    }

    /// More than two channels are in several streams, whose frames alternate.
    fn decode_mpeg(&self, data: &[u8]) -> Result<Vec<i16>> {
        let frames = mpeg_frames(data)?;
        let is_mono = frames[0][3] >> 6 == 3;
        let count = self.channels.div_ceil(if is_mono { 1 } else { 2 });
        let mut result = vec![0i16; self.samples * self.channels];
        for stream in 0..count {
            let frames: Vec<&[u8]> = frames.iter().skip(stream).step_by(count).copied().collect();
            if frames.is_empty() {
                break;
            }
            let part = decode_file("mp3", frames.concat().into(), true)?;
            let first = stream * if is_mono { 1 } else { 2 };
            for (output, input) in result.chunks_exact_mut(self.channels).zip(part.samples.chunks_exact(part.channels)) {
                output[first..].iter_mut().zip(input).for_each(|(output, input)| *output = *input);
            }
        }
        Ok(result)
    }

    /// Sound banks only contain the packets of Vorbis files. The headers have to be added.
    fn vorbis_headers(&self) -> Result<(Vec<u8>, &'static [u8])> {
        let checksum = self.vorbis_setup.ok_or_else(|| Error::new("the sound does not name its Vorbis headers"))?;
        let setup = *VORBIS_HEADERS.get(&checksum).ok_or_else(|| Error::new(format!("the Vorbis headers {checksum:08x} are not known")))?;
        let mut identification = b"\x01vorbis\0\0\0\0".to_vec();
        identification.push(self.channels as u8);
        identification.extend(self.sample_rate.to_le_bytes());
        identification.extend([0; 12]);
        identification.push((LARGE_BLOCK.ilog2() << 4 | SMALL_BLOCK.ilog2()) as u8);
        identification.push(1);
        Ok((identification, setup))
    }

    fn vorbis_file(&self, data: &[u8]) -> Result<Vec<u8>> {
        let (identification, setup) = self.vorbis_headers()?;
        let comment = b"\x03vorbis\x0a\0\0\0RustRipper\0\0\0\0\x01";

        let mut writer = OggWriter::default();
        writer.packet(&identification, 0);
        writer.flush(false);
        writer.packet(comment, 0);
        writer.packet(setup, 0);
        writer.flush(false);
        let modes = read_mode_sizes(setup)?;
        let mode_bits = (modes.len() as u32).next_power_of_two().ilog2();
        let length = if self.samples > 0 { self.samples as u64 } else { u64::MAX };
        let (mut position, mut previous, mut has_first_page) = (0, 0, false);
        for packet in vorbis_packets(data) {
            let mode = usize::from(packet[0] >> 1) & ((1 << mode_bits) - 1);
            let current = if modes.get(mode).copied().unwrap_or(false) { LARGE_BLOCK } else { SMALL_BLOCK };
            if previous != 0 {
                position += previous / 4 + current / 4;
            }
            previous = current;
            writer.packet(packet, position.min(length));
            // Players only cut off the end of the last page, so nothing may follow after the end of the sound.
            if position >= length {
                break;
            }
            // Players which use FFmpeg only find the end of a short sound if there is a page before the last one.
            if position > 0 && !has_first_page {
                writer.flush(false);
                has_first_page = true;
            }
        }
        writer.flush(true);
        Ok(writer.file)
    }

    /// Symphonia mixes more than two channels up, because it joins pairs of channels in the wrong order.
    fn decode_vorbis(&self, data: &[u8]) -> Result<Vec<i16>> {
        use lewton::audio::{PreviousWindowRight, read_audio_packet};
        use lewton::header::{read_header_ident, read_header_setup};
        let (identification, setup) = self.vorbis_headers()?;
        let failed = |error| Error::new(format!("invalid Vorbis headers: {error}"));
        let identification = read_header_ident(&identification).map_err(failed)?;
        let sizes = (identification.blocksize_0, identification.blocksize_1);
        let setup = read_header_setup(setup, identification.audio_channels, sizes).map_err(failed)?;
        let mut window = PreviousWindowRight::new();
        let mut samples = Vec::with_capacity(self.samples * self.channels);
        for packet in vorbis_packets(data) {
            // A damaged part does not make the others useless.
            let Ok(part) = read_audio_packet(&identification, &setup, packet, &mut window) else { continue };
            let count = part.iter().map(Vec::len).min().unwrap_or(0);
            samples.extend((0..count).flat_map(|i| part.iter().map(move |channel| channel[i])));
        }
        Ok(samples)
    }
}

const SMALL_BLOCK: u64 = 256;
const LARGE_BLOCK: u64 = 2048;

/// The packets of a sound bank, which have their size in front
fn vorbis_packets(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut reader = Reader::little(data);
    std::iter::from_fn(move || {
        let size = reader.u16().ok().filter(|&size| size != 0 && size != u16::MAX)?;
        reader.bytes(size.into()).ok()
    })
}

static VORBIS_HEADERS: LazyLock<HashMap<u32, &'static [u8]>> = LazyLock::new(|| {
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&include_bytes!("../data/vorbis_headers.bin.z")[..]), &mut data)
        .expect("the included data is valid");
    let mut reader = Reader::little(data.leak());
    let count = reader.u32().unwrap_or(0);
    (0..count)
        .map_while(|_| {
            Some((reader.u32().ok()?, reader.u32().ok()? as usize)).and_then(|(checksum, size)| Some((checksum, reader.bytes(size).ok()?)))
        })
        .collect()
});

/// Finds out for every mode whether its blocks are large. The modes are at the end of the header, so they are read backwards.
fn read_mode_sizes(setup: &[u8]) -> Result<Vec<bool>> {
    let bit = |index: usize| setup[setup.len() - 1 - index / 8] >> (7 - index % 8) & 1;
    let bits = |start: usize, count: usize| (start..start + count).fold(0u32, |value, index| value << 1 | u32::from(bit(index)));
    let total = setup.len() * 8;
    let Some(framing) = (0..total).find(|&i| bit(i) != 0) else { bail!("invalid Vorbis headers") };
    // A mode has a bit for the size, 16 bits each for the window and transform types, which are 0, and 8 bits for the mapping.
    let start = framing + 1;
    let mut count = 0;
    let mut position = start;
    for number in 1..=64 {
        if position + 41 + 6 > total || bits(position, 8) > 63 || bits(position + 8, 16) != 0 || bits(position + 24, 16) != 0 {
            break;
        }
        position += 41;
        if bits(position, 6) + 1 == number {
            count = number as usize;
        }
    }
    if count == 0 {
        bail!("the Vorbis headers have no modes");
    }
    Ok((0..count).rev().map(|mode| bit(start + mode * 41 + 40) != 0).collect())
}

/// Puts packets into the pages of an Ogg file.
#[derive(Default)]
struct OggWriter {
    file: Vec<u8>,
    segments: Vec<u8>,
    content: Vec<u8>,
    position: u64,
    page: u32,
    last_page_is_open: bool,
}

impl OggWriter {
    fn packet(&mut self, data: &[u8], position: u64) {
        // Packets are kept whole if possible, so that every page has a position.
        if self.segments.len() + data.len() / 255 + 1 > 255 || self.content.len() > 4096 {
            self.flush(false);
        }
        let mut rest = data;
        loop {
            if self.segments.len() == 255 {
                // Only the setup header is that long.
                self.write_page(u64::MAX, 0);
            }
            let size = rest.len().min(255);
            self.segments.push(size as u8);
            self.content.extend(&rest[..size]);
            rest = &rest[size..];
            if size < 255 {
                break;
            }
        }
        self.position = position;
    }

    fn flush(&mut self, is_last: bool) {
        if !self.segments.is_empty() || is_last {
            self.write_page(self.position, if is_last { 4 } else { 0 });
        }
    }

    fn write_page(&mut self, position: u64, flags: u8) {
        static TABLE: [u32; 256] = {
            let mut table = [0; 256];
            let mut i = 0;
            while i < 256 {
                let mut value = (i as u32) << 24;
                let mut bit = 0;
                while bit < 8 {
                    value = value << 1 ^ if value & 0x8000_0000 != 0 { 0x04C1_1DB7 } else { 0 };
                    bit += 1;
                }
                table[i] = value;
                i += 1;
            }
            table
        };
        let is_continued = self.page > 0 && self.last_page_is_open;
        let start = self.file.len();
        self.file.extend(b"OggS\0");
        self.file.push(flags | if self.page == 0 { 2 } else { 0 } | u8::from(is_continued));
        self.file.extend(position.to_le_bytes());
        self.file.extend(1u32.to_le_bytes());
        self.file.extend(self.page.to_le_bytes());
        self.file.extend([0; 4]);
        self.file.push(self.segments.len() as u8);
        self.file.append(&mut self.segments);
        self.file.append(&mut self.content);
        let checksum = self.file[start..].iter().fold(0u32, |sum, &byte| sum << 8 ^ TABLE[(sum >> 24) as usize ^ usize::from(byte)]);
        self.file[start + 22..start + 26].copy_from_slice(&checksum.to_le_bytes());
        self.last_page_is_open = position == u64::MAX;
        self.page += 1;
    }
}

/// Finds the frames, which have padding between them.
fn mpeg_frames(data: &[u8]) -> Result<Vec<&[u8]>> {
    let mut frames = Vec::new();
    let mut position = 0;
    while position + 4 <= data.len() {
        let header = u32::from_be_bytes([data[position], data[position + 1], data[position + 2], data[position + 3]]);
        let Some(size) = mpeg_frame_size(header) else {
            position += 1;
            continue;
        };
        let end = (position + size).min(data.len());
        frames.push(&data[position..end]);
        position = end;
    }
    if frames.is_empty() {
        bail!("the sound has no MPEG frames");
    }
    Ok(frames)
}

fn mpeg_frame_size(header: u32) -> Option<usize> {
    if header >> 21 != 0x7FF {
        return None;
    }
    let (version, layer) = (header >> 19 & 3, header >> 17 & 3);
    let (bit_rate, sample_rate) = ((header >> 12 & 15) as usize, (header >> 10 & 3) as usize);
    if version == 1 || layer == 0 || bit_rate == 0 || bit_rate == 15 || sample_rate == 3 {
        return None;
    }
    let is_first_version = version == 3;
    let rates: [usize; 14] = match (is_first_version, layer) {
        (true, 3) => [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        (true, 2) => [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        (true, _) => [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        (false, 3) => [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        (false, _) => [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    };
    let bit_rate = rates[bit_rate - 1] * 1000;
    let sample_rate = [44100, 48000, 32000][sample_rate] >> [2, 0, 1, 0][version as usize];
    let padding = (header >> 9 & 1) as usize;
    Some(match layer {
        3 => (12 * bit_rate / sample_rate + padding) * 4,
        1 if !is_first_version => 72 * bit_rate / sample_rate + padding,
        _ => 144 * bit_rate / sample_rate + padding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_vorbis_headers_have_modes() {
        assert!(VORBIS_HEADERS.len() > 100);
        for (checksum, setup) in VORBIS_HEADERS.iter() {
            let modes = read_mode_sizes(setup).unwrap();
            assert!(modes.len() <= 2, "{checksum:x}: {modes:?}");
            assert_eq!(modes, [false, true][..modes.len()], "{checksum:x}");
        }
    }

    #[test]
    fn pages_have_valid_checksums() {
        let mut writer = OggWriter::default();
        writer.packet(&[1; 30], 0);
        writer.flush(false);
        // Longer than one page can be.
        writer.packet(&[2; 70000], 5);
        writer.flush(true);
        let mut position = 0;
        let mut content = 0;
        let mut pages = 0;
        while position < writer.file.len() {
            let page = &writer.file[position..];
            assert_eq!(&page[..4], b"OggS");
            let count = usize::from(page[26]);
            content += page[27..27 + count].iter().map(|&s| usize::from(s)).sum::<usize>();
            position += 27 + count + page[27..27 + count].iter().map(|&s| usize::from(s)).sum::<usize>();
            pages += 1;
        }
        assert_eq!((content, pages), (70030, 3));
    }

    #[test]
    fn padding_between_mpeg_frames_is_removed() {
        // 128 kbit/s at 44100 Hz: 417 bytes per frame
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 1);
        let mut data = frame.clone();
        data.extend([0; 3]);
        data.extend(&frame);
        assert_eq!(mpeg_frames(&data).unwrap().concat().len(), 834);
    }

    fn stream(channels: usize, samples: usize, vorbis_setup: Option<u32>) -> Stream {
        Stream { sample_rate: 8000, channels, samples, vorbis_setup, coefficients: Vec::new() }
    }

    #[test]
    fn nothing_follows_after_the_end_of_vorbis_sounds() {
        // Every packet is empty and has a small block, which gives 128 samples together with the one before.
        let data: Vec<u8> = (0..20).flat_map(|_| [1, 0, 0]).collect();
        for &checksum in VORBIS_HEADERS.keys() {
            for (samples, packets) in [(300, 2), (384, 2), (385, 3)] {
                // Many of the headers join two channels, so they are not valid for one.
                let file = stream(2, samples, Some(checksum)).vorbis_file(&data).unwrap();
                assert_eq!(ogg_length(&file), Some(samples));
                // The first two packets are in the page before.
                let last = file.windows(4).rposition(|part| part == b"OggS").unwrap();
                assert_eq!((file[last + 5], usize::from(file[last + 26])), (4, packets), "{checksum:x}: {samples}");
                let sound = Sound { extension: "ogg", data: file.into(), length: Some(samples) };
                assert_eq!(to_wave(sound).unwrap().data.len(), 44 + samples * 4, "{checksum:x}");
            }
        }
    }

    #[test]
    fn channels_of_ima_sounds_alternate() {
        for channels in [1, 2, 3, 6] {
            let run = if channels > 2 { 2 } else { 4 };
            // Each channel starts with another sample, and all of its steps are zero.
            let channel = |c: usize| [&(c as i16 * 100 + 7).to_le_bytes()[..], &[0; 34]].concat();
            let block: Vec<u8> =
                (0..36 / run).flat_map(|i| (0..channels).flat_map(move |c| channel(c)[i * run..][..run].to_vec())).collect();
            let samples = stream(channels, 64, None).decode_ima(&block);
            for (i, sample) in samples.iter().enumerate() {
                assert_eq!(*sample, (i % channels) as i16 * 100 + 7, "{channels} channels, sample {i}");
            }
        }
    }

    #[test]
    fn waves_have_headers() {
        let file = stream(2, 3, None).wave_16(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(file.len(), 44 + 12);
        assert_eq!(decode(file.into()).unwrap().extension, "wav");
    }
}
