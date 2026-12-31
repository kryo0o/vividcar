//! Codec/container identification from the leading bytes of a decrypted payload.
//!
//! An `.ncm` container does not record a trustworthy codec identifier: the metadata's `format`
//! field describes the store product (frequently "mp3" even for lossless purchases), so detection
//! runs on the decrypted payload itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioFormat {
    Unknown,
    Mp3,
    Flac,
    /// Dolby Digital Plus (E-AC-3), the codec used by NetEase immersive/surround tracks.
    Eac3,
    /// Legacy Dolby Digital (AC-3).
    Ac3,
    Aac,
    Ogg,
    Wav,
    Mp4,
}

impl AudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => ".mp3",
            AudioFormat::Flac => ".flac",
            AudioFormat::Mp4 => ".m4a",
            AudioFormat::Eac3 => ".eac3",
            AudioFormat::Ac3 => ".ac3",
            AudioFormat::Aac => ".aac",
            AudioFormat::Ogg => ".ogg",
            AudioFormat::Wav => ".wav",
            AudioFormat::Unknown => ".bin",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "MP3",
            AudioFormat::Flac => "FLAC",
            AudioFormat::Eac3 => "E-AC-3",
            AudioFormat::Ac3 => "AC-3",
            AudioFormat::Aac => "AAC",
            AudioFormat::Ogg => "Ogg",
            AudioFormat::Wav => "WAV",
            AudioFormat::Mp4 => "MP4",
            AudioFormat::Unknown => "unknown",
        }
    }
}

/// Bytes needed to make a confident determination.
pub const SNIFF_LENGTH: usize = 64;

/// Identifies a payload from its leading bytes.
pub fn detect(head: &[u8]) -> (AudioFormat, Option<String>) {
    if head.len() < 4 {
        return (AudioFormat::Unknown, None);
    }

    // FLAC: "fLaC"
    if &head[0..4] == b"fLaC" {
        return (AudioFormat::Flac, None);
    }
    // Ogg: "OggS"
    if &head[0..4] == b"OggS" {
        return (AudioFormat::Ogg, None);
    }
    // RIFF/WAVE
    if &head[0..4] == b"RIFF" {
        return (AudioFormat::Wav, None);
    }
    // ISO base media ("....ftyp"): M4A/AAC-in-MP4.
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        return (AudioFormat::Mp4, None);
    }
    // ID3v2 tag in front of MPEG audio.
    if head.len() >= 3 && &head[0..3] == b"ID3" {
        return (AudioFormat::Mp3, None);
    }
    // Dolby sync word 0x0B77 — shared by AC-3 and E-AC-3.
    if head[0] == 0x0B && head[1] == 0x77 {
        if head.len() < 6 {
            return (AudioFormat::Eac3, None);
        }
        // bsid sits at bit 40 of the frame, which is the top five bits of byte 5.
        let bsid = head[5] >> 3;
        if (11..=16).contains(&bsid) {
            return (AudioFormat::Eac3, Some(format!("E-AC-3 (bsid={bsid})")));
        }
        if bsid <= 8 {
            return (AudioFormat::Ac3, Some(format!("AC-3 (bsid={bsid})")));
        }
        return (AudioFormat::Eac3, Some(format!("Dolby, unrecognised bsid={bsid}")));
    }
    // MPEG audio frame sync: 11 set bits, not an ADTS header.
    if head[0] == 0xFF && (head[1] & 0xE0) == 0xE0 {
        let is_adts = (head[1] & 0xF6) == 0xF0;
        if is_adts {
            return (AudioFormat::Aac, None);
        }
        let version_bits = (head[1] >> 3) & 0x03;
        let layer_bits = (head[1] >> 1) & 0x03;
        if version_bits != 0x01 && layer_bits != 0x00 {
            return (AudioFormat::Mp3, None);
        }
    }

    (AudioFormat::Unknown, None)
}

/// Stricter signature test for the payload-start scan.
///
/// The basic detector accepts an 11-bit MPEG sync word, which occurs by chance roughly once every
/// 2 KB of random data — inside a 64 MB scan that is a guaranteed false start. Here MPEG/ADTS
/// candidates are only accepted when the frame header parses and the *next* frame's sync word sits
/// exactly where the first frame says it should. FLAC/Ogg/WAV/MP4 have 4-8 byte magics and need no
/// extra proof.
pub fn detect_scan_signature(rest: &[u8]) -> Option<AudioFormat> {
    if rest.len() < 4 {
        return None;
    }
    if &rest[0..4] == b"fLaC" {
        return Some(AudioFormat::Flac);
    }
    if &rest[0..4] == b"OggS" {
        return Some(AudioFormat::Ogg);
    }
    if &rest[0..4] == b"RIFF" {
        return Some(AudioFormat::Wav);
    }
    if rest.len() >= 8 && &rest[4..8] == b"ftyp" {
        return Some(AudioFormat::Mp4);
    }
    if rest.len() >= 3 && &rest[0..3] == b"ID3" {
        return Some(AudioFormat::Mp3);
    }
    if rest[0] == 0xFF && (rest[1] & 0xE0) == 0xE0 {
        if (rest[1] & 0xF6) == 0xF0 {
            return validate_adts(rest).then_some(AudioFormat::Aac);
        }
        return validate_mp3(rest).then_some(AudioFormat::Mp3);
    }
    None
}

