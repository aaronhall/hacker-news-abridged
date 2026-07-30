//! Pluggable summarizer. v1 ships [`OpenAiCompatible`] (works against
//! OpenRouter and any OpenAI-shaped endpoint; the OpenCode Go endpoint may
//! be wired in by editing `base_url`). The [`Summarizer`] trait leaves
//! room for a future Anthropic-shape impl without touching orchestration.

use anyhow::Result;
use async_trait::async_trait;

#[async_trait]
pub trait Summarizer: Send + Sync {
    /// Generate a 1-2 paragraph summary of `article_text`. Returning an
    /// `Err` marks the entry as [`crate::model::EntryStatus::SummarizeFailed`].
    async fn summarize(&self, article_text: &str) -> Result<String>;
}

pub mod openai;
