//! Turns an `.ncm` container into a tagged, artwork-bearing audio file.
//!
//! The pipeline distinguishes *remux* from *transcode*. When the payload already is the requested
//! codec, the audio bytes are copied verbatim and only metadata is rewritten; re-encoding happens
//! only when the request genuinely requires a different codec or channel count.
//!
//! Compared with the C# original this version also fixes three defects:
//! * scratch directories (including the temp fallback) are removed by an RAII guard;
//! * two sources with the same base name never write into the same output file;
//! * ffmpeg capability probes are cached process-wide instead of re-running per track.

use crate::audio::samples;
use crate::audio::{read_flac_info, AudioFormat};
use crate::covers::{fetch_online_cover, CoverQuery};
use crate::error::{CancelToken, Error, OutputClaims, Reporter, Result, TempDir};
use crate::lyrics;
use crate::ncm::NcmFile;
use crate::pipeline::ladder::{CodecLadder, EncodeTarget};
use crate::pipeline::options::*;
use crate::pipeline::selector::{self, AudioQualityTier};
use crate::pipeline::verifier;
use crate::tagging::mp4::Mp4TagResult;
use crate::tagging::{flac, id3v2, mp4, CoverArt, TrackTags};
use crate::tools::{ExternalDecoder, FfmpegTool, ProcessResult};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub struct ConversionPipeline {
    http: reqwest::Client,
    claims: Arc<Mutex<OutputClaims>>,
}

struct BlockingOutcome {
    final_output_path: PathBuf,
    warnings: Vec<String>,
    output_bytes: u64,
}

struct LadderOutcome {
    encoded_path: PathBuf,
    target: EncodeTarget,
    #[allow(dead_code)]
    attempt_index: usize,
    warnings: Vec<String>,
}

