//! Minimal ISO-BMFF reader that recovers the audio sample entry's coding name.
//!
//! This exists because the codec tag is the only trustworthy statement about what an immersive
//! `.ncm` payload actually holds: the container's own metadata calls every store product "m4a", and
//! ffmpeg reports `codec_name=unknown` for tags it does not implement (AVS3-P3, for example).

use crate::util::{read_at_seek, stream_len};
use std::io::{Read, Seek};

#[derive(Clone, Debug, PartialEq)]
pub struct Mp4AudioTrack {
    pub codec_fourcc: String,
    pub codec_name: String,
    pub channels: u32,
    pub sample_size: u32,
    pub sample_rate: u32,
    pub duration_secs: Option<f64>,
}

fn known_codec_name(fourcc: &str) -> String {
    let name = match fourcc {
        "av3a" => "AVS3-P3 (Audio Vivid / 菁彩声)",
        "ec-3" => "Dolby Digital Plus (E-AC-3)",
        "ac-3" | "dac3" => "Dolby Digital (AC-3)",
        "dec3" => "Dolby Digital Plus (E-AC-3)",
        "mp4a" => "MPEG-4 Audio (AAC)",
        "alac" => "Apple Lossless (ALAC)",
        "fLaC" | "flac" => "FLAC",
        "Opus" | "opus" => "Opus",
        "twos" => "PCM (big-endian)",
        "sowt" => "PCM (little-endian)",
        "lpcm" => "PCM",
        "samr" => "AMR",
        "dtsc" => "DTS",
        "dtsh" => "DTS-HD",
        "dtsl" => "DTS-HD Master Audio",
        "mlpa" => "Dolby TrueHD",
        _ => return format!("unknown ({fourcc})"),
    };
    name.to_owned()
}

#[derive(Clone, Copy, Debug)]
pub struct BoxHeader {
    pub start: u64,
    pub size: u64,
    pub header_size: u64,
    pub box_type: [u8; 4],
}

impl BoxHeader {
    pub fn type_str(&self) -> String {
        String::from_utf8_lossy(&self.box_type).into_owned()
    }

    pub fn payload_start(&self) -> u64 {
        self.start + self.header_size
    }

    pub fn payload_end(&self) -> u64 {
        self.start + self.size
    }

    pub fn next(&self) -> u64 {
        self.start + self.size
    }
}

pub fn is_printable_type(t: &[u8; 4]) -> bool {
    t.iter().all(|&c| (0x20..=0x7E).contains(&c))
}

/// Reads a box header at `position`, bounded by `end`.
pub fn read_box_header<R: Read + Seek>(reader: &mut R, position: u64, end: u64) -> Option<BoxHeader> {
    if position + 8 > end {
        return None;
    }
    let mut header = [0u8; 16];
    if read_at_seek(reader, position, &mut header[..8]).ok()? != 8 {
        return None;
    }
    let mut size = u32::from_be_bytes(header[0..4].try_into().unwrap()) as u64;
    let box_type: [u8; 4] = header[4..8].try_into().unwrap();
    let mut header_size = 8u64;

    if size == 1 {
        if read_at_seek(reader, position + 8, &mut header[8..16]).ok()? != 8 {
            return None;
        }
        size = u64::from_be_bytes(header[8..16].try_into().unwrap());
        header_size = 16;
    } else if size == 0 {
        size = end - position;
    }

    if !is_printable_type(&box_type) || size < header_size || position + size > end {
        return None;
    }

    Some(BoxHeader {
        start: position,
        size,
        header_size,
        box_type,
    })
}

/// Iterates direct children of the range `[start, end)`.
pub fn child_boxes<R: Read + Seek>(reader: &mut R, start: u64, end: u64) -> Vec<BoxHeader> {
    let mut boxes = Vec::new();
    let mut cursor = start;
    let mut guard = 0;
    while cursor < end && guard < 4096 {
        guard += 1;
        match read_box_header(reader, cursor, end) {
            Some(h) => {
                cursor = h.next();
                boxes.push(h);
            }
            None => break,
        }
    }
    boxes
}

