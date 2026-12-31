use std::path::PathBuf;

/// Every failure the core can produce.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The container could not be parsed as an .ncm file.
    #[error("{0}")]
    Format(String),

    /// A conversion could not proceed or failed.
    #[error("{0}")]
    Conversion(String),

    #[error("invalid data: {0}")]
    InvalidData(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn format(msg: impl Into<String>) -> Self {
        Self::Format(msg.into())
    }

    pub fn conversion(msg: impl Into<String>) -> Self {
        Self::Conversion(msg.into())
    }

    pub fn invalid_data(msg: impl Into<String>) -> Self {
        Self::InvalidData(msg.into())
    }
}

/// Cooperative cancellation token shared between the UI/CLI and worker tasks.
///
/// The original C# code threaded a `CancellationToken` through every async call; this is the same
/// idea in a fraction of the plumbing, and it works from blocking threads (ffmpeg waits, file
/// copies) as well as async tasks.
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Log/progress sink. Cheap to clone and safe to call from any thread.
#[derive(Clone, Default)]
pub struct Reporter {
    log: Option<std::sync::Arc<dyn Fn(&str) + Send + Sync>>,
    progress: Option<std::sync::Arc<dyn Fn(f64) + Send + Sync>>,
}

impl Reporter {
    pub fn new(
        log: impl Fn(&str) + Send + Sync + 'static,
        progress: impl Fn(f64) + Send + Sync + 'static,
    ) -> Self {
        Self {
            log: Some(std::sync::Arc::new(log)),
            progress: Some(std::sync::Arc::new(progress)),
        }
    }

    pub fn with_log(log: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            log: Some(std::sync::Arc::new(log)),
            progress: None,
        }
    }

    pub fn log(&self, message: impl AsRef<str>) {
        if let Some(f) = &self.log {
            f(message.as_ref());
        }
    }

    pub fn progress(&self, value: f64) {
        if let Some(f) = &self.progress {
            f(value);
        }
    }
}

/// Removes a directory tree on drop, best-effort. Used for the scratch directory so the fallback
/// location can never leak (the C# version reassigned the variable and lost track of the original
/// directory in the process).
pub struct TempDir {
    path: PathBuf,
    fallback: Option<PathBuf>,
    keep: bool,
    parent_staging: Option<PathBuf>,
}

impl TempDir {
    /// Creates a scratch directory beside the output first, falling back to the system temp dir.
    pub fn create(output_dir: &std::path::Path, keep: bool) -> Result<Self> {
        let id = unique_id();
        let staging = output_dir.join(".vividcar-tmp");
        let beside = staging.join(&id);
        if std::fs::create_dir_all(&beside).is_ok() {
            return Ok(Self {
                path: beside,
                fallback: None,
                keep,
                parent_staging: Some(staging),
            });
        }

        let sys = std::env::temp_dir().join("vividcar").join(&id);
        std::fs::create_dir_all(&sys)?;
        Ok(Self {
            path: sys,
            fallback: None,
            keep,
            parent_staging: None,
        })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Moves work to a directory outside the output tree when ffmpeg is refused write access there.
    /// The new directory is tracked and removed by the same guard.
    pub fn switch_to_fallback(&mut self) -> Result<&std::path::Path> {
        if self.fallback.is_none() {
            let name = self
                .path
                .file_name()
                .map(|s| s.to_os_string())
                .unwrap_or_else(|| "work".into());
            let path = std::env::temp_dir().join("vividcar").join(name);
            std::fs::create_dir_all(&path)?;
            self.fallback = Some(path);
        }
        Ok(self.fallback.as_ref().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let _ = std::fs::remove_dir_all(&self.path);
        if let Some(fallback) = &self.fallback {
            let _ = std::fs::remove_dir_all(fallback);
        }
        if let Some(staging) = &self.parent_staging {
            // Only succeeds when empty, which is exactly when it should go away.
            let _ = std::fs::remove_dir(staging);
        }
    }
}

/// Process-unique identifier for scratch directories and cache keys (no rand dependency).
pub fn unique_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}-{:x}", nanos as u64, (nanos >> 64) as u64, n)
}

/// Tracks output paths claimed during this process so two sources with the same base name never
/// write into the same file. The same source converting twice reuses its own path.
#[derive(Default)]
pub struct OutputClaims {
    map: std::collections::HashMap<PathBuf, PathBuf>,
}

impl OutputClaims {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the output path for `source` and claims it.
    ///
    /// `preferred` is the natural path (output_dir/base.ext). When another *source* already claimed
    /// it, a numbered suffix " (2)", " (3)", ... is appended until a free name is found.
    pub fn claim(&mut self, source: &std::path::Path, preferred: PathBuf) -> PathBuf {
        if let Some(owner) = self.map.get(&preferred) {
            if owner == source {
                return preferred;
            }
        } else {
            self.map.insert(preferred.clone(), source.to_path_buf());
            return preferred;
        }

        let parent = preferred.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let stem = preferred
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = preferred
            .extension()
            .map(|s| format!(".{}", s.to_string_lossy()))
            .unwrap_or_default();

        for n in 2..10_000u32 {
            let candidate = parent.join(format!("{stem} ({n}){ext}"));
            match self.map.get(&candidate) {
                Some(owner) if owner == source => return candidate,
                Some(_) => continue,
                None => {
                    self.map.insert(candidate.clone(), source.to_path_buf());
                    return candidate;
                }
            }
        }

        // Absurd number of collisions: fall back to a unique name rather than overwriting.
        let candidate = parent.join(format!("{stem} ({}){ext}", unique_id()));
        self.map.insert(candidate.clone(), source.to_path_buf());
        candidate
    }

    /// Releases a claim (used when a planned path is abandoned before anything was written).
    pub fn release(&mut self, path: &std::path::Path) {
        self.map.remove(path);
    }
}
