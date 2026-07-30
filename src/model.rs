//! Domain types shared across the pipeline.
//!
//! A [`Story`] is a row scraped from a source (HN front day page today,
//! arbitrary RSS feed tomorrow). A [`DigestEntry`] is the per-story
//! record in a finished digest: the original story plus an outcome
//! ([`EntryStatus`]), any non-fatal errors, and (on success) the
//! generated summary.

use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;

/// One story from a [`crate::source::StorySource`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Story {
    /// Source-native id (HN item id, RSS guid, ...).
    pub id: String,
    /// Title as published. Markdown-rendered verbatim (with escaping).
    pub title: String,
    /// External article URL for summarization. `None` for self-posts
    /// (Ask HN, jobs, text posts) — handled as [`EntryStatus::NoExternalLink`].
    pub url: Option<Url>,
    /// Site/domain label (e.g. `github.com`, `nytimes.com`).
    pub site: String,
    /// Upvote / point count. Sorting key for "top stories".
    pub points: u32,
    /// Submitting user (no `@`).
    pub author: String,
    /// Count of comments on the source's discussion page.
    pub comments: u32,
}

/// Per-entry pipeline outcome.
///
/// The four failures are retained distinctly so the digest can surface
/// a useful note for each bad article instead of dropping it silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Ok,
    /// Story had no external URL to follow (Ask HN, self-post).
    NoExternalLink,
    /// Following the link failed (DNS / network / 5xx / timeout).
    FetchFailed,
    /// Link resolved but main text couldn't be extracted (paywall, JS-only).
    ExtractFailed,
    /// Extraction worked but the summarizer errored (auth / rate-limit / 5xx).
    SummarizeFailed,
}

impl EntryStatus {
    /// User-facing short label for the Markdown digest.
    pub fn note(self) -> &'static str {
        match self {
            EntryStatus::Ok => "ok",
            EntryStatus::NoExternalLink => "no external link; nothing to summarize",
            EntryStatus::FetchFailed => "article could not be fetched",
            EntryStatus::ExtractFailed => "article text could not be extracted",
            EntryStatus::SummarizeFailed => "summarization failed",
        }
    }

    #[allow(dead_code)]
    pub fn is_ok(self) -> bool {
        matches!(self, EntryStatus::Ok)
    }
}

impl fmt::Display for EntryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.note())
    }
}

/// A finished story record in a [`DayDigest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestEntry {
    pub story: Story,
    pub status: EntryStatus,
    /// Non-fatal error messages (one per failed stage). Empty on success.
    #[serde(default)]
    pub errors: Vec<String>,
    /// Generated summary, in Markdown paragraph form. `None` unless
    /// [`EntryStatus::Ok`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl DigestEntry {
    pub fn ok(story: Story, summary: String) -> Self {
        Self {
            story,
            status: EntryStatus::Ok,
            errors: Vec::new(),
            summary: Some(summary),
        }
    }

    pub fn failed(story: Story, status: EntryStatus, errors: Vec<String>) -> Self {
        debug_assert_ne!(status, EntryStatus::Ok, "called failed() with Ok status");
        Self {
            story,
            status,
            errors,
            summary: None,
        }
    }
}

/// The full per-day digest. Canonical cache payload + serialized JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayDigest {
    /// ISO date in the source's local timezone (per CLI choice).
    pub date: chrono::NaiveDate,
    /// Source name (e.g. `"hn_front"`).
    pub source: String,
    /// Top-N entries, in the order rendered (already sorted by points desc).
    pub entries: Vec<DigestEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_story() -> Story {
        Story {
            id: "42".into(),
            title: "Hello & world".into(),
            url: Some(Url::parse("https://example.com/a").unwrap()),
            site: "example.com".into(),
            points: 9001,
            author: "anon".into(),
            comments: 7,
        }
    }

    #[test]
    fn status_serializes_snake_case_roundtrip() {
        for s in [
            EntryStatus::Ok,
            EntryStatus::NoExternalLink,
            EntryStatus::FetchFailed,
            EntryStatus::ExtractFailed,
            EntryStatus::SummarizeFailed,
        ] {
            let v = serde_json::to_string(&s).unwrap();
            let back: EntryStatus = serde_json::from_str(&v).unwrap();
            assert_eq!(s, back, "roundtrip {s:?} -> {v}");
        }
        assert_eq!(
            serde_json::to_string(&EntryStatus::NoExternalLink).unwrap(),
            "\"no_external_link\""
        );
    }

    #[test]
    fn digest_json_roundtrip_preserves_all_fields() {
        let digest = DayDigest {
            date: chrono::NaiveDate::from_ymd_opt(2026, 7, 29).unwrap(),
            source: "hn_front".into(),
            entries: vec![
                DigestEntry::ok(
                    sample_story(),
                    "Two short paragraphs.\n\nSecond one here.".into(),
                ),
                DigestEntry::failed(sample_story(), EntryStatus::FetchFailed, vec!["404".into()]),
            ],
        };
        let json = serde_json::to_string_pretty(&digest).unwrap();
        let back: DayDigest = serde_json::from_str(&json).unwrap();
        assert_eq!(digest, back);
    }

    #[test]
    fn ok_entry_has_summary_failed_does_not() {
        let ok = DigestEntry::ok(sample_story(), "x".into());
        assert!(ok.status.is_ok());
        assert_eq!(ok.summary.as_deref(), Some("x"));
        let fail = DigestEntry::failed(sample_story(), EntryStatus::FetchFailed, vec!["e".into()]);
        assert!(fail.summary.is_none());
        assert!(!fail.status.is_ok());
    }

    #[test]
    fn skip_serializing_none_summary_when_absent() {
        let e = DigestEntry::failed(sample_story(), EntryStatus::NoExternalLink, vec![]);
        let v = serde_json::to_value(&e).unwrap();
        assert!(v.get("summary").is_none(), "summary should be skipped");
    }
}
