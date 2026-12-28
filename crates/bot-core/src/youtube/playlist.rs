//! Parsing of `yt-dlp --flat-playlist --dump-json` output (one JSON object per line).

use serde::Deserialize;

use crate::queue::TrackItem;

#[derive(Debug, Deserialize)]
struct FlatEntry {
    id: Option<String>,
    title: Option<String>,
    url: Option<String>,
    webpage_url: Option<String>,
    duration: Option<f64>,
    uploader: Option<String>,
    channel: Option<String>,
    thumbnails: Option<Vec<Thumb>>,
    thumbnail: Option<String>,
    availability: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Thumb {
    url: Option<String>,
}

/// Result of parsing a block of playlist output.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ParsedPlaylist {
    pub items: Vec<TrackItem>,
    /// Lines that were not valid JSON or had no usable video id.
    pub skipped: usize,
}

/// Parses one flat-playlist JSON line. Returns `None` for unusable entries
/// (private/deleted videos, malformed lines).
pub fn parse_flat_line(line: &str) -> Option<TrackItem> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let entry: FlatEntry = serde_json::from_str(line).ok()?;
    if matches!(
        entry.availability.as_deref(),
        Some("private" | "needs_auth" | "subscriber_only")
    ) {
        return None;
    }
    let title = entry.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    // Deleted/private videos show up with placeholder titles.
    let title = match title {
        Some(t) if t == "[Private video]" || t == "[Deleted video]" => return None,
        Some(t) => t.to_string(),
        None => return None,
    };
    let url = watch_url(&entry)?;
    let thumbnail = entry
        .thumbnail
        .or_else(|| entry.thumbnails.and_then(|ts| ts.into_iter().rev().find_map(|t| t.url)));
    Some(TrackItem {
        id: TrackItem::new(&title, &url).id,
        title,
        url,
        duration_secs: entry.duration.filter(|d| d.is_finite() && *d >= 0.0).map(|d| d as u64),
        thumbnail,
        channel: entry.channel.or(entry.uploader),
        requested_by: None,
        metadata_pending: false,
        download_progress: None,
        queued_at: std::time::Instant::now(),
    })
}

fn watch_url(entry: &FlatEntry) -> Option<String> {
    if let Some(w) = entry.webpage_url.as_deref().filter(|u| u.starts_with("https://")) {
        return Some(w.to_string());
    }
    if let Some(u) = entry.url.as_deref().filter(|u| u.starts_with("https://")) {
        return Some(u.to_string());
    }
    let id = entry.id.as_deref()?.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    Some(format!("https://www.youtube.com/watch?v={id}"))
}

/// Parses a complete block of output.
pub fn parse_flat_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> ParsedPlaylist {
    let mut out = ParsedPlaylist::default();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        match parse_flat_line(line) {
            Some(item) => out.items.push(item),
            None => out.skipped += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"_type": "url", "id": "dQw4w9WgXcQ", "url": "dQw4w9WgXcQ", "ie_key": "Youtube", "title": "Never Gonna Give You Up", "duration": 213.0, "channel": "Rick Astley", "thumbnails": [{"url": "https://i.ytimg.com/a.jpg"}, {"url": "https://i.ytimg.com/b.jpg"}]}"#;

    #[test]
    fn parses_flat_entry_into_track() {
        let item = parse_flat_line(SAMPLE).expect("valid entry");
        assert_eq!(item.title, "Never Gonna Give You Up");
        assert_eq!(item.url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(item.duration_secs, Some(213));
        assert_eq!(item.channel.as_deref(), Some("Rick Astley"));
        assert_eq!(item.thumbnail.as_deref(), Some("https://i.ytimg.com/b.jpg"));
    }

    #[test]
    fn prefers_webpage_url_and_uploader_fallback() {
        let line = r#"{"id":"abc_DEF-1","title":"x","webpage_url":"https://www.youtube.com/watch?v=abc_DEF-1","uploader":"Up"}"#;
        let item = parse_flat_line(line).unwrap();
        assert_eq!(item.url, "https://www.youtube.com/watch?v=abc_DEF-1");
        assert_eq!(item.channel.as_deref(), Some("Up"));
        assert_eq!(item.duration_secs, None);
    }

    #[test]
    fn skips_private_deleted_and_garbage() {
        assert!(parse_flat_line(r#"{"id":"aaaaaaaaaaa","title":"[Private video]"}"#).is_none());
        assert!(parse_flat_line(r#"{"id":"aaaaaaaaaaa","title":"[Deleted video]"}"#).is_none());
        assert!(parse_flat_line(r#"{"id":"aaaaaaaaaaa","title":"x","availability":"private"}"#).is_none());
        assert!(parse_flat_line("not json").is_none());
        assert!(parse_flat_line("   ").is_none());
        // Id with characters that could inject into a URL is rejected.
        assert!(parse_flat_line(r#"{"id":"a&b","title":"x"}"#).is_none());
    }

    #[test]
    fn handles_large_playlists_and_counts_skips() {
        let mut lines: Vec<String> = (0..150)
            .map(|i| format!(r#"{{"id":"vid{i:08}","title":"Song {i}","duration":60}}"#))
            .collect();
        lines.insert(10, "garbage".into());
        lines.push(String::new());
        let parsed = parse_flat_lines(lines.iter().map(String::as_str));
        assert_eq!(parsed.items.len(), 150);
        assert_eq!(parsed.skipped, 1);
        assert_eq!(parsed.items[149].title, "Song 149");
    }

    #[test]
    fn negative_or_nan_durations_are_dropped() {
        let item = parse_flat_line(r#"{"id":"aaaaaaaaaaa","title":"x","duration":-5}"#).unwrap();
        assert_eq!(item.duration_secs, None);
    }
}