impl ConversionPipeline {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            claims: Arc::new(Mutex::new(OutputClaims::new())),
        }
    }

    /// Builds a pipeline with the default HTTP client (shared by CLI and GUI).
    pub fn with_default_client() -> Self {
        Self::new(crate::covers::http_client())
    }

    /// Decides the route without touching the filesystem.
    pub fn plan(ncm: &NcmFile, options: &ConversionOptions) -> Result<ConversionPlan> {
        let format = ncm.format();
        let channel_count = resolve_channel_count(ncm).unwrap_or(0) as i32;
        let decodable = can_decode_locally(ncm, options);
        // Naming a codec is itself the request to re-encode, so the remux shortcuts below must not
        // swallow an explicit codec choice.
        let force_reencode = options.force_reencode || options.target_codec.is_some();

        if options.format == OutputFormat::LosslessCopy {
            return Ok(ConversionPlan::new("lossless-copy", extension_for(ncm, options), "lossless copy requested"));
        }

        if !decodable && options.external_decoder_command.as_deref().map_or(true, |s| s.trim().is_empty()) {
            return Ok(ConversionPlan::new(
                "lossless-copy",
                extension_for(ncm, options),
                format!(
                    "the configured ffmpeg has no decoder for {}; the payload is copied bit-for-bit. \
                     Point at an ffmpeg build that supports it, or configure an external decoder.",
                    ncm.codec_display_name()
                ),
            ));
        }

        if options.format == OutputFormat::Mp3 {
            if !force_reencode && format == AudioFormat::Mp3 && (channel_count == 0 || channel_count <= 2) {
                return Ok(ConversionPlan::new("remux", ".mp3", "payload is already MP3; audio copied verbatim"));
            }
            return Ok(ConversionPlan::new(
                "transcode",
                ".mp3",
                format!("encode {} to MP3", ncm.codec_display_name()),
            ));
        }

        // FLAC.
        if !force_reencode && format == AudioFormat::Flac && channel_count > 0 && channel_count <= 8 {
            return Ok(ConversionPlan::new("remux", ".flac", "payload is already FLAC; audio copied verbatim"));
        }

        let probe = FfmpegTool::locate(options.ffmpeg_path.as_deref());

        // An explicit codec choice takes precedence over everything below.
        if let Some(requested) = options.target_codec.as_deref() {
            let rung = CodecLadder::find(requested)
                .ok_or_else(|| Error::conversion(format!("Unknown output codec: {requested}")))?;
            let chosen = CodecLadder::for_conversion(
                channel_count,
                options.bitrate_kbps,
                probe.as_deref(),
                Some(&rung.key),
                options.sample_rate,
            );
            if chosen.is_empty() {
                return Err(Error::conversion(format!(
                    "This ffmpeg build has no {} encoder ({}), so it cannot be the output format.",
                    rung.label,
                    rung.encoder.unwrap_or("none")
                )));
            }
            return Ok(ConversionPlan::new("ladder", rung.extension, format!("encode with {}", rung.label)));
        }

        if options.format == OutputFormat::Compatible && force_reencode {
            let ladder = CodecLadder::for_conversion(
                channel_count,
                options.bitrate_kbps,
                probe.as_deref(),
                None,
                options.sample_rate,
            );
            if let Some(first) = ladder.first() {
                let labels: Vec<&str> = ladder.iter().map(|r| r.label).collect();
                return Ok(ConversionPlan::new(
                    "ladder",
                    first.extension,
                    format!("按优先级逐档尝试：{}", labels.join(" → ")),
                ));
            }
        }

        // "Compatible" leaves the codec choice to the selector, so the plan is built from it.
        let tool = FfmpegTool::locate(options.ffmpeg_path.as_deref());
        let (choice, selector_note) = selector::select(
            options.format,
            selector::tier_of(ncm),
            channel_count.max(0) as u32,
            if force_reencode { options.hardware } else { HardwareAcceleration::Disabled },
            tool.as_deref(),
        );

        if options.format == OutputFormat::Compatible && !force_reencode && is_already_compatible(ncm, channel_count) {
            return Ok(ConversionPlan::new(
                "remux",
                payload_extension(ncm),
                "payload is already broadly playable; audio copied verbatim",
            ));
        }

        if channel_count > 8 && (choice.target_channels.unwrap_or(0) > 8) {
            return Err(Error::conversion(format!(
                "FLAC stores at most 8 channels but the source has {channel_count}. \
                 Choose a 7.1 or 5.1 downmix, or use lossless copy to keep every channel."
            )));
        }
        if channel_count > 8
            && options.surround == SurroundMapping::Preserve
            && !choice.accelerated
            && choice.extension == ".flac"
        {
            return Err(Error::conversion(format!(
                "FLAC stores at most 8 channels but the source has {channel_count}. \
                 Choose a 7.1 or 5.1 downmix, or use lossless copy to keep every channel."
            )));
        }

        let mut reason = format!("{} → {}", choice.reason, choice.codec_label);
        if let Some(note) = selector_note {
            reason.push_str(&format!("（{note}）"));
        }
        Ok(ConversionPlan::new("transcode", choice.extension, reason))
    }

    /// Runs a conversion end to end.
    pub async fn convert(
        &self,
        ncm_path: &Path,
        options: &ConversionOptions,
        reporter: &Reporter,
        cancel: &CancelToken,
    ) -> Result<ConversionResult> {
        cancel.check()?;
        let ncm = NcmFile::open(ncm_path)?;
        let channels = resolve_channel_count(&ncm);
        reporter.log(format!(
            "container : {} — {}, {} bytes of payload",
            ncm_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            ncm.layout().label(),
            ncm.audio_length()
        ));
        reporter.log(format!(
            "payload   : {}{}",
            ncm.codec_display_name(),
            channels.map(|c| format!(", {c} channels")).unwrap_or_default()
        ));

        let plan = Self::plan(&ncm, options)?;
        reporter.log(format!("plan      : {} -> {} ({})", plan.action, plan.output_extension, plan.reason));

        let output_directory = options
            .output_directory
            .clone()
            .unwrap_or_else(|| ncm_path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from(".")));
        std::fs::create_dir_all(&output_directory)?;
        let base_name = ncm_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "track".to_owned());

        let preferred = output_directory.join(format!("{base_name}{}", plan.output_extension));
        let output_path = {
            let mut claims = self.claims.lock().unwrap();
            claims.claim(ncm_path, preferred)
        };
        if output_path.exists() && !options.overwrite {
            return Err(Error::conversion(format!("Output already exists: {}", output_path.display())));
        }

        let temp = TempDir::create(&output_directory, options.keep_temporary_files)?;

        let cover = resolve_cover(&self.http, &ncm, options, reporter).await;
        let mut tags = TrackTags::from_metadata(ncm.metadata());
        tags.cover = if options.cover == CoverMode::None { None } else { cover.clone() };
        if tags.comment.is_none() {
            tags.comment = Some(format!(
                "Decoded from NetEase .ncm by VividCar ({})",
                ncm.codec_display_name()
            ));
        }
        apply_lyrics(ncm_path, &ncm, options, &mut tags, reporter);

        let extract_es = options.extract_elementary_stream && ncm.format() == AudioFormat::Mp4;
        let can_tag_copy = !extract_es && matches!(ncm.format(), AudioFormat::Mp3 | AudioFormat::Flac | AudioFormat::Mp4);

        let claims = self.claims.clone();
        let source = ncm_path.to_path_buf();
        let output_dir_c = output_directory.clone();
        let base_c = base_name.clone();
        let plan_c = plan.clone();
        let options_c = options.clone();
        let ncm_c = ncm.clone();
        let tags_c = tags.clone();
        let reporter_c = reporter.clone();
        let cancel_c = cancel.clone();
        let output_path_c = output_path.clone();

        // All blocking work (file I/O, tagging, ffmpeg waits) runs on a worker thread so the async
        // runtime — and therefore the GUI's event loop — stays responsive.
        let outcome = tokio::task::spawn_blocking(move || -> Result<BlockingOutcome> {
            let mut temp = temp;
            let work_dir = temp.path().to_path_buf();
            let mut warnings: Vec<String> = Vec::new();
            let mut final_output_path = output_path_c.clone();

            match plan_c.action.as_str() {
                "ladder" => {
                    let ladder_input = work_dir.join(format!("{base_c}{}", payload_extension(&ncm_c)));
                    reporter_c.progress(0.05);
                    ncm_c.extract_audio_to(&ladder_input, &reporter_c, &cancel_c)?;
                    reporter_c.progress(0.35);

                    let ladder_outcome =
                        run_ladder(&ncm_c, &ladder_input, &options_c, &tags_c, &mut temp, &base_c, &reporter_c, &cancel_c)?;

                    let final_preferred = output_dir_c.join(format!("{base_c}{}", ladder_outcome.target.extension));
                    final_output_path = {
                        let mut claims = claims.lock().unwrap();
                        let path = claims.claim(&source, final_preferred);
                        if path != output_path_c {
                            claims.release(&output_path_c);
                        }
                        path
                    };
                    if final_output_path.exists() && !options_c.overwrite {
                        return Err(Error::conversion(format!(
                            "Output already exists: {}",
                            final_output_path.display()
                        )));
                    }

                    tag_ladder_output(&ladder_outcome, &final_output_path, &tags_c, &reporter_c)?;
                    warnings.extend(ladder_outcome.warnings);
                    reporter_c.progress(1.0);
                }
                "lossless-copy" if !can_tag_copy => {
                    write_lossless_copy(&ncm_c, &output_path_c, &options_c, &reporter_c, &cancel_c)?;
                    reporter_c.progress(1.0);
                }
                "remux" => {
                    // Stream the decrypted payload straight from the container into the tag
                    // writer: no intermediate payload file is written or read back, which roughly
                    // halves the disk I/O of a remux and leaves no scratch copy behind.
                    reporter_c.progress(0.1);
                    let mut source = ncm_c.open_decrypted();
                    write_tagged_remux(&mut source, &output_path_c, ncm_c.format(), &tags_c, &reporter_c)?;
                    reporter_c.progress(0.95);
                }
                "lossless-copy" if can_tag_copy => {
                    reporter_c.progress(0.1);
                    let mut source = ncm_c.open_decrypted();
                    write_tagged_remux(&mut source, &output_path_c, ncm_c.format(), &tags_c, &reporter_c)?;
                    reporter_c.progress(0.95);
                }
                _ => {
                    let payload_path = work_dir.join(format!("{base_c}{}", payload_extension(&ncm_c)));
                    reporter_c.progress(0.05);
                    ncm_c.extract_audio_to(&payload_path, &reporter_c, &cancel_c)?;
                    reporter_c.progress(0.35);

                    transcode(
                        &ncm_c,
                        &payload_path,
                        &output_path_c,
                        &options_c,
                        &tags_c,
                        &mut temp,
                        &base_c,
                        &reporter_c,
                        &cancel_c,
                    )?;
                    reporter_c.progress(1.0);
                }
            }

            let output_bytes = std::fs::metadata(&final_output_path)?.len();
            Ok(BlockingOutcome {
                final_output_path,
                warnings,
                output_bytes,
            })
        })
        .await
        .map_err(|e| Error::conversion(format!("conversion worker failed: {e}")))??;

        reporter.log(format!(
            "done      : {} ({} bytes)",
            outcome.final_output_path.display(),
            outcome.output_bytes
        ));
        for warning in &outcome.warnings {
            reporter.log(format!("warning   : {warning}"));
        }

        if options.lyrics == LyricsMode::Sidecar
            && !extract_es
            && tags.lyrics.as_deref().is_some_and(|l| !l.trim().is_empty())
        {
            let lrc_dir = outcome.final_output_path.parent().map(Path::to_path_buf).unwrap_or_else(|| output_directory.clone());
            let stem = outcome
                .final_output_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| base_name.clone());
            let lrc_path = lrc_dir.join(format!("{stem}.lrc"));
            let body = tags.lyrics.as_deref().unwrap_or_default().replace("\r\n", "\n").replace('\n', "\r\n");
            match write_utf8_bom(&lrc_path, &body) {
                Ok(()) => reporter.log(format!(
                    "lyrics    : sidecar .lrc written -> {}",
                    lrc_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                )),
                Err(e) => reporter.log(format!("lyrics    : could not write sidecar .lrc ({e})")),
            }
        }

        Ok(ConversionResult {
            source_path: ncm_path.to_path_buf(),
            output_path: outcome.final_output_path,
            codec: ncm.codec_display_name(),
            source_channels: channels.unwrap_or(0),
            plan,
            cover,
            output_bytes: outcome.output_bytes,
            warnings: outcome.warnings,
        })
    }

    /// Channel count of the decoded audio, or `None` when it cannot be determined cheaply.
    pub fn resolve_channel_count(ncm: &NcmFile) -> Option<u32> {
        resolve_channel_count(ncm)
    }

    /// Sample rate of the decoded audio, or `None` when unknown.
    pub fn resolve_sample_rate(ncm: &NcmFile) -> Option<u32> {
        resolve_sample_rate(ncm)
    }
}

