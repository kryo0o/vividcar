//! The ordered set of codecs a re-encode may fall back through, and the catalogue a user picks from.

use crate::tools::FfmpegTool;
use std::sync::LazyLock;

/// One codec VividCar can encode to, and everything a chooser needs to know about it.
#[derive(Clone, Debug)]
pub struct EncodeTarget {
    /// Stable identifier used by the CLI and the settings file.
    pub key: &'static str,
    pub label: &'static str,
    /// The ffmpeg encoder name, or `None` for a rung no build provides.
    pub encoder: Option<&'static str>,
    pub extension: &'static str,
    /// Encoder-specific ffmpeg arguments (bitrate, `-strict`, ...).
    pub extra_arguments: Vec<String>,
    /// Most channels this encoder was *measured* to produce.
    pub max_channels: u32,
    pub lossless: bool,
    /// True when VividCar's own writers handle this container's tags.
    pub self_tagged: bool,
    /// True for the final MP4/MP3 rungs, which warrant a warning when reached.
    pub last_resort: bool,
    pub compatibility: &'static str,
    pub note: &'static str,
    /// Whether the automatic fallback may land here.
    pub in_ladder: bool,
}

pub struct CodecLadder;

pub const MAX_DISPLAYED_CHANNELS: u32 = 255;

