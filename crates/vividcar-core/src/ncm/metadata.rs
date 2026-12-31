//! The JSON metadata block embedded in every `.ncm` container.
//!
//! The schema is not documented and varies by product line (standard, lossless, immersive). The
//! raw JSON is kept and typed accessors read through it defensively; a malformed block never sinks
//! a conversion because the audio is still valid.

use serde_json::Value;

#[derive(Clone, Debug)]
pub struct NcmMetadata {
    raw_json: String,
    root: Option<Value>,
}

const ARTIST_NAME_FALLBACKS: [&str; 3] = ["artistName", "artists", "singer"];

impl NcmMetadata {
    pub fn parse(raw_json: &str) -> Self {
        let root = serde_json::from_str::<Value>(raw_json).ok().filter(|v| v.is_object());
        Self {
            raw_json: raw_json.to_owned(),
            root,
        }
    }

    /// The verbatim UTF-8 JSON text, with the `music:` prefix already removed.
    pub fn raw_json(&self) -> &str {
        &self.raw_json
    }

    /// Parsed root value, or `None` when the payload was not a JSON object.
    pub fn root(&self) -> Option<&Value> {
        self.root.as_ref()
    }

    fn field(&self, name: &str) -> Option<&Value> {
        self.root.as_ref()?.get(name)
    }

    fn get_string(&self, name: &str) -> Option<String> {
        match self.field(name)? {
            Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    fn get_i64(&self, name: &str) -> Option<i64> {
        match self.field(name)? {
            Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    }

    fn get_f64(&self, name: &str) -> Option<f64> {
        match self.field(name)? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn music_id(&self) -> Option<i64> {
        self.get_i64("musicId")
    }

    pub fn music_name(&self) -> Option<String> {
        self.get_string("musicName")
    }

    pub fn album(&self) -> Option<String> {
        self.get_string("album")
    }

    pub fn album_id(&self) -> Option<i64> {
        self.get_i64("albumId")
    }

    /// Cover art URL carried inside the container itself, when present.
    pub fn album_pic_url(&self) -> Option<String> {
        self.get_string("albumPic")
    }

    /// Declared container/codec label, e.g. "mp3", "flac", "eac3".
    pub fn format(&self) -> Option<String> {
        self.get_string("format")
    }

    pub fn bitrate(&self) -> Option<i64> {
        self.get_i64("bitrate")
    }

    pub fn sample_rate(&self) -> Option<i64> {
        self.get_i64("sr")
    }

    pub fn channels(&self) -> Option<i64> {
        self.get_i64("channels")
    }

    pub fn bits_per_sample(&self) -> Option<i64> {
        self.get_i64("bitsPerSample")
    }

    pub fn volume_delta(&self) -> Option<f64> {
        self.get_f64("volumeDelta")
    }

    /// Track duration in milliseconds, as declared by the container.
    pub fn duration_ms(&self) -> Option<i64> {
        self.get_i64("duration")
    }

    /// Performer names, flattened from the `[["name", id], ...]` shape.
    pub fn artists(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(Value::Array(items)) = self.field("artist") {
            for entry in items {
                let name = match entry {
                    Value::Array(pair) => pair.first().and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Value::Object(obj) => obj.get("name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned),
                    _ => None,
                };
                if let Some(n) = name {
                    names.push(n);
                }
            }
        }

        if names.is_empty() {
            for key in ARTIST_NAME_FALLBACKS {
                if let Some(fallback) = self.get_string(key) {
                    if !fallback.trim().is_empty() {
                        names.push(fallback.trim().to_owned());
                        break;
                    }
                }
            }
        }
        names
    }

    /// `"Artist A / Artist B"`, or `None` when nothing was recorded.
    pub fn artist_display(&self) -> Option<String> {
        let artists = self.artists();
        if artists.is_empty() {
            None
        } else {
            Some(artists.join(" / "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_standard_shape() {
        let json = r#"{"musicId":123,"musicName":"夜曲","artist":[["周杰伦",1],["方文山",2]],"album":"十一月的萧邦","albumPic":"http://x/y.jpg","format":"mp3","bitrate":320000,"duration":226000}"#;
        let m = NcmMetadata::parse(json);
        assert_eq!(m.music_id(), Some(123));
        assert_eq!(m.music_name().as_deref(), Some("夜曲"));
        assert_eq!(m.artist_display().as_deref(), Some("周杰伦 / 方文山"));
        assert_eq!(m.album().as_deref(), Some("十一月的萧邦"));
        assert_eq!(m.format().as_deref(), Some("mp3"));
        assert_eq!(m.duration_ms(), Some(226000));
    }

    #[test]
    fn tolerates_malformed_json_and_odd_types() {
        let m = NcmMetadata::parse("not json at all");
        assert_eq!(m.music_name(), None);
        assert!(m.artists().is_empty());

        let m = NcmMetadata::parse(r#"{"musicId":"42","musicName":7,"artists":"Solo","volumeDelta":"1.5"}"#);
        assert_eq!(m.music_id(), Some(42));
        assert_eq!(m.music_name().as_deref(), Some("7"));
        assert_eq!(m.artist_display().as_deref(), Some("Solo"));
        assert_eq!(m.volume_delta(), Some(1.5));
    }
}