fn is_container(t: &[u8; 4]) -> bool {
    matches!(t, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta")
}

/// Depth-first search for a box type inside `[start, end)`, descending into container boxes.
pub fn find_box<R: Read + Seek>(reader: &mut R, start: u64, end: u64, wanted: &[u8; 4]) -> Option<(u64, u64)> {
    let mut cursor = start;
    let mut guard = 0;
    while cursor < end && guard < 4096 {
        guard += 1;
        let h = read_box_header(reader, cursor, end)?;
        if &h.box_type == wanted {
            return Some((h.payload_start(), h.payload_end()));
        }
        if is_container(&h.box_type) {
            if let Some(found) = find_box(reader, h.payload_start(), h.payload_end(), wanted) {
                return Some(found);
            }
        }
        cursor = h.next();
    }
    None
}

fn read_u32_at<R: Read + Seek>(reader: &mut R, pos: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    (read_at_seek(reader, pos, &mut b).ok()? == 4).then(|| u32::from_be_bytes(b))
}

fn read_u64_at<R: Read + Seek>(reader: &mut R, pos: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    (read_at_seek(reader, pos, &mut b).ok()? == 8).then(|| u64::from_be_bytes(b))
}

/// Reads the first audio track, or `None` when the stream is not ISO-BMFF.
pub fn probe<R: Read + Seek>(reader: &mut R) -> Option<Mp4AudioTrack> {
    let length = stream_len(reader).ok()?;
    let (moov_start, moov_end) = find_box(reader, 0, length, b"moov")?;

    let movie_duration = read_duration_box(reader, moov_start, moov_end, b"mvhd");

    for trak in child_boxes(reader, moov_start, moov_end) {
        if &trak.box_type != b"trak" {
            continue;
        }
        if let Some(track) = probe_track(reader, trak.payload_start(), trak.payload_end(), movie_duration) {
            return Some(track);
        }
    }
    None
}

/// Reads timescale/duration from an `mvhd` or `mdhd` full box inside `[start, end)`.
fn read_duration_box<R: Read + Seek>(reader: &mut R, start: u64, end: u64, wanted: &[u8; 4]) -> Option<f64> {
    let (payload_start, _) = find_box(reader, start, end, wanted)?;
    let mut version = [0u8; 1];
    if read_at_seek(reader, payload_start, &mut version).ok()? != 1 {
        return None;
    }
    let (timescale, duration) = if version[0] == 1 {
        // version/flags(4) + creation(8) + modification(8) + timescale(4) + duration(8)
        let ts = read_u32_at(reader, payload_start + 4 + 16)?;
        let dur = read_u64_at(reader, payload_start + 4 + 20)?;
        (ts, dur)
    } else {
        // version/flags(4) + creation(4) + modification(4) + timescale(4) + duration(4)
        let ts = read_u32_at(reader, payload_start + 4 + 8)?;
        let dur = read_u32_at(reader, payload_start + 4 + 12)? as u64;
        (ts, dur)
    };
    (timescale != 0).then(|| duration as f64 / timescale as f64)
}

fn probe_track<R: Read + Seek>(
    reader: &mut R,
    trak_start: u64,
    trak_end: u64,
    movie_duration: Option<f64>,
) -> Option<Mp4AudioTrack> {
    let (mdia_start, mdia_end) = find_box(reader, trak_start, trak_end, b"mdia")?;

    // Only audio tracks are interesting.
    if let Some((hdlr_start, _)) = find_box(reader, mdia_start, mdia_end, b"hdlr") {
        let mut handler = [0u8; 4];
        if read_at_seek(reader, hdlr_start + 8, &mut handler).ok()? == 4 && &handler != b"soun" {
            return None;
        }
    }

    let (minf_start, minf_end) = find_box(reader, mdia_start, mdia_end, b"minf")?;
    let (stbl_start, stbl_end) = find_box(reader, minf_start, minf_end, b"stbl")?;
    let (stsd_start, _) = find_box(reader, stbl_start, stbl_end, b"stsd")?;

    // stsd payload: version(1)+flags(3) = 4 bytes, entry_count(4), then the sample entry boxes.
    if read_u32_at(reader, stsd_start + 4)? < 1 {
        return None;
    }

    let entry_start = stsd_start + 8;
    let mut entry_header = [0u8; 8];
    if read_at_seek(reader, entry_start, &mut entry_header).ok()? != 8 {
        return None;
    }
    let fourcc = String::from_utf8_lossy(&entry_header[4..8]).into_owned();

    // AudioSampleEntry: channelcount at +24, samplesize at +26, samplerate (16.16) at +32.
    let mut audio = [0u8; 12];
    if read_at_seek(reader, entry_start + 24, &mut audio).ok()? != 12 {
        return None;
    }
    let channels = u16::from_be_bytes([audio[0], audio[1]]) as u32;
    let sample_size = u16::from_be_bytes([audio[2], audio[3]]) as u32;
    let sample_rate = u32::from_be_bytes(audio[8..12].try_into().unwrap()) >> 16;

    let duration = read_duration_box(reader, mdia_start, mdia_end, b"mdhd").or(movie_duration);

    Some(Mp4AudioTrack {
        codec_name: known_codec_name(&fourcc),
        codec_fourcc: fourcc,
        channels,
        sample_size,
        sample_rate,
        duration_secs: duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn bx(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + payload.len());
        v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        v.extend_from_slice(kind);
        v.extend_from_slice(payload);
        v
    }

    fn full(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 4];
        body.extend_from_slice(payload);
        bx(kind, &body)
    }

    /// Builds a minimal audio-only MP4: ftyp + moov(mvhd, trak(mdia(hdlr, mdhd, minf(stbl(stsd))))) + mdat
    fn sample_mp4() -> Vec<u8> {
        let mut hdlr = vec![0u8; 12];
        hdlr[4..8].copy_from_slice(b"soun");
        let hdlr_box = full(b"hdlr", &hdlr);

        let mut mdhd = Vec::new();
        mdhd.extend_from_slice(&0u32.to_be_bytes()); // creation
        mdhd.extend_from_slice(&0u32.to_be_bytes()); // modification
        mdhd.extend_from_slice(&44100u32.to_be_bytes()); // timescale
        mdhd.extend_from_slice(&441000u32.to_be_bytes()); // duration = 10s
        let mdhd_box = full(b"mdhd", &mdhd);

        // AudioSampleEntry payload (28 bytes): reserved(6) data_ref(2) reserved(8) channels(2)
        // sample_size(2) pre_defined(2) reserved(2) sample_rate(4).
        let mut entry = vec![0u8; 28];
        entry[16..18].copy_from_slice(&8u16.to_be_bytes()); // channels = 8
        entry[18..20].copy_from_slice(&16u16.to_be_bytes()); // sample size
        entry[24..28].copy_from_slice(&(48000u32 << 16).to_be_bytes());
        let entry_box = bx(b"ec-3", &entry);

        let mut stsd = Vec::new();
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&entry_box);
        let stsd_box = full(b"stsd", &stsd);

        let stbl = bx(b"stbl", &stsd_box);
        let minf = bx(b"minf", &stbl);
        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&hdlr_box);
        mdia_payload.extend_from_slice(&mdhd_box);
        mdia_payload.extend_from_slice(&minf);
        let mdia = bx(b"mdia", &mdia_payload);
        let trak = bx(b"trak", &mdia);

        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&0u32.to_be_bytes());
        mvhd.extend_from_slice(&0u32.to_be_bytes());
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&5000u32.to_be_bytes());
        let mvhd_box = full(b"mvhd", &mvhd);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd_box);
        moov_payload.extend_from_slice(&trak);
        let moov = bx(b"moov", &moov_payload);
        let ftyp = bx(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
        let mdat = bx(b"mdat", &[0xAA; 32]);

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&mdat);
        out
    }

    #[test]
    fn probes_audio_track_from_mp4() {
        let mut cursor = Cursor::new(sample_mp4());
        let track = probe(&mut cursor).unwrap();
        assert_eq!(track.codec_fourcc, "ec-3");
        assert_eq!(track.channels, 8);
        assert_eq!(track.sample_size, 16);
        assert_eq!(track.sample_rate, 48000);
        assert!((track.duration_secs.unwrap() - 10.0).abs() < 1e-9);
    }

    #[test]
    fn returns_none_for_non_mp4() {
        let mut cursor = Cursor::new(b"not an mp4 file at all".to_vec());
        assert!(probe(&mut cursor).is_none());
    }
}
