//! Writes iTunes-style metadata into an ISO base media file.
//!
//! The movie box is rebuilt with a `udta/meta/ilst` while the media data is copied through
//! untouched. Because growing the movie box shifts everything after it, the chunk offset tables
//! (`stco`/`co64`) are rewritten by the same delta — skipping that step would produce a file whose
//! samples point at the wrong bytes.

use crate::audio::ImageFormat;
use crate::error::{Error, Result};
use crate::tagging::tags::TrackTags;
use crate::util::{read_at_seek, stream_len};
use std::collections::HashSet;
use std::io::{Read, Seek, Write};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mp4TagResult {
    pub tagged: bool,
    pub offset_delta: i64,
    pub atoms: Vec<String>,
}

const NAME_TITLE: [u8; 4] = [0xA9, b'n', b'a', b'm'];
const NAME_ARTIST: [u8; 4] = [0xA9, b'A', b'R', b'T'];
const NAME_ALBUM: [u8; 4] = [0xA9, b'a', b'l', b'b'];
const NAME_ALBUM_ARTIST: [u8; 4] = *b"aART";
const NAME_GENRE: [u8; 4] = [0xA9, b'g', b'e', b'n'];
const NAME_YEAR: [u8; 4] = [0xA9, b'd', b'a', b'y'];
const NAME_COMMENT: [u8; 4] = [0xA9, b'c', b'm', b't'];
const NAME_LYRICS: [u8; 4] = [0xA9, b'l', b'y', b'r'];
const NAME_TRACK: [u8; 4] = *b"trkn";
const NAME_DISC: [u8; 4] = *b"disk";
const NAME_COVER: [u8; 4] = *b"covr";

const TEXT_TYPE: u32 = 1;
const JPEG_TYPE: u32 = 13;
const PNG_TYPE: u32 = 14;

#[derive(Clone, Copy)]
struct TopLevelBox {
    box_type: [u8; 4],
    offset: u64,
    size: u64,
}

#[derive(Clone)]
struct ItemAtom {
    box_type: [u8; 4],
    atom: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct MemBox {
    box_type: [u8; 4],
    start: usize,
    end: usize,
    payload_start: usize,
    payload_end: usize,
}

/// Copies `source` to `destination` with metadata written into a rebuilt movie box. Audio samples
/// are copied byte for byte.
pub fn write_tagged<R: Read + Seek, W: Write>(
    source: &mut R,
    destination: &mut W,
    tags: &TrackTags,
) -> Result<Mp4TagResult> {
    let length = stream_len(source)?;
    let boxes = read_top_level_boxes(source, length)?;
    let moov = boxes
        .iter()
        .find(|b| &b.box_type == b"moov")
        .copied()
        .ok_or_else(|| Error::invalid_data("The stream has no moov box, so it is not an ISO base media file."))?;

    let old_moov = read_bytes(source, moov.offset, moov.size as usize)?;
    let (mut new_moov, atoms) = rebuild_movie(&old_moov, tags);

    let delta = new_moov.len() as i64 - old_moov.len() as i64;

    // Only media data positioned after the movie box moves, so only then do offsets shift.
    let media_follows_movie = boxes
        .iter()
        .any(|b| b.offset > moov.offset && (&b.box_type == b"mdat" || &b.box_type == b"moof"));
    if media_follows_movie && delta != 0 {
        shift_chunk_offsets(&mut new_moov, delta);
    }

    let mut sorted = boxes.clone();
    sorted.sort_by_key(|b| b.offset);
    let mut buffer = vec![0u8; 1 << 20];
    for b in &sorted {
        if b.offset == moov.offset {
            destination.write_all(&new_moov)?;
            continue;
        }
        copy_range(source, destination, b.offset, b.size, &mut buffer)?;
    }

    Ok(Mp4TagResult {
        tagged: !atoms.is_empty(),
        offset_delta: if media_follows_movie { delta } else { 0 },
        atoms,
    })
}

/// Lists the metadata atoms that would be written for these tags.
pub fn describe_atoms(tags: &TrackTags) -> Vec<&'static str> {
    let mut names = Vec::new();
    if tags.title.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        names.push("©nam");
    }
    if tags.artist.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        names.push("©ART");
    }
    if tags.album.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        names.push("©alb");
    }
    if tags.track_number.is_some() {
        names.push("trkn");
    }
    if tags.lyrics.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        names.push("©lyr");
    }
    if tags.cover.is_some() {
        names.push("covr");
    }
    names
}

