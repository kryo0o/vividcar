//! A read-only, seekable view over an `.ncm` container's audio payload with the keystream removed.
//!
//! Decryption is applied lazily per read, so converting a large immersive track never materialises
//! the whole payload in memory and seeking is O(1). Reads use positional I/O, so the reader is
//! independent of any other handle on the same file.

use crate::ncm::keystream::NcmKeystream;
use crate::util::read_file_at;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

pub struct DecryptedReader {
    file: File,
    keystream: NcmKeystream,
    audio_offset: u64,
    length: u64,
    pos: u64,
}

impl DecryptedReader {
    pub(crate) fn new(file: File, keystream: NcmKeystream, audio_offset: u64, length: u64) -> Self {
        Self {
            file,
            keystream,
            audio_offset,
            length,
            pos: 0,
        }
    }
}

impl Read for DecryptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.length || buf.is_empty() {
            return Ok(0);
        }
        let to_read = buf.len().min((self.length - self.pos) as usize);
        let read = read_file_at(&self.file, self.audio_offset + self.pos, &mut buf[..to_read])?;
        if read == 0 {
            return Ok(0);
        }
        self.keystream.apply(&mut buf[..read], self.pos);
        self.pos += read as u64;
        Ok(read)
    }
}

impl Seek for DecryptedReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let target: i128 = match style {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.pos as i128 + n as i128,
            SeekFrom::End(n) => self.length as i128 + n as i128,
        };
        if target < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Attempted to seek before the start of the audio stream.",
            ));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}
