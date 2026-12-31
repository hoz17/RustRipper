//! The encryption of asset bundles in the Chinese version of Unity.
//!
//! It changes the numbers in LZ4 blocks, which say how much data follows and what is repeated, but not the data itself.
//! The key has 16 bytes, and the header of a bundle shows whether a key is right. How this works is known from
//! [UnityPy](https://github.com/K0lb3/UnityPy).

use std::array;

use aes::Aes128;
use aes::cipher::{BlockCipherEncrypt, KeyInit};

use crate::{Reader, Result};

const SIGNATURE: &[u8; 16] = b"#$unity3dchina!@";

/// What the header of an encrypted bundle has in addition
pub(crate) struct Lock {
    table: [u8; 16],
    table_key: [u8; 16],
    signature: [u8; 16],
    signature_key: [u8; 16],
}

impl Lock {
    pub fn read(reader: &mut Reader) -> Result<Self> {
        reader.u32()?;
        let (table, table_key) = (reader.array()?, reader.array()?);
        reader.u8()?;
        let (signature, signature_key) = (reader.array()?, reader.array()?);
        reader.u8()?;
        Ok(Self { table, table_key, signature, signature_key })
    }

    /// What decrypts the blocks, if the key is right
    pub fn open(&self, key: [u8; 16]) -> Option<Decryptor> {
        let cipher = Aes128::new(&key.into());
        let decrypt = |data: &[u8; 16], key: &[u8; 16]| -> [u8; 16] {
            let mut block = (*key).into();
            cipher.encrypt_block(&mut block);
            array::from_fn(|i| data[i] ^ block[i])
        };
        if decrypt(&self.signature, &self.signature_key) != *SIGNATURE {
            return None;
        }
        let table = decrypt(&self.table, &self.table_key);
        let half = |i: usize| if i.is_multiple_of(2) { table[i / 2] >> 4 } else { table[i / 2] & 15 };
        Some(Decryptor { digits: array::from_fn(half), offsets: array::from_fn(|i| half(16 + i % 4 * 4 + i / 4)) })
    }
}

/// Decrypts the blocks of a bundle.
pub(crate) struct Decryptor {
    digits: [u8; 16],
    offsets: [u8; 16],
}

impl Decryptor {
    /// Decrypts a block with its number in the bundle. If the data is damaged, the decompression fails afterwards.
    pub fn decrypt(&self, data: &mut [u8], number: usize) {
        let mut position = 0;
        let mut index = number;
        while self.decrypt_sequence(data, &mut position, index).is_some() {
            index += 1;
        }
    }

    /// Decrypts the numbers of a part of the block: some new data, and then a repetition of older data.
    fn decrypt_sequence(&self, data: &mut [u8], position: &mut usize, mut index: usize) -> Option<()> {
        let mut next = |position: &mut usize| {
            let byte = data.get_mut(*position)?;
            let offset = [index & 3, (index >> 2 & 3) + 4, (index >> 4 & 3) + 8, (index >> 6 & 3) + 12];
            let offset = offset.iter().map(|&i| self.offsets[i]).sum::<u8>();
            let digit = |old: u8| self.digits[usize::from(old)].wrapping_sub(offset) & 15;
            *byte = digit(*byte >> 4) << 4 | digit(*byte & 15);
            (*position, index) = (*position + 1, index + 1);
            Some(*byte)
        };
        let lengths = next(position)?;
        let mut length = usize::from(lengths >> 4);
        if length == 15 {
            loop {
                let more = next(position)?;
                length += usize::from(more);
                if more != 255 {
                    break;
                }
            }
        }
        *position += length;
        // The last part has no repetition.
        next(position)?;
        next(position)?;
        if lengths & 15 == 15 {
            while next(position)? == 255 {}
        }
        Some(())
    }
}
