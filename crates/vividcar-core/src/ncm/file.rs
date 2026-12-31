//! Reader for the NetEase Cloud Music `.ncm` container: parses the header, unwraps the per-file
//! key and JSON metadata, locates the audio payload, and removes the keystream.

use crate::audio::image::{detect_image, find_image_length, ImageFormat};
use crate::audio::{detect, mp4, AudioFormat, Mp4AudioTrack, SNIFF_LENGTH};
use crate::error::{CancelToken, Error, Reporter, Result};
use crate::ncm::crypto;
use crate::ncm::decrypted::DecryptedReader;
use crate::ncm::keystream::NcmKeystream;
use crate::ncm::metadata::NcmMetadata;
use crate::util::read_file_at;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// How the audio payload was located inside a container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcmPayloadLayout {
    /// The documented shape: `[metadata][CRC32 + 5 reserved][audio]`.
    Standard,
    /// Immersive shape: `[metadata][CRC32 + 5 reserved][uint32 cover length][cover image][audio]`.
    AfterEmbeddedImage,
    /// The layout was not recognised and the payload start was found by signature scan.
    Scanned,
}

impl NcmPayloadLayout {
    pub fn label(self) -> &'static str {
        match self {
            NcmPayloadLayout::Standard => "standard layout",
            NcmPayloadLayout::AfterEmbeddedImage => "immersive layout with an embedded cover",
            NcmPayloadLayout::Scanned => "layout recovered by signature scan",
        }
    }
}

/// Cover art carried inside the container itself, stored in the clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcmEmbeddedImage {
    /// Absolute offset of the image's first byte in the container.
    pub offset: u64,
    /// Block length declared by the container's `uint32` field.
    pub declared_length: u32,
    /// Length of the image up to and including its own end marker.
    pub image_length: usize,
    pub format: ImageFormat,
}

const MAGIC: &[u8; 8] = b"CTENFDAM";
/// Bytes between the metadata block and the payload in both known layouts: a CRC32 followed by
/// five reserved bytes.
const STANDARD_TRAILER_LENGTH: u64 = 9;
/// How far a fallback signature scan will look for a payload start.
const MAX_SCAN_DISTANCE: u64 = 64 << 20;
const SCAN_CHUNK: usize = 1 << 20;
const SCAN_OVERLAP: usize = 64;

struct NcmInner {
    file: File,
    audio_key: Vec<u8>,
    keystream: NcmKeystream,
    metadata: NcmMetadata,
    metadata_end: u64,
    audio_offset: u64,
    layout: NcmPayloadLayout,
    embedded: Option<NcmEmbeddedImage>,
    format: OnceLock<AudioFormat>,
    format_detail: OnceLock<Option<String>>,
    mp4_track: OnceLock<Option<Mp4AudioTrack>>,
}

/// Cheap-to-clone handle over an open `.ncm` container.
#[derive(Clone)]
pub struct NcmFile {
    inner: Arc<NcmInner>,
}

impl std::fmt::Debug for NcmFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NcmFile")
            .field("layout", &self.inner.layout)
            .field("audio_offset", &self.inner.audio_offset)
            .field("audio_length", &self.audio_length())
            .field("music_name", &self.inner.metadata.music_name())
            .finish()
    }
}