impl CodecLadder {
    /// Every codec VividCar knows how to ask ffmpeg for, in preference order.
    pub fn rungs() -> &'static [EncodeTarget] {
        static RUNGS: LazyLock<Vec<EncodeTarget>> = LazyLock::new(|| {
            let rung = |key, label, encoder, extension, extra: &[&str], max_channels, lossless, self_tagged, last_resort, compatibility, note, in_ladder| EncodeTarget {
                key,
                label,
                encoder: Some(encoder),
                extension,
                extra_arguments: extra.iter().map(|s| (*s).to_owned()).collect(),
                max_channels,
                lossless,
                self_tagged,
                last_resort,
                compatibility,
                note,
                in_ladder,
            };
            vec![
                rung("wavpack", "WavPack", "wavpack", ".wv", &[], 64, true, false, false,
                    "foobar2000 / VLC / mpv 可放；系统自带播放器大多不行",
                    "实测可无损承载至 64 声道，是本表中唯一不会为降混而丢声道的无损选择", true),
                rung("truehd", "Dolby TrueHD", "truehd", ".mka", &["-strict", "-2"], 6, true, false, false,
                    "VLC / PotPlayer / mpv 可放；Windows Media Player 不支持",
                    "ffmpeg 的 TrueHD 编码器实测上限 6 声道（5.1）；需 Matroska 容器", true),
                rung("eac3", "E-AC-3 (DD+)", "eac3", ".mka", &[], 6, false, false, false,
                    "电视、功放与主流播放器广泛支持",
                    "ffmpeg 无法写入 Atmos 对象元数据，因此这是 DD+ 而非真正的 Atmos；实测上限 5.1", true),
                rung("dts", "DTS", "dca", ".mka", &["-strict", "-2"], 6, false, false, false,
                    "家庭影院设备与 VLC / PotPlayer 支持",
                    "ffmpeg 没有 DTS-HD MA 编码器，dca 产出的是有损 DTS 核心；实测上限 5.1", true),
                rung("flac", "FLAC", "flac", ".flac", &[], 8, true, true, false,
                    "全平台通用，无损首选",
                    "上限 8 声道，超过需降混", true),
                // The two PCM entries sit beside FLAC because that is where a chooser looks for
                // lossless, but neither takes part in the automatic ladder.
                rung("wav", "WAV (16-bit PCM)", "pcm_s16le", ".wav", &[], 256, true, false, false,
                    "所有播放器与音频编辑软件都支持",
                    "未压缩 PCM，文件极大。16 位与 NCM 负载的位深一致，因此逐比特无损；负载若为 24 位请改用 WAV (24-bit PCM)", false),
                rung("wav24", "WAV (24-bit PCM)", "pcm_s24le", ".wav", &[], 64, true, false, false,
                    "所有播放器与音频编辑软件都支持",
                    "未压缩 24 位 PCM，永远不会截断位深；但从 16 位源转 24 位要经过 ffmpeg 重采样器，实测上限 64 声道", false),
                rung("alac", "ALAC", "alac", ".m4a", &[], 8, true, true, false,
                    "Apple 生态原生支持；Windows Media Player 不支持",
                    "实测上限 8 声道", true),
                rung("opus", "Opus", "libopus", ".opus", &[], 8, false, false, false,
                    "现代浏览器与移动端；较老的硬件播放器不支持",
                    "标准声道映射上限 8 声道", true),
                rung("aac", "AAC-LC (MP4)", "aac", ".m4a", &["-profile:a", "aac_low"], 8, false, true, true,
                    "兼容性最好：Windows、移动端、各播放器通吃",
                    "标准 AAC-LC（MP4 封装），支持 7.1 声道，高码率下车载与播放器通用", true),
                rung("mp3", "MP3", "libmp3lame", ".mp3", &[], 2, false, true, true,
                    "所有播放器都支持",
                    "最后手段：仅立体声", true),
            ]
        });
        &RUNGS
    }

    /// Finds a codec by its key, ignoring case and surrounding spaces.
    pub fn find(key: &str) -> Option<&'static EncodeTarget> {
        let wanted = key.trim();
        if wanted.is_empty() {
            return None;
        }
        Self::rungs().iter().find(|r| r.key.eq_ignore_ascii_case(wanted))
    }

    pub fn is_codec_key(key: &str) -> bool {
        Self::find(key).is_some()
    }

    /// Reads as "WavPack · 无损 · 最多 64 声道 · foobar2000 / VLC / mpv 可放；…".
    pub fn describe(rung: &EncodeTarget) -> String {
        format!(
            "{} · {} · 最多 {} 声道 · {}",
            rung.label,
            if rung.lossless { "无损" } else { "有损" },
            rung.max_channels.min(MAX_DISPLAYED_CHANNELS),
            rung.compatibility
        )
    }

    /// Builds the ladder for one conversion: rungs this build cannot encode are dropped, and each
    /// remaining rung is told how many channels it should target.
    pub fn for_conversion(
        _source_channels: i32,
        bitrate_kbps: i32,
        ffmpeg: Option<&FfmpegTool>,
        only_key: Option<&str>,
        sample_rate: i32,
    ) -> Vec<EncodeTarget> {
        let available = ffmpeg.map(|f| f.encoder_names());
        let mut ladder = Vec::new();

        for rung in Self::rungs() {
            let Some(encoder) = rung.encoder else { continue };
            if let Some(key) = only_key {
                if !rung.key.eq_ignore_ascii_case(key) {
                    continue;
                }
            }
            // An explicit choice may name anything; the automatic ladder only walks the rungs that
            // are meant to be fallen back to.
            if only_key.is_none() && !rung.in_ladder {
                continue;
            }
            // Without a probe, assume everything is available and let ffmpeg report otherwise.
            let mut encoder_name = encoder;
            if let Some(set) = available {
                if !set.is_empty() && !set.contains(&encoder.to_ascii_lowercase()) {
                    // The bundled AV3A ffmpeg build has no libmp3lame, but it does carry Windows
                    // Media Foundation's mp3_mf; use that instead of dropping the rung.
                    if rung.key == "mp3" && set.contains("mp3_mf") {
                        encoder_name = "mp3_mf";
                    } else {
                        continue;
                    }
                }
            }
            let mut rung = rung.clone();
            rung.encoder = Some(encoder_name);
            rung.extra_arguments = with_encoding_parameters(&rung, bitrate_kbps, sample_rate);
            ladder.push(rung);
        }
        ladder
    }

    /// Reports whether the caller should be warned about the rung a conversion settled on.
    pub fn needs_warning(target: &EncodeTarget, source_channels: i32, fell_back: bool) -> bool {
        target.last_resort || fell_back || (target.max_channels as i32) < source_channels
    }

    /// Explains, in one line, what the fallback cost.
    pub fn describe_degradation(target: &EncodeTarget, source_channels: i32, attempt_index: usize) -> String {
        let mut reasons: Vec<String> = Vec::new();
        if attempt_index > 0 {
            reasons.push(format!("前 {attempt_index} 种编码不可用"));
        }
        if (target.max_channels as i32) < source_channels && source_channels > 0 {
            reasons.push(format!("{source_channels} 声道降混为 {}", target.max_channels));
        }
        if target.last_resort {
            reasons.push("已降到兼容性兜底编码".to_owned());
        }
        reasons.join("；")
    }
}

