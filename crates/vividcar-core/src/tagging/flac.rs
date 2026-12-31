//! Rewrites a FLAC file's metadata section to carry Vorbis comments and an embedded cover.
//!
//! FLAC stores tags as metadata blocks ahead of the audio frames, so tagging means rebuilding that
//! block chain and copying the frames through untouched. SEEKTABLE entries stay valid across the
//! rewrite: FLAC defines their offsets relative to the first frame, not to the start of the file.

use crate::audio::image::probe_image;
use crate::error::{Error, Result};
use crate::tagging::tags::{CoverArt, TrackTags};
use crate::util::{read_at_seek, stream_len};
use std::io::{Read, Seek, SeekFrom, Write};

const STREAMINFO: u8 = 0;
const PADDING: u8 = 1;
const APPLICATION: u8 = 2;
const SEEKTABLE: u8 = 3;
const VORBIS_COMMENT: u8 = 4;
const CUESHEET: u8 = 5;
const PICTURE: u8 = 6;

const MAX_BLOCK_LENGTH: usize = 0xFF_FFFF;
const PADDING_BYTES: usize = 8192;
const VENDOR: &str = "VividCar 1.0";

pub fn is_flac<R: Read + Seek>(stream: &mut R) -> bool {
    let Ok(length) = stream_len(stream) else {
        return false;
    };
    if length < 4 {
        return false;
    }
    let mut magic = [0u8; 4];
    read_at_seek(stream, 0, &mut magic).map(|n| n == 4).unwrap_or(false) && &magic == b"fLaC"
}

/// Lists the metadata blocks without rewriting anything: `(type, length, is_last)`.
pub fn list_blocks<R: Read + Seek>(flac: &mut R) -> Vec<(u8, usize, bool)> {
    let mut blocks = Vec::new();
    let Ok(length) = stream_len(flac) else {
        return blocks;
    };
    let mut magic = [0u8; 4];
    if read_at_seek(flac, 0, &mut magic).ok() != Some(4) || &magic != b"fLaC" {
        return blocks;
    }
    let mut pos = 4u64;
    let mut header = [0u8; 4];
    while pos + 4 <= length {
        if read_at_seek(flac, pos, &mut header).ok() != Some(4) {
            break;
        }
        let is_last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7F;
        let block_len = ((header[1] as usize) << 16) | ((header[2] as usize) << 8) | header[3] as usize;
        blocks.push((block_type, block_len, is_last));
        pos += 4;
        if pos + block_len as u64 > length {
            break;
        }
        pos += block_len as u64;
        if is_last {
            break;
        }
    }
    blocks
}

/// Writes `flac` to `destination` with fresh tags; frames are copied verbatim.
pub fn write_tagged<R: Read + Seek, W: Write>(flac: &mut R, destination: &mut W, tags: &TrackTags) -> Result<()> {
    let length = stream_len(flac)?;
    let mut magic = [0u8; 4];
    if read_at_seek(flac, 0, &mut magic)? != 4 || &magic != b"fLaC" {
        return Err(Error::invalid_data("Not a FLAC stream: the fLaC marker is missing."));
    }

    let mut stream_info: Option<Vec<u8>> = None;
    let mut preserved: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut first_frame_offset: Option<u64> = None;

    let mut pos = 4u64;
    let mut header = [0u8; 4];
    while pos + 4 <= length {
        if read_at_seek(flac, pos, &mut header)? != 4 {
            break;
        }
        let is_last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7F;
        let block_len = ((header[1] as usize) << 16) | ((header[2] as usize) << 8) | header[3] as usize;
        pos += 4;

        if pos + block_len as u64 > length {
            return Err(Error::invalid_data(format!(
                "FLAC metadata block {block_type} declares length {block_len}, which runs past the end of the stream."
            )));
        }
        let mut data = vec![0u8; block_len];
        if read_at_seek(flac, pos, &mut data)? != block_len {
            return Err(Error::invalid_data("Truncated FLAC metadata block."));
        }
        pos += block_len as u64;

        match block_type {
            STREAMINFO => stream_info = Some(data),
            // Existing comments and pictures are replaced; padding is dropped so the file does not
            // keep carrying dead space from a previous tagger.
            VORBIS_COMMENT | PICTURE | PADDING => {}
            APPLICATION | SEEKTABLE | CUESHEET => preserved.push((block_type, data)),
            _ => {}
        }

        if is_last {
            first_frame_offset = Some(pos);
            break;
        }
    }

    let stream_info = stream_info.ok_or_else(|| Error::invalid_data("FLAC stream has no STREAMINFO block, so it cannot be rewritten."))?;
    let first_frame_offset = first_frame_offset
        .ok_or_else(|| Error::invalid_data("FLAC metadata chain has no terminating last-block flag."))?;

    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::with_capacity(preserved.len() + 4);
    blocks.push((STREAMINFO, stream_info));
    blocks.extend(preserved);
    blocks.push((VORBIS_COMMENT, build_vorbis_comment(tags)));
    if let Some(cover) = &tags.cover {
        blocks.push((PICTURE, build_picture(cover)));
    }
    blocks.push((PADDING, vec![0u8; PADDING_BYTES]));

    destination.write_all(b"fLaC")?;
    for (i, (block_type, data)) in blocks.iter().enumerate() {
        if data.len() > MAX_BLOCK_LENGTH {
            return Err(Error::invalid_data(format!(
                "Metadata block {block_type} is {} bytes, exceeding the FLAC limit of {MAX_BLOCK_LENGTH}.",
                data.len()
            )));
        }
        let is_last = i == blocks.len() - 1;
        let out_header = [
            (if is_last { 0x80 } else { 0x00 }) | block_type,
            ((data.len() >> 16) & 0xFF) as u8,
            ((data.len() >> 8) & 0xFF) as u8,
            (data.len() & 0xFF) as u8,
        ];
        destination.write_all(&out_header)?;
        destination.write_all(data)?;
    }

    // Frames are copied verbatim, so the audio is untouched.
    flac.seek(SeekFrom::Start(first_frame_offset))?;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = flac.read(&mut buf)?;
        if n == 0 {
            break;
        }
        destination.write_all(&buf[..n])?;
    }
    Ok(())
}

