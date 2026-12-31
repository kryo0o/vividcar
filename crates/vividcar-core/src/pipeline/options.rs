//! Conversion options and result types.

use crate::error::Error;
use crate::tagging::CoverArt;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Target container/codec for a conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutputFormat {
    /// MPEG-1 Layer III. Stereo only, so multichannel sources are downmixed.
    Mp3,
    /// FLAC. Lossless, limited to 8 channels by the format specification.
    Flac,
    /// Let the tool pick a codec that widespread players can decode, at the source's quality tier.
    Compatible,
    /// Copy the decrypted payload out byte-for-byte under its native container.
    LosslessCopy,
}

/// What to do when the source carries more channels than the target can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SurroundMapping {
    /// Keep the native channel count. Only valid when the target supports it.
    Preserve,
    /// Fold everything down to stereo.
    DownmixToStereo,
    /// Fold down to 5.1 (6 channels).
    DownmixTo51,
    /// Fold down to 7.1 (8 channels), the widest layout FLAC can store.
    DownmixTo71,
}

/// How cover art is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoverMode {
    None,
    Embedded,
    Online,
    OnlineThenEmbedded,
}

/// What gets handed to an external decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExternalDecoderInput {
    Payload,
    /// The raw elementary stream pulled out of an MP4 payload.
    ElementaryStream,
}

/// How lyrics are obtained.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LyricsMode {
    None,
    Sidecar,
}

/// Which encoder implementation the re-encode should ask ffmpeg for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareAcceleration {
    Disabled,
    Auto,
    MediaFoundation,
    Nvenc,
    NvCuda,
    Qsv,
    Amf,
    VaApi,
    VideoToolbox,
    MediaCodec,
    V4l2,
}

impl HardwareAcceleration {
    pub fn label(self) -> &'static str {
        match self {
            HardwareAcceleration::Disabled => "Disabled",
            HardwareAcceleration::Auto => "Auto",
            HardwareAcceleration::MediaFoundation => "MediaFoundation",
            HardwareAcceleration::Nvenc => "Nvenc",
            HardwareAcceleration::NvCuda => "NvCuda",
            HardwareAcceleration::Qsv => "Qsv",
            HardwareAcceleration::Amf => "Amf",
            HardwareAcceleration::VaApi => "VaApi",
            HardwareAcceleration::VideoToolbox => "VideoToolbox",
            HardwareAcceleration::MediaCodec => "MediaCodec",
            HardwareAcceleration::V4l2 => "V4l2",
        }
    }
}

/// Everything that controls one conversion.
#[derive(Clone, Debug)]
pub struct ConversionOptions {
    pub format: OutputFormat,
    /// A specific codec to encode with, named by [`crate::pipeline::CodecLadder`]'s key. When set,
    /// this wins over `format` and implies re-encoding.
    pub target_codec: Option<String>,
    pub force_reencode: bool,
    /// Sample rate in Hz for every re-encode, or 0 to keep whatever the payload uses.
    pub sample_rate: i32,
    pub hardware: HardwareAcceleration,
    pub surround: SurroundMapping,
    pub cover: CoverMode,
    pub lyrics: LyricsMode,
    /// Bitrate for lossy targets (MP3, AAC), in kbps.
    pub bitrate_kbps: i32,
    pub flac_compression_level: i32,
    pub output_directory: Option<PathBuf>,
    pub ffmpeg_path: Option<PathBuf>,
    /// Transcode even when the capability probe does not recognise the codec.
    pub force_ffmpeg_decode: bool,
    /// Command that decodes a codec ffmpeg cannot handle. Placeholders: {input} {output}
    /// {channels} {sampleRate}.
    pub external_decoder_command: Option<String>,
    pub external_decoder_input: ExternalDecoderInput,
    /// Extract the raw elementary stream when the payload is an ISO base media file.
    pub extract_elementary_stream: bool,
    pub keep_temporary_files: bool,
    pub overwrite: bool,
}

impl Default for ConversionOptions {
    fn default() -> Self {
        Self {
            format: OutputFormat::Compatible,
            target_codec: None,
            force_reencode: false,
            sample_rate: 44_100,
            hardware: HardwareAcceleration::Disabled,
            surround: SurroundMapping::DownmixTo71,
            cover: CoverMode::Embedded,
            lyrics: LyricsMode::Sidecar,
            bitrate_kbps: 768,
            flac_compression_level: 5,
            output_directory: None,
            ffmpeg_path: None,
            force_ffmpeg_decode: false,
            external_decoder_command: None,
            external_decoder_input: ExternalDecoderInput::ElementaryStream,
            extract_elementary_stream: false,
            keep_temporary_files: false,
            overwrite: true,
        }
    }
}

/// What the pipeline decided to do, before it does it.
#[derive(Clone, Debug)]
pub struct ConversionPlan {
    pub action: String,
    pub output_extension: String,
    pub reason: String,
}

impl ConversionPlan {
    pub fn new(action: &str, output_extension: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: action.to_owned(),
            output_extension: output_extension.into(),
            reason: reason.into(),
        }
    }
}

/// The outcome of a completed conversion.
#[derive(Clone, Debug)]
pub struct ConversionResult {
    pub source_path: PathBuf,
    pub output_path: PathBuf,
    pub codec: String,
    pub source_channels: u32,
    pub plan: ConversionPlan,
    pub cover: Option<CoverArt>,
    pub output_bytes: u64,
    pub warnings: Vec<String>,
}

impl ConversionResult {
    pub fn has_warnings(&self) -> bool {
        !self.warnings.is_empty()
    }
}

/// Convenience constructor for a conversion error.
pub fn conversion_error(message: impl Into<String>) -> Error {
    Error::conversion(message)
}
