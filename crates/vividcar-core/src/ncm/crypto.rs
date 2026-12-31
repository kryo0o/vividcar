//! Cryptographic primitives used by the NetEase Cloud Music `.ncm` container.
//!
//! Two independent layers protect an `.ncm` file:
//! 1. An AES-128-ECB layer wrapping the per-file RC4 key and the JSON metadata.
//! 2. A byte-wise RC4-derived keystream XORed over the compressed audio frames.
//!
//! Both fixed AES keys are constants of the container format, not user secrets.

use crate::error::{Error, Result};
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use base64::Engine as _;

/// AES-128 key protecting the per-file RC4 key. ASCII "hzHRAmso5kInbaxW".
const KEY_PROTECTION_KEY: [u8; 16] = [
    0x68, 0x7A, 0x48, 0x52, 0x41, 0x6D, 0x73, 0x6F, 0x35, 0x6B, 0x49, 0x6E, 0x62, 0x61, 0x78, 0x57,
];

/// AES-128 key protecting the JSON metadata block. ASCII "#14ljk_!\]&0U<'(".
const METADATA_PROTECTION_KEY: [u8; 16] = [
    0x23, 0x31, 0x34, 0x6C, 0x6A, 0x6B, 0x5F, 0x21, 0x5C, 0x5D, 0x26, 0x30, 0x55, 0x3C, 0x27, 0x28,
];

/// XOR mask applied to the raw key block before AES decryption.
const KEY_BLOCK_XOR: u8 = 0x64;
/// XOR mask applied to the raw metadata block before base64/AES decoding.
const METADATA_BLOCK_XOR: u8 = 0x63;

const METADATA_HEADER: &[u8] = b"163 key(Don't modify):";
const METADATA_PAYLOAD_PREFIX: &[u8] = b"music:";
const KEY_PAYLOAD_PREFIX: &[u8] = b"neteasecloudmusic";

/// Both readings of the AES plaintext of the key block.
///
/// The container's PKCS#7 padding is not applied uniformly by every writer: normally the final
/// block carries padding that must be stripped, but some payloads are an exact block multiple with
/// no padding at all. The caller verifies which reading yields coherent audio.
pub struct KeyCandidates {
    pub padded: Vec<u8>,
    pub verbatim: Vec<u8>,
    pub prefix_valid: bool,
}

/// Recovers the per-file RC4 key (padded reading only). Prefer [`decode_key_candidates`] when the
/// caller can validate the result against the payload.
pub fn decode_key_block(raw_key_block: &[u8]) -> Result<Vec<u8>> {
    Ok(decode_key_candidates(raw_key_block)?.padded)
}

pub fn decode_key_candidates(raw_key_block: &[u8]) -> Result<KeyCandidates> {
    if raw_key_block.is_empty() {
        return Err(Error::format("The .ncm key block is empty."));
    }

    let scrambled: Vec<u8> = raw_key_block.iter().map(|b| b ^ KEY_BLOCK_XOR).collect();
    let full = aes_ecb_decrypt(&scrambled, &KEY_PROTECTION_KEY)?;
    let unpadded = remove_pkcs7_padding(&full);

    let prefix_len = KEY_PAYLOAD_PREFIX.len().min(full.len());
    let prefix_valid = full[..prefix_len] == KEY_PAYLOAD_PREFIX[..prefix_len];

    let padded = if unpadded.len() > KEY_PAYLOAD_PREFIX.len() {
        unpadded[KEY_PAYLOAD_PREFIX.len()..].to_vec()
    } else {
        Vec::new()
    };
    let verbatim = if full.len() > KEY_PAYLOAD_PREFIX.len() {
        full[KEY_PAYLOAD_PREFIX.len()..].to_vec()
    } else {
        Vec::new()
    };

    Ok(KeyCandidates {
        padded,
        verbatim,
        prefix_valid,
    })
}

/// Decodes the AES/base64 protected JSON metadata block into UTF-8 JSON text.
pub fn decode_metadata_block(raw_metadata_block: &[u8]) -> Result<String> {
    if raw_metadata_block.len() <= METADATA_HEADER.len() {
        return Err(Error::format(
            "The .ncm metadata block is shorter than its 22-byte header.",
        ));
    }

    let unmasked: Vec<u8> = raw_metadata_block.iter().map(|b| b ^ METADATA_BLOCK_XOR).collect();
    let body = &unmasked[METADATA_HEADER.len()..];

    let cipher = base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|e| Error::format(format!("The .ncm metadata block is not valid base64: {e}")))?;

    let mut plain = aes_ecb_decrypt(&cipher, &METADATA_PROTECTION_KEY)?;
    plain = remove_pkcs7_padding(&plain);

    if plain.len() <= METADATA_PAYLOAD_PREFIX.len() {
        return Err(Error::format(
            "The .ncm metadata payload is shorter than its 6-byte prefix.",
        ));
    }

    String::from_utf8(plain[METADATA_PAYLOAD_PREFIX.len()..].to_vec())
        .map_err(|e| Error::format(format!("The .ncm metadata is not valid UTF-8: {e}")))
}

