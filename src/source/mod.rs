//! Pluggable source abstraction. v1 ships `HackerNewsFront`; the
//! `StorySource` trait leaves room for an RSS impl later without
//! touching orchestration.

use anyhow::Result;
use async_trait::async_trait;
use chrono::NaiveDate;

use crate::fetch::HttpClient;

/// Per-run context passed to a source so it can reuse the orchestrator's
/// HTTP client (retries, broker, UA, semaphore).
pub struct SourceCtx<'a> {
    pub http: &'a HttpClient,
    pub max_pages: usize,
}

#[async_trait]
pub trait StorySource: Send + Sync {
    /// Stable identifier written into `DayDigest.source`.
    fn name(&self) -> &'static str;

    /// Collect every candidate story for `day` (orchestration sorts by
    /// `points` desc and trims to `--limit`). Sources may return failures
    /// inline by emitting [`crate::model::Story`] records without external
    /// urls; fatal source errors propagate.
    async fn stories_for(
        &self,
        day: NaiveDate,
        ctx: &SourceCtx<'_>,
    ) -> Result<Vec<crate::model::Story>>;
}

pub mod hn_front;