/// Rebuilds the movie box so its user data carries the tags, keeping atoms it does not set.
fn rebuild_movie(moov: &[u8], tags: &TrackTags) -> (Vec<u8>, Vec<String>) {
    let (items, names) = build_items(tags);
    if names.is_empty() {
        return (moov.to_vec(), names);
    }

    let replaced: HashSet<[u8; 4]> = items.iter().map(|i| i.box_type).collect();
    let mut merged: Vec<Vec<u8>> = Vec::new();
    for existing in read_existing_items(moov) {
        if !replaced.contains(&existing.box_type) {
            merged.push(existing.atom);
        }
    }
    merged.extend(items.into_iter().map(|i| i.atom));

    let mut children: Vec<Vec<u8>> = Vec::new();
    for b in read_boxes(moov, 8, moov.len(), false) {
        // An existing user-data box is replaced, never duplicated.
        if &b.box_type == b"udta" {
            continue;
        }
        children.push(moov[b.start..b.end].to_vec());
    }

    let mut hdlr_payload = Vec::with_capacity(21);
    hdlr_payload.extend_from_slice(&[0u8; 4]); // pre_defined
    hdlr_payload.extend_from_slice(b"mdir"); // handler_type: metadata
    hdlr_payload.extend_from_slice(&[0u8; 12]); // reserved
    hdlr_payload.push(0x00); // empty name
    let hdlr = full_box(b"hdlr", 0, 0, &hdlr_payload);

    let ilst = bx(b"ilst", &merged.concat());
    let mut meta_payload = hdlr;
    meta_payload.extend_from_slice(&ilst);
    let meta = full_box(b"meta", 0, 0, &meta_payload);
    children.push(bx(b"udta", &meta));

    (bx(b"moov", &children.concat()), names)
}

/// Reads the metadata atoms already present in the movie box's user data.
fn read_existing_items(moov: &[u8]) -> Vec<ItemAtom> {
    let mut found = Vec::new();
    let Some(udta) = find_child(moov, 8, moov.len(), b"udta") else {
        return found;
    };
    let Some(meta) = find_child(moov, udta.payload_start, udta.payload_end, b"meta") else {
        return found;
    };
    // meta is a full box, so its children begin after version/flags.
    let Some(ilst) = find_child(moov, meta.payload_start + 4, meta.payload_end, b"ilst") else {
        return found;
    };
    for child in read_boxes(moov, ilst.payload_start, ilst.payload_end, false) {
        found.push(ItemAtom {
            box_type: child.box_type,
            atom: moov[child.start..child.end].to_vec(),
        });
    }
    found
}

fn find_child(buf: &[u8], start: usize, end: usize, wanted: &[u8; 4]) -> Option<MemBox> {
    read_boxes(buf, start, end, false).into_iter().find(|b| &b.box_type == wanted)
}

