pub mod detect;
pub mod flac;
pub mod image;
pub mod mp4;
pub mod samples;

pub use detect::{detect, AudioFormat, SNIFF_LENGTH};
pub use flac::{read_flac_info, FlacStreamInfo};
pub use image::{ImageFormat, ImageInfo};
pub use mp4::Mp4AudioTrack;
pub use samples::Mp4ExtractionResult;
