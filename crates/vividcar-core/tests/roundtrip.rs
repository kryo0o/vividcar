//! Integration tests: container round-trips, layout recovery, key-block readings, output path
//! claims and an end-to-end remux conversion through the pipeline.

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit};
use aes::Aes128;
use vividcar_core::error::{CancelToken, OutputClaims, Reporter, TempDir};
use vividcar_core::ncm::{NcmFile, NcmPayloadLayout, NcmWriteOptions, NcmWriter};
use vividcar_core::pipeline::options::{ConversionOptions, CoverMode, LyricsMode, OutputFormat, SurroundMapping};
use vividcar_core::pipeline::ConversionPipeline;
use std::path::PathBuf;

fn minimal_flac(channels: u32, sample_rate: u32) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"fLaC");
    data.extend_from_slice(&[0x80, 0, 0, 34]);
    let mut info = [0u8; 34];
    let packed: u64 = ((sample_rate as u64) << 44) | (((channels - 1) as u64) << 41) | (15u64 << 36) | 44_100u64;
    info[10..18].copy_from_slice(&packed.to_be_bytes());
    data.extend_from_slice(&info);
    data.extend_from_slice(b"FRAME-DATA-0123456789");
    data
}

fn minimal_mp3() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    data.extend_from_slice(&[0xAB; 413]);
    data.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    data.extend_from_slice(&[0xCD; 413]);
    data
}

fn fake_jpeg() -> Vec<u8> {
    let mut img = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    img.extend_from_slice(&[0x42; 64]);
    img.extend_from_slice(&[0xFF, 0xD9]);
    img
}

fn write_temp(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vividcar-test-{}", vividcar_core::error::unique_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn read_all<R: std::io::Read>(mut r: R) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn standard_container_round_trip() {
    let payload = minimal_flac(8, 48_000);
    let options = NcmWriteOptions {
        title: Some("夜曲".into()),
        artist: Some("周杰伦".into()),
        album: Some("十一月的萧邦".into()),
        music_id: Some(987_654),
        duration_ms: Some(226_000),
        ..NcmWriteOptions::new("flac")
    };
    let container = NcmWriter::build_container(&payload, &options, Some(b"test-key-0123456789")).unwrap();
    let path = write_temp("standard.ncm", &container);

    let ncm = NcmFile::open(&path).unwrap();
    assert_eq!(ncm.layout(), NcmPayloadLayout::Standard);
    assert_eq!(ncm.metadata().music_name().as_deref(), Some("夜曲"));
    assert_eq!(ncm.metadata().artist_display().as_deref(), Some("周杰伦"));
    assert_eq!(ncm.metadata().music_id(), Some(987_654));
    assert_eq!(ncm.audio_key(), b"test-key-0123456789");
    assert_eq!(ncm.format(), vividcar_core::audio::AudioFormat::Flac);
    assert_eq!(ncm.audio_length(), payload.len() as u64);
    assert_eq!(ncm.embedded_image(), None);

    // The decrypted payload must equal the original byte for byte.
    assert_eq!(read_all(ncm.open_decrypted()), payload);
    let mut copied = Vec::new();
    ncm.copy_audio_to(&mut copied, None, &CancelToken::new()).unwrap();
    assert_eq!(copied, payload);
}

#[test]
fn immersive_layout_recovers_embedded_cover() {
    let payload = minimal_flac(2, 44_100);
    let cover = fake_jpeg();
    let options = NcmWriteOptions {
        title: Some("沉浸声".into()),
        embedded_cover: Some(cover.clone()),
        ..NcmWriteOptions::new("flac")
    };
    let container = NcmWriter::build_container(&payload, &options, Some(b"immersive-key")).unwrap();
    let path = write_temp("immersive.ncm", &container);

    let ncm = NcmFile::open(&path).unwrap();
    assert_eq!(ncm.layout(), NcmPayloadLayout::AfterEmbeddedImage);
    let image = ncm.embedded_image().unwrap();
    assert_eq!(image.format, vividcar_core::audio::ImageFormat::Jpeg);
    assert_eq!(image.image_length, cover.len());
    assert_eq!(ncm.read_embedded_image().unwrap(), cover);
    assert_eq!(read_all(ncm.open_decrypted()), payload);
}