fn write_utf8_bom(path: &Path, body: &str) -> std::io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(&[0xEF, 0xBB, 0xBF])?;
    file.write_all(body.as_bytes())
}

/// Channel count of the decoded audio, or `None` when it cannot be determined cheaply.
pub fn resolve_channel_count(ncm: &NcmFile) -> Option<u32> {
    match ncm.format() {
        AudioFormat::Flac => {
            let mut stream = ncm.open_decrypted();
            read_flac_info(&mut stream).map(|i| i.channels)
        }
        AudioFormat::Mp3 | AudioFormat::Aac => Some(2),
        AudioFormat::Mp4 => ncm.mp4_track().map(|t| t.channels),
        _ => None,
    }
}

/// Sample rate of the decoded audio, or `None` when unknown.
pub fn resolve_sample_rate(ncm: &NcmFile) -> Option<u32> {
    match ncm.format() {
        AudioFormat::Flac => {
            let mut stream = ncm.open_decrypted();
            read_flac_info(&mut stream).map(|i| i.sample_rate)
        }
        AudioFormat::Mp4 => ncm.mp4_track().map(|t| t.sample_rate),
        _ => None,
    }
}

fn is_already_compatible(ncm: &NcmFile, channel_count: i32) -> bool {
    match ncm.format() {
        AudioFormat::Mp3 => channel_count == 0 || channel_count <= 2,
        AudioFormat::Aac => true,
        AudioFormat::Flac => channel_count > 0 && channel_count <= 8,
        _ => false,
    }
}

fn payload_extension(ncm: &NcmFile) -> &'static str {
    ncm.format().extension()
}

fn extension_for(ncm: &NcmFile, options: &ConversionOptions) -> String {
    if options.extract_elementary_stream && ncm.format() == AudioFormat::Mp4 {
        let fourcc = ncm.mp4_track().map(|t| t.codec_fourcc).unwrap_or_default();
        return match fourcc.as_str() {
            "av3a" => ".av3a".to_owned(),
            "ec-3" | "dec3" => ".eac3".to_owned(),
            "ac-3" | "dac3" => ".ac3".to_owned(),
            _ => ".raw".to_owned(),
        };
    }
    payload_extension(ncm).to_owned()
}