impl NcmFile {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let file = File::open(path.as_ref())?;
        Self::from_file(file)
    }

    pub fn from_file(file: File) -> Result<Self> {
        let container_len = file.metadata()?.len();
        if container_len < 16 {
            return Err(Error::format("File is too small to be an .ncm container."));
        }

        let mut magic = [0u8; 8];
        if read_file_at(&file, 0, &mut magic)? != 8 || &magic != MAGIC {
            return Err(Error::format(
                "Not an .ncm container: the file does not begin with the CTENFDAM magic. \
                 Unencrypted MP3/FLAC files need no conversion.",
            ));
        }

        // Bytes 8..10 are the container version; the key block length follows at offset 10.
        let mut pos = 10u64;
        let key_length = read_i32_le(&file, &mut pos)?;
        if key_length <= 0 || key_length > (1 << 20) || pos + key_length as u64 > container_len {
            return Err(Error::format(format!(
                "Declared key block length {key_length} is out of range."
            )));
        }
        let mut raw_key_block = vec![0u8; key_length as usize];
        read_exact_file_at(&file, pos, &mut raw_key_block)?;
        pos += key_length as u64;

        let metadata_length = read_i32_le(&file, &mut pos)?;
        if metadata_length < 0 || metadata_length > (1 << 24) || pos + metadata_length as u64 > container_len {
            return Err(Error::format(format!(
                "Declared metadata block length {metadata_length} is out of range."
            )));
        }
        let mut raw_metadata_block = vec![0u8; metadata_length as usize];
        read_exact_file_at(&file, pos, &mut raw_metadata_block)?;
        pos += metadata_length as u64;
        let metadata_end = pos;

        let metadata = NcmMetadata::parse(&crypto::decode_metadata_block(&raw_metadata_block)?);

        // The key block's padding is not applied uniformly by every writer. Prefer the padded
        // reading, fall back to the verbatim one when only that yields a recognisable payload
        // (the C# code computed both candidates but never actually used the second one).
        let candidates = crypto::decode_key_candidates(&raw_key_block)?;
        let mut chosen: Option<(Vec<u8>, NcmKeystream, (u64, NcmPayloadLayout, Option<NcmEmbeddedImage>))> = None;

        for key in [&candidates.padded, &candidates.verbatim] {
            if key.is_empty() {
                continue;
            }
            if let Some(prev) = &chosen {
                if prev.0 == *key {
                    continue;
                }
            }
            let Ok(keystream) = NcmKeystream::new(key) else {
                continue;
            };
            if let Ok(Some(resolved)) = resolve_payload(&file, &keystream, metadata_end, container_len, false) {
                chosen = Some((key.clone(), keystream, resolved));
                break;
            }
        }

        let (audio_key, keystream, (audio_offset, layout, embedded)) = match chosen {
            Some(c) => c,
            None => {
                // No candidate produced a recognisable signature without scanning: use the padded
                // reading and let the (linear, chunked) scan locate the payload.
                let key = if candidates.padded.is_empty() {
                    candidates.verbatim.clone()
                } else {
                    candidates.padded.clone()
                };
                let keystream = NcmKeystream::new(&key)?;
                let resolved = resolve_payload(&file, &keystream, metadata_end, container_len, true)?
                    .ok_or_else(|| Error::format("The container holds no audio payload after its metadata block."))?;
                (key, keystream, resolved)
            }
        };

        Ok(Self {
            inner: Arc::new(NcmInner {
                file,
                audio_key,
                keystream,
                metadata,
                metadata_end,
                audio_offset,
                layout,
                embedded,
                format: OnceLock::new(),
                format_detail: OnceLock::new(),
                mp4_track: OnceLock::new(),
            }),
        })
    }

    /// Quick check that a file looks like an `.ncm` container, without decrypting anything.
    pub fn is_ncm_file(path: impl AsRef<Path>) -> bool {
        let Ok(file) = File::open(path.as_ref()) else {
            return false;
        };
        let mut magic = [0u8; 8];
        read_file_at(&file, 0, &mut magic).map(|n| n == 8).unwrap_or(false) && &magic == MAGIC
    }

    pub fn metadata(&self) -> &NcmMetadata {
        &self.inner.metadata
    }

    /// The recovered per-file RC4 key. Exposed for diagnostics and regression tests.
    pub fn audio_key(&self) -> &[u8] {
        &self.inner.audio_key
    }

    /// Offset of the first byte after the metadata block, in the container.
    pub fn metadata_end_offset(&self) -> u64 {
        self.inner.metadata_end
    }

    /// Offset of the first encrypted audio byte, in the container.
    pub fn audio_offset(&self) -> u64 {
        self.inner.audio_offset
    }

    pub fn layout(&self) -> NcmPayloadLayout {
        self.inner.layout
    }

    pub fn embedded_image(&self) -> Option<NcmEmbeddedImage> {
        self.inner.embedded
    }

    pub fn container_length(&self) -> u64 {
        self.inner.file.metadata().map(|m| m.len()).unwrap_or(0)
    }

    /// Length of the encrypted audio payload.
    pub fn audio_length(&self) -> u64 {
        self.container_length().saturating_sub(self.inner.audio_offset)
    }

    /// Codec detected from the decrypted payload's leading bytes.
    pub fn format(&self) -> AudioFormat {
        *self.inner.format.get_or_init(|| {
            let mut head = [0u8; SNIFF_LENGTH];
            let read = self.read_decrypted_at(self.inner.audio_offset, &mut head);
            let (fmt, detail) = detect(&head[..read]);
            let _ = self.inner.format_detail.set(detail);
            fmt
        })
    }

    /// Extra detail from detection (for example the Dolby `bsid`).
    pub fn format_detail(&self) -> Option<String> {
        let _ = self.format();
        self.inner.format_detail.get().cloned().flatten()
    }

    /// Audio track description when the payload is an ISO base media file; otherwise `None`.
    pub fn mp4_track(&self) -> Option<Mp4AudioTrack> {
        self.inner
            .mp4_track
            .get_or_init(|| {
                if self.format() == AudioFormat::Mp4 {
                    let mut reader = self.open_decrypted();
                    mp4::probe(&mut reader)
                } else {
                    None
                }
            })
            .clone()
    }

    /// The codec actually carried, preferring the MP4 sample entry over the sniffed magic.
    pub fn codec_display_name(&self) -> String {
        if let Some(track) = self.mp4_track() {
            return track.codec_name;
        }
        match self.format() {
            AudioFormat::Mp3 => "MPEG-1/2 Audio Layer III (MP3)".to_owned(),
            AudioFormat::Flac => "FLAC".to_owned(),
            AudioFormat::Eac3 => self.format_detail().unwrap_or_else(|| "Dolby Digital Plus (E-AC-3)".to_owned()),
            AudioFormat::Ac3 => self.format_detail().unwrap_or_else(|| "Dolby Digital (AC-3)".to_owned()),
            AudioFormat::Aac => "AAC (ADTS)".to_owned(),
            AudioFormat::Ogg => "Ogg".to_owned(),
            AudioFormat::Wav => "RIFF/WAVE".to_owned(),
            AudioFormat::Mp4 => "ISO Base Media".to_owned(),
            AudioFormat::Unknown => "unknown".to_owned(),
        }
    }

    /// Reads the embedded cover art bytes, trimmed to the image itself.
    pub fn read_embedded_image(&self) -> Option<Vec<u8>> {
        let image = self.inner.embedded?;
        let mut buffer = vec![0u8; image.image_length];
        let read = read_file_at(&self.inner.file, image.offset, &mut buffer).ok()?;
        buffer.truncate(read);
        Some(buffer)
    }

    fn read_decrypted_at(&self, offset: u64, destination: &mut [u8]) -> usize {
        let Some(phase) = offset.checked_sub(self.inner.audio_offset) else {
            return 0;
        };
        let read = read_file_at(&self.inner.file, offset, destination).unwrap_or(0);
        if read > 0 {
            self.inner.keystream.apply(&mut destination[..read], phase);
        }
        read
    }

    /// Opens the decrypted payload as a seekable read-only stream with its own file handle.
    pub fn open_decrypted(&self) -> DecryptedReader {
        let file = self.inner.file.try_clone().expect("duplicating the container handle");
        DecryptedReader::new(file, self.inner.keystream.clone(), self.inner.audio_offset, self.audio_length())
    }

    /// Streams the decrypted payload to `destination` with optional progress (bytes written).
    pub fn copy_audio_to<W: Write>(
        &self,
        destination: &mut W,
        progress: Option<&dyn Fn(u64)>,
        cancel: &CancelToken,
    ) -> Result<u64> {
        const BUFFER_SIZE: usize = 1 << 20;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        let length = self.audio_length();
        let mut written = 0u64;

        while written < length {
            cancel.check()?;
            let want = (length - written).min(BUFFER_SIZE as u64) as usize;
            let read = read_file_at(&self.inner.file, self.inner.audio_offset + written, &mut buffer[..want])?;
            if read == 0 {
                break;
            }
            self.inner.keystream.apply(&mut buffer[..read], written);
            destination.write_all(&buffer[..read])?;
            written += read as u64;
            if let Some(p) = progress {
                p(written);
            }
        }
        Ok(written)
    }

    /// Writes the decrypted payload to `path`.
    pub fn extract_audio_to(
        &self,
        path: impl AsRef<Path>,
        reporter: &Reporter,
        cancel: &CancelToken,
    ) -> Result<u64> {
        let mut destination = std::io::BufWriter::with_capacity(1 << 20, File::create(path.as_ref())?);
        let total = self.audio_length().max(1);
        let written = self.copy_audio_to(
            &mut destination,
            Some(&|bytes| reporter.progress(0.05 + 0.30 * (bytes as f64 / total as f64))),
            cancel,
        )?;
        destination.flush()?;
        Ok(written)
    }
}

