//! Renderers: JSON serialization (mirror to output dir for downstream use)
//! and Markdown for human consumption. JSON comes for free via `serde_json`
//! and is the cache format; Markdown is hand-built so we control escaping
//! and the entry framing.

use std::path::Path;

use anyhow::{Context, Result};
use chrono::NaiveDate;

use crate::model::{DayDigest, DigestEntry, EntryStatus};

/// Write the digest as pretty-printed JSON to `<dir>/<date>.json`.
pub fn write_json(digest: &DayDigest, out_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("creating out_dir {}", out_dir.display()))?;
    let path = out_dir.join(format!("{}.json", digest.date.format("%Y-%m-%d")));
    let pretty = serde_json::to_string_pretty(digest).context("rendering json")?;
    std::fs::write(&path, pretty).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

/// Render the digest as Markdown text (caller writes it to a file).
pub fn render_markdown(digest: &DayDigest) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Hacker News Abridged — {}\n\n", digest.date));
    out.push_str(&format!(
        "_Source: `{}` · {} entries_\n\n",
        digest.source,
        digest.entries.len()
    ));
    for (i, e) in digest.entries.iter().enumerate() {
        let rank = i + 1;
        push_entry(&mut out, rank, e, digest.date);
    }
    out
}

fn push_entry(out: &mut String, rank: usize, e: &DigestEntry, _day: NaiveDate) {
    let story = &e.story;
    let title = escape_markdown(&story.title);
    out.push_str(&format!("## {rank}. {title}\n\n"));
    let mut meta = String::new();
    meta.push_str(&format!("**{} points**", story.points));
    if !story.site.is_empty() {
        meta.push_str(&format!(
            " · [{}](https://news.ycombinator.com/from?site={})",
            story.site,
            urlencoding::minimal(&story.site)
        ));
    }
    meta.push_str(&format!(
        " · [discussion](https://news.ycombinator.com/item?id={})",
        story.id
    ));
    meta.push_str(&format!(" · {} comments", story.comments));
    if !story.author.is_empty() {
        meta.push_str(&format!(
            " · by [{}]({})",
            story.author,
            author_url(&story.id, &story.author)
        ));
    }
    out.push_str(&meta);
    out.push_str("\n\n");

    match e.status {
        EntryStatus::Ok => {
            if let Some(s) = &e.summary {
                out.push_str(s.trim());
                out.push_str("\n\n");
            }
        }
        other => {
            out.push_str(&format!("_[note: {}]_\n\n", other));
            for err in &e.errors {
                out.push_str(&format!("- _{err}_\n"));
            }
            if !e.errors.is_empty() {
                out.push('\n');
            }
        }
    }

    if let Some(url) = &story.url {
        out.push_str(&format!("[source]({})\n\n", url.as_str()));
    }
}

fn author_url(id: &str, author: &str) -> String {
    let _ = id;
    format!("https://news.ycombinator.com/user?id={author}")
}

/// Minimal percent-encoding for the `site` parameter in the `from?site=` URL.
/// Avoids pulling in the `percent-encoding` crate for one use site.
mod urlencoding {
    pub fn minimal(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for b in input.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
}

/// Escape characters with Markdown significance in a title.
/// We keep this conservative — only `[`, `]`, backtick, and `\` — because
/// over-escaping makes titles unreadable. Other punctuation in HN titles
/// rarely breaks CommonMark rendering.
fn escape_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '[' | ']' | '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EntryStatus, Story};
    use chrono::NaiveDate;
    use insta::assert_json_snapshot;
    use url::Url;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 7, 29).unwrap()
    }

    fn story(
        id: &str,
        title: &str,
        points: u32,
        comments: u32,
        author: &str,
        site: &str,
        url: Option<&str>,
    ) -> Story {
        Story {
            id: id.into(),
            title: title.into(),
            url: url.map(|u| Url::parse(u).unwrap()),
            site: site.into(),
            points,
            author: author.into(),
            comments,
        }
    }

    fn sample_digest() -> DayDigest {
        DayDigest {
            date: day(),
            source: "hn_front".into(),
            entries: vec![
                DigestEntry::ok(
                    story(
                        "42",
                        "Tea & biscuits [urvey]",
                        9001,
                        311,
                        "alice",
                        "example.com",
                        Some("https://example.com/post"),
                    ),
                    "First paragraph.\n\nSecond paragraph.".into(),
                ),
                DigestEntry::failed(
                    story("43", "Ask HN: how do I X?", 200, 5, "bob", "", None),
                    EntryStatus::NoExternalLink,
                    vec![],
                ),
                DigestEntry::failed(
                    story(
                        "44",
                        "Paywalled piece",
                        100,
                        8,
                        "carol",
                        "nytimes.com",
                        Some("https://nytimes.com/x"),
                    ),
                    EntryStatus::ExtractFailed,
                    vec!["no article text found".into()],
                ),
                DigestEntry::failed(
                    story(
                        "45",
                        "Good source",
                        50,
                        2,
                        "d",
                        "example.net",
                        Some("https://example.net/a"),
                    ),
                    EntryStatus::SummarizeFailed,
                    vec!["summarizer HTTP 401: bad key".into()],
                ),
            ],
        }
    }

    #[test]
    fn markdown_includes_all_entries_and_statuses() {
        let md = render_markdown(&sample_digest());
        insta::assert_snapshot!("digest_markdown", md);
    }

    #[test]
    fn json_roundtrip_via_render() {
        let d = sample_digest();
        let pretty = serde_json::to_string_pretty(&d).unwrap();
        assert_json_snapshot!(
            "digest_json",
            serde_json::from_str::<serde_json::Value>(&pretty).unwrap()
        );
        let back: DayDigest = serde_json::from_str(&pretty).unwrap();
        assert_eq!(d, back);
    }

    #[test]
    fn json_write_creates_file_under_out_dir() {
        let td = tempfile::tempdir().unwrap();
        let d = sample_digest();
        write_json(&d, td.path()).unwrap();
        let written = std::fs::read_to_string(td.path().join("2026-07-29.json")).unwrap();
        let parsed: DayDigest = serde_json::from_str(&written).unwrap();
        assert_eq!(parsed, d);
    }

    #[test]
    fn escape_handles_brackets_in_title() {
        let s = escape_markdown("A [prefix] and `code` \\back");
        assert_eq!(s, "A \\[prefix\\] and \\`code\\` \\\\back");
    }

    #[test]
    fn markdown_escapes_titles() {
        let d = DayDigest {
            date: day(),
            source: "hn_front".into(),
            entries: vec![DigestEntry::ok(
                story("1", "Hello [World]", 1, 0, "u", "", None),
                "neat.".into(),
            )],
        };
        let md = render_markdown(&d);
        assert!(md.contains("Hello \\[World\\]"), "title escaped: {md}");
    }
}