fn can_decode_locally(ncm: &NcmFile, options: &ConversionOptions) -> bool {
    if ncm.format() != AudioFormat::Mp4 {
        return true;
    }
    let fourcc = ncm.mp4_track().map(|t| t.codec_fourcc).unwrap_or_default();
    if fourcc.is_empty() || options.force_ffmpeg_decode {
        return true;
    }
    match FfmpegTool::locate(options.ffmpeg_path.as_deref()) {
        // No ffmpeg at all is reported later as its own, clearer error.
        None => true,
        Some(tool) => tool.has_decoder_for(Some(&fourcc)),
    }
}

fn target_channel_count(options: &ConversionOptions, source_channels: i32) -> Option<u32> {
    let _ = source_channels;
    if options.format == OutputFormat::Mp3 {
        return Some(2);
    }
    match options.surround {
        SurroundMapping::DownmixToStereo => Some(2),
        SurroundMapping::DownmixTo51 => Some(6),
        SurroundMapping::DownmixTo71 => Some(8),
        SurroundMapping::Preserve => None,
    }
}

fn apply_lyrics(ncm_path: &Path, ncm: &NcmFile, options: &ConversionOptions, tags: &mut TrackTags, reporter: &Reporter) {
    if options.lyrics == LyricsMode::None {
        return;
    }
    let title = ncm.metadata().music_name();
    let Some(document) = lyrics::find_and_load(ncm_path, title.as_deref(), reporter) else {
        return;
    };
    tags.lyrics = Some(document.to_lrc());
    tags.plain_lyrics = Some(document.to_plain_text());
}

async fn resolve_cover(
    http: &reqwest::Client,
    ncm: &NcmFile,
    options: &ConversionOptions,
    reporter: &Reporter,
) -> Option<CoverArt> {
    if options.cover == CoverMode::None {
        return None;
    }

    let embedded = match (ncm.read_embedded_image(), ncm.embedded_image()) {
        (Some(bytes), Some(image)) if !bytes.is_empty() => Some(CoverArt::new(bytes, image.format, "embedded")),
        _ => None,
    };

    if options.cover == CoverMode::Embedded {
        reporter.log(match &embedded {
            None => "cover     : none embedded in the container",
            Some(_) => "cover     : using the container's own artwork",
        });
        return embedded;
    }

    // Online modes never hand the embedded image to the fetcher, so the network is genuinely tried.
    let query = CoverQuery::from_metadata(ncm.metadata());
    if let Some(online) = fetch_online_cover(http, &query, reporter).await {
        return Some(online);
    }

    if options.cover == CoverMode::OnlineThenEmbedded {
        if embedded.is_some() {
            reporter.log("cover     : falling back to the container's own artwork");
            return embedded;
        }
    }
    None
}

