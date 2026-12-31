//! Parsing and loading of NetEase lyric sidecars (hybrid JSON + LRC, GBK/UTF-8/UTF-16).

use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub timestamp_ms: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct LyricDocument {
    pub lines: Vec<LyricLine>,
}

impl LyricDocument {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Parses hybrid NetEase or plain LRC content.
    pub fn parse(content: &str) -> Self {
        let mut lines: Vec<LyricLine> = Vec::new();

        for raw in content.split('\n') {
            let line = raw.trim_end_matches(['\r', ' ', '\t']);
            if line.is_empty() {
                continue;
            }

            if line.starts_with('{') {
                if let Some(credit) = parse_credit_line(line) {
                    lines.push(credit);
                }
                continue;
            }

            if is_tag_line(line) {
                // [ti:] [ar:] [offset:] and friends carry no lyric text.
                continue;
            }

            if let Some((stamps, text)) = parse_timed_line(line) {
                let text = strip_word_timings(&text).trim_end().to_owned();
                for stamp in stamps {
                    lines.push(LyricLine {
                        timestamp_ms: stamp,
                        text: text.clone(),
                    });
                }
                continue;
            }

            // Untimed trailing text: keep it, anchored to the last known position.
            let ts = lines.last().map(|l| l.timestamp_ms).unwrap_or(0.0);
            lines.push(LyricLine {
                timestamp_ms: ts,
                text: line.trim().to_owned(),
            });
        }

        // Stable sort so credits sharing a timestamp keep their authored order.
        lines.sort_by(|a, b| a.timestamp_ms.partial_cmp(&b.timestamp_ms).unwrap_or(std::cmp::Ordering::Equal));
        Self { lines }
    }

    /// Renders standard LRC, the form players read for synchronised display.
    pub fn to_lrc(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            let total_ms = line.timestamp_ms.max(0.0).round() as u64;
            let minutes = total_ms / 60_000;
            let seconds = (total_ms % 60_000) / 1000;
            let millis = total_ms % 1000;
            out.push_str(&format!("[{minutes}:{seconds:02}.{millis:03}]{}\n", line.text));
        }
        out
    }

    /// Renders the text alone, for players that only display unsynchronised lyrics.
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(&line.text);
            out.push('\n');
        }
        out
    }
}

/// Reads one of NetEase's `{"t":0,"c":[{"tx":"..."}]}` credit lines.
fn parse_credit_line(line: &str) -> Option<LyricLine> {
    let root: Value = serde_json::from_str(line).ok()?;
    let milliseconds = root.get("t").and_then(|t| t.as_f64()).unwrap_or(0.0);
    let parts = root.get("c")?.as_array()?;

    let mut text = String::new();
    for part in parts {
        if let Some(piece) = part.get("tx").and_then(|tx| tx.as_str()) {
            text.push_str(piece);
        }
    }
    let combined = text.trim();
    if combined.is_empty() {
        return None;
    }
    Some(LyricLine {
        timestamp_ms: milliseconds,
        text: combined.to_owned(),
    })
}

/// `[ti:...]`, `[ar:...]`, `[offset:...]` etc.: a bracket whose key is alphabetic.
fn is_tag_line(line: &str) -> bool {
    if !line.starts_with('[') || !line.ends_with(']') {
        return false;
    }
    let Some(colon) = line.find(':') else {
        return false;
    };
    let key = &line[1..colon];
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphabetic())
}

/// Parses `[mm:ss.xx][mm:ss.xx]text`, returning the timestamps and the remaining text.
fn parse_timed_line(line: &str) -> Option<(Vec<f64>, String)> {
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut stamps = Vec::new();
    while pos < bytes.len() && bytes[pos] == b'[' {
        let close = line[pos + 1..].find(']')? + pos + 1;
        let inner = &line[pos + 1..close];
        let Some(ms) = parse_timestamp(inner) else {
            break;
        };
        stamps.push(ms);
        pos = close + 1;
    }
    if stamps.is_empty() {
        return None;
    }
    Some((stamps, line[pos..].to_owned()))
}

/// Parses `mm:ss`, `mm:ss.xx`, `mm:ss:xx` into milliseconds.
fn parse_timestamp(inner: &str) -> Option<f64> {
    let colon = inner.find(':')?;
    let minutes_part = &inner[..colon];
    if minutes_part.is_empty() || !minutes_part.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let minutes: f64 = minutes_part.parse().ok()?;
    let rest: String = inner[colon + 1..].chars().map(|c| if c == ':' { '.' } else { c }).collect();
    if rest.is_empty() {
        return None;
    }
    let seconds: f64 = rest.parse().ok()?;
    Some(minutes * 60_000.0 + seconds * 1000.0)
}

