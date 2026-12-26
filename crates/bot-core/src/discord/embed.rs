//! Pure formatting helpers for now-playing embeds and text output (unit-tested).

use serenity::all::{Colour, CreateEmbed};

use crate::queue::{LoopMode, TrackItem};

pub const ACCENT: u32 = 0x1DB954;

/// Formats seconds as `m:ss` or `h:mm:ss`.
pub fn format_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Text progress bar of `width` cells. Unknown durations render an empty bar.
pub fn progress_bar(position_secs: u64, duration_secs: Option<u64>, width: usize) -> String {
    let width = width.max(1);
    let filled = match duration_secs {
        Some(d) if d > 0 => {
            let ratio = (position_secs.min(d) as f64) / (d as f64);
            ((ratio * width as f64).round() as usize).min(width)
        }
        _ => 0,
    };
    // The cursor always occupies a cell, even at 100 %.
    let cursor = filled.min(width - 1);
    let mut bar = String::with_capacity(width * 3);
    for i in 0..width {
        bar.push(if i == cursor {
            '●'
        } else if i < filled {
            '━'
        } else {
            '─'
        });
    }
    bar
}

/// `1:23 ━━━●──── 4:56` line.
pub fn progress_line(position_secs: u64, duration_secs: Option<u64>) -> String {
    let total = duration_secs.map(format_duration).unwrap_or_else(|| "live".into());
    format!(
        "{} {} {}",
        format_duration(position_secs),
        progress_bar(position_secs, duration_secs, 16),
        total
    )
}

pub fn loop_label(mode: LoopMode) -> &'static str {
    match mode {
        LoopMode::Off => "off",
        LoopMode::Track => "🔂 track",
        LoopMode::Queue => "🔁 queue",
    }
}

pub fn now_playing_embed(
    item: &TrackItem,
    position_secs: u64,
    paused: bool,
    volume_pct: u8,
    loop_mode: LoopMode,
) -> CreateEmbed {
    let mut embed = CreateEmbed::new()
        .title(if paused { "⏸ Paused" } else { "▶ Now playing" })
        .description(format!("**[{}]({})**", escape_md(&item.title), item.url))
        .colour(Colour::new(ACCENT))
        .field("Progress", progress_line(position_secs, item.duration_secs), false)
        .field("Volume", format!("{volume_pct}%"), true)
        .field("Loop", loop_label(loop_mode), true);
    if let Some(ch) = item.channel.as_deref() {
        embed = embed.field("Channel", escape_md(ch), true);
    }
    if let Some(thumb) = item.thumbnail.as_deref().filter(|t| t.starts_with("https://")) {
        embed = embed.thumbnail(thumb);
    }
    if let Some(who) = item.requested_by.as_deref() {
        embed = embed.footer(serenity::all::CreateEmbedFooter::new(format!("Requested by {who}")));
    }
    embed
}

/// Escapes Discord markdown characters in user/video text.
pub fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '_' | '~' | '`' | '|' | '[' | ']' | '(' | ')' | '>' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Numbered queue listing, truncated to Discord's message size.
pub fn queue_text(current: Option<&TrackItem>, upcoming: &[TrackItem], loop_mode: LoopMode) -> String {
    let mut s = String::new();
    match current {
        Some(c) => s.push_str(&format!("**Now:** {}\n", escape_md(&c.title))),
        None => s.push_str("**Now:** nothing\n"),
    }
    s.push_str(&format!("Loop: {}\n", loop_label(loop_mode)));
    if upcoming.is_empty() {
        s.push_str("_Queue is empty._");
        return s;
    }
    const MAX_LINES: usize = 15;
    for (i, item) in upcoming.iter().take(MAX_LINES).enumerate() {
        let dur = item
            .duration_secs
            .map(|d| format!(" ({})", format_duration(d)))
            .unwrap_or_default();
        s.push_str(&format!("{}. {}{}\n", i + 1, escape_md(&item.title), dur));
    }
    if upcoming.len() > MAX_LINES {
        s.push_str(&format!("…and {} more", upcoming.len() - MAX_LINES));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(3725), "1:02:05");
    }

    #[test]
    fn progress_bar_bounds() {
        assert_eq!(progress_bar(0, Some(100), 4), "●───");
        assert_eq!(progress_bar(100, Some(100), 4), "━━━●");
        assert_eq!(progress_bar(500, Some(100), 4), "━━━●");
        assert_eq!(progress_bar(10, None, 4), "●───");
        assert_eq!(progress_bar(10, Some(0), 3), "●──");
    }

    #[test]
    fn escapes_markdown() {
        assert_eq!(escape_md("a*b_c[d]"), "a\\*b\\_c\\[d\\]");
    }

    #[test]
    fn queue_text_truncates() {
        let items: Vec<TrackItem> = (0..20).map(|i| TrackItem::new(format!("t{i}"), "https://x")).collect();
        let text = queue_text(None, &items, LoopMode::Off);
        assert!(text.contains("15. t14"));
        assert!(text.contains("…and 5 more"));
        assert!(queue_text(None, &[], LoopMode::Off).contains("empty"));
    }
}