fn write_lossless_copy(
    ncm: &NcmFile,
    output_path: &Path,
    options: &ConversionOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<()> {
    if options.extract_elementary_stream && ncm.format() == AudioFormat::Mp4 {
        let mut source = ncm.open_decrypted();
        let mut destination = BufWriter::new(File::create(output_path)?);
        let result = samples::extract(&mut source, &mut destination)
            .ok_or_else(|| Error::conversion("The MP4 payload has no readable audio sample table."))?;
        destination.flush()?;
        reporter.log(format!(
            "extracted : {} {} samples, {} bytes of elementary stream",
            result.sample_count, result.codec_fourcc, result.byte_count
        ));
        return Ok(());
    }
    ncm.extract_audio_to(output_path, reporter, cancel)?;
    Ok(())
}

fn write_tagged_remux<R: std::io::Read + std::io::Seek>(
    source: &mut R,
    output_path: &Path,
    format: AudioFormat,
    tags: &TrackTags,
    reporter: &Reporter,
) -> Result<()> {
    let mut destination = BufWriter::new(File::create(output_path)?);
    match format {
        AudioFormat::Mp3 => {
            id3v2::write_tagged(source, &mut destination, tags)?;
            reporter.log("tagged    : ID3v2.3 written (remux, audio untouched)");
        }
        AudioFormat::Flac => {
            flac::write_tagged(source, &mut destination, tags)?;
            reporter.log("tagged    : Vorbis comments + PICTURE written (remux, frames untouched)");
        }
        AudioFormat::Mp4 => {
            let result: Mp4TagResult = mp4::write_tagged(source, &mut destination, tags)?;
            reporter.log(if result.atoms.is_empty() {
                "tagged    : MP4 copied unchanged (nothing to write)".to_owned()
            } else {
                format!("tagged    : MP4 metadata written ({}), samples untouched", result.atoms.join(", "))
            });
        }
        other => {
            return Err(Error::conversion(format!(
                "Cannot remux {} with tags; this path should have been a transcode.",
                other.label()
            )))
        }
    }
    destination.flush()?;
    Ok(())
}

/// Writes tags into the freshly encoded file, using the writer its container needs.
fn tag_encoded_output(encoded_path: &Path, extension: &str, output_path: &Path, tags: &TrackTags, reporter: &Reporter) -> Result<()> {
    let mut encoded = File::open(encoded_path)?;
    let mut destination = BufWriter::new(File::create(output_path)?);
    match extension {
        ".mp3" => {
            id3v2::write_tagged(&mut encoded, &mut destination, tags)?;
            reporter.log("tagged    : ID3v2.3 + cover written");
        }
        ".flac" => {
            flac::write_tagged(&mut encoded, &mut destination, tags)?;
            reporter.log("tagged    : Vorbis comments + PICTURE written");
        }
        _ => {
            // AAC lands in an MP4 container, which takes iTunes-style atoms.
            let result = mp4::write_tagged(&mut encoded, &mut destination, tags)?;
            reporter.log(if result.atoms.is_empty() {
                "tagged    : MP4 copied unchanged (nothing to write)".to_owned()
            } else {
                format!("tagged    : MP4 metadata written ({})", result.atoms.join(", "))
            });
        }
    }
    destination.flush()?;
    Ok(())
}

/// Moves the successful rung's output into place, writing tags where we can.
fn tag_ladder_output(outcome: &LadderOutcome, output_path: &Path, tags: &TrackTags, reporter: &Reporter) -> Result<()> {
    if outcome.target.self_tagged {
        return tag_encoded_output(&outcome.encoded_path, outcome.target.extension, output_path, tags, reporter);
    }
    // Containers with no writer here already carry the metadata ffmpeg was given, so the file is
    // moved rather than rebuilt.
    move_or_copy(&outcome.encoded_path, output_path)?;
    reporter.log(format!("tagged    : {} 容器由 ffmpeg 写入元数据", outcome.target.label));
    Ok(())
}

fn move_or_copy(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

fn transcode(
    ncm: &NcmFile,
    payload_path: &Path,
    output_path: &Path,
    options: &ConversionOptions,
    tags: &TrackTags,
    temp: &mut TempDir,
    base_name: &str,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<()> {
    let ffmpeg = FfmpegTool::locate(options.ffmpeg_path.as_deref()).ok_or_else(|| {
        Error::conversion(
            "ffmpeg was not found. Install it, put it on PATH, or set VIVIDCAR_FFMPEG / the ffmpeg path in settings.",
        )
    })?;

    let channel_count = resolve_channel_count(ncm).unwrap_or(0) as i32;
    let mut ffmpeg_input = payload_path.to_path_buf();

    if !can_decode_locally(ncm, options) {
        // A missing AVS3 plugin is a broken installation, not a request for an external decoder.
        let fourcc = ncm.mp4_track().map(|t| t.codec_fourcc).unwrap_or_default();
        if fourcc.eq_ignore_ascii_case("av3a") && ffmpeg.needs_av3a_plugin() && ffmpeg.av3a_plugin_path().is_none() {
            return Err(Error::conversion(
                "ffmpeg 缺少 AVS3 解码插件 libAVS3AudioDec.so（应与 ffmpeg 放在同一目录）。",
            ));
        }
        ffmpeg_input = decode_with_external_tool(ncm, payload_path, options, channel_count as u32, temp, base_name, reporter, cancel)?;
        reporter.progress(0.55);
    }

    let (choice, note) = selector::select(
        options.format,
        selector::tier_of(ncm),
        channel_count.max(0) as u32,
        if options.force_reencode { options.hardware } else { HardwareAcceleration::Disabled },
        Some(&ffmpeg),
    );
    if let Some(note) = note {
        reporter.log(format!("encoder   : {note}"));
    }
    reporter.log(format!("encoder   : {} → {}（{}）", choice.encoder, choice.codec_label, choice.reason));

    let target = choice.target_channels.or_else(|| target_channel_count(options, channel_count));
    let work_dir = temp.path().to_path_buf();
    let mut encoded_path = work_dir.join(format!("{base_name}.encoded{}", choice.extension));

    let mut result = run_encode(&ffmpeg, &ffmpeg_input, &encoded_path, &choice.encoder, &choice.extension, target, options, reporter, cancel)?;

    // An accelerated encoder can fail for reasons outside our control; retry on the CPU encoder.
    if !result.succeeded() && choice.accelerated && !choice.encoder.eq_ignore_ascii_case(&choice.fallback_encoder) {
        reporter.log(format!(
            "encoder   : {} 失败（exit {}），回退 {} 重试",
            choice.encoder, result.exit_code, choice.fallback_encoder
        ));
        result = run_encode(&ffmpeg, &ffmpeg_input, &encoded_path, &choice.fallback_encoder, &choice.extension, target, options, reporter, cancel)?;
    }

    if !result.succeeded() && is_output_write_failure(&result.stderr) {
        let fallback_directory = temp.switch_to_fallback()?.to_path_buf();
        let fallback_path = fallback_directory.join(format!("{base_name}.encoded{}", choice.extension));
        reporter.log(format!("retry     : 输出目录拒绝 ffmpeg 写入，改用 {} 重试", fallback_directory.display()));

        result = run_encode(&ffmpeg, &ffmpeg_input, &fallback_path, &choice.encoder, &choice.extension, target, options, reporter, cancel)?;
        if result.succeeded() {
            encoded_path = fallback_path;
        }
    }

    if !result.succeeded() {
        return Err(Error::conversion(format!(
            "ffmpeg failed with exit code {}.\n{}",
            result.exit_code,
            tail(&result.stderr, 12)
        )));
    }

    reporter.progress(0.85);
    tag_encoded_output(&encoded_path, &choice.extension, output_path, tags, reporter)
}

#[allow(clippy::too_many_arguments)]
fn run_encode(
    ffmpeg: &FfmpegTool,
    input: &Path,
    output: &Path,
    encoder: &str,
    extension: &str,
    channels: Option<u32>,
    options: &ConversionOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<ProcessResult> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-map".into(),
        "0:a:0".into(),
        "-vn".into(),
        "-sn".into(),
        "-dn".into(),
    ];

    if let Some(ch) = channels.filter(|&c| c > 0) {
        args.push("-ac".into());
        args.push(ch.to_string());
        if let Some(layout) = channel_layout_name(ch) {
            args.push("-channel_layout".into());
            args.push(layout.into());
        }
    }

    args.push("-c:a".into());
    args.push(encoder.to_owned());
    if extension == ".m4a" {
        // Only the AAC encoder understands this profile; ALAC shares the .m4a extension but not
        // the option (the C# code applied it unconditionally to any .m4a target).
        if encoder == "aac" {
            args.push("-profile:a".into());
            args.push("aac_low".into());
        }
        args.push("-movflags".into());
        args.push("+faststart".into());
    }

    if extension == ".flac" {
        args.push("-compression_level".into());
        args.push(options.flac_compression_level.to_string());
    } else {
        args.push("-b:a".into());
        args.push(format!("{}k", options.bitrate_kbps));
    }

    // Tags are written by this tool, so ffmpeg must not carry any across.
    args.push("-map_metadata".into());
    args.push("-1".into());
    args.push(output.to_string_lossy().into_owned());

    reporter.log(format!("ffmpeg    : {}", args.join(" ")));
    ffmpeg.run(&args, cancel)
}

fn channel_layout_name(channels: u32) -> Option<&'static str> {
    match channels {
        2 => Some("stereo"),
        6 => Some("5.1"),
        8 => Some("7.1"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_ladder(
    ncm: &NcmFile,
    payload_path: &Path,
    options: &ConversionOptions,
    tags: &TrackTags,
    temp: &mut TempDir,
    base_name: &str,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<LadderOutcome> {
    let ffmpeg = FfmpegTool::locate(options.ffmpeg_path.as_deref()).ok_or_else(|| {
        Error::conversion(
            "ffmpeg was not found. Install it, put it on PATH, or set VIVIDCAR_FFMPEG / the ffmpeg path in settings.",
        )
    })?;

    let channel_count = resolve_channel_count(ncm).unwrap_or(0) as i32;
    let mut input = payload_path.to_path_buf();

    if !can_decode_locally(ncm, options) {
        input = decode_with_external_tool(ncm, payload_path, options, channel_count.max(0) as u32, temp, base_name, reporter, cancel)?;
    }

    let ladder = CodecLadder::for_conversion(
        channel_count,
        options.bitrate_kbps,
        Some(&ffmpeg),
        options.target_codec.as_deref(),
        options.sample_rate,
    );
    if ladder.is_empty() {
        return Err(Error::conversion(
            "This ffmpeg build provides none of the encoders the fallback ladder needs.",
        ));
    }

    // An explicit choice of one codec reads as a decision, not as a ladder to walk.
    if options.target_codec.is_none() {
        let labels: Vec<&str> = ladder.iter().map(|r| r.label).collect();
        reporter.log(format!("ladder    : {}", labels.join(" → ")));
    } else {
        reporter.log(format!("encoder   : {}（已指定输出格式）", ladder[0].label));
    }

    let work_dir = temp.path().to_path_buf();
    let mut cover_path: Option<PathBuf> = None;
    if options.cover != CoverMode::None {
        if let Some(cover) = &tags.cover {
            let path = work_dir.join(format!("{base_name}.cover{}", cover.format.extension()));
            std::fs::write(&path, &cover.data)?;
            cover_path = Some(path);
        }
    }

    let mut failures: Vec<String> = Vec::new();
    let mut used_fallback_directory = false;

    for (i, rung) in ladder.iter().enumerate() {
        let mut work_dir = temp.path().to_path_buf();
        let max_channels = rung.max_channels as i32;
        let mut target_channels: Option<u32> = match options.surround {
            SurroundMapping::DownmixToStereo => Some(2),
            SurroundMapping::DownmixTo51 => Some(6.min(if max_channels > 0 { max_channels } else { 6 }) as u32),
            SurroundMapping::DownmixTo71 => Some(8.min(if max_channels > 0 { max_channels } else { 8 }) as u32),
            SurroundMapping::Preserve => {
                (channel_count > max_channels && max_channels > 0).then_some(max_channels as u32)
            }
        };
        if (1..=2).contains(&max_channels) && target_channels.unwrap_or(0) > 2 {
            target_channels = Some(2);
        }
        let mut encoded_path = work_dir.join(format!("{base_name}.rung{i}{}", rung.extension));

        let downmix = target_channels.map(|c| format!("（降混到 {c} 声道）")).unwrap_or_default();
        reporter.log(format!("attempt   : [{}/{}] {}{}", i + 1, ladder.len(), rung.label, downmix));
        reporter.progress(0.4 + 0.4 * (i as f64 / ladder.len() as f64));

        let mut result = run_encode_ladder(&ffmpeg, &input, &encoded_path, rung, target_channels, options, tags, cover_path.as_deref(), reporter, cancel)?;

        // If ffmpeg cannot create its output here, the folder is refusing it rather than the
        // arguments being wrong (Controlled Folder Access / antivirus on Music folders).
        if !result.succeeded() && !used_fallback_directory && is_output_write_failure(&result.stderr) {
            used_fallback_directory = true;
            work_dir = temp.switch_to_fallback()?.to_path_buf();
            encoded_path = work_dir.join(format!("{base_name}.rung{i}{}", rung.extension));
            reporter.log(format!("retry     : 输出目录拒绝 ffmpeg 写入，改用 {} 重试", work_dir.display()));
            result = run_encode_ladder(&ffmpeg, &input, &encoded_path, rung, target_channels, options, tags, cover_path.as_deref(), reporter, cancel)?;
        }

        // A container that cannot take the picture should not cost us the rung.
        if !result.succeeded() && cover_path.is_some() && !rung.self_tagged {
            reporter.log(format!("retry     : {} 去掉封面重试", rung.label));
            result = run_encode_ladder(&ffmpeg, &input, &encoded_path, rung, target_channels, options, tags, None, reporter, cancel)?;
        }

        let expected_channels = target_channels.unwrap_or(channel_count.max(0) as u32);

        // ffmpeg can exit 0 having quietly emitted fewer channels than asked for, so the file
        // itself is checked. Without this the ladder would stop on a half-empty mix.
        if result.succeeded() && expected_channels > 0 {
            let mut actual = verifier::count_channels(&ffmpeg, &encoded_path, cancel)?;
            if !verifier::matches(actual, expected_channels) {
                reporter.log(format!(
                    "retry     : {} 实际输出 {actual} 声道（期望 {expected_channels}），显式指定后重试",
                    rung.label
                ));
                let cover = if rung.self_tagged { None } else { cover_path.as_deref() };
                result = run_encode_ladder(&ffmpeg, &input, &encoded_path, rung, Some(expected_channels), options, tags, cover, reporter, cancel)?;
                actual = if result.succeeded() {
                    verifier::count_channels(&ffmpeg, &encoded_path, cancel)?
                } else {
                    0
                };
                if result.succeeded() && !verifier::matches(actual, expected_channels) {
                    failures.push(format!("{}: 静默降为 {actual} 声道（期望 {expected_channels}）", rung.label));
                    reporter.log(format!("failed    : {} — 声道被静默降低，尝试下一档", rung.label));
                    continue;
                }
            }
        }

        if result.succeeded() {
            let mut warnings = Vec::new();
            if options.target_codec.is_none() && CodecLadder::needs_warning(rung, channel_count, i > 0) {
                let detail = CodecLadder::describe_degradation(rung, channel_count, i);
                warnings.push(format!("{}：{detail}。{}", rung.label, rung.note));
            }
            if rung.encoder == Some("truehd") || rung.encoder == Some("dca") {
                reporter.log(format!("note      : {} 使用 ffmpeg 的实验性编码器（-strict -2）", rung.label));
            }
            return Ok(LadderOutcome {
                encoded_path,
                target: rung.clone(),
                attempt_index: i,
                warnings,
            });
        }

        let reason = first_line(&result.stderr);
        failures.push(format!("{}: {reason}", rung.label));
        reporter.log(format!("failed    : {} — {reason}", rung.label));
    }

    // One named codec is a choice the user made, so report it as that codec failing rather than
    // as a ladder having run out of rungs.
    Err(if options.target_codec.is_none() {
        Error::conversion(format!(
            "所有候选编码都失败了：\n{}",
            failures.iter().map(|f| format!("  • {f}")).collect::<Vec<_>>().join("\n")
        ))
    } else {
        Error::conversion(format!(
            "指定的输出格式编码失败：\n  • {}",
            failures.first().cloned().unwrap_or_default()
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn run_encode_ladder(
    ffmpeg: &FfmpegTool,
    input: &Path,
    output: &Path,
    rung: &EncodeTarget,
    channels: Option<u32>,
    options: &ConversionOptions,
    tags: &TrackTags,
    cover_path: Option<&Path>,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<ProcessResult> {
    // Every input is declared before any output option: ffmpeg binds options that precede an -i
    // to that input.
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().into_owned(),
    ];

    let attach_cover = cover_path.is_some() && !rung.self_tagged;
    if attach_cover {
        args.push("-i".into());
        args.push(cover_path.unwrap().to_string_lossy().into_owned());
    }

    args.push("-map".into());
    args.push("0:a:0".into());
    // -vn would discard the very stream the cover is mapped from, so the audio-only guards only
    // apply when no picture is attached.
    if attach_cover {
        args.push("-sn".into());
        args.push("-dn".into());
    } else {
        args.push("-vn".into());
        args.push("-sn".into());
        args.push("-dn".into());
    }

    if let Some(ch) = channels.filter(|&c| c > 0) {
        args.push("-ac".into());
        args.push(ch.to_string());
        if let Some(layout) = channel_layout_name(ch) {
            args.push("-channel_layout".into());
            args.push(layout.into());
        }
    }

    args.push("-c:a".into());
    args.push(rung.encoder.unwrap_or_default().to_owned());
    if rung.extension == ".m4a" {
        args.push("-movflags".into());
        args.push("+faststart".into());
    }
    if rung.extension == ".flac" {
        args.push("-compression_level".into());
        args.push(options.flac_compression_level.to_string());
    }
    args.extend(rung.extra_arguments.iter().cloned());

    // Tags are written by this tool for self-tagged containers, so ffmpeg must not carry any across.
    args.push("-map_metadata".into());
    args.push("-1".into());
    if !rung.self_tagged {
        add_metadata_arguments(&mut args, tags);
        if attach_cover {
            args.push("-map".into());
            args.push("1:v".into());
            args.push("-c:v".into());
            args.push("copy".into());
            args.push("-disposition:v".into());
            args.push("attached_pic".into());
        }
    }
    args.push(output.to_string_lossy().into_owned());

    reporter.log(format!("ffmpeg    : {}", args.join(" ")));
    ffmpeg.run(&args, cancel)
}

/// Passes text metadata to ffmpeg for containers this tool cannot tag itself.
fn add_metadata_arguments(args: &mut Vec<String>, tags: &TrackTags) {
    let mut add = |key: &str, value: Option<&str>| {
        if let Some(v) = value.filter(|v| !v.trim().is_empty()) {
            args.push("-metadata".into());
            args.push(format!("{key}={v}"));
        }
    };
    add("title", tags.title.as_deref());
    add("artist", tags.artist.as_deref());
    add("album", tags.album.as_deref());
    add("album_artist", tags.album_artist.as_deref().or(tags.artist.as_deref()));
    add("genre", tags.genre.as_deref());
    add("comment", tags.comment.as_deref());
    add("lyrics", tags.plain_lyrics.as_deref());
    let date = tags.year.map(|y| y.to_string());
    add("date", date.as_deref());
}

fn decode_with_external_tool(
    ncm: &NcmFile,
    payload_path: &Path,
    options: &ConversionOptions,
    channel_count: u32,
    temp: &mut TempDir,
    base_name: &str,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<PathBuf> {
    let template = options
        .external_decoder_command
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Error::conversion("No external decoder command is configured."))?;
    let decoder = ExternalDecoder::new(template)?;
    decoder.is_usable().map_err(|problem| Error::conversion(format!("The external decoder command is invalid: {problem}.")))?;

    let work_dir = temp.path().to_path_buf();
    let mut decoder_input = payload_path.to_path_buf();

    // Codecs carried in MP4 usually have to be pulled out of the sample tables first.
    if options.external_decoder_input == ExternalDecoderInput::ElementaryStream && ncm.format() == AudioFormat::Mp4 {
        let elementary = work_dir.join(format!("{base_name}.elementary"));
        let mut source = ncm.open_decrypted();
        let mut destination = BufWriter::new(File::create(&elementary)?);
        let extracted = samples::extract(&mut source, &mut destination)
            .ok_or_else(|| Error::conversion("Could not extract an elementary stream from the MP4 payload for the external decoder."))?;
        destination.flush()?;
        if extracted.byte_count == 0 {
            return Err(Error::conversion(
                "Could not extract an elementary stream from the MP4 payload for the external decoder.",
            ));
        }
        reporter.log(format!(
            "extracted : elementary stream {}, {} samples, {} bytes",
            extracted.codec_fourcc, extracted.sample_count, extracted.byte_count
        ));
        decoder_input = elementary;
    }

    let wav_path = work_dir.join(format!("{base_name}.decoded.wav"));
    let sample_rate = ncm
        .mp4_track()
        .map(|t| t.sample_rate)
        .or_else(|| ncm.metadata().sample_rate().map(|v| v.max(0) as u32))
        .unwrap_or(0);

    decoder.decode(&decoder_input, &wav_path, channel_count, sample_rate, reporter, cancel)?;
    Ok(wav_path)
}

/// Picks the line of ffmpeg's output that actually explains a failure.
pub fn first_line(text: &str) -> String {
    if text.trim().is_empty() {
        return "(no diagnostics)".to_owned();
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("In fftools/"))
        .collect();
    if lines.is_empty() {
        return "(no diagnostics)".to_owned();
    }

    // Ordered by how much each tells the reader; the first match wins.
    // A missing AVS3 plugin is the one failure users hit most with Audio Vivid sources; name it
    // instead of echoing ffmpeg's "Bad address".
    if text.contains("load libAVS3AudioDec") {
        return "AVS3 解码插件 libAVS3AudioDec.so 缺失或无法加载（应与 ffmpeg 放在同一目录）".to_owned();
    }

    // "Error while opening decoder" comes before "Error opening output": ffmpeg prints the latter
    // for any failure after the output was created, including decoder errors.
    const MARKERS: [&str; 9] = [
        "Permission denied",
        "Error while opening decoder",
        "Unknown encoder",
        "Error while opening encoder",
        "Error opening output",
        "No such file or directory",
        "Error initializing",
        "Invalid argument",
        "not supported",
    ];
    for marker in MARKERS {
        if let Some(hit) = lines.iter().find(|l| l.to_ascii_lowercase().contains(&marker.to_ascii_lowercase())) {
            return shorten(hit);
        }
    }
    // With no recognised marker the reason is the last thing ffmpeg said before giving up.
    let last = lines.iter().rev().find(|l| !l.starts_with("Input #")).copied().unwrap_or(lines[lines.len() - 1]);
    shorten(last)
}

fn shorten(line: &str) -> String {
    if line.chars().count() > 200 {
        let truncated: String = line.chars().take(200).collect();
        format!("{truncated}…")
    } else {
        line.to_owned()
    }
}

/// Whether ffmpeg failed because the output directory refused the write.
///
/// ffmpeg prints "Error opening output file ..." for *any* failure after the output was opened
/// (a broken decoder or filtergraph included), so only an explicit permission / read-only /
/// disk-full marker counts as a directory problem. Matching the generic line made every decode
/// failure re-run in the %TEMP% fallback and hid the real cause.
pub fn is_output_write_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("拒绝访问")
        || lower.contains("read-only file system")
        || lower.contains("no space left on device")
}

fn tail(text: &str, lines: usize) -> String {
    if text.trim().is_empty() {
        return "(no diagnostics)".to_owned();
    }
    let all: Vec<&str> = text.split('\n').filter(|l| !l.trim().is_empty()).collect();
    let start = all.len().saturating_sub(lines);
    all[start..].join("\n").trim().to_owned()
}

/// Resolve the quality tier of a container; re-exported for callers that only need the label.
pub fn tier_of(ncm: &NcmFile) -> AudioQualityTier {
    selector::tier_of(ncm)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_failure_is_not_mistaken_for_a_directory_problem() {
        // Exactly what the bundled ffmpeg prints when the AVS3 plugin is missing: the output file
        // was opened fine, the failure happened later, yet ffmpeg still says "Error opening output".
        let stderr = "[libarcdav3a @ 000001] load libAVS3AudioDec.so failed: 0\n\
[aist#0:0/av3a @ 000002] Error while opening decoder: Bad address\n\
[aost#0:0/flac @ 000003] Error initializing a simple filtergraph\n\
Error opening output file C:/out/song.encoded.flac.\n\
Error opening output files: Bad address";
        assert!(!is_output_write_failure(stderr));
        assert!(first_line(stderr).contains("libAVS3AudioDec"));
        assert!(!first_line(stderr).contains("Error opening output"));
    }

    #[test]
    fn real_permission_errors_still_trigger_the_fallback() {
        assert!(is_output_write_failure(
            "Error opening output file D:/out/a.m4a.\nError opening output files: Permission denied"
        ));
        assert!(is_output_write_failure(
            "Error opening output file D:/out/a.m4a.\nError opening output files: Access is denied"
        ));
        assert_eq!(
            first_line("Error opening output file D:/out/a.m4a.\nError opening output files: Permission denied"),
            "Error opening output files: Permission denied"
        );
    }

    #[test]
    fn decoder_errors_win_over_the_generic_output_line() {
        let stderr = "Error opening output file C:/x.m4a.\n[aist#0:0/av3a @ 1] Error while opening decoder: Invalid data found when processing input";
        assert_eq!(
            first_line(stderr),
            "[aist#0:0/av3a @ 1] Error while opening decoder: Invalid data found when processing input"
        );
    }
}
