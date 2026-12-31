//! Tag values written into output files.

use crate::audio::ImageFormat;
use crate::ncm::NcmMetadata;

/// Cover art to be embedded into an output file.
#[derive(Clone, Debug)]
pub struct CoverArt {
    pub data: Vec<u8>,
    pub format: ImageFormat,
    /// Where the image came from, for reporting ("embedded", "netease", "itunes", ...).
    pub source: Option<String>,
    pub description: Option<String>,
}

impl CoverArt {
    pub fn new(data: Vec<u8>, format: ImageFormat, source: impl Into<String>) -> Self {
        Self {
            data,
            format,
            source: Some(source.into()),
            description: None,
        }
    }

    pub fn mime_type(&self) -> &'static str {
        self.format.mime_type()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// The tag values written into an output file.
#[derive(Clone, Debug, Default)]
pub struct TrackTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub comment: Option<String>,
    pub track_number: Option<u32>,
    pub track_total: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<i32>,
    pub cover: Option<CoverArt>,
    /// Full lyrics in LRC form, timestamps included.
    pub lyrics: Option<String>,
    /// Lyrics text with timestamps stripped, for players that only display plain text.
    pub plain_lyrics: Option<String>,
    /// NetEase song id, written as a comment so the source stays traceable.
    pub music_id: Option<i64>,
}

impl TrackTags {
    pub fn from_metadata(metadata: &NcmMetadata) -> Self {
        Self {
            title: metadata.music_name(),
            artist: metadata.artist_display(),
            album: metadata.album(),
            music_id: metadata.music_id(),
            ..Default::default()
        }
    }
}