fn build_items(tags: &TrackTags) -> (Vec<ItemAtom>, Vec<String>) {
    let mut items = Vec::new();
    let mut labels = Vec::new();

    let mut text = |btype: [u8; 4], label: &str, value: Option<&str>| {
        let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
            return;
        };
        items.push(ItemAtom {
            box_type: btype,
            atom: bx(&btype, &data_box(TEXT_TYPE, value.as_bytes())),
        });
        labels.push(label.to_owned());
    };

    text(NAME_TITLE, "©nam", tags.title.as_deref());
    text(NAME_ARTIST, "©ART", tags.artist.as_deref());
    text(NAME_ALBUM, "©alb", tags.album.as_deref());
    text(NAME_ALBUM_ARTIST, "aART", tags.album_artist.as_deref().or(tags.artist.as_deref()));
    text(NAME_GENRE, "©gen", tags.genre.as_deref());
    text(NAME_COMMENT, "©cmt", tags.comment.as_deref());
    let year = tags.year.map(|y| y.to_string());
    text(NAME_YEAR, "©day", year.as_deref());
    text(NAME_LYRICS, "©lyr", tags.lyrics.as_deref());

    if let Some(track) = tags.track_number {
        // trkn is binary: two reserved bytes, number, total, then two more reserved.
        let mut value = [0u8; 8];
        value[2..4].copy_from_slice(&(track as u16).to_be_bytes());
        value[4..6].copy_from_slice(&(tags.track_total.unwrap_or(0) as u16).to_be_bytes());
        items.push(ItemAtom {
            box_type: NAME_TRACK,
            atom: bx(&NAME_TRACK, &data_box(0, &value)),
        });
        labels.push("trkn".to_owned());
    }
    if let Some(disc) = tags.disc_number {
        let mut value = [0u8; 6];
        value[2..4].copy_from_slice(&(disc as u16).to_be_bytes());
        items.push(ItemAtom {
            box_type: NAME_DISC,
            atom: bx(&NAME_DISC, &data_box(0, &value)),
        });
        labels.push("disk".to_owned());
    }
    if let Some(cover) = &tags.cover {
        let well_known = if cover.format == ImageFormat::Png { PNG_TYPE } else { JPEG_TYPE };
        items.push(ItemAtom {
            box_type: NAME_COVER,
            atom: bx(&NAME_COVER, &data_box(well_known, &cover.data)),
        });
        labels.push("covr".to_owned());
    }

    (items, labels)
}

/// Builds a `data` atom: version, well-known type, locale, then the value.
fn data_box(well_known_type: u32, value: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(8 + value.len());
    body.push(0); // version
    body.push(((well_known_type >> 16) & 0xFF) as u8);
    body.push(((well_known_type >> 8) & 0xFF) as u8);
    body.push((well_known_type & 0xFF) as u8);
    body.extend_from_slice(&[0u8; 4]); // locale
    body.extend_from_slice(value);
    bx(b"data", &body)
}

/// Adds `delta` to every entry of every chunk offset table.
fn shift_chunk_offsets(moov: &mut [u8], delta: i64) {
    let boxes = read_boxes(moov, 8, moov.len(), true);
    for b in boxes {
        if &b.box_type == b"stco" {
            // Payload: version/flags(4), entry_count(4), then 32-bit offsets.
            if b.payload_start + 8 > b.payload_end {
                continue;
            }
            let count = i32::from_be_bytes(moov[b.payload_start + 4..b.payload_start + 8].try_into().unwrap());
            for i in 0..count.max(0) as usize {
                let at = b.payload_start + 8 + i * 4;
                if at + 4 > b.payload_end {
                    break;
                }
                let value = u32::from_be_bytes(moov[at..at + 4].try_into().unwrap());
                moov[at..at + 4].copy_from_slice(&value.wrapping_add(delta as u32).to_be_bytes());
            }
        } else if &b.box_type == b"co64" {
            if b.payload_start + 8 > b.payload_end {
                continue;
            }
            let count = i32::from_be_bytes(moov[b.payload_start + 4..b.payload_start + 8].try_into().unwrap());
            for i in 0..count.max(0) as usize {
                let at = b.payload_start + 8 + i * 8;
                if at + 8 > b.payload_end {
                    break;
                }
                let value = u64::from_be_bytes(moov[at..at + 8].try_into().unwrap());
                moov[at..at + 8].copy_from_slice(&value.wrapping_add(delta as u64).to_be_bytes());
            }
        }
    }
}

/// Walks the boxes in `buffer[start..end]`. With `recurse`, container boxes are descended into and
/// their descendants are yielded too (depth-first, before the box itself).
fn read_boxes(buffer: &[u8], start: usize, end: usize, recurse: bool) -> Vec<MemBox> {
    let mut out = Vec::new();
    let mut cursor = start;
    let mut guard = 0;

    while cursor + 8 <= end && guard < 4096 {
        guard += 1;
        let mut size = u32::from_be_bytes(buffer[cursor..cursor + 4].try_into().unwrap()) as usize;
        let box_type: [u8; 4] = buffer[cursor + 4..cursor + 8].try_into().unwrap();
        let mut header_size = 8usize;

        if size == 1 {
            if cursor + 16 > end {
                break;
            }
            size = u64::from_be_bytes(buffer[cursor + 8..cursor + 16].try_into().unwrap()) as usize;
            header_size = 16;
        } else if size == 0 {
            size = end - cursor;
        }

        if size < header_size || cursor + size > end {
            break;
        }

        let box_start = cursor;
        let box_end = cursor + size;
        let payload_start = cursor + header_size;
        let payload_end = box_end;

        // meta is a full box, so its children begin after version/flags.
        let child_start = if &box_type == b"meta" { payload_start + 4 } else { payload_start };
        if recurse
            && matches!(&box_type, b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"udta" | b"meta")
            && child_start < payload_end
        {
            out.extend(read_boxes(buffer, child_start, payload_end, true));
        }

        out.push(MemBox {
            box_type,
            start: box_start,
            end: box_end,
            payload_start,
            payload_end,
        });
        cursor = box_end;
    }
    out
}

