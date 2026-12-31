//! Builds `.ncm` containers (used by `vividcar pack`, tests and round-trip fixtures).

use crate::audio::image::ImageFormat;
use crate::ncm::crypto;
use crate::ncm::keystream::NcmKeystream;
use crate::util::crc32;
use serde_json::json;
use std::io::Write;

#[derive(Clone, Debug, Default)]
pub struct NcmWriteOptions {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub music_id: Option<i64>,
    pub format: String,
    pub duration_ms: Option<i64>,
    pub cover_url: Option<String>,
    /// When set, the container is built in the immersive layout: a `uint32` length and the image in
    /// the clear, ahead of the encrypted audio.
    pub embedded_cover: Option<Vec<u8>>,
}

impl NcmWriteOptions {
    pub fn new(format: &str) -> Self {
        Self {
            format: format.to_owned(),
            ..Default::default()
        }
    }
}

/// Builds the metadata JSON in the shape NetEase itself uses.
pub fn build_metadata_json(options: &NcmWriteOptions) -> String {
    let mut artist = Vec::new();
    if let Some(name) = options.artist.as_ref().filter(|s| !s.trim().is_empty()) {
        artist.push(json!([name, "1"]));
    }
    let value = json!({
        "musicId": options.music_id.unwrap_or(0).to_string(),
        "musicName": options.title.clone().unwrap_or_else(|| "Unknown".to_owned()),
        "artist": artist,
        "albumId": "1",
        "album": options.album.clone().or_else(|| options.title.clone()).unwrap_or_else(|| "Unknown".to_owned()),
        "albumPic": options.cover_url.clone().unwrap_or_default(),
        "bitrate": 320000,
        "duration": options.duration_ms.unwrap_or(0),
        "format": options.format,
    });
    value.to_string()
}

/// Generates a random-looking per-file key of the length real containers use (~98 printable
/// characters). Any non-empty key works with the keystream; this avoids a `rand` dependency.
pub fn create_key() -> Vec<u8> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut state = seed();
    let mut key = vec![0u8; 98];
    for slot in &mut key {
        state = splitmix64(state);
        *slot = ALPHABET[(state % ALPHABET.len() as u64) as usize];
    }
    key
}

fn seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    nanos ^ ((std::process::id() as u64) << 32) ^ 0xA076_1D64_78BD_642F
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Writes a container to `destination` from an unencrypted audio payload.
pub fn write_container<W: Write>(
    destination: &mut W,
    audio: &[u8],
    options: &NcmWriteOptions,
    audio_key: Option<&[u8]>,
) -> crate::error::Result<()> {
    let key = match audio_key {
        Some(k) if !k.is_empty() => k.to_vec(),
        Some(_) => return Err(crate::error::Error::conversion("The audio key must not be empty.")),
        None => create_key(),
    };

    destination.write_all(b"CTENFDAM")?;
    destination.write_all(&[0x01, 0x70])?;

    let key_block = crypto::encode_key_block(&key);
    destination.write_all(&(key_block.len() as i32).to_le_bytes())?;
    destination.write_all(&key_block)?;

    let metadata_block = crypto::encode_metadata_block(&build_metadata_json(options));
    destination.write_all(&(metadata_block.len() as i32).to_le_bytes())?;
    destination.write_all(&metadata_block)?;

    // The audio is masked with the same periodic keystream the reader removes.
    let keystream = NcmKeystream::new(&key)?;
    let mut masked = audio.to_vec();
    keystream.apply(&mut masked, 0);

    // Trailer: a CRC32 over the masked payload, then five reserved bytes.
    let mut trailer = [0u8; 9];
    trailer[0..4].copy_from_slice(&crc32(&masked).to_le_bytes());
    destination.write_all(&trailer)?;

    if let Some(cover) = options.embedded_cover.as_ref().filter(|c| !c.is_empty()) {
        destination.write_all(&(cover.len() as u32).to_le_bytes())?;
        destination.write_all(cover)?;
    }

    destination.write_all(&masked)?;
    Ok(())
}

/// Convenience: builds a container in memory.
pub fn build_container(audio: &[u8], options: &NcmWriteOptions, audio_key: Option<&[u8]>) -> crate::error::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(audio.len() + 4096);
    write_container(&mut out, audio, options, audio_key)?;
    Ok(out)
}

/// Sniffs the image format of a cover block for convenience.
pub fn guess_image_format(data: &[u8]) -> ImageFormat {
    crate::audio::image::detect_image(data)
}
