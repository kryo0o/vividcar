//! Pulls the coded audio samples out of an ISO base media file into a raw elementary stream.
//!
//! This is the bridge that makes an external decoder usable for codecs no local library
//! implements. The reference AVS3-P3 decoder, for example, consumes a bare `.av3a` stream rather
//! than an MP4, so the samples have to be walked out of the sample tables first.

use crate::audio::mp4::{child_boxes, find_box, probe};
use crate::util::{read_at_seek, stream_len};
use std::io::{Read, Seek, Write};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4ExtractionResult {
    pub codec_fourcc: String,
    pub sample_count: u32,
    pub byte_count: u64,
}

/// Extracts the first audio track's samples, returning `None` when it is not ISO-BMFF or has no
/// readable sample table.
pub fn extract<R: Read + Seek, W: Write>(stream: &mut R, destination: &mut W) -> Option<Mp4ExtractionResult> {
    let length = stream_len(stream).ok()?;
    let track = probe(stream)?;
    let fourcc = track.codec_fourcc.clone();

    let (stbl_start, stbl_end) = find_audio_stbl(stream, length)?;
    let sizes = read_sample_sizes(stream, stbl_start, stbl_end);
    if sizes.is_empty() {
        return None;
    }
    let stsc = read_sample_to_chunk(stream, stbl_start, stbl_end);
    let chunk_offsets = read_chunk_offsets(stream, stbl_start, stbl_end);
    if stsc.is_empty() || chunk_offsets.is_empty() {
        return None;
    }

    let mut buffer = vec![0u8; 1 << 20];
    let mut total = 0u64;
    let mut sample_index = 0usize;
    let mut table_index = 0usize;

    for (chunk_index, &chunk_offset) in chunk_offsets.iter().enumerate() {
        if sample_index >= sizes.len() {
            break;
        }
        let chunk_number = chunk_index as u32 + 1;
        while table_index + 1 < stsc.len() && chunk_number >= stsc[table_index + 1].1 {
            table_index += 1;
        }
        let samples_per_chunk = stsc[table_index].0;
        let mut offset = chunk_offset;

        for _ in 0..samples_per_chunk {
            if sample_index >= sizes.len() {
                break;
            }
            let size = sizes[sample_index] as usize;
            if size == 0 {
                sample_index += 1;
                continue;
            }
            if size > buffer.len() {
                buffer.resize(size, 0);
            }
            let read = read_at_seek(stream, offset, &mut buffer[..size]).ok()?;
            if read != size {
                // A truncated table means the rest cannot be trusted.
                return Some(Mp4ExtractionResult {
                    codec_fourcc: fourcc,
                    sample_count: sample_index as u32,
                    byte_count: total,
                });
            }
            destination.write_all(&buffer[..size]).ok()?;
            total += size as u64;
            offset += size as u64;
            sample_index += 1;
        }
    }

    Some(Mp4ExtractionResult {
        codec_fourcc: fourcc,
        sample_count: sample_index as u32,
        byte_count: total,
    })
}

fn find_audio_stbl<R: Read + Seek>(stream: &mut R, length: u64) -> Option<(u64, u64)> {
    let (moov_start, moov_end) = find_box(stream, 0, length, b"moov")?;

    for trak in child_boxes(stream, moov_start, moov_end) {
        if &trak.box_type != b"trak" {
            continue;
        }
        let Some((mdia_start, mdia_end)) = find_box(stream, trak.payload_start(), trak.payload_end(), b"mdia") else {
            continue;
        };
        let Some((hdlr_start, _)) = find_box(stream, mdia_start, mdia_end, b"hdlr") else {
            continue;
        };
        let mut handler = [0u8; 4];
        if read_at_seek(stream, hdlr_start + 8, &mut handler).ok()? != 4 || &handler != b"soun" {
            continue;
        }
        let Some((minf_start, minf_end)) = find_box(stream, mdia_start, mdia_end, b"minf") else {
            continue;
        };
        if let Some(stbl) = find_box(stream, minf_start, minf_end, b"stbl") {
            return Some(stbl);
        }
    }
    None
}

