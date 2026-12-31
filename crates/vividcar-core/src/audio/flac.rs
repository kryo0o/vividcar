//! Reads the STREAMINFO block of a FLAC stream.

use std::io::{Read, Seek, SeekFrom};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlacStreamInfo {
    pub sample_rate: u32,
    pub channels: u32,
    pub bits_per_sample: u32,
    pub total_samples: u64,
}

impl FlacStreamInfo {
    pub fn duration_secs(&self) -> Option<f64> {
        (self.sample_rate > 0 && self.total_samples > 0)
            .then(|| self.total_samples as f64 / self.sample_rate as f64)
    }
}

/// Returns STREAMINFO, or `None` when the stream is not FLAC. Leaves the stream at its start.
pub fn read_flac_info<R: Read + Seek>(stream: &mut R) -> Option<FlacStreamInfo> {
    let length = stream.seek(SeekFrom::End(0)).ok()?;
    stream.seek(SeekFrom::Start(0)).ok()?;
    if length < 42 {
        return None;
    }

    let mut header = [0u8; 8];
    stream.read_exact(&mut header).ok()?;
    if &header[0..4] != b"fLaC" {
        return None;
    }

    // STREAMINFO must be the first block: 1 byte header + 3 bytes length, then 34 bytes.
    let block_type = header[4] & 0x7F;
    let block_len = ((header[5] as usize) << 16) | ((header[6] as usize) << 8) | header[7] as usize;
    if block_type != 0 || block_len < 34 {
        return None;
    }

    let mut info = [0u8; 34];
    stream.read_exact(&mut info).ok()?;
    let _ = stream.seek(SeekFrom::Start(0));

    // Bytes 10..17 pack sample rate (20), channels-1 (3), bits-1 (5) and total samples (36).
    let sample_rate = ((info[10] as u32) << 12) | ((info[11] as u32) << 4) | ((info[12] as u32) >> 4);
    let channels = (((info[12] >> 1) & 0x07) as u32) + 1;
    let bits_per_sample = ((((info[12] & 0x01) as u32) << 4) | ((info[13] >> 4) as u32)) + 1;
    let total_samples = (((info[13] & 0x0F) as u64) << 32)
        | ((info[14] as u64) << 24)
        | ((info[15] as u64) << 16)
        | ((info[16] as u64) << 8)
        | (info[17] as u64);

    Some(FlacStreamInfo {
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_streaminfo() {
        // fLaC + STREAMINFO block header (type 0, len 34, last) + 34 bytes
        let mut data = Vec::new();
        data.extend_from_slice(b"fLaC");
        data.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
        let mut info = [0u8; 34];
        // sample rate 48000 = 0xBB80, 8 channels (7), 24 bits (23), total samples 480000
        let packed: u64 = (48000u64 << 44) | (7u64 << 41) | (23u64 << 36) | 480_000u64;
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        data.extend_from_slice(&info);
        data.extend_from_slice(&[0u8; 16]);

        let parsed = read_flac_info(&mut Cursor::new(data)).unwrap();
        assert_eq!(parsed.sample_rate, 48000);
        assert_eq!(parsed.channels, 8);
        assert_eq!(parsed.bits_per_sample, 24);
        assert_eq!(parsed.total_samples, 480_000);
    }

    #[test]
    fn rejects_non_flac() {
        let mut data = b"not flac".to_vec();
        data.resize(100, 0);
        assert!(read_flac_info(&mut Cursor::new(data)).is_none());
    }
}