fn read_i32_le(file: &File, pos: &mut u64) -> Result<i32> {
    let mut b = [0u8; 4];
    read_exact_file_at(file, *pos, &mut b)?;
    *pos += 4;
    Ok(i32::from_le_bytes(b))
}

fn read_exact_file_at(file: &File, pos: u64, buf: &mut [u8]) -> Result<()> {
    let read = read_file_at(file, pos, buf)?;
    if read != buf.len() {
        return Err(Error::format("Unexpected end of .ncm container."));
    }
    Ok(())
}

/// Locates the first audio byte and any embedded cover art.
///
/// Two layouts are known and both are confirmed against the payload's own signature rather than
/// trusted: `[metadata][CRC32+5][audio]` and the immersive variant
/// `[metadata][CRC32+5][uint32 cover length][cover][audio]` whose cover is stored in the clear.
/// Anything else is recovered by a bounded scan.
fn resolve_payload(
    file: &File,
    keystream: &NcmKeystream,
    metadata_end: u64,
    container_len: u64,
    allow_scan: bool,
) -> Result<Option<(u64, NcmPayloadLayout, Option<NcmEmbeddedImage>)>> {
    let trailer_end = metadata_end + STANDARD_TRAILER_LENGTH;

    // Immersive layout: a uint32 block length followed by a clear-text image.
    let image = try_read_embedded_image(file, trailer_end, container_len)?;
    if let Some(img) = image {
        let after_image = img.offset + img.declared_length as u64;
        if after_image < container_len && probe_format(file, keystream, after_image) != AudioFormat::Unknown {
            return Ok(Some((after_image, NcmPayloadLayout::AfterEmbeddedImage, Some(img))));
        }
        // The image is real but the payload did not follow it; fall through while reporting it.
    }

    if trailer_end < container_len && probe_format(file, keystream, trailer_end) != AudioFormat::Unknown {
        return Ok(Some((trailer_end, NcmPayloadLayout::Standard, image)));
    }

    if allow_scan {
        if let Some(found) = scan_for_payload(file, keystream, metadata_end, trailer_end, container_len)? {
            return Ok(Some((found, NcmPayloadLayout::Scanned, image)));
        }
    }

    if !allow_scan {
        // Candidate-validation pass: without a confirmed signature the reading is not accepted
        // (the C# code always fell through to "standard at trailerEnd", so its second key reading
        // was never actually tried).
        return Ok(None);
    }

    if trailer_end >= container_len {
        return Ok(None);
    }

    Ok(Some((trailer_end, NcmPayloadLayout::Standard, image)))
}