/// Wraps a raw per-file key into the container's key block: prefix, PKCS#7 pad, AES-128-ECB,
/// then the `0x64` XOR mask.
pub fn encode_key_block(audio_key: &[u8]) -> Vec<u8> {
    let mut plain = Vec::with_capacity(KEY_PAYLOAD_PREFIX.len() + audio_key.len());
    plain.extend_from_slice(KEY_PAYLOAD_PREFIX);
    plain.extend_from_slice(audio_key);

    let mut cipher = aes_ecb_encrypt(&add_pkcs7_padding(&plain), &KEY_PROTECTION_KEY);
    for b in &mut cipher {
        *b ^= KEY_BLOCK_XOR;
    }
    cipher
}

/// Wraps JSON metadata into the container's metadata block: the `music:` prefix, PKCS#7 pad,
/// AES-128-ECB, the ASCII header, base64, then the `0x63` XOR mask.
pub fn encode_metadata_block(json: &str) -> Vec<u8> {
    let mut plain = Vec::with_capacity(METADATA_PAYLOAD_PREFIX.len() + json.len());
    plain.extend_from_slice(METADATA_PAYLOAD_PREFIX);
    plain.extend_from_slice(json.as_bytes());

    let cipher = aes_ecb_encrypt(&add_pkcs7_padding(&plain), &METADATA_PROTECTION_KEY);
    let base64 = base64::engine::general_purpose::STANDARD.encode(cipher);

    let mut block = Vec::with_capacity(METADATA_HEADER.len() + base64.len());
    block.extend_from_slice(METADATA_HEADER);
    block.extend_from_slice(base64.as_bytes());
    for b in &mut block {
        *b ^= METADATA_BLOCK_XOR;
    }
    block
}

fn aes_ecb_decrypt(cipher: &[u8], key: &[u8; 16]) -> Result<Vec<u8>> {
    if cipher.is_empty() || cipher.len() % 16 != 0 {
        return Err(Error::format(format!(
            "AES block length {} is not a positive multiple of 16.",
            cipher.len()
        )));
    }
    let aes = Aes128::new(GenericArray::from_slice(key));
    let mut out = cipher.to_vec();
    for chunk in out.chunks_exact_mut(16) {
        aes.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    Ok(out)
}

fn aes_ecb_encrypt(plain: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let aes = Aes128::new(GenericArray::from_slice(key));
    let mut out = plain.to_vec();
    for chunk in out.chunks_exact_mut(16) {
        aes.encrypt_block(GenericArray::from_mut_slice(chunk));
    }
    out
}

fn add_pkcs7_padding(data: &[u8]) -> Vec<u8> {
    let padding = 16 - (data.len() % 16);
    let mut padded = Vec::with_capacity(data.len() + padding);
    padded.extend_from_slice(data);
    padded.resize(data.len() + padding, padding as u8);
    padded
}

/// Lenient PKCS#7 strip: returns the input unchanged when the tail is not valid padding. A wrong
/// AES key produces random bytes that occasionally end in a plausible pad byte, which is why the
/// key block has a second (verbatim) reading and the prefix check.
pub fn remove_pkcs7_padding(data: &[u8]) -> Vec<u8> {
    let Some(&pad) = data.last() else {
        return Vec::new();
    };
    let pad = pad as usize;
    if pad == 0 || pad > 16 || pad > data.len() {
        return data.to_vec();
    }
    if data[data.len() - pad..].iter().any(|&b| b as usize != pad) {
        return data.to_vec();
    }
    data[..data.len() - pad].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_block_round_trip() {
        let key = b"0123456789ABCDEF0123456789ABCDEF";
        let block = encode_key_block(key);
        let candidates = decode_key_candidates(&block).unwrap();
        assert!(candidates.prefix_valid);
        assert_eq!(candidates.padded, key);
    }

    #[test]
    fn metadata_block_round_trip() {
        let json = r#"{"musicName":"测试","artist":[["歌手",1]]}"#;
        let block = encode_metadata_block(json);
        assert_eq!(decode_metadata_block(&block).unwrap(), json);
    }

    #[test]
    fn rejects_empty_key_block() {
        assert!(decode_key_candidates(&[]).is_err());
    }
}