#[test]
fn scan_layout_finds_payload_after_garbage() {
    // Build a container by hand: metadata, trailer, 37 junk bytes, then masked FLAC payload.
    let payload = minimal_flac(6, 48_000);
    let key = b"scan-key-123456";
    let mut container = Vec::new();
    container.extend_from_slice(b"CTENFDAM");
    container.extend_from_slice(&[0x01, 0x70]);
    let key_block = vividcar_core::ncm::crypto::encode_key_block(key);
    container.extend_from_slice(&(key_block.len() as i32).to_le_bytes());
    container.extend_from_slice(&key_block);
    let meta_block = vividcar_core::ncm::crypto::encode_metadata_block(r#"{"musicName":"scan","format":"flac"}"#);
    container.extend_from_slice(&(meta_block.len() as i32).to_le_bytes());
    container.extend_from_slice(&meta_block);
    container.extend_from_slice(&[0u8; 9]); // CRC trailer

    let keystream = vividcar_core::ncm::NcmKeystream::new(key).unwrap();
    let mask = keystream.mask();

    // Junk that, when probed at trailer_end, decrypts to harmless 0x11 bytes — except that at
    // candidate trailer_end+5 a lone 0xFF 0xFB 0x90 0x00 (MP3 sync word without a second frame)
    // appears. The scan must reject that false start and find the real FLAC payload 37 bytes in.
    let mut junk = vec![0u8; 37];
    for (j, slot) in junk.iter_mut().enumerate() {
        *slot = 0x11 ^ mask[(j + 1) & 255];
    }
    junk[5] = 0xFF ^ mask[1];
    junk[6] = 0xFB ^ mask[2];
    junk[7] = 0x90 ^ mask[3];
    junk[8] = 0x00 ^ mask[4];
    container.extend_from_slice(&junk);

    let mut masked = payload.clone();
    keystream.apply(&mut masked, 0);
    container.extend_from_slice(&masked);

    let path = write_temp("scan.ncm", &container);
    let ncm = NcmFile::open(&path).unwrap();
    assert_eq!(ncm.layout(), NcmPayloadLayout::Scanned);
    assert_eq!(ncm.audio_offset(), ncm.metadata_end_offset() + 9 + 37);
    assert_eq!(read_all(ncm.open_decrypted()), payload);
}

#[test]
fn verbatim_key_reading_is_used_when_padding_is_ambiguous() {
    // Key block without PKCS#7 padding whose last byte is 0x01: stripping "padding" would eat it,
    // so the padded reading yields the wrong key and the verbatim reading must be chosen.
    let key = b"AAAAAAAAAAAAAA\x01";
    let mut plain = b"neteasecloudmusic".to_vec();
    plain.extend_from_slice(key);
    assert_eq!(plain.len() % 16, 0);

    let aes = Aes128::new(GenericArray::from_slice(&[
        0x68, 0x7A, 0x48, 0x52, 0x41, 0x6D, 0x73, 0x6F, 0x35, 0x6B, 0x49, 0x6E, 0x62, 0x61, 0x78, 0x57,
    ]));
    let mut cipher = plain.clone();
    for chunk in cipher.chunks_exact_mut(16) {
        aes.encrypt_block(GenericArray::from_mut_slice(chunk));
    }
    for b in &mut cipher {
        *b ^= 0x64;
    }

    let payload = minimal_flac(2, 44_100);
    let mut container = Vec::new();
    container.extend_from_slice(b"CTENFDAM");
    container.extend_from_slice(&[0x01, 0x70]);
    container.extend_from_slice(&(cipher.len() as i32).to_le_bytes());
    container.extend_from_slice(&cipher);
    let meta_block = vividcar_core::ncm::crypto::encode_metadata_block(r#"{"musicName":"verbatim"}"#);
    container.extend_from_slice(&(meta_block.len() as i32).to_le_bytes());
    container.extend_from_slice(&meta_block);
    container.extend_from_slice(&[0u8; 9]);

    let keystream = vividcar_core::ncm::NcmKeystream::new(key).unwrap();
    let mut masked = payload.clone();
    keystream.apply(&mut masked, 0);
    container.extend_from_slice(&masked);

    let path = write_temp("verbatim.ncm", &container);
    let ncm = NcmFile::open(&path).unwrap();
    assert_eq!(ncm.audio_key(), key.as_slice());
    assert_eq!(ncm.format(), vividcar_core::audio::AudioFormat::Flac);
    assert_eq!(read_all(ncm.open_decrypted()), payload);
}

#[test]
fn rejects_non_ncm_and_truncated_files() {
    let path = write_temp("not.ncm", b"ID3\x03 not an ncm file at all");
    let err = NcmFile::open(&path).unwrap_err();
    assert!(err.to_string().contains("CTENFDAM"));

    let path = write_temp("tiny.ncm", b"CTENF");
    assert!(NcmFile::open(&path).is_err());
}

#[test]
fn output_claims_disambiguate_same_named_sources() {
    let mut claims = OutputClaims::new();
    let dir = PathBuf::from("C:/out");
    let a = PathBuf::from("C:/music/a/song.ncm");
    let b = PathBuf::from("C:/music/b/song.ncm");

    let first = claims.claim(&a, dir.join("song.flac"));
    let second = claims.claim(&b, dir.join("song.flac"));
    assert_eq!(first, dir.join("song.flac"));
    assert_eq!(second, dir.join("song (2).flac"));

    // The same source converting again reuses its own path.
    assert_eq!(claims.claim(&a, dir.join("song.flac")), first);
    assert_eq!(claims.claim(&b, dir.join("song.flac")), second);
}

#[test]
fn temp_dir_guard_removes_work_and_fallback_directories() {
    let base = std::env::temp_dir().join(format!("vividcar-guard-{}", vividcar_core::error::unique_id()));
    std::fs::create_dir_all(&base).unwrap();

    let (work, fallback) = {
        let mut temp = TempDir::create(&base, false).unwrap();
        let work = temp.path().to_path_buf();
        std::fs::write(work.join("payload.bin"), b"data").unwrap();
        let fallback = temp.switch_to_fallback().unwrap().to_path_buf();
        std::fs::write(fallback.join("encoded.m4a"), b"encoded").unwrap();
        (work, fallback)
    };

    assert!(!work.exists(), "scratch directory leaked: {}", work.display());
    assert!(!fallback.exists(), "fallback directory leaked: {}", fallback.display());
    // The shared staging parent is removed once empty.
    assert!(!base.join(".vividcar-tmp").exists());
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn pipeline_remuxes_flac_with_tags_cover_and_lyrics() {
    let payload = minimal_flac(2, 44_100);
    let cover = fake_jpeg();
    let options = NcmWriteOptions {
        title: Some("测试歌曲".into()),
        artist: Some("测试歌手".into()),
        album: Some("测试专辑".into()),
        embedded_cover: Some(cover.clone()),
        ..NcmWriteOptions::new("flac")
    };
    let container = NcmWriter::build_container(&payload, &options, Some(b"pipeline-key-123")).unwrap();

    let dir = std::env::temp_dir().join(format!("vividcar-pipe-{}", vividcar_core::error::unique_id()));
    let input_dir = dir.join("in");
    let output_dir = dir.join("out");
    std::fs::create_dir_all(&input_dir).unwrap();
    let input = input_dir.join("track.ncm");
    std::fs::write(&input, &container).unwrap();
    std::fs::write(input_dir.join("track.lrc"), "[00:01.00]第一句歌词\n[00:02.00]第二句歌词\n").unwrap();

    let mut opts = ConversionOptions {
        format: OutputFormat::Flac,
        cover: CoverMode::Embedded,
        lyrics: LyricsMode::Sidecar,
        output_directory: Some(output_dir.clone()),
        ..Default::default()
    };
    opts.force_reencode = false;

    let pipeline = ConversionPipeline::with_default_client();
    let reporter = Reporter::with_log(|_| {});
    let result = pipeline.convert(&input, &opts, &reporter, &CancelToken::new()).await.unwrap();

    assert_eq!(result.plan.action, "remux");
    assert_eq!(result.output_path, output_dir.join("track.flac"));
    assert!(result.output_path.is_file());

    // Output: fLaC header, Vorbis comment with our title, embedded cover, frames intact.
    let out = std::fs::read(&result.output_path).unwrap();
    assert_eq!(&out[0..4], b"fLaC");
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("TITLE=测试歌曲"));
    assert!(text.contains("ARTIST=测试歌手"));
    assert!(text.contains("LYRICS=[0:01.000]第一句歌词"));
    assert!(out.ends_with(b"FRAME-DATA-0123456789"));
    assert!(out.windows(2).any(|w| w == [0xFF, 0xD8]), "embedded cover should be present");

    // Sidecar .lrc: UTF-8 BOM + CRLF line endings.
    let lrc = std::fs::read(output_dir.join("track.lrc")).unwrap();
    assert_eq!(&lrc[0..3], &[0xEF, 0xBB, 0xBF]);
    let lrc_text = String::from_utf8_lossy(&lrc[3..]).into_owned();
    assert!(lrc_text.contains("第一句歌词\r\n"));

    // No scratch directory is left behind.
    assert!(!output_dir.join(".vividcar-tmp").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pipeline_gives_same_named_tracks_distinct_outputs() {
    let payload = minimal_flac(2, 44_100);
    let container = NcmWriter::build_container(&payload, &NcmWriteOptions::new("flac"), Some(b"dup-key")).unwrap();

    let dir = std::env::temp_dir().join(format!("vividcar-dup-{}", vividcar_core::error::unique_id()));
    for sub in ["a", "b"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
        std::fs::write(dir.join(sub).join("song.ncm"), &container).unwrap();
    }
    let output_dir = dir.join("out");

    let opts = ConversionOptions {
        format: OutputFormat::Flac,
        cover: CoverMode::None,
        lyrics: LyricsMode::None,
        output_directory: Some(output_dir.clone()),
        ..Default::default()
    };
    let pipeline = ConversionPipeline::with_default_client();
    let reporter = Reporter::with_log(|_| {});
    let cancel = CancelToken::new();

    let first = pipeline.convert(&dir.join("a").join("song.ncm"), &opts, &reporter, &cancel).await.unwrap();
    let second = pipeline.convert(&dir.join("b").join("song.ncm"), &opts, &reporter, &cancel).await.unwrap();

    assert_eq!(first.output_path, output_dir.join("song.flac"));
    assert_eq!(second.output_path, output_dir.join("song (2).flac"));
    assert!(first.output_path.is_file());
    assert!(second.output_path.is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plan_chooses_expected_routes() {
    let flac = minimal_flac(2, 44_100);
    let container = NcmWriter::build_container(&flac, &NcmWriteOptions::new("flac"), Some(b"plan-key")).unwrap();
    let path = write_temp("plan.ncm", &container);
    let ncm = NcmFile::open(&path).unwrap();

    // Already FLAC + FLAC format => remux.
    let plan = ConversionPipeline::plan(&ncm, &ConversionOptions { format: OutputFormat::Flac, ..Default::default() }).unwrap();
    assert_eq!(plan.action, "remux");
    assert_eq!(plan.output_extension, ".flac");

    // Explicit AAC codec => ladder with the .m4a extension.
    let plan = ConversionPipeline::plan(
        &ncm,
        &ConversionOptions { target_codec: Some("aac".into()), force_reencode: true, ..Default::default() },
    )
    .unwrap();
    assert_eq!(plan.action, "ladder");
    assert_eq!(plan.output_extension, ".m4a");

    // Lossless copy.
    let plan = ConversionPipeline::plan(&ncm, &ConversionOptions { format: OutputFormat::LosslessCopy, ..Default::default() }).unwrap();
    assert_eq!(plan.action, "lossless-copy");

    // Unknown codec is rejected.
    let err = ConversionPipeline::plan(&ncm, &ConversionOptions { target_codec: Some("nope".into()), ..Default::default() }).unwrap_err();
    assert!(err.to_string().contains("Unknown output codec"));

    // MP3 payload + MP3 format => remux.
    let mp3 = minimal_mp3();
    let container = NcmWriter::build_container(&mp3, &NcmWriteOptions::new("mp3"), Some(b"plan-key")).unwrap();
    let path = write_temp("plan-mp3.ncm", &container);
    let ncm = NcmFile::open(&path).unwrap();
    assert_eq!(ncm.format(), vividcar_core::audio::AudioFormat::Mp3);
    let plan = ConversionPipeline::plan(
        &ncm,
        &ConversionOptions { format: OutputFormat::Mp3, surround: SurroundMapping::DownmixTo71, ..Default::default() },
    )
    .unwrap();
    assert_eq!(plan.action, "remux");
}