/// Builds a Vorbis comment block. Its lengths are little-endian, unlike the rest of FLAC.
fn build_vorbis_comment(tags: &TrackTags) -> Vec<u8> {
    let mut pairs: Vec<(&str, String)> = Vec::new();
    let mut add = |key: &'static str, value: Option<&str>| {
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            pairs.push((key, v.to_owned()));
        }
    };

    add("TITLE", tags.title.as_deref());
    add("ARTIST", tags.artist.as_deref());
    add("ALBUM", tags.album.as_deref());
    add("ALBUMARTIST", tags.album_artist.as_deref().or(tags.artist.as_deref()));
    add("GENRE", tags.genre.as_deref());
    let year = tags.year.map(|y| y.to_string());
    add("DATE", year.as_deref());
    let track = tags.track_number.map(|t| t.to_string());
    add("TRACKNUMBER", track.as_deref());
    let total = tags.track_total.map(|t| t.to_string());
    add("TRACKTOTAL", total.as_deref());
    let disc = tags.disc_number.map(|d| d.to_string());
    add("DISCNUMBER", disc.as_deref());
    let music_id = tags.music_id.map(|m| m.to_string());
    add("NETEASE_MUSICID", music_id.as_deref());
    add("COMMENT", tags.comment.as_deref());
    // LYRICS carries the timestamped text that players synchronise against; UNSYNCEDLYRICS
    // carries the same words without timestamps for plain display.
    add("LYRICS", tags.lyrics.as_deref());
    add("UNSYNCEDLYRICS", tags.plain_lyrics.as_deref());
    add("ENCODER", Some(VENDOR));

    let mut out = Vec::new();
    out.extend_from_slice(&(VENDOR.len() as i32).to_le_bytes());
    out.extend_from_slice(VENDOR.as_bytes());
    out.extend_from_slice(&(pairs.len() as i32).to_le_bytes());
    for (key, value) in &pairs {
        let entry = format!("{key}={value}");
        out.extend_from_slice(&(entry.len() as i32).to_le_bytes());
        out.extend_from_slice(entry.as_bytes());
    }
    out
}

/// Builds a PICTURE block tied to the front cover.
fn build_picture(cover: &CoverArt) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&3i32.to_be_bytes()); // picture type: front cover

    let mime = cover.mime_type().as_bytes();
    out.extend_from_slice(&(mime.len() as i32).to_be_bytes());
    out.extend_from_slice(mime);

    let description = cover.description.as_deref().unwrap_or("").as_bytes();
    out.extend_from_slice(&(description.len() as i32).to_be_bytes());
    out.extend_from_slice(description);

    let info = probe_image(&cover.data, cover.format);
    out.extend_from_slice(&info.map(|i| i.width).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&info.map(|i| i.height).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&info.map(|i| i.depth_bits()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&0i32.to_be_bytes()); // indexed-colour palette size

    out.extend_from_slice(&(cover.data.len() as i32).to_be_bytes());
    out.extend_from_slice(&cover.data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::ImageFormat;
    use std::io::Cursor;

    /// Minimal FLAC: fLaC + STREAMINFO(34) + one fake frame.
    fn minimal_flac() -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(b"fLaC");
        data.extend_from_slice(&[0x80, 0, 0, 34]);
        let mut info = [0u8; 34];
        let packed: u64 = (44100u64 << 44) | (1u64 << 41) | (15u64 << 36) | 44100u64;
        info[10..18].copy_from_slice(&packed.to_be_bytes());
        data.extend_from_slice(&info);
        data.extend_from_slice(b"FRAME-DATA-1234");
        data
    }

    #[test]
    fn writes_comments_picture_and_keeps_frames() {
        let tags = TrackTags {
            title: Some("标题".into()),
            artist: Some("Artist".into()),
            lyrics: Some("[00:00.00]line".into()),
            plain_lyrics: Some("line".into()),
            cover: Some(CoverArt::new(vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0xFF, 0xD9], ImageFormat::Jpeg, "test")),
            ..Default::default()
        };
        let mut src = Cursor::new(minimal_flac());
        let mut out = Vec::new();
        write_tagged(&mut src, &mut out, &tags).unwrap();

        assert_eq!(&out[0..4], b"fLaC");
        let blocks = list_blocks(&mut Cursor::new(out.clone()));
        let types: Vec<u8> = blocks.iter().map(|b| b.0).collect();
        assert_eq!(types, vec![STREAMINFO, VORBIS_COMMENT, PICTURE, PADDING]);
        assert!(out.ends_with(b"FRAME-DATA-1234"));

        // The Vorbis comment must contain the UTF-8 title.
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("TITLE=标题"));
        assert!(text.contains("ENCODER=VividCar 1.0"));
        assert!(text.contains("UNSYNCEDLYRICS=line"));
    }

    #[test]
    fn rejects_non_flac() {
        let mut src = Cursor::new(b"not flac data".to_vec());
        let mut out = Vec::new();
        assert!(write_tagged(&mut src, &mut out, &TrackTags::default()).is_err());
    }
}
