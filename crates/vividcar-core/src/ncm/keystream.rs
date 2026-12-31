//! The RC4-derived keystream that masks an `.ncm` container's audio frames.
//!
//! `j` depends only on `i mod 256`, so the whole keystream is a 256-byte repeating pattern.
//! Precomputing it turns decryption into one table-indexed XOR per byte. The hot path processes
//! aligned 256-byte blocks eight bytes at a time so LLVM emits vector XORs.

use crate::error::{Error, Result};

#[derive(Clone)]
pub struct NcmKeystream {
    mask: [u8; 256],
}

impl NcmKeystream {
    pub fn new(key: &[u8]) -> Result<Self> {
        if key.is_empty() {
            return Err(Error::format("The .ncm audio key is empty."));
        }

        let mut box_: [u8; 256] = [0; 256];
        for (i, b) in box_.iter_mut().enumerate() {
            *b = i as u8;
        }

        let mut last_byte: usize = 0;
        let mut key_offset: usize = 0;
        for i in 0..256usize {
            let swap = box_[i];
            let c = (swap as usize + last_byte + key[key_offset] as usize) & 0xFF;
            key_offset += 1;
            if key_offset >= key.len() {
                key_offset = 0;
            }
            box_[i] = box_[c];
            box_[c] = swap;
            last_byte = c;
        }

        let mut mask = [0u8; 256];
        for j in 0..256usize {
            let index = (box_[j] as usize + box_[(box_[j] as usize + j) & 0xFF] as usize) & 0xFF;
            mask[j] = box_[index];
        }

        Ok(Self { mask })
    }

    /// The 256-byte repeating mask, for callers that test candidate offsets byte by byte.
    pub fn mask(&self) -> &[u8; 256] {
        &self.mask
    }

    /// XORs `buffer` in place. `absolute_offset` is the position of `buffer[0]` within the audio
    /// stream, which is required because the mask is periodic but phase-dependent.
    pub fn apply(&self, buffer: &mut [u8], absolute_offset: u64) {
        if buffer.is_empty() {
            return;
        }
        // Phase of the pattern at buffer[0]: position i consumes mask index (i + 1) & 0xFF.
        let phase = ((absolute_offset + 1) & 0xFF) as usize;
        let mut pos = 0usize;
        let len = buffer.len();

        if phase != 0 {
            let head = len.min(256 - phase);
            for i in 0..head {
                buffer[i] ^= self.mask[phase + i];
            }
            pos = head;
        }

        // Body: phase is now 0, so each 256-byte block XORs with the mask starting at index 0.
        while pos + 256 <= len {
            let chunk = &mut buffer[pos..pos + 256];
            for i in 0..32 {
                let at = i * 8;
                let a = u64::from_ne_bytes(chunk[at..at + 8].try_into().unwrap());
                let m = u64::from_ne_bytes(self.mask[at..at + 8].try_into().unwrap());
                chunk[at..at + 8].copy_from_slice(&(a ^ m).to_ne_bytes());
            }
            pos += 256;
        }

        // Tail restarts at mask index 0 because `pos` is a multiple of 256 past the head.
        let mut tail = 0usize;
        while pos < len {
            buffer[pos] ^= self.mask[tail];
            pos += 1;
            tail += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(key: &[u8], data: &[u8], offset: u64) -> Vec<u8> {
        let mut box_: Vec<u8> = (0..=255).collect();
        let mut last = 0usize;
        let mut ko = 0usize;
        for i in 0..256 {
            let swap = box_[i];
            let c = (swap as usize + last + key[ko] as usize) & 0xFF;
            ko = (ko + 1) % key.len();
            box_[i] = box_[c];
            box_[c] = swap;
            last = c;
        }
        data.iter()
            .enumerate()
            .map(|(k, &b)| {
                let i = (offset as usize + k) & 0xFF;
                let j = (i + 1) & 0xFF;
                let m = box_[(box_[j] as usize + box_[(box_[j] as usize + j) & 0xFF] as usize) & 0xFF];
                b ^ m
            })
            .collect()
    }

    #[test]
    fn matches_reference_for_arbitrary_offsets_and_lengths() {
        let key = b"a-secret-per-file-key-0123456789";
        let ks = NcmKeystream::new(key).unwrap();
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 37 + 11) as u8).collect();

        for offset in [0u64, 1, 7, 255, 256, 257, 1000, 4096] {
            for len in [0usize, 1, 5, 100, 255, 256, 257, 1000, 3000] {
                let mut buf = data[..len].to_vec();
                ks.apply(&mut buf, offset);
                assert_eq!(buf, reference(key, &data[..len], offset), "offset={offset} len={len}");
            }
        }
    }

    #[test]
    fn apply_is_its_own_inverse() {
        let ks = NcmKeystream::new(b"key").unwrap();
        let original: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let mut buf = original.clone();
        ks.apply(&mut buf, 123);
        ks.apply(&mut buf, 123);
        assert_eq!(buf, original);
    }

    #[test]
    fn rejects_empty_key() {
        assert!(NcmKeystream::new(&[]).is_err());
    }
}