/// Sequential chunked scan for an unambiguous payload signature.
///
/// Candidate `c` is tested by decrypting the bytes at `c` with phase 0 (i.e. mask index
/// `(j + 1) & 255` for byte `j` after `c`). Only a cheap 4-byte signature test runs per byte; when
/// it matches, a window is decrypted and validated properly (MPEG/ADTS need two consecutive frames,
/// FLAC/Ogg/WAV/MP4 have 4-8 byte magics). This replaces the C# byte-by-byte seek scan, which
/// issued up to 64 million positional reads on an unrecognised file.
fn scan_for_payload(
    file: &File,
    keystream: &NcmKeystream,
    metadata_end: u64,
    trailer_end: u64,
    container_len: u64,
) -> Result<Option<u64>> {
    let limit = container_len.saturating_sub(16).min(trailer_end + MAX_SCAN_DISTANCE);
    if limit <= metadata_end {
        return Ok(None);
    }

    const WINDOW: usize = 4096;
    let mask = keystream.mask();
    let mut buffer = vec![0u8; SCAN_CHUNK + SCAN_OVERLAP];
    let mut window = vec![0u8; WINDOW];
    let mut pos = metadata_end;

    while pos < limit {
        let want = ((limit - pos).min((SCAN_CHUNK + SCAN_OVERLAP) as u64)) as usize;
        let read = read_file_at(file, pos, &mut buffer[..want])?;
        if read < 4 {
            break;
        }
        let raw = &buffer[..read];
        let max_k = read.saturating_sub(4).min(SCAN_CHUNK);

        for k in 0..max_k {
            let candidate = pos + k as u64;
            if candidate == trailer_end || candidate > limit {
                continue;
            }
            // The mask phase is relative to the candidate start, so byte j after the candidate
            // uses mask[(j + 1) & 255] regardless of where the chunk begins.
            let b0 = raw[k] ^ mask[1];
            let b1 = raw[k + 1] ^ mask[2];
            let b2 = raw[k + 2] ^ mask[3];
            let b3 = raw[k + 3] ^ mask[4];
            let b4 = raw[k + 4] ^ mask[5];
            let b5 = raw[k + 5] ^ mask[6];
            let b6 = raw[k + 6] ^ mask[7];
            let b7 = raw[k + 7] ^ mask[8];

            let maybe = (b0 == b'f' && b1 == b'L' && b2 == b'a' && b3 == b'C')
                || (b0 == b'O' && b1 == b'g' && b2 == b'g' && b3 == b'S')
                || (b0 == b'R' && b1 == b'I' && b2 == b'F' && b3 == b'F')
                || (b0 == b'I' && b1 == b'D' && b2 == b'3')
                || (b0 == 0xFF && (b1 & 0xE0) == 0xE0)
                || (b4 == b'f' && b5 == b't' && b6 == b'y' && b7 == b'p');
            if !maybe {
                continue;
            }

            let win_len = read.saturating_sub(k).min(WINDOW);
            window[..win_len].copy_from_slice(&raw[k..k + win_len]);
            keystream.apply(&mut window[..win_len], 0);
            if crate::audio::detect::detect_scan_signature(&window[..win_len]).is_some() {
                return Ok(Some(candidate));
            }
        }

        if read < SCAN_CHUNK + SCAN_OVERLAP {
            break;
        }
        pos += SCAN_CHUNK as u64;
    }

    Ok(None)
}

