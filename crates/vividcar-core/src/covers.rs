//! Cover art lookup: container-embedded art first (free, authoritative), then NetEase's own
//! record, then general databases (iTunes, Deezer, Cover Art Archive) as fallbacks.
//!
//! Downloads are capped in size and validated as real images so an error page or a misbehaving
//! CDN cannot be embedded as artwork (or exhaust memory).

use crate::audio::image::{detect_image, ImageFormat};
use crate::error::Reporter;
use crate::ncm::NcmMetadata;
use crate::tagging::CoverArt;
use futures_util::StreamExt;
use serde_json::Value;

/// Upper bound for a downloaded cover. Real covers are a few hundred KB; 16 MB is generous.
const MAX_COVER_BYTES: usize = 16 << 20;
const MAX_JSON_BYTES: usize = 4 << 20;

#[derive(Clone, Debug, Default)]
pub struct CoverQuery {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub music_id: Option<i64>,
    pub netease_cover_url: Option<String>,
}

impl CoverQuery {
    pub fn from_metadata(metadata: &NcmMetadata) -> Self {
        Self {
            title: metadata.music_name(),
            artist: metadata.artist_display(),
            album: metadata.album(),
            music_id: metadata.music_id(),
            netease_cover_url: metadata.album_pic_url(),
        }
    }

    /// Longest useful search string for databases that take free text.
    pub fn search_text(&self) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(t) = self.title.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(t.trim());
        }
        if let Some(a) = self.artist.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(a.trim());
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("VividCar/1.0 (+https://github.com/vividcar)")
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .expect("building the HTTP client")
}

/// Tries the online sources in priority order. Returns `None` when every source fails.
pub async fn fetch_online_cover(client: &reqwest::Client, query: &CoverQuery, reporter: &Reporter) -> Option<CoverArt> {
    let sources: [(&str, fn(&reqwest::Client, &CoverQuery) -> futures_util::future::BoxFuture<'static, Option<CoverArt>>); 4] = [
        ("netease", |c, q| {
            let c = c.clone();
            let q = q.clone();
            Box::pin(async move { netease_cover(&c, &q).await })
        }),
        ("itunes", |c, q| {
            let c = c.clone();
            let q = q.clone();
            Box::pin(async move { itunes_cover(&c, &q).await })
        }),
        ("deezer", |c, q| {
            let c = c.clone();
            let q = q.clone();
            Box::pin(async move { deezer_cover(&c, &q).await })
        }),
        ("coverartarchive", |c, q| {
            let c = c.clone();
            let q = q.clone();
            Box::pin(async move { cover_art_archive(&c, &q).await })
        }),
    ];

    for (name, source) in sources {
        let cover = source(client, query).await;
        match cover {
            Some(c) => {
                reporter.log(format!("cover     : {name} supplied {} bytes ({:?})", c.len(), c.format));
                return Some(c);
            }
            None => reporter.log(format!("cover     : {name} found nothing")),
        }
    }
    reporter.log("cover     : no artwork found in any source");
    None
}

fn netease_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(v) = reqwest::header::HeaderValue::from_str("https://music.163.com/") {
        headers.insert(reqwest::header::REFERER, v);
    }
    headers
}

fn netease_get(client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
    client.get(url).headers(netease_headers())
}

/// Downloads an image and validates that it really is one.
async fn download_cover(client: &reqwest::Client, url: &str, source: &str, netease: bool) -> Option<CoverArt> {
    let request = if netease { netease_get(client, url) } else { client.get(url) };
    let response = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            log_quiet(format!("cover[{source}]: request failed ({e})"));
            return None;
        }
    };
    if !response.status().is_success() {
        log_quiet(format!("cover[{source}]: HTTP {} for {url}", response.status().as_u16()));
        return None;
    }
    if let Some(len) = response.content_length() {
        if len as usize > MAX_COVER_BYTES {
            log_quiet(format!("cover[{source}]: response too large ({len} bytes)"));
            return None;
        }
    }

    let mut bytes: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return None;
        };
        if bytes.len() + chunk.len() > MAX_COVER_BYTES {
            log_quiet(format!("cover[{source}]: response exceeded {MAX_COVER_BYTES} bytes"));
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }

    // Guard against error pages and truncated responses being embedded as "artwork".
    if bytes.len() < 512 {
        log_quiet(format!("cover[{source}]: response too small ({} bytes)", bytes.len()));
        return None;
    }
    let format = detect_image(&bytes);
    if format == ImageFormat::Unknown {
        log_quiet(format!("cover[{source}]: response is not a recognised image"));
        return None;
    }
    Some(CoverArt::new(bytes, format, source))
}

fn log_quiet(_message: String) {
    // The fetcher's log callback is only wired into the pipeline's reporter in the online path;
    // individual source failures are non-fatal and intentionally silent here (the caller logs the
    // summary per source).
}

