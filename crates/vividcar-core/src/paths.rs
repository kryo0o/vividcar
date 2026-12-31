//! Filesystem locations VividCar uses.
//!
//! The application is fully portable: it reads and writes only inside its own folder and the
//! directory you point it at. It keeps no configuration file of its own.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Folder the pipeline creates its scratch files in, relative to the output directory.
pub const WORKING_DIRECTORY_NAME: &str = ".vividcar-tmp";

/// Folder the running executable was loaded from.
pub fn application_directory() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    })
}

/// Where conversions go when the caller does not choose a directory.
pub fn default_output_directory() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        if let Some(music) = music_directory() {
            return music.join("VividCar");
        }
        application_directory().join("output")
    })
}

fn music_directory() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join("Music"))
    } else {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join("Music"))
    }
}