fn read_top_level_boxes<R: Read + Seek>(source: &mut R, length: u64) -> Result<Vec<TopLevelBox>> {
    let mut boxes = Vec::new();
    let mut position = 0u64;
    let mut header = [0u8; 16];

    while position + 8 <= length {
        if read_at_seek(source, position, &mut header[..8])? != 8 {
            break;
        }
        let mut size = u32::from_be_bytes(header[0..4].try_into().unwrap()) as u64;
        let box_type: [u8; 4] = header[4..8].try_into().unwrap();
        let mut header_size = 8u64;

        if size == 1 {
            if read_at_seek(source, position + 8, &mut header[8..16])? != 8 {
                break;
            }
            size = u64::from_be_bytes(header[8..16].try_into().unwrap());
            header_size = 16;
        } else if size == 0 {
            size = length - position;
        }

        if size < header_size || position + size > length {
            break;
        }
        boxes.push(TopLevelBox {
            box_type,
            offset: position,
            size,
        });
        position += size;
    }
    Ok(boxes)
}

fn read_bytes<R: Read + Seek>(source: &mut R, offset: u64, length: usize) -> Result<Vec<u8>> {
    let mut buffer = vec![0u8; length];
    let read = read_at_seek(source, offset, &mut buffer)?;
    buffer.truncate(read);
    Ok(buffer)
}

fn copy_range<R: Read + Seek, W: Write>(source: &mut R, destination: &mut W, offset: u64, length: u64, buffer: &mut [u8]) -> Result<()> {
    source.seek(std::io::SeekFrom::Start(offset))?;
    let mut remaining = length;
    while remaining > 0 {
        let want = (buffer.len() as u64).min(remaining) as usize;
        let read = source.read(&mut buffer[..want])?;
        if read == 0 {
            break;
        }
        destination.write_all(&buffer[..read])?;
        remaining -= read as u64;
    }
    Ok(())
}

fn bx(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(box_type);
    out.extend_from_slice(payload);
    out
}

