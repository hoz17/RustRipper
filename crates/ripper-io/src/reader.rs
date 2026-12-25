//! Reads numbers and texts from bytes, in both byte orders. Reading behind the end is an error, not a panic.

use crate::{Error, Result};

/// Reads numbers and strings from a slice.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    data: &'a [u8],
    position: usize,
    pub big_endian: bool,
}

macro_rules! numbers {
    ($($name:ident $type:ty),*) => {
        $(pub fn $name(&mut self) -> Result<$type> {
            let bytes = self.array()?;
            Ok(if self.big_endian { <$type>::from_be_bytes(bytes) } else { <$type>::from_le_bytes(bytes) })
        })*
    };
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8], big_endian: bool) -> Self {
        Self { data, position: 0, big_endian }
    }

    pub fn little(data: &'a [u8]) -> Self {
        Self::new(data, false)
    }

    pub fn big(data: &'a [u8]) -> Self {
        Self::new(data, true)
    }

    numbers!(u16 u16, i16 i16, u32 u32, i32 i32, u64 u64, i64 i64, f32 f32, f64 f64);

    pub fn position(&self) -> usize {
        self.position
    }

    /// Goes to a position from the start. A position behind the end is an error.
    pub fn seek(&mut self, position: usize) -> Result<()> {
        if position > self.data.len() {
            return Err(self.end_of_data(position - self.data.len()));
        }
        self.position = position;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// The count of bytes up to the end.
    pub fn remaining(&self) -> usize {
        self.data.len() - self.position
    }

    /// All bytes, not only the remaining ones.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    fn end_of_data(&self, missing: usize) -> Error {
        Error::new(format!("{missing} bytes are missing at offset {} of {}", self.position, self.data.len()))
    }

    /// The next bytes, without a copy.
    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let rest = &self.data[self.position..];
        if count > rest.len() {
            return Err(self.end_of_data(count - rest.len()));
        }
        self.position += count;
        Ok(&rest[..count])
    }

    /// The next bytes as an array of a fixed size.
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().expect("the slice has this length"))
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    pub fn bool(&mut self) -> Result<bool> {
        Ok(self.u8()? != 0)
    }

    /// The number of elements which follow. Every element needs at least `element_size` bytes, so wrong numbers do not reserve much memory.
    pub fn count(&mut self, element_size: usize) -> Result<usize> {
        let count = self.i32()?;
        match usize::try_from(count) {
            Ok(count) if count.saturating_mul(element_size) <= self.remaining() => Ok(count),
            _ => Err(Error::new(format!("{count} elements do not fit in the {} bytes at offset {}", self.remaining(), self.position))),
        }
    }

    /// Skips bytes until the position is a multiple of `alignment`.
    pub fn align(&mut self, alignment: usize) -> Result<()> {
        // Some files end without the padding.
        self.position = self.position.next_multiple_of(alignment).min(self.data.len());
        Ok(())
    }

    /// A string which ends with a zero byte.
    pub fn string_zero(&mut self) -> Result<String> {
        let rest = &self.data[self.position..];
        let length = rest.iter().position(|&b| b == 0).ok_or_else(|| self.end_of_data(1))?;
        self.position += length + 1;
        Ok(String::from_utf8_lossy(&rest[..length]).into_owned())
    }

    /// A string which starts with its length in 7-bit groups, as written by .NET.
    pub fn string_net(&mut self) -> Result<String> {
        let mut length = 0usize;
        for shift in (0..35).step_by(7) {
            let byte = self.u8()?;
            length |= usize::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Ok(String::from_utf8_lossy(self.bytes(length)?).into_owned());
            }
        }
        Err(Error::new("invalid string length"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_byte_orders() {
        let data = [1, 2, 3, 4, 5, 6];
        assert_eq!(Reader::big(&data).u32(), Ok(0x01020304));
        assert_eq!(Reader::little(&data).u32(), Ok(0x04030201));
    }

    #[test]
    fn missing_data_is_an_error() {
        let mut reader = Reader::little(&[1, 2]);
        assert!(reader.u32().is_err());
        assert_eq!(reader.u16(), Ok(0x0201));
        assert!(reader.string_zero().is_err());
    }

    #[test]
    fn unreasonable_counts_are_errors() {
        let mut data = vec![0xFF, 0xFF, 0xFF, 0x7F];
        data.resize(100, 0);
        assert!(Reader::little(&data).count(1).is_err());
        assert!(Reader::big(&[0xFF; 8]).count(0).is_err());
    }

    #[test]
    fn alignment_does_not_pass_the_end() {
        let mut reader = Reader::little(&[0; 6]);
        reader.bytes(5).unwrap();
        reader.align(4).unwrap();
        assert_eq!(reader.position(), 6);
    }
}
