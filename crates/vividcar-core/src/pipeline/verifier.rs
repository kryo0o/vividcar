//! Checks what an encoder actually produced, rather than trusting that it exited successfully.
//!
//! ffmpeg will happily *succeed* while silently changing the channel layout: asked for 12 channels,
//! its TrueHD encoder errors, its E-AC-3 and DTS encoders quietly emit 5.0, and its ALAC encoder
//! emits 6.1. Without a check, the fallback ladder would stop at the first rung that "worked" and
//! hand back a mix with half the channels missing.

use crate::audio::{read_flac_info, AudioFormat};
use crate::error::{CancelToken, Result};
use crate::tools::FfmpegTool;
use std::path::Path;

/// Reports how many channels an encoded file actually contains, or 0 when it cannot be told.
pub fn count_channels(ffmpeg: &FfmpegTool, path: &Path, cancel: &CancelToken) -> Result<u32> {
    // Prefer reading the container directly where a parser exists.
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "flac" => {
            if let Ok(mut file) = std::fs::File::open(path) {
                if let Some(info) = read_flac_info(&mut file) {
                    return Ok(info.channels);
                }
            }
        }
        "m4a" | "mp4" => {
            if let Ok(mut file) = std::fs::File::open(path) {
                if let Some(track) = crate::audio::mp4::probe(&mut file) {
                    return Ok(track.channels);
                }
            }
        }
        "mp3" => return Ok(2),
        _ => {}
    }

    count_channels_from_banner(ffmpeg, path, cancel)
}

/// Reads the channel layout out of ffmpeg's own description of the file.
fn count_channels_from_banner(ffmpeg: &FfmpegTool, path: &Path, cancel: &CancelToken) -> Result<u32> {
    // No output file is given, so ffmpeg only reports what it found and exits.
    let args = vec![
        "-hide_banner".to_owned(),
        "-i".to_owned(),
        path.to_string_lossy().into_owned(),
    ];
    let result = ffmpeg.run(&args, cancel)?;
    let text = format!("{}\n{}", result.stderr, result.stdout);
    Ok(parse_banner_layout(&text).as_deref().map(count_channels_from_layout).unwrap_or(0))
}

/// Finds the layout token ffmpeg prints between the sample rate and the bitrate:
/// `Audio: aac ..., 44100 Hz, 7.1, fltp, 768 kb/s`.
pub fn parse_banner_layout(text: &str) -> Option<String> {
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find("Hz,") {
        let start = search_from + rel + 3;
        let rest = text[start..].trim_start();
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '(' || *c == ')')
            .collect();
        if token.is_empty() {
            search_from = start;
            continue;
        }
        // ffmpeg prints channel layouts as lowercase words or dotted numbers; skip non-layouts
        // such as "fltp" (a sample format can directly follow "Hz," for some streams).
        let lower = token.to_ascii_lowercase();
        if lower.starts_with(|c: char| c.is_ascii_digit())
            || matches!(lower.as_str(), "mono" | "stereo" | "quad" | "octagonal" | "hexadecagonal" | "unknown")
        {
            return Some(lower);
        }
        search_from = start;
    }
    None
}

/// Turns a layout name into a channel count. Dotted layouts are summed ("7.1.4" is 12), named
/// layouts are mapped explicitly. An unrecognised value yields 0, which callers treat as "cannot
/// verify" rather than as a failure.
pub fn count_channels_from_layout(layout: &str) -> u32 {
    let mut cleaned = layout.trim().to_ascii_lowercase();
    if let Some(paren) = cleaned.find('(') {
        cleaned.truncate(paren);
    }
    match cleaned.as_str() {
        "mono" => return 1,
        "stereo" => return 2,
        "quad" => return 4,
        "octagonal" => return 8,
        "hexadecagonal" => return 16,
        "unknown" => return 0,
        _ => {}
    }
    let mut total = 0u32;
    let mut saw_digit = false;
    for part in cleaned.split('.') {
        if let Ok(v) = part.parse::<u32>() {
            total += v;
            saw_digit = true;
        }
    }
    if saw_digit {
        total
    } else {
        0
    }
}

/// Whether an encoded file carries the channel count that was asked for.
pub fn matches(actual: u32, expected: u32) -> bool {
    actual == 0 || expected == 0 || actual == expected
}

/// Extension helper used when picking the container for a payload format.
pub fn extension_for_format(format: AudioFormat) -> &'static str {
    format.extension()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_dotted_and_named_layouts() {
        assert_eq!(count_channels_from_layout("7.1"), 8);
        assert_eq!(count_channels_from_layout("7.1.4"), 12);
        assert_eq!(count_channels_from_layout("5.1(side)"), 6);
        assert_eq!(count_channels_from_layout("5.0"), 5);
        assert_eq!(count_channels_from_layout("stereo"), 2);
        assert_eq!(count_channels_from_layout("mono"), 1);
        assert_eq!(count_channels_from_layout("octagonal"), 8);
        assert_eq!(count_channels_from_layout("weird"), 0);
    }

    #[test]
    fn parses_layout_out_of_ffmpeg_banner() {
        let banner = "  Stream #0:0: Audio: aac (LC), 44100 Hz, 7.1, fltp, 768 kb/s";
        assert_eq!(parse_banner_layout(banner).as_deref(), Some("7.1"));
        let banner = "  Stream #0:0: Audio: flac, 48000 Hz, 7.1.4, s16, 3000 kb/s";
        assert_eq!(parse_banner_layout(banner).as_deref(), Some("7.1.4"));
        let banner = "  Stream #0:0: Audio: pcm_s16le, 44100 Hz, stereo, s16, 1411 kb/s";
        assert_eq!(parse_banner_layout(banner).as_deref(), Some("stereo"));
    }

    #[test]
    fn matches_treats_zero_as_unknown() {
        assert!(matches(0, 8));
        assert!(matches(8, 8));
        assert!(!matches(6, 8));
    }
}
