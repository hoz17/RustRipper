//! Decodes videos with the decoders of Windows.

use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use std::time::Duration;

use ripper_core::io::Bytes;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_I8;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, HSTRING, Interface, Result};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const WHOLE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

pub struct Frame {
    pub time: Duration,
    pub width: usize,
    pub height: usize,
    /// Four bytes for every pixel: red, green, blue and 255.
    pub pixels: Vec<u8>,
}

/// Reads either the pictures or the sound of a video.
pub struct VideoReader {
    reader: IMFSourceReader,
    stream: u32,
    width: usize,
    height: usize,
    stride: i32,
    /// The part of the pictures which is meant to be seen: left, top, width and height.
    visible: [usize; 4],
    pub channels: u16,
    pub rate: u32,
}

pub fn duration(reader: &VideoReader) -> Duration {
    // SAFETY: The value is a number if the attribute exists.
    let ticks = unsafe {
        reader
            .reader
            .GetPresentationAttribute(WHOLE, &MF_PD_DURATION)
            .map(|value| value.Anonymous.Anonymous.Anonymous.uhVal)
            .unwrap_or_default()
    };
    ticks_to_time(ticks as i64)
}

/// Windows counts in steps of 100 nanoseconds.
fn ticks_to_time(ticks: i64) -> Duration {
    Duration::from_nanos(ticks.max(0) as u64 * 100)
}

fn media_type(major: GUID, sub: GUID) -> Result<IMFMediaType> {
    // SAFETY: These calls have no conditions.
    unsafe {
        let result = MFCreateMediaType()?;
        result.SetGUID(&MF_MT_MAJOR_TYPE, &major)?;
        result.SetGUID(&MF_MT_SUBTYPE, &sub)?;
        Ok(result)
    }
}

impl VideoReader {
    pub fn pictures(data: &Bytes, extension: &str) -> Result<Self> {
        Self::open(data, extension, VIDEO)
    }

    /// An error means that the video has no sound.
    pub fn sound(data: &Bytes, extension: &str) -> Result<Self> {
        Self::open(data, extension, AUDIO)
    }

    fn open(data: &Bytes, extension: &str, stream: u32) -> Result<Self> {
        // SAFETY: The data is copied by the first call, and all objects count their users.
        unsafe {
            // It does not matter if the thread was prepared before.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
            let memory = SHCreateMemStream(Some(data)).ok_or_else(windows::core::Error::from_thread)?;
            let bytes = MFCreateMFByteStreamOnStream(&memory)?;
            let content = match extension {
                "webm" => "video/webm",
                "avi" => "video/avi",
                "wmv" | "asf" => "video/x-ms-wmv",
                "mpg" | "mpeg" => "video/mpeg",
                _ => "video/mp4",
            };
            bytes.cast::<IMFAttributes>()?.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(content))?;
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            if let Some(attributes) = &attributes {
                attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            }
            let reader = MFCreateSourceReaderFromByteStream(&bytes, attributes.as_ref())?;
            reader.SetStreamSelection(ALL, false)?;
            reader.SetStreamSelection(stream, true)?;
            let wanted = match stream {
                VIDEO => media_type(MFMediaType_Video, MFVideoFormat_RGB32)?,
                _ => media_type(MFMediaType_Audio, MFAudioFormat_Float)?,
            };
            reader.SetCurrentMediaType(stream, None, &wanted)?;
            let mut result = Self { reader, stream, width: 0, height: 0, stride: 0, visible: [0; 4], channels: 0, rate: 0 };
            result.read_format()?;
            Ok(result)
        }
    }

    fn read_format(&mut self) -> Result<()> {
        // SAFETY: These calls only read attributes.
        unsafe {
            let format = self.reader.GetCurrentMediaType(self.stream)?;
            if self.stream == VIDEO {
                let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
                (self.width, self.height) = ((size >> 32) as usize, size as u32 as usize);
                self.stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(self.width as i32 * 4, |s| s as i32);
                let mut area = [0; 16];
                let native = self.reader.GetNativeMediaType(self.stream, 0)?;
                let has_area = [&format, &native].iter().any(|f| f.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok());
                let number = |at: usize| i32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]]) as usize;
                let area = [number(0) >> 16, number(4) >> 16, number(8), number(12)];
                let is_valid = area[2] > 0 && area[3] > 0 && area[0] + area[2] <= self.width && area[1] + area[3] <= self.height;
                self.visible = if has_area && is_valid { area } else { [0, 0, self.width, self.height] };
            } else {
                self.channels = format.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as u16;
                self.rate = format.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
            }
            Ok(())
        }
    }

    pub fn size(&self) -> [usize; 2] {
        [self.visible[2], self.visible[3]]
    }

    pub fn seek(&self, time: Duration) -> Result<()> {
        let ticks = (time.as_nanos() / 100) as i64;
        let value = PROPVARIANT_0_0 { vt: VT_I8, Anonymous: PROPVARIANT_0_0_0 { hVal: ticks }, ..Default::default() };
        let value = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: ManuallyDrop::new(value) } };
        // SAFETY: The type and the content of the value belong together.
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &value) }
    }

    /// The next part of the stream with its time, or nothing at the end.
    fn next_sample(&mut self) -> Result<Option<(Duration, IMFSample)>> {
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            // SAFETY: All pointers lead to variables which live longer than the call.
            unsafe { self.reader.ReadSample(self.stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))? };
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.read_format()?;
            }
            if let Some(sample) = sample {
                return Ok(Some((ticks_to_time(time), sample)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
        }
    }

    pub fn next_frame(&mut self) -> Result<Option<Frame>> {
        let Some((time, sample)) = self.next_sample()? else { return Ok(None) };
        let [left, top, width, height] = self.visible;
        let mut pixels = vec![255; width * height * 4];
        // SAFETY: Only as many bytes are read as the locked memory has.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let data = std::slice::from_raw_parts(start, length as usize);
            let stride = self.stride.unsigned_abs() as usize;
            for (row, target) in pixels.chunks_exact_mut((width * 4).max(1)).enumerate() {
                // Some pictures start with the lowest line.
                let row = if self.stride < 0 { self.height - 1 - top - row } else { top + row };
                let start = row * stride + left * 4;
                if let Some(source) = data.get(start..start + width * 4) {
                    for (target, source) in target.as_chunks_mut::<4>().0.iter_mut().zip(source.as_chunks::<4>().0) {
                        *target = [source[2], source[1], source[0], 255];
                    }
                }
            }
            buffer.Unlock()?;
        }
        Ok(Some(Frame { time, width, height, pixels }))
    }

    /// The next part of the sound. The values of all channels follow each other.
    pub fn next_sound(&mut self) -> Result<Option<Vec<f32>>> {
        let Some((_, sample)) = self.next_sample()? else { return Ok(None) };
        // SAFETY: Only as many bytes are read as the locked memory has.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut start, mut length) = (null_mut(), 0);
            buffer.Lock(&mut start, None, Some(&mut length))?;
            let data = std::slice::from_raw_parts(start, length as usize);
            let result = data.as_chunks::<4>().0.iter().map(|&b| f32::from_le_bytes(b)).collect();
            buffer.Unlock()?;
            Ok(Some(result))
        }
    }
}