fn full_box(box_type: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.push(((flags >> 16) & 0xFF) as u8);
    body.push(((flags >> 8) & 0xFF) as u8);
    body.push((flags & 0xFF) as u8);
    body.extend_from_slice(payload);
    bx(box_type, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::mp4::probe;
    use std::io::Cursor;

    fn bx_t(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        bx(kind, payload)
    }

    /// ftyp + moov(mvhd, trak(...)) + mdat, with a stco whose offset points into mdat.
    fn sample_m4a() -> Vec<u8> {
        let mut mvhd = vec![0u8; 4];
        mvhd.extend_from_slice(&[0u8; 8]);
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        let mvhd = full_box(b"mvhd", 0, 0, &mvhd[4..]);

        let mut entry = vec![0u8; 28];
        entry[16..18].copy_from_slice(&2u16.to_be_bytes());
        entry[18..20].copy_from_slice(&16u16.to_be_bytes());
        entry[24..28].copy_from_slice(&(44100u32 << 16).to_be_bytes());
        let entry_box = bx_t(b"mp4a", &entry);

        let mut stsd_payload = Vec::new();
        stsd_payload.extend_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&entry_box);
        let stsd = full_box(b"stsd", 0, 0, &stsd_payload);

        let mut stco_payload = Vec::new();
        stco_payload.extend_from_slice(&1u32.to_be_bytes());
        stco_payload.extend_from_slice(&0u32.to_be_bytes()); // patched
        let stco = full_box(b"stco", 0, 0, &stco_payload);

        let stbl = bx_t(b"stbl", &[stsd, stco].concat());
        let minf = bx_t(b"minf", &stbl);
        let mut mdia_payload = vec![0u8; 12];
        mdia_payload[4..8].copy_from_slice(b"soun");
        let hdlr = full_box(b"hdlr", 0, 0, &mdia_payload);
        let mut mdia = Vec::new();
        mdia.extend_from_slice(&hdlr);
        mdia.extend_from_slice(&minf);
        let mdia = bx_t(b"mdia", &mdia);
        let trak = bx_t(b"trak", &mdia);

        let mut udta_ilst_item = Vec::new();
        udta_ilst_item.extend_from_slice(&bx_t(&[0xA9, b't', b'o', b'o'], &data_box(1, b"old-encoder")));
        let ilst = bx_t(b"ilst", &udta_ilst_item);
        let meta_hdlr = full_box(b"hdlr", 0, 0, &[0u8; 8]);
        let mut meta_payload = meta_hdlr;
        meta_payload.extend_from_slice(&ilst);
        let meta = full_box(b"meta", 0, 0, &meta_payload);
        let udta = bx_t(b"udta", &meta);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        moov_payload.extend_from_slice(&udta);
        let mut moov = bx_t(b"moov", &moov_payload);

        let ftyp = bx_t(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
        let mdat_payload = b"ENCODED-AUDIO-DATA-0123456789".to_vec();
        let mdat = bx_t(b"mdat", &mdat_payload);
        let mdat_start = (ftyp.len() + moov.len() + 8) as u32;

        // Patch the stco entry: type pos + 4 (version/flags) + 4 (entry count) then the offset.
        let pos = moov.windows(4).position(|w| w == b"stco").unwrap();
        let offset_at = pos + 4 + 4 + 4;
        moov[offset_at..offset_at + 4].copy_from_slice(&mdat_start.to_be_bytes());

        [ftyp, moov, mdat].concat()
    }

    #[test]
    fn writes_tags_and_fixes_chunk_offsets() {
        let source = sample_m4a();
        let tags = TrackTags {
            title: Some("歌曲".into()),
            artist: Some("歌手".into()),
            album: Some("专辑".into()),
            track_number: Some(3),
            track_total: Some(12),
            lyrics: Some("[00:00.00]词".into()),
            cover: Some(crate::tagging::tags::CoverArt::new(vec![0xFF, 0xD8, 0xFF, 0xD9], ImageFormat::Jpeg, "t")),
            ..Default::default()
        };
        let mut cursor = Cursor::new(source.clone());
        let mut out = Vec::new();
        let result = write_tagged(&mut cursor, &mut out, &tags).unwrap();
        assert!(result.tagged);
        assert!(result.offset_delta > 0);
        assert!(result.atoms.contains(&"©nam".to_owned()));

        // The probe must still find the track in the rebuilt file.
        let track = probe(&mut Cursor::new(out.clone())).unwrap();
        assert_eq!(track.codec_fourcc, "mp4a");
        assert_eq!(track.channels, 2);

        // The stco entry must point at the mdat payload in the *new* file.
        let stco_pos = out.windows(4).position(|w| w == b"stco").unwrap();
        let value_at = stco_pos + 4 + 4 + 4;
        let offset = u32::from_be_bytes(out[value_at..value_at + 4].try_into().unwrap()) as usize;
        assert_eq!(&out[offset..offset + 8], b"ENCODED-");

        // Existing atom not replaced must survive, and new atoms must be present.
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("old-encoder"));
        assert!(text.contains("歌曲"));
        // Atom types use 0xA9 (©) which is not valid UTF-8, so compare raw bytes.
        assert!(out.windows(4).any(|w| w == [0xA9, b'l', b'y', b'r']));
    }

    #[test]
    fn empty_tags_return_moov_untouched() {
        let source = sample_m4a();
        let mut cursor = Cursor::new(source.clone());
        let mut out = Vec::new();
        let result = write_tagged(&mut cursor, &mut out, &TrackTags::default()).unwrap();
        assert!(!result.tagged);
        assert_eq!(out, source);
    }
}