fn read_sample_sizes<R: Read + Seek>(stream: &mut R, stbl_start: u64, stbl_end: u64) -> Vec<u32> {
    let Some((start, end)) = find_box(stream, stbl_start, stbl_end, b"stsz") else {
        return Vec::new();
    };
    let mut header = [0u8; 12];
    if read_at_seek(stream, start + 4, &mut header).ok() != Some(12) {
        return Vec::new();
    }
    let uniform_size = u32::from_be_bytes(header[0..4].try_into().unwrap());
    let count = i32::from_be_bytes(header[4..8].try_into().unwrap());
    if !(0..=1 << 26).contains(&count) {
        return Vec::new();
    }
    let count = count as usize;

    if uniform_size != 0 {
        return vec![uniform_size; count];
    }

    // stsz payload: version/flags(4), uniform sample size(4), sample count(4), then the table.
    let table_start = start + 12;
    if table_start + (count as u64) * 4 > end {
        return Vec::new();
    }

    let mut sizes = vec![0u32; count];
    let mut chunk = vec![0u8; count.min(4096) * 4];
    let mut index = 0usize;
    let mut position = table_start;
    while index < count {
        let batch = (count - index).min(chunk.len() / 4);
        let bytes = batch * 4;
        if read_at_seek(stream, position, &mut chunk[..bytes]).ok() != Some(bytes) {
            break;
        }
        for i in 0..batch {
            sizes[index + i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        index += batch;
        position += bytes as u64;
    }
    sizes
}

fn read_sample_to_chunk<R: Read + Seek>(stream: &mut R, stbl_start: u64, stbl_end: u64) -> Vec<(u32, u32)> {
    let mut entries = Vec::new();
    let Some((start, _)) = find_box(stream, stbl_start, stbl_end, b"stsc") else {
        return entries;
    };
    let mut count_bytes = [0u8; 4];
    if read_at_seek(stream, start + 4, &mut count_bytes).ok() != Some(4) {
        return entries;
    }
    let count = i32::from_be_bytes(count_bytes);
    if count <= 0 || count > 1 << 20 {
        return entries;
    }
    let mut entry = [0u8; 12];
    for i in 0..count as u64 {
        if read_at_seek(stream, start + 8 + i * 12, &mut entry).ok() != Some(12) {
            break;
        }
        let first_chunk = u32::from_be_bytes(entry[0..4].try_into().unwrap());
        let samples_per_chunk = u32::from_be_bytes(entry[4..8].try_into().unwrap());
        entries.push((samples_per_chunk, first_chunk));
    }
    entries
}

fn read_chunk_offsets<R: Read + Seek>(stream: &mut R, stbl_start: u64, stbl_end: u64) -> Vec<u64> {
    // co64 holds 64-bit offsets; stco holds 32-bit. Large immersive files can use either.
    if let Some((start, _)) = find_box(stream, stbl_start, stbl_end, b"co64") {
        return read_offsets(stream, start, 8);
    }
    if let Some((start, _)) = find_box(stream, stbl_start, stbl_end, b"stco") {
        return read_offsets(stream, start, 4);
    }
    Vec::new()
}

fn read_offsets<R: Read + Seek>(stream: &mut R, start: u64, width: u64) -> Vec<u64> {
    let mut count_bytes = [0u8; 4];
    if read_at_seek(stream, start + 4, &mut count_bytes).ok() != Some(4) {
        return Vec::new();
    }
    let count = i32::from_be_bytes(count_bytes);
    if count <= 0 || count > 1 << 26 {
        return Vec::new();
    }
    let mut offsets = Vec::with_capacity(count as usize);
    let mut entry = [0u8; 8];
    for i in 0..count as u64 {
        if read_at_seek(stream, start + 8 + i * width, &mut entry[..width as usize]).ok() != Some(width as usize) {
            break;
        }
        let value = if width == 8 {
            u64::from_be_bytes(entry)
        } else {
            u32::from_be_bytes(entry[0..4].try_into().unwrap()) as u64
        };
        offsets.push(value);
    }
    offsets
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

    fn mp4_with_samples(samples: &[&[u8]]) -> Vec<u8> {
        let mut hdlr = vec![0u8; 12];
        hdlr[4..8].copy_from_slice(b"soun");
        let hdlr_box = full(b"hdlr", &hdlr);

        let mut mdhd = Vec::new();
        mdhd.extend_from_slice(&[0u8; 8]);
        mdhd.extend_from_slice(&48000u32.to_be_bytes());
        mdhd.extend_from_slice(&48000u32.to_be_bytes());
        let mdhd_box = full(b"mdhd", &mdhd);

        let mut entry = vec![0u8; 28];
        entry[16..18].copy_from_slice(&2u16.to_be_bytes());
        entry[18..20].copy_from_slice(&16u16.to_be_bytes());
        entry[24..28].copy_from_slice(&(48000u32 << 16).to_be_bytes());
        let entry_box = bx(b"av3a", &entry);

        let mut stsd = Vec::new();
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&entry_box);
        let stsd_box = full(b"stsd", &stsd);

        let mut stsz = Vec::new();
        stsz.extend_from_slice(&0u32.to_be_bytes());
        stsz.extend_from_slice(&(samples.len() as u32).to_be_bytes());
        for s in samples {
            stsz.extend_from_slice(&(s.len() as u32).to_be_bytes());
        }
        let stsz_box = full(b"stsz", &stsz);

        let mut stsc = Vec::new();
        stsc.extend_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first chunk
        stsc.extend_from_slice(&(samples.len() as u32).to_be_bytes()); // samples per chunk
        stsc.extend_from_slice(&1u32.to_be_bytes());
        let stsc_box = full(b"stsc", &stsc);

        let mut stco = Vec::new();
        stco.extend_from_slice(&1u32.to_be_bytes());
        let offset_pos = stco.len();
        stco.extend_from_slice(&0u32.to_be_bytes()); // patched below
        let stco_box = full(b"stco", &stco);

        let mut stbl_payload = Vec::new();
        stbl_payload.extend_from_slice(&stsd_box);
        stbl_payload.extend_from_slice(&stsz_box);
        stbl_payload.extend_from_slice(&stsc_box);
        stbl_payload.extend_from_slice(&stco_box);
        let stbl = bx(b"stbl", &stbl_payload);
        let minf = bx(b"minf", &stbl);
        let mut mdia_payload = Vec::new();
        mdia_payload.extend_from_slice(&hdlr_box);
        mdia_payload.extend_from_slice(&mdhd_box);
        mdia_payload.extend_from_slice(&minf);
        let mdia = bx(b"mdia", &mdia_payload);
        let trak = bx(b"trak", &mdia);
        let moov = bx(b"moov", &trak);

        let ftyp = bx(b"ftyp", b"M4A \0\0\0\0");
        let mdat_payload: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();
        let mdat = bx(b"mdat", &mdat_payload);

        let mdat_payload_start = ftyp.len() + moov.len() + 8;
        let mut moov = moov;
        // Locate the stco payload: search for the stco box and patch its first offset.
        let stco_marker = b"stco";
        let pos = moov.windows(4).position(|w| w == stco_marker).unwrap();
        // box header(4 size + 4 type) + version/flags(4) + entry_count(4) then offset
        let offset_at = pos + 4 + 4 + 4;
        moov[offset_at..offset_at + 4].copy_from_slice(&(mdat_payload_start as u32).to_be_bytes());
        let _ = offset_pos;

        let mut out = Vec::new();
        out.extend_from_slice(&ftyp);
        out.extend_from_slice(&moov);
        out.extend_from_slice(&mdat);
        out
    }

    #[test]
    fn extracts_samples_in_order() {
        let mp4 = mp4_with_samples(&[b"aaaa", b"bbbbbb", b"cc"]);
        let mut cursor = Cursor::new(mp4);
        let mut out = Vec::new();
        let result = extract(&mut cursor, &mut out).unwrap();
        assert_eq!(result.codec_fourcc, "av3a");
        assert_eq!(result.sample_count, 3);
        assert_eq!(result.byte_count, 12);
        assert_eq!(out, b"aaaabbbbbbcc");
    }
}