/// Applies the caller's bitrate and sample rate to the rung.
fn with_encoding_parameters(rung: &EncodeTarget, bitrate_kbps: i32, sample_rate: i32) -> Vec<String> {
    let mut arguments = rung.extra_arguments.clone();

    if !rung.lossless && bitrate_kbps > 0 {
        // AAC keeps the requested bitrate 1:1 (the car edition relies on this for 768 kbps 7.1);
        // other multichannel codecs get double so surround does not sound starved.
        let scaled = if rung.key == "aac" {
            bitrate_kbps
        } else if rung.max_channels >= 6 {
            bitrate_kbps * 2
        } else {
            bitrate_kbps
        };
        arguments.push("-b:a".to_owned());
        arguments.push(format!("{scaled}k"));
    }

    if sample_rate > 0 {
        arguments.push("-ar".to_owned());
        arguments.push(sample_rate.to_string());
    }

    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_order_and_descriptions() {
        let keys: Vec<&str> = CodecLadder::rungs().iter().map(|r| r.key).collect();
        assert_eq!(keys.first(), Some(&"wavpack"));
        assert_eq!(keys.last(), Some(&"mp3"));
        assert!(CodecLadder::find("AAC").is_some());
        assert!(CodecLadder::find("nope").is_none());
        let desc = CodecLadder::describe(CodecLadder::find("flac").unwrap());
        assert!(desc.contains("无损"));
        assert!(desc.contains("8 声道"));
    }

    #[test]
    fn automatic_ladder_excludes_pcm_rungs() {
        let ladder = CodecLadder::for_conversion(12, 768, None, None, 0);
        let keys: Vec<&str> = ladder.iter().map(|r| r.key).collect();
        assert!(!keys.contains(&"wav"));
        assert!(!keys.contains(&"wav24"));
        assert!(keys.contains(&"wavpack"));
    }

    #[test]
    fn aac_bitrate_is_not_doubled_but_others_are() {
        let ladder = CodecLadder::for_conversion(8, 768, None, Some("aac"), 44_100);
        let aac = &ladder[0];
        let bitrate_pos = aac.extra_arguments.iter().position(|a| a == "-b:a").unwrap();
        assert_eq!(aac.extra_arguments[bitrate_pos + 1], "768k");
        assert!(aac.extra_arguments.contains(&"-ar".to_owned()));
        assert!(aac.extra_arguments.contains(&"aac_low".to_owned()));

        let ladder = CodecLadder::for_conversion(8, 768, None, Some("eac3"), 0);
        let eac3 = &ladder[0];
        let bitrate_pos = eac3.extra_arguments.iter().position(|a| a == "-b:a").unwrap();
        assert_eq!(eac3.extra_arguments[bitrate_pos + 1], "1536k");
    }

    #[test]
    fn degradation_text_explains_loss() {
        let mp3 = CodecLadder::find("mp3").unwrap();
        let text = CodecLadder::describe_degradation(mp3, 12, 3);
        assert!(text.contains("12 声道降混为 2"));
        assert!(text.contains("兜底"));
        assert!(CodecLadder::needs_warning(mp3, 12, false));
    }
}
