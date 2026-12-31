//! Locates and runs ffmpeg.
//!
//! What the binary can actually do is *probed* rather than assumed, and the probe results are
//! cached per resolved ffmpeg path for the life of the process. The C# version created a fresh
//! `FfmpegTool` on every `Locate()` call, so each track re-ran `ffmpeg -decoders`/`-encoders`/
//! `-hwaccels`; here `locate()` returns the same `Arc` and the probes run once.

use crate::error::{CancelToken, Error, Result};
use crate::pipeline::HardwareAcceleration;
use crate::tools::bundle;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub stderr: String,
    pub stdout: String,
}

impl ProcessResult {
    pub fn succeeded(&self) -> bool {
        self.exit_code == 0
    }
}

#[derive(Clone, Debug)]
pub struct HardwareFamilyInfo {
    pub family: HardwareAcceleration,
    /// The suffix that identifies it in encoder names (`nvenc`, `qsv`, `mf`, ...).
    pub name: String,
    pub encoders: Vec<String>,
    pub has_audio_encoder: bool,
}

impl HardwareFamilyInfo {
    pub fn is_available(&self) -> bool {
        !self.encoders.is_empty()
    }
}

pub struct FfmpegTool {
    ffmpeg: PathBuf,
    ffprobe: Option<PathBuf>,
    bundled: bool,
    decoders: OnceLock<HashSet<String>>,
    encoders: OnceLock<HashSet<String>>,
    hwaccels: OnceLock<HashSet<String>>,
}

static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<FfmpegTool>>>> = OnceLock::new();

impl FfmpegTool {
    pub fn ffmpeg_path(&self) -> &Path {
        &self.ffmpeg
    }

    pub fn ffprobe_path(&self) -> Option<&Path> {
        self.ffprobe.as_deref()
    }

    pub fn has_ffprobe(&self) -> bool {
        self.ffprobe.is_some()
    }

    /// True when the binary sits inside the application's own directory or the embedded cache,
    /// i.e. it was shipped with the app rather than installed on the machine.
    pub fn is_bundled(&self) -> bool {
        self.bundled
    }

    /// Finds ffmpeg from an explicit path, the `VIVIDCAR_FFMPEG` environment variable, the sidecar
    /// `tools/ffmpeg` folder next to the executable, the embedded bundle, PATH, or well-known
    /// install locations. Returns `None` when absent.
    pub fn locate(explicit: Option<&Path>) -> Option<Arc<FfmpegTool>> {
        let exe_name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let probe_name = if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" };

        let mut bundled_dirs: Vec<PathBuf> = Vec::new();
        let mut other_dirs: Vec<PathBuf> = Vec::new();

        if let Some(path) = explicit.filter(|p| !p.as_os_str().is_empty()) {
            if path.is_file() {
                if let Some(parent) = path.parent() {
                    other_dirs.push(parent.to_path_buf());
                }
            } else {
                other_dirs.push(path.to_path_buf());
            }
        }

        if let Some(env_path) = std::env::var_os("VIVIDCAR_FFMPEG").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(env_path);
            if p.is_file() {
                if let Some(parent) = p.parent() {
                    other_dirs.push(parent.to_path_buf());
                }
            } else {
                other_dirs.push(p);
            }
        }

        // A build shipped beside the application wins over whatever is on PATH.
        if let Some(exe_dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
            bundled_dirs.push(exe_dir.join("tools").join("ffmpeg"));
            bundled_dirs.push(exe_dir.join("tools"));
            bundled_dirs.push(exe_dir.clone());
            if let Some(parent) = exe_dir.parent() {
                bundled_dirs.push(parent.join("tools").join("ffmpeg"));
            }
        }

        // The embedded bundle: extracted once to the per-user cache.
        if let Ok(dir) = bundle::extract_bundled_ffmpeg() {
            bundled_dirs.push(dir);
        }

        if let Some(path_var) = std::env::var_os("PATH") {
            for part in std::env::split_paths(&path_var) {
                other_dirs.push(part);
            }
        }

        if cfg!(windows) {
            for root in ["C:\\", "D:\\", "E:\\"] {
                for folder in ["ffmpeg\\bin", "Program Files\\ffmpeg\\bin", "Program Files (x86)\\ffmpeg\\bin"] {
                    other_dirs.push(Path::new(root).join(folder));
                }
            }
        } else {
            for dir in ["/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"] {
                other_dirs.push(PathBuf::from(dir));
            }
        }

        for (dirs, bundled) in [(bundled_dirs, true), (other_dirs, false)] {
            for dir in dirs {
                if dir.as_os_str().is_empty() {
                    continue;
                }
                let ffmpeg = dir.join(exe_name);
                if ffmpeg.is_file() {
                    let ffprobe = dir.join(probe_name);
                    return Some(cached(ffmpeg, ffprobe.is_file().then_some(ffprobe), bundled));
                }
            }
        }

