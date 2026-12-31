pub mod crypto;
pub mod decrypted;
pub mod file;
pub mod keystream;
pub mod metadata;
pub mod writer;

pub use decrypted::DecryptedReader;
pub use file::{NcmEmbeddedImage, NcmFile, NcmPayloadLayout};
pub use keystream::NcmKeystream;
pub use metadata::NcmMetadata;
pub use writer::NcmWriteOptions;

/// Namespace for container writing helpers, mirroring the original `NcmWriter` entry point.
pub struct NcmWriter;

impl NcmWriter {
    pub fn write_container<W: std::io::Write>(
        destination: &mut W,
        audio: &[u8],
        options: &NcmWriteOptions,
        audio_key: Option<&[u8]>,
    ) -> crate::error::Result<()> {
        writer::write_container(destination, audio, options, audio_key)
    }

    pub fn build_container(
        audio: &[u8],
        options: &NcmWriteOptions,
        audio_key: Option<&[u8]>,
    ) -> crate::error::Result<Vec<u8>> {
        writer::build_container(audio, options, audio_key)
    }

    pub fn write(
        path: impl AsRef<std::path::Path>,
        audio: &[u8],
        options: &NcmWriteOptions,
        audio_key: Option<&[u8]>,
    ) -> crate::error::Result<()> {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path.as_ref())?);
        writer::write_container(&mut file, audio, options, audio_key)?;
        std::io::Write::flush(&mut file)?;
        Ok(())
    }
}
