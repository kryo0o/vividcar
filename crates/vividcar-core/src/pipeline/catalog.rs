//! The output formats offered to a user, in the order they should appear.
//!
//! Lives in the core library rather than the UI so the command line, the desktop window and the
//! tests all read one list.

use crate::pipeline::ladder::CodecLadder;
use crate::pipeline::options::OutputFormat;
use std::sync::LazyLock;

#[derive(Clone, Debug)]
pub struct FormatOption {
    pub label: String,
    pub format: OutputFormat,
    /// Set when the entry names one codec from [`CodecLadder`]; `None` for modes.
    pub codec_key: Option<String>,
}

pub struct FormatCatalog;

impl FormatCatalog {
    /// Every format a user can choose, in display order.
    pub fn all() -> &'static [FormatOption] {
        static ALL: LazyLock<Vec<FormatOption>> = LazyLock::new(|| {
            let mut options = vec![
                FormatOption {
                    label: "M4A 高码率（有损 AAC-LC，最多8声道）".to_owned(),
                    format: OutputFormat::Compatible,
                    codec_key: Some("aac".to_owned()),
                },
                FormatOption {
                    label: "自动兼容（同级编码，按兼容性逐档尝试）".to_owned(),
                    format: OutputFormat::Compatible,
                    codec_key: None,
                },
                FormatOption {
                    label: "MP3（已是 MP3 则直接重封装）".to_owned(),
                    format: OutputFormat::Mp3,
                    codec_key: None,
                },
                FormatOption {
                    label: "FLAC（已是 FLAC 则直接重封装）".to_owned(),
                    format: OutputFormat::Flac,
                    codec_key: None,
                },
            ];

            for rung in CodecLadder::rungs() {
                if matches!(rung.key, "mp3" | "flac" | "aac") {
                    continue;
                }
                options.push(FormatOption {
                    label: CodecLadder::describe(rung),
                    format: OutputFormat::Compatible,
                    codec_key: Some(rung.key.to_owned()),
                });
            }

            options.push(FormatOption {
                label: "原样无损提取（不改编码，保留原始容器与声道）".to_owned(),
                format: OutputFormat::LosslessCopy,
                codec_key: None,
            });
            options
        });
        &ALL
    }

    /// Finds the entry that names a given codec.
    pub fn for_codec(key: &str) -> Option<&'static FormatOption> {
        Self::all()
            .iter()
            .find(|o| o.codec_key.as_deref().is_some_and(|k| k.eq_ignore_ascii_case(key)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_starts_with_aac_and_ends_with_lossless_copy() {
        let all = FormatCatalog::all();
        assert_eq!(all.first().unwrap().codec_key.as_deref(), Some("aac"));
        assert_eq!(all.last().unwrap().format, OutputFormat::LosslessCopy);
        // mp3/flac/aac are represented by their mode entries, not duplicated from the ladder.
        let codec_keys: Vec<&str> = all.iter().filter_map(|o| o.codec_key.as_deref()).collect();
        assert_eq!(codec_keys.iter().filter(|k| **k == "aac").count(), 1);
        assert!(!codec_keys.contains(&"mp3"));
        assert!(!codec_keys.contains(&"flac"));
        assert!(codec_keys.contains(&"wavpack"));
        assert!(FormatCatalog::for_codec("FLAC").is_none() || FormatCatalog::for_codec("FLAC").unwrap().format != OutputFormat::Flac);
    }
}