        None
    }

    /// Runs ffmpeg with the supplied arguments, capturing its diagnostics.
    pub fn run(&self, args: &[String], cancel: &CancelToken) -> Result<ProcessResult> {
        run_process(&self.ffmpeg, args, cancel)
    }

    // ---------- capability probes ----------

    /// Reports whether this ffmpeg build has a decoder able to handle the given MP4 coding name.
    /// When the probe itself fails the answer is optimistic (`true`): refusing work the binary
    /// might be able to do is worse than letting the transcode attempt fail with ffmpeg's message.
    pub fn has_decoder_for(&self, codec_fourcc: Option<&str>) -> bool {
        let Some(fourcc) = codec_fourcc.filter(|s| !s.trim().is_empty()) else {
            return true;
        };
        let decoders = self.decoder_names();
        if !decoders.is_empty() && !matches_any_candidate(decoders, fourcc) {
            return false;
        }
        if fourcc.eq_ignore_ascii_case("av3a") && self.needs_av3a_plugin() {
            // The listing still shows `av3a` when the runtime plugin is missing, so the plugin
            // file is what actually decides whether Audio Vivid can be decoded.
            return self.av3a_plugin_path().is_some();
        }
        true
    }

    /// Path of the AVS3-P3 decoder plugin shipped beside ffmpeg, if present.
    ///
    /// The bundled build registers `av3a` as a thin shim that loads `libAVS3AudioDec.so` (a PE
    /// DLL with a misleading extension) from ffmpeg's own directory at runtime. Without the
    /// plugin the decoder shows up in `-decoders` but every decode fails.
    pub fn av3a_plugin_path(&self) -> Option<PathBuf> {
        let dir = self.ffmpeg.parent()?;
        for name in ["libAVS3AudioDec.so", "libAVS3AudioDec.dll"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// True when this ffmpeg build loads the AVS3 decoder from the runtime plugin (detected by
    /// the loader's string in ffmpeg.exe / avcodec*.dll), as opposed to a statically linked one.
    pub fn needs_av3a_plugin(&self) -> bool {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(hit) = cache.lock().unwrap().get(&self.ffmpeg) {
            return *hit;
        }

        let mut binaries = vec![self.ffmpeg.clone()];
        if let Some(dir) = self.ffmpeg.parent() {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.starts_with("avcodec") && name.ends_with(".dll") {
                        binaries.push(entry.path());
                    }
                }
            }
        }
        let needle = b"libAVS3AudioDec";
        let needs = binaries.iter().any(|path| {
            std::fs::read(path)
                .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
                .unwrap_or(false)
        });
        cache.lock().unwrap().insert(self.ffmpeg.clone(), needs);
        needs
    }

    pub fn decoder_names(&self) -> &HashSet<String> {
        self.decoders.get_or_init(|| parse_listing(&self.run_list("-decoders")))
    }

    pub fn encoder_names(&self) -> &HashSet<String> {
        self.encoders.get_or_init(|| parse_listing(&self.run_list("-encoders")))
    }

    pub fn hardware_accelerators(&self) -> &HashSet<String> {
        self.hwaccels.get_or_init(|| {
            let mut found = HashSet::new();
            for line in self.run_list("-hwaccels") {
                let trimmed = line.trim();
                if !trimmed.is_empty() && !trimmed.contains(':') && !trimmed.contains(' ') {
                    found.insert(trimmed.to_ascii_lowercase());
                }
            }
            found
        })
    }

    /// Reports which hardware/system encoder families this build actually provides.
    pub fn hardware_families(&self) -> Vec<HardwareFamilyInfo> {
        let encoders = self.encoder_names();
        let hw = self.hardware_accelerators();

        let build = |family: HardwareAcceleration, suffix: &str| {
            let mut matching: Vec<String> = encoders
                .iter()
                .filter(|e| e.to_ascii_lowercase().ends_with(suffix))
                .cloned()
                .collect();
            matching.sort_by_key(|e| e.to_ascii_lowercase());
            // The *_mf family is the only one that wraps audio codecs; the rest are video-only.
            let has_audio = matching.iter().any(|e| matches!(e.as_str(), "aac_mf" | "mp3_mf" | "ac3_mf" | "eac3_mf"));
            HardwareFamilyInfo {
                family,
                name: suffix.trim_start_matches('_').to_owned(),
                encoders: matching,
                has_audio_encoder: has_audio,
            }
        };

        vec![
            build(HardwareAcceleration::MediaFoundation, "_mf"),
            build(HardwareAcceleration::Nvenc, "_nvenc"),
            HardwareFamilyInfo {
                family: HardwareAcceleration::NvCuda,
                name: "cuda".to_owned(),
                encoders: if hw.contains("cuda") { vec!["cuda".to_owned()] } else { Vec::new() },
                has_audio_encoder: false,
            },
            build(HardwareAcceleration::Qsv, "_qsv"),
            build(HardwareAcceleration::Amf, "_amf"),
            build(HardwareAcceleration::VaApi, "_vaapi"),
            build(HardwareAcceleration::VideoToolbox, "_videotoolbox"),
            build(HardwareAcceleration::MediaCodec, "_mediacodec"),
            build(HardwareAcceleration::V4l2, "_v4l2m2m"),
        ]
    }

    fn run_list(&self, argument: &str) -> Vec<String> {
        let output = Command::new(&self.ffmpeg)
            .args(["-hide_banner", argument])
            .stdin(Stdio::null())
            .output();
        match output {
            Ok(out) => String::from_utf8_lossy(&out.stdout).split('\n').map(str::to_owned).collect(),
            Err(_) => Vec::new(),
        }
    }
}