fn validate_adts(rest: &[u8]) -> bool {
    if rest.len() < 7 {
        return false;
    }
    let frame_len = (((rest[3] & 0x03) as usize) << 11) | ((rest[4] as usize) << 3) | ((rest[5] >> 5) as usize);
    let header_len = if rest[1] & 0x01 == 1 { 7 } else { 9 };
    if frame_len < header_len + 2 || rest.len() < frame_len + 2 {
        return false;
    }
    rest[frame_len] == 0xFF && (rest[frame_len + 1] & 0xF6) == 0xF0
}

fn validate_mp3(rest: &[u8]) -> bool {
    let Some(len) = mp3_frame_length(rest) else {
        return false;
    };
    if len < 24 || rest.len() < len + 4 {
        return false;
    }
    mp3_frame_length(&rest[len..]).is_some()
}

fn mp3_frame_length(h: &[u8]) -> Option<usize> {
    if h.len() < 4 || h[0] != 0xFF || (h[1] & 0xE0) != 0xE0 {
        return None;
    }
    let version = (h[1] >> 3) & 0x03; // 0=2.5, 2=MPEG2, 3=MPEG1
    let layer = (h[1] >> 1) & 0x03; // 3=I, 2=II, 1=III
    if version == 1 || layer == 0 {
        return None;
    }
    let br_index = ((h[2] >> 4) & 0x0F) as usize;
    let sr_index = ((h[2] >> 2) & 0x03) as usize;
    let padding = ((h[2] >> 1) & 0x01) as usize;
    if br_index == 0 || br_index == 15 || sr_index == 3 {
        return None;
    }

    const BR_V1_L1: [u32; 16] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0];
    const BR_V1_L2: [u32; 16] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0];
    const BR_V1_L3: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const BR_V2_L1: [u32; 16] = BR_V1_L1;
    const BR_V2_L23: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];

    let bitrate_kbps = match (version, layer) {
        (3, 3) => BR_V1_L1[br_index],
        (3, 2) => BR_V1_L2[br_index],
        (3, 1) => BR_V1_L3[br_index],
        (_, 3) => BR_V2_L1[br_index],
        _ => BR_V2_L23[br_index],
    };
    if bitrate_kbps == 0 {
        return None;
    }

    let sample_rate = match version {
        3 => [44100u32, 48000, 32000][sr_index],
        2 => [22050, 24000, 16000][sr_index],
        _ => [11025, 12000, 8000][sr_index],
    };

    let bitrate = bitrate_kbps as usize * 1000;
    let len = match layer {
        3 => (12 * bitrate / sample_rate as usize + padding) * 4,
        2 => 144 * bitrate / sample_rate as usize + padding,
        _ => {
            let samples = if version == 3 { 1152 } else { 576 };
            samples / 8 * bitrate / sample_rate as usize + padding
        }
    };
    (len >= 24).then_some(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_magics() {
        assert_eq!(detect(b"fLaC\0\0\0\0").0, AudioFormat::Flac);
        assert_eq!(detect(b"OggS\0\0\0\0").0, AudioFormat::Ogg);
        assert_eq!(detect(b"RIFF\0\0\0\0WAVE").0, AudioFormat::Wav);
        assert_eq!(detect(b"\0\0\0\x18ftypM4A ").0, AudioFormat::Mp4);
        assert_eq!(detect(b"ID3\x03\0\0\0\0\0\0").0, AudioFormat::Mp3);
        assert_eq!(detect(b"\x0b\x77\x00\x00\x00\x80").0, AudioFormat::Eac3);
        assert_eq!(detect(b"\x0b\x77\x00\x00\x00\x40").0, AudioFormat::Ac3);
        assert_eq!(detect(b"\xff\xfb\x90\x00").0, AudioFormat::Mp3);
        assert_eq!(detect(b"\xff\xf1\x50\x80").0, AudioFormat::Aac);
        assert_eq!(detect(b"junk").0, AudioFormat::Unknown);
    }

    #[test]
    fn adts_bsid_is_read_from_the_right_bit_offset() {
        // bsid 16 -> 0b10000 at top of byte 5.
        let (fmt, detail) = detect(&[0x0b, 0x77, 0, 0, 0, 16 << 3]);
        assert_eq!(fmt, AudioFormat::Eac3);
        assert_eq!(detail.as_deref(), Some("E-AC-3 (bsid=16)"));
    }

    #[test]
    fn scan_signature_rejects_random_mpeg_sync() {
        // A single 0xFF 0xFB followed by garbage is not a confirmed MPEG frame.
        let mut data = vec![0u8; 64];
        data[0] = 0xFF;
        data[1] = 0xFB;
        data[2] = 0x90;
        data[3] = 0x00;
        assert_eq!(detect_scan_signature(&data), None);
    }

    #[test]
    fn scan_signature_accepts_two_real_mpeg_frames() {
        // MPEG1 Layer III, 128 kbps, 44100 Hz, no padding -> frame length 417 bytes.
        let frame = [0xFFu8, 0xFB, 0x90, 0x00];
        let mut data = vec![0u8; 417 * 2 + 16];
        data[0..4].copy_from_slice(&frame);
        data[417..421].copy_from_slice(&frame);
        assert_eq!(detect_scan_signature(&data), Some(AudioFormat::Mp3));
    }
}
