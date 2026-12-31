//! Writes an ID3v2.3 tag in front of an MPEG audio stream.
//!
//! ID3v2.3 with UTF-16 text is chosen over ID3v2.4/UTF-8 deliberately: it is the variant read
//! correctly by the widest range of players and by Windows' own tag readers, which matters because
//! NetEase titles and artists are frequently non-Latin.

use crate::error::Result;
use crate::tagging::tags::{CoverArt, TrackTags};
use crate::util::read_at_seek;
use std::io::{Read, Seek, SeekFrom, Write};

const HEADER_LENGTH: u64 = 10;
const BOM: [u8; 2] = [0xFF, 0xFE]; // UTF-16LE with BOM (Encoding.Unicode preamble)

fn utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + text.len() * 2);
    out.extend_from_slice(&BOM);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

fn build_frame(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.extend_from_slice(id);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0u8; 2]); // flags stay zero
    frame.extend_from_slice(payload);
    frame
}

fn add_text_frame(frames: &mut Vec<Vec<u8>>, id: &[u8; 4], value: Option<&str>) {
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return;
    };
    let mut payload = Vec::with_capacity(1 + 2 + value.len() * 2);
    payload.push(0x01); // UTF-16 with BOM
    payload.extend_from_slice(&utf16le_with_bom(value));
    frames.push(build_frame(id, &payload));
}

fn add_user_text_frame(frames: &mut Vec<Vec<u8>>, description: &str, value: &str) {
    let mut payload = Vec::new();
    payload.push(0x01);
    payload.extend_from_slice(&utf16le_with_bom(description));
    payload.extend_from_slice(&[0x00, 0x00]); // description terminator
    payload.extend_from_slice(&utf16le_with_bom(value));
    frames.push(build_frame(b"TXXX", &payload));
}

fn add_comment_frame(frames: &mut Vec<Vec<u8>>, comment: &str) {
    // COMM: encoding(1) language(3) short description(UTF-16 with BOM, terminated) text.
    let mut payload = Vec::new();
    payload.push(0x01);
    payload.extend_from_slice(b"eng");
    payload.extend_from_slice(&utf16le_with_bom(""));
    payload.extend_from_slice(&[0x00, 0x00]);
    payload.extend_from_slice(&utf16le_with_bom(comment));
    frames.push(build_frame(b"COMM", &payload));
}

fn add_lyrics_frame(frames: &mut Vec<Vec<u8>>, lyrics: &str) {
    let mut payload = Vec::new();
    payload.push(0x01);
    payload.extend_from_slice(detect_language(lyrics).as_bytes());
    payload.extend_from_slice(&utf16le_with_bom(""));
    payload.extend_from_slice(&[0x00, 0x00]);
    payload.extend_from_slice(&utf16le_with_bom(lyrics));
    frames.push(build_frame(b"USLT", &payload));
}

fn add_picture_frame(frames: &mut Vec<Vec<u8>>, cover: &CoverArt) {
    // APIC: encoding(1) mime(term) picture type(1) description(term) data. The description is left
    // empty and the encoding is Latin-1, so no text encoding subtleties can corrupt the image.
    let mime = cover.mime_type().as_bytes();
    let mut payload = Vec::with_capacity(1 + mime.len() + 1 + 1 + 1 + cover.data.len());
    payload.push(0x00);
    payload.extend_from_slice(mime);
    payload.push(0x00);
    payload.push(0x03); // front cover
    payload.push(0x00); // empty description terminator
    payload.extend_from_slice(&cover.data);
    frames.push(build_frame(b"APIC", &payload));
}

/// Picks an ISO-639-2 language code by looking for CJK ideographs.
fn detect_language(text: &str) -> &'static str {
    for c in text.chars() {
        if ('\u{3400}'..='\u{4DBF}').contains(&c)
            || ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{F900}'..='\u{FAFF}').contains(&c)
        {
            return "chi";
        }
    }
    "eng"
}