async fn get_json(_client: &reqwest::Client, request: reqwest::RequestBuilder, source: &str) -> Option<Value> {
    let response = match request.send().await {
        Ok(r) => r,
        Err(_) => {
            log_quiet(format!("cover[{source}]: request failed"));
            return None;
        }
    };
    if !response.status().is_success() {
        log_quiet(format!("cover[{source}]: HTTP {}", response.status().as_u16()));
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.len() > MAX_JSON_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

/// Appends the CDN's sizing parameter so a thumbnail URL yields a usable cover.
fn with_size(url: &str) -> String {
    let bare = url.split('?').next().unwrap_or(url);
    format!("{bare}?param=1024y1024")
}

async fn netease_artwork_url(client: &reqwest::Client, song_id: i64) -> Option<String> {
    let url = format!("https://music.163.com/api/song/detail/?id={song_id}&ids=%5B{song_id}%5D");
    let doc = get_json(client, netease_get(client, &url), "netease").await?;
    let pic = doc.pointer("/songs/0/album/picUrl").and_then(|v| v.as_str())?;
    (!pic.is_empty()).then(|| pic.to_owned())
}

async fn netease_cover(client: &reqwest::Client, query: &CoverQuery) -> Option<CoverArt> {
    // 1. The container's own metadata already named the artwork.
    if let Some(url) = query.netease_cover_url.as_deref().filter(|u| !u.trim().is_empty()) {
        if let Some(cover) = download_cover(client, &with_size(url), "netease", true).await {
            return Some(cover);
        }
    }

    // 2. Look the song up by id to obtain the canonical, current artwork URL.
    if let Some(id) = query.music_id {
        if let Some(url) = netease_artwork_url(client, id).await {
            if let Some(cover) = download_cover(client, &with_size(&url), "netease", true).await {
                return Some(cover);
            }
        }
    }

    // 3. Fall back to a text search, which also covers containers with no identifiers.
    if let Some(term) = query.search_text() {
        let request = netease_get(client, "https://music.163.com/api/search/get/web").query(&[
            ("s", term.as_str()),
            ("type", "1"),
            ("offset", "0"),
            ("total", "true"),
            ("limit", "5"),
        ]);
        if let Some(doc) = get_json(client, request, "netease").await {
            if let Some(id) = doc.pointer("/result/songs/0/id").and_then(|v| v.as_i64()) {
                if let Some(url) = netease_artwork_url(client, id).await {
                    if let Some(cover) = download_cover(client, &with_size(&url), "netease", true).await {
                        return Some(cover);
                    }
                }
            }
        }
    }
    None
}

async fn itunes_cover(client: &reqwest::Client, query: &CoverQuery) -> Option<CoverArt> {
    let term = query.search_text()?;
    let request = client.get("https://itunes.apple.com/search").query(&[
        ("term", term.as_str()),
        ("entity", "song"),
        ("limit", "5"),
    ]);
    let doc = get_json(client, request, "itunes").await?;
    for result in doc.get("results")?.as_array()? {
        let Some(thumb) = result.get("artworkUrl100").and_then(|v| v.as_str()) else {
            continue;
        };
        if thumb.trim().is_empty() {
            continue;
        }
        // The CDN serves any size by rewriting the dimension segment.
        let full = thumb.replace("100x100bb", "1400x1400bb").replace("100x100", "1400x1400");
        if let Some(cover) = download_cover(client, &full, "itunes", false).await {
            return Some(cover);
        }
    }
    None
}

async fn deezer_cover(client: &reqwest::Client, query: &CoverQuery) -> Option<CoverArt> {
    let term = query.search_text()?;
    let request = client.get("https://api.deezer.com/search").query(&[("q", term.as_str()), ("limit", "5")]);
    let doc = get_json(client, request, "deezer").await?;
    for track in doc.get("data")?.as_array()? {
        let Some(album) = track.get("album") else {
            continue;
        };
        for property in ["cover_xl", "cover_big", "cover_medium"] {
            if let Some(url) = album.get(property).and_then(|v| v.as_str()).filter(|u| !u.is_empty()) {
                if let Some(cover) = download_cover(client, url, "deezer", false).await {
                    return Some(cover);
                }
            }
        }
    }
    None
}

async fn cover_art_archive(client: &reqwest::Client, query: &CoverQuery) -> Option<CoverArt> {
    let term = query.search_text()?;
    let request = client.get("https://musicbrainz.org/ws/2/release").query(&[
        ("query", term.as_str()),
        ("fmt", "json"),
        ("limit", "5"),
    ]);
    let doc = get_json(client, request, "coverartarchive").await?;
    for release in doc.get("releases")?.as_array()? {
        let Some(mbid) = release.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let url = format!("https://coverartarchive.org/release/{mbid}/front-1200");
        if let Some(cover) = download_cover(client, &url, "coverartarchive", false).await {
            return Some(cover);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_search_text_joins_title_and_artist() {
        let q = CoverQuery {
            title: Some("夜曲".into()),
            artist: Some("周杰伦".into()),
            ..Default::default()
        };
        assert_eq!(q.search_text().as_deref(), Some("夜曲 周杰伦"));
        assert_eq!(CoverQuery::default().search_text(), None);
    }

    #[test]
    fn with_size_replaces_existing_query() {
        assert_eq!(with_size("http://p1.music.126.net/a.jpg?param=100y100"), "http://p1.music.126.net/a.jpg?param=1024y1024");
        assert_eq!(with_size("http://p1.music.126.net/a.jpg"), "http://p1.music.126.net/a.jpg?param=1024y1024");
    }
}
