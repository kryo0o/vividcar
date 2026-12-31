//! VividCar core: NCM decryption, audio probing, tag writing, lyrics, covers and the conversion
//! pipeline — a Rust port of the .NET 8 `VividCar.Core` library with the defects found in review
//! fixed and the hot paths reworked.

pub mod audio;
pub mod covers;
pub mod error;
pub mod lyrics;
pub mod ncm;
pub mod paths;
pub mod pipeline;
pub mod tagging;
pub mod tools;
pub mod util;

pub use error::{CancelToken, Error, Reporter, Result};
pub use ncm::{NcmFile, NcmMetadata};
pub use pipeline::{ConversionOptions, ConversionPipeline, ConversionResult};