fn write_sync_safe(dst: &mut [u8], value: usize) {
    dst[0] = ((value >> 21) & 0x7F) as u8;
    dst[1] = ((value >> 14) & 0x7F) as u8;
    dst[2] = ((value >> 7) & 0x7F) as u8;
    dst[3] = (value & 0x7F) as u8;
}

fn read_sync_safe(src: &[u8]) -> usize {
    ((src[0] as usize) << 21) | ((src[1] as usize) << 14) | ((src[2] as usize) << 7) | src[3] as usize
}

/// Builds a complete ID3v2.3 tag for the supplied values.
pub fn build_tag(tags: &TrackTags) -> Vec<u8> {
    let mut frames: Vec<Vec<u8>> = Vec::new();

    add_text_frame(&mut frames, b"TIT2", tags.title.as_deref());
    add_text_frame(&mut frames, b"TPE1", tags.artist.as_deref());
    add_text_frame(&mut frames, b"TALB", tags.album.as_deref());
    add_text_frame(&mut frames, b"TPE2", tags.album_artist.as_deref().or(tags.artist.as_deref()));
    add_text_frame(&mut frames, b"TCON", tags.genre.as_deref());

    if let Some(track) = tags.track_number {
        let text = match tags.track_total {
            Some(total) => format!("{track}/{total}"),
            None => track.to_string(),
        };
        add_text_frame(&mut frames, b"TRCK", Some(&text));
    }
    if let Some(disc) = tags.disc_number {
        add_text_frame(&mut frames, b"TPOS", Some(&disc.to_string()));
    }
    if let Some(year) = tags.year {
        add_text_frame(&mut frames, b"TYER", Some(&year.to_string()));
    }
    if let Some(music_id) = tags.music_id {
        add_user_text_frame(&mut frames, "VIVIDCAR_MUSICID", &music_id.to_string());
    }
    if let Some(comment) = tags.comment.as_deref().filter(|c| !c.trim().is_empty()) {
        add_comment_frame(&mut frames, comment);
    }
    if let Some(cover) = &tags.cover {
        add_picture_frame(&mut frames, cover);
    }
    if let Some(lyrics) = tags.lyrics.as_deref().filter(|l| !l.trim().is_empty()) {
        add_lyrics_frame(&mut frames, lyrics);
    }

    let body_length: usize = frames.iter().map(|f| f.len()).sum();
    let mut tag = vec![0u8; HEADER_LENGTH as usize + body_length];
    tag[0..3].copy_from_slice(b"ID3");
    tag[3] = 0x03; // ID3v2.3
    tag[4] = 0x00;
    tag[5] = 0x00;
    write_sync_safe(&mut tag[6..10], body_length);

    let mut offset = HEADER_LENGTH as usize;
    for frame in &frames {
        tag[offset..offset + frame.len()].copy_from_slice(frame);
        offset += frame.len();
    }
    tag
}

/// Returns the offset of the first audio byte, skipping an existing ID3v2 tag.
pub fn skip_existing_tag<R: Read + Seek>(audio: &mut R) -> Result<u64> {
    let length = audio.seek(SeekFrom::End(0))?;
    audio.seek(SeekFrom::Start(0))?;
    if length < HEADER_LENGTH {
        return Ok(0);
    }
    let mut header = [0u8; 10];
    if read_at_seek(audio, 0, &mut header)? != 10 {
        return Ok(0);
    }
    let looks_like_tag = &header[0..3] == b"ID3"
        && header[3] != 0xFF
        && (header[6] | header[7] | header[8] | header[9]) < 0x80;
    if !looks_like_tag {
        audio.seek(SeekFrom::Start(0))?;
        return Ok(0);
    }
    let mut size = read_sync_safe(&header[6..10]) as u64 + HEADER_LENGTH;
    if header[5] & 0x10 != 0 {
        size += HEADER_LENGTH; // footer
    }
    Ok(size.min(length))
}