fn cached(ffmpeg: PathBuf, ffprobe: Option<PathBuf>, bundled: bool) -> Arc<FfmpegTool> {
    let key = std::fs::canonicalize(&ffmpeg).unwrap_or_else(|_| ffmpeg.clone());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap();
    if let Some(existing) = guard.get(&key) {
        return existing.clone();
    }
    let tool = Arc::new(FfmpegTool {
        ffmpeg,
        ffprobe,
        bundled,
        decoders: OnceLock::new(),
        encoders: OnceLock::new(),
        hwaccels: OnceLock::new(),
    });
    guard.insert(key, tool.clone());
    tool
}

/// Both `-decoders` and `-encoders` list one name per line in this shape:
/// ` ------\n V....D libx264  description` — six flag characters, whitespace, then the name.
fn parse_listing(lines: &[String]) -> HashSet<String> {
    let mut found = HashSet::new();
    for line in lines {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(flags) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        if flags.len() == 6
            && flags.chars().all(|c| c.is_ascii_uppercase() || c == '.')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        {
            found.insert(name.to_ascii_lowercase());
        }
    }
    found
}

/// Decoder names that satisfy a given MP4 coding name (matched as substrings, because a patched
/// build is free to call its decoder something nobody can predict: NetEase's own ffmpeg registers
/// the Audio Vivid decoder as `avs3p3_3d_audio`).
fn decoder_candidates(fourcc: &str) -> &'static [&'static str] {
    match fourcc.to_ascii_lowercase().as_str() {
        "av3a" => &["avs3p3", "av3a", "avs3a", "avs3-p3", "avs3_p3", "vivid"],
        "ec-3" | "dec3" => &["eac3"],
        "ac-3" | "dac3" => &["ac3"],
        "mp4a" => &["aac"],
        "alac" => &["alac"],
        "opus" => &["opus"],
        "flac" => &["flac"],
        _ => &[],
    }
}

pub fn matches_any_candidate(decoders: &HashSet<String>, fourcc: &str) -> bool {
    let candidates = decoder_candidates(fourcc);
    if candidates.is_empty() {
        let lower = fourcc.to_ascii_lowercase();
        return decoders.iter().any(|d| d.contains(&lower));
    }
    decoders.iter().any(|d| candidates.iter().any(|c| d.contains(c)))
}

/// Runs an external process, draining both pipes on reader threads so a full pipe can never
/// deadlock the child, and polling for cancellation so a stuck ffmpeg can be killed.
pub fn run_process(executable: &Path, args: &[String], cancel: &CancelToken) -> Result<ProcessResult> {
    let mut child = Command::new(executable)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::conversion(format!("Failed to start {}: {e}", executable.display())))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || read_all(stdout_pipe));
    let stderr_reader = std::thread::spawn(move || read_all(stderr_pipe));

    let start = Instant::now();
    let status = loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(Error::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                // A short sleep keeps CPU use negligible while still reacting to cancellation fast.
                std::thread::sleep(Duration::from_millis(20));
                let _ = start;
            }
            Err(e) => return Err(Error::Io(e)),
        }
    };

    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(ProcessResult {
        exit_code: status.code().unwrap_or(-1),
        stderr,
        stdout,
    })
}

fn read_all<R: std::io::Read + Send + 'static>(pipe: Option<R>) -> String {
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffmpeg_listing_lines() {
        let lines = vec![
            " ------.split".to_owned(),
            " V..... = Video".to_owned(),
            " A....D aac                  AAC (Advanced Audio Coding)".to_owned(),
            " A....D libmp3lame           libmp3lame MP3 (MPEG audio layer 3)".to_owned(),
            " A....D aac_mf               AAC via MediaFoundation".to_owned(),
        ];
        let set = parse_listing(&lines);
        assert!(set.contains("aac"));
        assert!(set.contains("libmp3lame"));
        assert!(set.contains("aac_mf"));
        assert!(!set.contains("video"));
        assert_eq!(set.len(), 3);
    }

    #[test]
    fn decoder_candidates_match_by_substring() {
        let mut decoders = HashSet::new();
        decoders.insert("avs3p3_3d_audio".to_owned());
        assert!(matches_any_candidate(&decoders, "av3a"));
        assert!(!matches_any_candidate(&decoders, "ec-3"));
    }
}
