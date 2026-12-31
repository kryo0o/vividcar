//! The ffmpeg build embedded into the executable at compile time.
//!
//! The C# build shipped ffmpeg as a 35 MB content folder inside a single-file bundle that
//! re-extracted itself into `%TEMP%\.net\...` on *every* launch. Here the files are compiled into
//! the binary with `include_bytes!` and extracted once into a per-user cache directory keyed by
//! content size; subsequent launches only stat the files. ffplay.exe is deliberately not
//! embedded. SDL2.dll IS needed because this ffmpeg build imports it, and
//! `libAVS3AudioDec.so` IS needed because the AVS3-P3 decoder loads it at runtime (it is a
//! Windows PE DLL despite the `.so` extension; without it every AV3A track fails with
//! "load libAVS3AudioDec.so failed").

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub struct EmbeddedFile {
    pub name: &'static str,
    pub bytes: &'static [u8],
}

macro_rules! embed {
    ($name:literal) => {
        EmbeddedFile {
            name: $name,
            bytes: include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/ffmpeg/", $name)),
        }
    };
}

/// Every file the bundled ffmpeg needs to run on Windows.
pub static EMBEDDED_FFMPEG: &[EmbeddedFile] = &[
    embed!("ffmpeg.exe"),
    embed!("ffprobe.exe"),
    embed!("avcodec-60.dll"),
    embed!("avdevice-60.dll"),
    embed!("avfilter-9.dll"),
    embed!("avformat-60.dll"),
    embed!("avutil-58.dll"),
    embed!("libav3a_binaural_render.dll"),
    embed!("libdhfilter.dll"),
    embed!("libbz2-1.dll"),
    embed!("libiconv-2.dll"),
    embed!("liblzma-5.dll"),
    embed!("libwinpthread-1.dll"),
    embed!("postproc-57.dll"),
    embed!("swresample-4.dll"),
    embed!("swscale-7.dll"),
    embed!("zlib1.dll"),
    // This custom ffmpeg build links SDL2 at load time even for the CLI; without it Windows
    // fails with STATUS_DLL_NOT_FOUND (0xC0000135).
    embed!("SDL2.dll"),
    // AVS3-P3 (Audio Vivid) decoder plugin, loaded by avcodec at runtime from ffmpeg's own
    // directory. It is a PE DLL that simply carries a `.so` name.
    embed!("libAVS3AudioDec.so"),
];

fn bundle_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let total: usize = EMBEDDED_FFMPEG.iter().map(|f| f.bytes.len()).sum();
        format!("v1-{total}")
    })
}

/// Root of the per-user cache directory (not the temp dir: survives reboots, per-user ACLs).
pub fn cache_root() -> PathBuf {
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("VividCar");
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("vividcar");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home).join(".cache").join("vividcar");
    }
    std::env::temp_dir().join("vividcar")
}

/// Extracts the embedded ffmpeg to the cache directory if needed and returns that directory.
pub fn extract_bundled_ffmpeg() -> std::io::Result<PathBuf> {
    let dir = cache_root().join("ffmpeg").join(bundle_id());
    let marker = dir.join(".complete");
    if marker.is_file() && EMBEDDED_FFMPEG.iter().all(|f| file_matches(&dir.join(f.name), f.bytes.len())) {
        return Ok(dir);
    }

    std::fs::create_dir_all(&dir)?;
    for file in EMBEDDED_FFMPEG {
        let target = dir.join(file.name);
        if file_matches(&target, file.bytes.len()) {
            continue;
        }
        // Write to a unique temp name then rename, so a concurrently starting second instance
        // never sees a half-written DLL.
        let tmp = dir.join(format!("{}.{}.tmp", file.name, std::process::id()));
        {
            let mut out = std::fs::File::create(&tmp)?;
            out.write_all(file.bytes)?;
            out.flush()?;
        }
        if std::fs::rename(&tmp, &target).is_err() {
            // Another process may have won the race; that is fine as long as the file is complete.
            let _ = std::fs::remove_file(&tmp);
            if !file_matches(&target, file.bytes.len()) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("could not place bundled ffmpeg file {}", target.display()),
                ));
            }
        }
    }

    let total: usize = EMBEDDED_FFMPEG.iter().map(|f| f.bytes.len()).sum();
    let _ = std::fs::write(&marker, format!("{total}\n"));
    Ok(dir)
}

fn file_matches(path: &Path, expected_len: usize) -> bool {
    std::fs::metadata(path).map(|m| m.is_file() && m.len() as usize == expected_len).unwrap_or(false)
}

/// Size of the embedded ffmpeg payload, for diagnostics.
pub fn embedded_size() -> usize {
    EMBEDDED_FFMPEG.iter().map(|f| f.bytes.len()).sum()
}