fn try_read_embedded_image(file: &File, length_field_offset: u64, container_len: u64) -> Result<Option<NcmEmbeddedImage>> {
    if length_field_offset + 4 + 8 > container_len {
        return Ok(None);
    }
    let mut length_bytes = [0u8; 4];
    if read_file_at(file, length_field_offset, &mut length_bytes)? != 4 {
        return Ok(None);
    }
    let declared = u32::from_le_bytes(length_bytes);
    let image_offset = length_field_offset + 4;
    if declared == 0 || image_offset + declared as u64 > container_len {
        return Ok(None);
    }

    let mut head = [0u8; 16];
    let head_len = (declared as usize).min(16);
    let head_read = read_file_at(file, image_offset, &mut head[..head_len])?;
    let format = detect_image(&head[..head_read]);
    if format == ImageFormat::Unknown {
        return Ok(None);
    }

    // Trim to the image's own end marker so trailing container padding is never tagged on.
    let probe_length = (declared as usize).min(4 << 20);
    let mut block = vec![0u8; probe_length];
    let read = read_file_at(file, image_offset, &mut block)?;
    let image_length = find_image_length(&block[..read], format);

    Ok(Some(NcmEmbeddedImage {
        offset: image_offset,
        declared_length: declared,
        image_length,
        format,
    }))
}

fn probe_format(file: &File, keystream: &NcmKeystream, offset: u64) -> AudioFormat {
    // A 4 KB window: enough for the two-frame confirmation MPEG/ADTS signatures need.
    let mut head = vec![0u8; 4096];
    let read = read_file_at(file, offset, &mut head).unwrap_or(0);
    if read < 4 {
        return AudioFormat::Unknown;
    }
    head.truncate(read);
    // Phase 0: the candidate is being tested as the payload start.
    keystream.apply(&mut head, 0);
    let (format, _) = detect(&head);
    match format {
        // Two-byte sync words occur by chance often enough that a wrong key would otherwise
        // "recognise" a payload; require the stricter two-frame confirmation here as well.
        AudioFormat::Mp3 | AudioFormat::Aac => {
            if crate::audio::detect::detect_scan_signature(&head) == Some(format) {
                format
            } else {
                AudioFormat::Unknown
            }
        }
        other => other,
    }
}