/// Removes `<mm:ss.xx>` word-timing tags embedded in enhanced LRC lines.
fn strip_word_timings(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel) = text[i + 1..].find('>') {
                let inner = &text[i + 1..i + 1 + rel];
                if parse_timestamp(inner).is_some() {
                    i = i + 1 + rel + 1;
                    continue;
                }
            }
        }
        // Advance one full UTF-8 character.
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Decodes lyric bytes, detecting the encoding rather than assuming one.
pub fn decode_lyrics(bytes: &[u8]) -> String {
    if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        return decode_utf16(&bytes[2..], false);
    }
    // Strict UTF-8 rejects invalid sequences, which is what distinguishes it from GBK bytes.
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    // Not UTF-8: fall through to the Chinese legacy code page (GB18030 is a superset of GBK).
    encoding_rs::GB18030.decode(bytes).0.into_owned()
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| if little_endian { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
        .collect();
    String::from_utf16_lossy(&units)
}

/// Lower-cases and strips separators so file names can be compared loosely.
fn normalize(value: &str) -> String {
    value.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// Returns the path of the lyrics file that would be used, without reading it.
pub fn find_sidecar(ncm_path: &Path, title: Option<&str>) -> Option<PathBuf> {
    let full = std::fs::canonicalize(ncm_path).unwrap_or_else(|_| ncm_path.to_path_buf());
    let directory = full.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let stem = full.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();

    let exact = directory.join(format!("{stem}.lrc"));
    if exact.is_file() {
        return Some(exact);
    }

    let title = title.map(str::trim).filter(|t| !t.is_empty())?;
    let entries = std::fs::read_dir(&directory).ok()?;
    let candidates: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("lrc")).unwrap_or(false))
        .collect();

    let wanted = normalize(title);
    for candidate in &candidates {
        let name = normalize(&candidate.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        if name == wanted {
            return Some(candidate.clone());
        }
    }

    // Last resort: a title embedded in a longer file name, as when a download keeps the
    // "Artist - Title" form while the container stores only the title.
    for candidate in &candidates {
        let name = normalize(&candidate.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default());
        if !name.is_empty() && !wanted.is_empty() && (name.contains(&wanted) || wanted.contains(&name)) {
            return Some(candidate.clone());
        }
    }
    None
}

/// Reads and parses a lyrics file.
pub fn load_lrc(lrc_path: &Path, reporter: &crate::error::Reporter) -> Option<LyricDocument> {
    match std::fs::read(lrc_path) {
        Ok(bytes) => Some(LyricDocument::parse(&decode_lyrics(&bytes))),
        Err(e) => {
            reporter.log(format!(
                "lyrics    : could not read {} ({e})",
                lrc_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
            ));
            None
        }
    }
}

/// Locates lyrics for a container: an exact sibling `.lrc` first, then a file named after the
/// track title.
pub fn find_and_load(ncm_path: &Path, title: Option<&str>, reporter: &crate::error::Reporter) -> Option<LyricDocument> {
    let path = find_sidecar(ncm_path, title)?;
    let document = load_lrc(&path, reporter)?;
    if document.is_empty() {
        reporter.log(format!(
            "lyrics    : {} contained no lyric lines",
            path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        ));
        return None;
    }
    reporter.log(format!(
        "lyrics    : {} ({} lines)",
        path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        document.lines.len()
    ));
    Some(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hybrid_netease_lyrics() {
        let content = concat!(
            "{\"t\":0,\"c\":[{\"tx\":\"作词： \"},{\"tx\":\"方文山\"}]}\n",
            "[ti:夜曲]\n",
            "[00:01.00]一群嗜血的蚂蚁\n",
            "[00:05.50][00:10.00]被腐肉所吸引\n",
            "[00:07.20]我面无表情<00:07.50>看孤独的风景\n",
        );
        let doc = LyricDocument::parse(content);
        assert_eq!(doc.lines.len(), 5);
        assert_eq!(doc.lines[0].text, "作词： 方文山");
        assert_eq!(doc.lines[1].text, "一群嗜血的蚂蚁");
        assert_eq!(doc.lines[2].text, "被腐肉所吸引");
        assert_eq!(doc.lines[2].timestamp_ms, 5500.0);
        assert_eq!(doc.lines[3].timestamp_ms, 7200.0);
        assert_eq!(doc.lines[3].text, "我面无表情看孤独的风景");
        assert_eq!(doc.lines[4].timestamp_ms, 10000.0);

        let lrc = doc.to_lrc();
        assert!(lrc.contains("[0:01.000]一群嗜血的蚂蚁\n"));
        assert!(lrc.contains("[0:05.500]被腐肉所吸引\n"));
        assert!(doc.to_plain_text().starts_with("作词： 方文山\n"));
    }

    #[test]
    fn decodes_gbk_and_utf8_with_bom() {
        let (gbk, _, _) = encoding_rs::GB18030.encode("[00:01.00]中文歌词");
        assert_eq!(decode_lyrics(&gbk), "[00:01.00]中文歌词");

        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("[00:01.00]UTF8".as_bytes());
        assert_eq!(decode_lyrics(&bom), "[00:01.00]UTF8");
    }

    #[test]
    fn keeps_untimed_lines_anchored() {
        let doc = LyricDocument::parse("plain text\n[00:02.00]timed\nmore text");
        assert_eq!(doc.lines.len(), 3);
        assert_eq!(doc.lines[0].text, "plain text");
        assert_eq!(doc.lines[2].timestamp_ms, 2000.0);
    }
}
