//! Chooses an encoder that widespread players can actually decode, at the source's quality tier.

use crate::audio::AudioFormat;
use crate::ncm::NcmFile;
use crate::pipeline::options::{HardwareAcceleration, OutputFormat};
use crate::tools::{FfmpegTool, HardwareFamilyInfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioQualityTier {
    Lossy,
    Lossless,
}

/// The encoder, container and channel count a re-encode should target.
#[derive(Clone, Debug)]
pub struct EncodeChoice {
    pub encoder: String,
    pub fallback_encoder: String,
    pub codec_label: String,
    pub extension: String,
    pub target_channels: Option<u32>,
    pub accelerated: bool,
    pub reason: String,
}

/// Determines whether a payload is lossless or lossy.
pub fn tier_of(ncm: &NcmFile) -> AudioQualityTier {
    let fourcc = ncm.mp4_track().map(|t| t.codec_fourcc).unwrap_or_default();
    match ncm.format() {
        AudioFormat::Flac | AudioFormat::Wav => AudioQualityTier::Lossless,
        // PCM and ALAC in an MP4 are lossless; everything else the container holds is not.
        AudioFormat::Mp4 if matches!(fourcc.as_str(), "alac" | "lpcm" | "twos" | "sowt" | "in24" | "in32") => {
            AudioQualityTier::Lossless
        }
        _ => AudioQualityTier::Lossy,
    }
}

/// Picks the encoder for a re-encode. Returns the choice and an optional note explaining anything
/// the caller should know (e.g. why an accelerator was not used).
pub fn select(
    requested: OutputFormat,
    tier: AudioQualityTier,
    source_channels: u32,
    hardware: HardwareAcceleration,
    ffmpeg: Option<&FfmpegTool>,
) -> (EncodeChoice, Option<String>) {
    let source_channels = source_channels as i32;
    let mut note: Option<String> = None;

    let (codec, fallback, label, extension, channels, reason): (&str, &str, &str, &str, Option<u32>, String) =
        if requested == OutputFormat::Mp3 {
            ("mp3", "libmp3lame", "MP3", ".mp3", Some(2), "MP3 请求：立体声，兼容所有播放器".to_owned())
        } else if requested == OutputFormat::Flac {
            (
                "flac",
                "flac",
                "FLAC",
                ".flac",
                (source_channels > 8).then_some(8),
                if source_channels > 8 { "FLAC 上限 8 声道，超出部分降混".to_owned() } else { "FLAC 请求：无损保留".to_owned() },
            )
        } else if tier == AudioQualityTier::Lossless {
            if source_channels > 8 {
                ("aac", "aac", "AAC-LC 5.1", ".m4a", Some(6), "无损源但超过 8 声道，FLAC 放不下，改用通用性最好的多声道 AAC".to_owned())
            } else {
                ("flac", "flac", "FLAC", ".flac", None, "无损源 → 无损目标，FLAC 是兼容性最好的无损格式".to_owned())
            }
        } else if source_channels > 2 {
            ("aac", "aac", "AAC-LC 5.1", ".m4a", Some(6), "有损多声道源 → AAC-LC 5.1，Windows/移动端/播放器通用".to_owned())
        } else {
            ("aac", "aac", "AAC-LC", ".m4a", Some(2), "有损源 → AAC-LC，兼容性优于 MP3 且同码率质量更好".to_owned())
        };

    let mut encoder = fallback.to_owned();
    let mut accelerated = false;

    // The bundled AV3A ffmpeg has no libmp3lame, but ships Windows Media Foundation's mp3_mf.
    if codec == "mp3" {
        if let Some(tool) = ffmpeg {
            let encoders = tool.encoder_names();
            if !encoders.is_empty() && !encoders.contains("libmp3lame") && encoders.contains("mp3_mf") {
                encoder = "mp3_mf".to_owned();
                note = Some("本机 ffmpeg 没有 libmp3lame，改用 Windows Media Foundation 的 mp3_mf".to_owned());
            }
        }
    }

    if hardware != HardwareAcceleration::Disabled {
        if let Some(tool) = ffmpeg {
            let (found, accelerator_note) = find_accelerated_encoder(codec, hardware, tool);
            match found {
                Some(name) => {
                    encoder = name;
                    accelerated = true;
                }
                None => {
                    note = Some(accelerator_note.unwrap_or_else(|| {
                        format!("{} 没有可用的 {codec} 编码器，改用 CPU 编码", hardware.label())
                    }));
                }
            }
        }
    }

    let codec_label = format!("{label}{}", if accelerated { "（硬件/系统编码）" } else { "" });
    (
        EncodeChoice {
            encoder,
            fallback_encoder: fallback.to_owned(),
            codec_label,
            extension: extension.to_owned(),
            target_channels: channels,
            accelerated,
            reason,
        },
        note,
    )
}

fn find_accelerated_encoder(
    codec: &str,
    hardware: HardwareAcceleration,
    ffmpeg: &FfmpegTool,
) -> (Option<String>, Option<String>) {
    let families = ffmpeg.hardware_families();
    let selected: Option<&HardwareFamilyInfo> = if hardware == HardwareAcceleration::Auto {
        // Only audio-capable families can accelerate an audio encode; in practice that is Media
        // Foundation, which is why the search is restricted rather than "first available".
        match families.iter().find(|f| f.is_available() && f.has_audio_encoder) {
            Some(f) => Some(f),
            None => {
                return (
                    None,
                    Some("自动：本机 ffmpeg 没有音频硬件编码器（NVENC/QSV/AMF/VA-API 等均为视频专用），改用 CPU 编码".to_owned()),
                )
            }
        }
    } else {
        match families.iter().find(|f| f.family == hardware) {
            Some(f) if f.is_available() => Some(f),
            _ => {
                return (
                    None,
                    Some(format!("所选硬件加速（{}）在本机 ffmpeg 中不可用，已回退 CPU 编码", hardware.label())),
                )
            }
        }
    };

    let Some(selected) = selected else {
        return (None, None);
    };
    if !selected.has_audio_encoder {
        let sample = selected.encoders.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        return (None, Some(format!("{} 只有视频编码器（{sample}…），音频仍需 CPU 编码", selected.name)));
    }
    let Some(encoder_name) = media_foundation_by_codec(codec) else {
        return (None, Some(format!("{} 没有 {codec} 编码器，改用 CPU", selected.name)));
    };
    if !selected.encoders.iter().any(|e| e.eq_ignore_ascii_case(encoder_name)) {
        return (None, Some(format!("{} 未提供 {encoder_name}，改用 CPU", selected.name)));
    }
    (Some(encoder_name.to_owned()), None)
}

fn media_foundation_by_codec(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "aac" => Some("aac_mf"),
        "mp3" => Some("mp3_mf"),
        "ac3" => Some("ac3_mf"),
        "eac3" => Some("eac3_mf"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_by_tier_and_channels() {
        let (choice, _) = select(OutputFormat::Compatible, AudioQualityTier::Lossless, 2, HardwareAcceleration::Disabled, None);
        assert_eq!(choice.encoder, "flac");
        assert_eq!(choice.extension, ".flac");

        let (choice, _) = select(OutputFormat::Compatible, AudioQualityTier::Lossy, 12, HardwareAcceleration::Disabled, None);
        assert_eq!(choice.encoder, "aac");
        assert_eq!(choice.target_channels, Some(6));

        let (choice, _) = select(OutputFormat::Mp3, AudioQualityTier::Lossless, 8, HardwareAcceleration::Disabled, None);
        assert_eq!(choice.encoder, "libmp3lame");
        assert_eq!(choice.target_channels, Some(2));

        let (choice, _) = select(OutputFormat::Flac, AudioQualityTier::Lossy, 12, HardwareAcceleration::Disabled, None);
        assert_eq!(choice.encoder, "flac");
        assert_eq!(choice.target_channels, Some(8));
    }
}