/// Writes `audio` to `destination` with a fresh tag, removing any tag the payload already carried
/// so duplicate tags are never produced.
pub fn write_tagged<R: Read + Seek, W: Write>(audio: &mut R, destination: &mut W, tags: &TrackTags) -> Result<()> {
    let tag = build_tag(tags);
    destination.write_all(&tag)?;
    let start = skip_existing_tag(audio)?;
    audio.seek(SeekFrom::Start(start))?;
    std::io::copy(audio, destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn find_frame<'a>(tag: &'a [u8], id: &[u8; 4]) -> Option<&'a [u8]> {
        let mut pos = 10usize;
        while pos + 10 <= tag.len() {
            let frame_id: &[u8; 4] = tag[pos..pos + 4].try_into().ok()?;
            let size = u32::from_be_bytes(tag[pos + 4..pos + 8].try_into().ok()?) as usize;
            if frame_id == id {
                return Some(&tag[pos + 10..pos + 10 + size]);
            }
            pos += 10 + size;
        }
        None
    }

    fn sample_tags() -> TrackTags {
        TrackTags {
            title: Some("夜曲".into()),
            artist: Some("周杰伦".into()),
            album: Some("十一月的萧邦".into()),
            music_id: Some(12345),
            comment: Some("Decoded from NetEase .ncm".into()),
            lyrics: Some("[00:01.00]一群嗜血的蚂蚁".into()),
            cover: Some(CoverArt::new(vec![0xFF, 0xD8, 0xFF, 0xD9], crate::audio::ImageFormat::Jpeg, "test")),
            ..Default::default()
        }
    }

    #[test]
    fn builds_v23_tag_with_expected_frames() {
        let tag = build_tag(&sample_tags());
        assert_eq!(&tag[0..4], b"ID3\x03");
        assert_eq!(read_sync_safe(&tag[6..10]), tag.len() - 10);

        let tit2 = find_frame(&tag, b"TIT2").unwrap();
        assert_eq!(tit2[0], 0x01);
        assert_eq!(&tit2[1..3], &[0xFF, 0xFE]);
        let text: Vec<u16> = tit2[3..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16(&text).unwrap(), "夜曲");

        assert!(find_frame(&tag, b"APIC").is_some());
        assert!(find_frame(&tag, b"USLT").is_some());
        assert!(find_frame(&tag, b"COMM").is_some());
        let txxx = find_frame(&tag, b"TXXX").unwrap();
        // payload: encoding(1) BOM(2) description(UTF-16LE) 00 00 BOM(2) value
        let rest = &txxx[3..];
        let mut end = 0usize;
        while end + 1 < rest.len() && !(rest[end] == 0 && rest[end + 1] == 0) {
            end += 2;
        }
        let desc: Vec<u16> = rest[..end].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16_lossy(&desc), "VIVIDCAR_MUSICID");
        let value: Vec<u16> = rest[end + 4..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(String::from_utf16_lossy(&value), "12345");
    }

    #[test]
    fn replaces_existing_tag_instead_of_duplicating() {
        let old_tag = build_tag(&TrackTags { title: Some("Old".into()), ..Default::default() });
        let mut payload = old_tag.clone();
        payload.extend_from_slice(b"\xFF\xFB\x90\x00audio-bytes");
        let mut cursor = Cursor::new(payload);
        assert_eq!(skip_existing_tag(&mut cursor).unwrap(), old_tag.len() as u64);

        let mut out = Vec::new();
        write_tagged(&mut cursor, &mut out, &sample_tags()).unwrap();
        let new_tag = build_tag(&sample_tags());
        assert_eq!(&out[..new_tag.len()], &new_tag[..]);
        assert_eq!(&out[new_tag.len()..], b"\xFF\xFB\x90\x00audio-bytes");
    }
}
