//! Small shared helpers: positional file reads and CRC-32.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};

/// Standard CRC-32 (IEEE 802.3 / zlib polynomial 0xEDB88320), matching the `.ncm` trailer field.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    !crc
}

/// Positional read from a `File` without touching the shared cursor.
///
/// Uses the OS positional-read API so concurrent readers (cover probe, tag writer, mp4 probe) can
/// share one handle safely and each read is a single syscall instead of seek + read.
#[cfg(windows)]
pub fn read_file_at(file: &File, mut pos: u64, mut buf: &mut [u8]) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    let mut total = 0usize;
    while !buf.is_empty() {
        let n = file.seek_read(buf, pos)?;
        if n == 0 {
            break;
        }
        total += n;
        pos += n as u64;
        buf = &mut buf[n..];
    }
    Ok(total)
}

#[cfg(unix)]
pub fn read_file_at(file: &File, mut pos: u64, mut buf: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut total = 0usize;
    while !buf.is_empty() {
        let n = file.read_at(buf, pos)?;
        if n == 0 {
            break;
        }
        total += n;
        pos += n as u64;
        buf = &mut buf[n..];
    }
    Ok(total)
}

/// Positional read over any `Read + Seek` source. Restores nothing; callers own the cursor.
pub fn read_at_seek<R: Read + Seek>(reader: &mut R, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
    reader.seek(SeekFrom::Start(pos))?;
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

/// Length of a `Read + Seek` source, leaving the cursor at the start.
pub fn stream_len<R: Read + Seek>(reader: &mut R) -> io::Result<u64> {
    let end = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }
}
