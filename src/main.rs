//! hacker-news-abridged — summarize the previous day's top Hacker News
//! stories into a daily digest.
//!
//! Pipeline: scrape `news.ycombinator.com/front?day=YYYY-MM-DD` (paginated),
//! sort by points desc, take the top `--limit`, fetch each linked article,
//! extract main text, run a 1-2 paragraph summarizer, and write the result
//! to `.cache/<date>.json` (canonical) + `<out_dir>/<date>.{json,md}`.
//!
//! Secrets are read only from `std::env`; wrap invocations with
//! `sops exec-env .env.sops -- hna ...` so `OPENROUTER_API_KEY` is in scope.

// Several clippy lints tripped here are stylistic and add no robustness; we
// silence them at the crate root to keep `-D warnings` clean and signal-worthy.
#![allow(
    clippy::single_match,
    clippy::explicit_auto_deref,
    clippy::unnecessary_sort_by,
    clippy::doc_lazy_continuation
)]

mod cache;
mod config;
mod extract;
mod fetch;
mod model;
mod render;
mod source;
mod summarize;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use chrono::{Local, NaiveDate};
use clap::Parser;

use crate::config::Config;
use crate::fetch::HttpClient;
use crate::model::{DayDigest, DigestEntry, EntryStatus, Story};
use crate::source::{SourceCtx, StorySource};
use crate::summarize::Summarizer;

#[derive(Debug, Parser)]
#[command(
    name = "hna",
    version,
    about = "Daily digest of yesterday's top Hacker News stories",
    long_about = None,
)]
struct Cli {
    /// Day to summarize, as YYYY-MM-DD (local timezone). Defaults to yesterday.
    #[arg(long, value_parser = parse_date)]
    date: Option<NaiveDate>,

    /// How many top stories (by points) to summarize.
    #[arg(long, default_value_t = 10)]
    limit: usize,

    /// Max HN front pages to walk (each ~30 stories).
    #[arg(long)]
    max_pages: Option<usize>,

    /// Concurrent article+summarize workers.
    #[arg(long)]
    concurrency: Option<usize>,

    /// Output directory (Markdown + mirrored JSON go here).
    #[arg(long)]
    out_dir: Option<PathBuf>,

    /// Override the summarizer model id.
    #[arg(long)]
    model: Option<String>,

    /// Override the summarizer impl key (`openai` only for now).
    #[arg(long, default_value = "openai")]
    provider: String,

    /// Explicit config file path (otherwise: $XDG_CONFIG_HOME/… or ./config.toml).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Verbose logging. `-vv` for trace.
    #[arg(short, long, action = clap::ArgAction::Count)]
    verbose: u8,
}

fn parse_date(s: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .with_context(|| format!("parsing --date '{s}' (expected YYYY-MM-DD)"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.verbose);

    let config_path = config::resolve_config_path(cli.config.as_deref());
    if let Some(ref p) = config_path {
        tracing::debug!(path = %p.display(), "using config file");
    } else {
        tracing::debug!("no config file found; defaults + env apply");
    }
    let mut cfg = config::load(config_path.as_deref())?;
    apply_cli_overrides(&mut cfg, &cli);

    // Secrets from env only — operator shims via `sops exec-env .env.sops`.
    let api_key = config::require_api_key()?;
    cfg.summarizer.model = cli.model.clone().unwrap_or(cfg.summarizer.model);

    let day = cli.date.unwrap_or_else(yesterday_local);
    tracing::info!(%day, limit = cli.limit, model = %cfg.summarizer.model, "starting digest run");

    let cache = cache::Cache::new(cfg.cache_dir.clone(), Box::new(cache::DialoguerPrompt));
    match cache.check_or_prompt(day)? {
        false => {
            tracing::warn!(%day, "operator declined overwrite (or non-interactive); aborting");
            println!("Aborting: cache for {day} exists and was not confirmed for overwrite.");
            return Ok(());
        }
        true => {}
    }

    let http = Arc::new(HttpClient::new(cfg.concurrency)?);
    let source = source::hn_front::HackerNewsFront::new(cfg.source.hn.base_url.clone());

    // 1. Collect stories (sorted by points desc).
    let src_ctx = SourceCtx {
        http: &*http,
        max_pages: cfg.max_pages,
    };
    let mut stories = source
        .stories_for(day, &src_ctx)
        .await
        .with_context(|| format!("scraping HN for {day}"))?;
    stories.sort_by(|a, b| b.points.cmp(&a.points));
    let top: Vec<Story> = stories.into_iter().take(cli.limit).collect();
    tracing::info!(collected = top.len(), "top stories selected");

    // 2. For each story: optionally fetch article text, extract, summarize.
    let summarizer = build_summarizer(&cfg, &api_key, &cli.provider)?;
    let entries = process_stories(top, &*http, summarizer.as_ref(), &cfg).await;

    let digest = DayDigest {
        date: day,
        source: source.name().to_string(),
        entries,
    };

    // 3. Persist (cache first as canonical, then mirror JSON + Markdown).
    let cache_path = cache.save(&digest)?;
    tracing::info!(cache = %cache_path.display(), "wrote cache");
    render::write_json(&digest, &cfg.out_dir)
        .with_context(|| format!("writing JSON to {}", cfg.out_dir.display()))?;
    let md = render::render_markdown(&digest);
    let md_path = cfg.out_dir.join(format!("{}.md", day.format("%Y-%m-%d")));
    std::fs::create_dir_all(&cfg.out_dir)
        .with_context(|| format!("creating out_dir {}", cfg.out_dir.display()))?;
    std::fs::write(&md_path, md).with_context(|| format!("writing {}", md_path.display()))?;
    tracing::info!(md = %md_path.display(), "wrote markdown");

    println!("Wrote digest for {day}: {} entries", digest.entries.len());
    println!("  cache: {}", cache_path.display());
    println!("  markdown: {}", md_path.display());
    Ok(())
}

fn yesterday_local() -> NaiveDate {
    Local::now().date_naive() - chrono::Duration::days(1)
}

fn apply_cli_overrides(cfg: &mut Config, cli: &Cli) {
    if let Some(c) = cli.concurrency {
        cfg.concurrency = c;
    }
    if let Some(m) = cli.max_pages {
        cfg.max_pages = m;
    }
    if let Some(o) = &cli.out_dir {
        cfg.out_dir = o.clone();
    }
}

fn build_summarizer(cfg: &Config, api_key: &str, provider: &str) -> Result<Box<dyn Summarizer>> {
    match provider {
        "openai" => Ok(Box::new(summarize::openai::OpenAiCompatible::new(
            cfg.summarizer.base_url.clone(),
            cfg.summarizer.model.clone(),
            api_key.to_string(),
            cfg.summarizer.max_tokens,
            cfg.summarizer.temperature,
        ))),
        other => Err(anyhow!(
            "unknown summarizer provider '{other}' (only 'openai' is implemented)"
        )),
    }
}

/// Concurrently fetch → extract → summarize each story; surface failures as
/// [`DigestEntry`] records rather than aborting (the operator still gets a
/// full digest with note-bearing entries for bad articles).
async fn process_stories(
    stories: Vec<Story>,
    http: &HttpClient,
    summarizer: &dyn Summarizer,
    cfg: &Config,
) -> Vec<DigestEntry> {
    use futures::stream::{self, StreamExt};

    let max_chars = cfg.summarizer.max_input_chars;

    let results: Vec<(usize, DigestEntry)> = stream::iter(stories.into_iter().enumerate())
        .map(|(rank, story)| async move {
            let entry = process_one(story, http, summarizer, max_chars).await;
            (rank, entry)
        })
        .buffer_unordered(cfg.concurrency.max(1))
        .collect()
        .await;

    let mut sorted = results;
    sorted.sort_by_key(|(rank, _)| *rank);
    sorted.into_iter().map(|(_, e)| e).collect()
}

async fn process_one(
    story: Story,
    http: &HttpClient,
    summarizer: &dyn Summarizer,
    max_chars: usize,
) -> DigestEntry {
    let url = match story.url.as_ref() {
        Some(u) => u,
        None => return DigestEntry::failed(story, EntryStatus::NoExternalLink, vec![]),
    };
    tracing::info!(title = %story.title, %url, "processing");
    let bytes = match http.get_bytes(url.as_str()).await {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::warn!(title = %story.title, %url, "fetch failed");
            return DigestEntry::failed(story, EntryStatus::FetchFailed, vec![msg]);
        }
    };
    tracing::info!(bytes = bytes.len(), title = %story.title, "fetched article");
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let extracted = match extract::extract(&html, max_chars) {
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::warn!(title = %story.title, "extraction failed");
            return DigestEntry::failed(story, EntryStatus::ExtractFailed, vec![msg]);
        }
        Ok(e) => e,
    };
    tracing::info!(chars = extracted.text.chars().count(), title = %story.title, "extracted text");
    match summarizer.summarize(&extracted.text).await {
        Ok(s) => {
            tracing::info!(title = %story.title, "summarized");
            DigestEntry::ok(story, s)
        }
        Err(e) => {
            let msg = format!("{e:#}");
            tracing::warn!(title = %story.title, "summarize failed");
            DigestEntry::failed(story, EntryStatus::SummarizeFailed, vec![msg])
        }
    }
}

fn init_tracing(verbose: u8) {
    let filter = match verbose {
        0 => "hna=info,warn",
        1 => "hna=debug,info",
        _ => "hna=trace,debug",
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yesterday_is_recent_date() {
        let now = Local::now().naive_local().date();
        let y = yesterday_local();
        let diff = (now - y).num_days();
        assert!(
            diff == 1,
            "yesterday_local should be 1 day before now, got {diff}"
        );
    }

    #[test]
    fn parse_date_rejects_garbage() {
        assert!(
            parse_date("2026/07/29").is_err(),
            "wrong separator rejected"
        );
        assert!(
            parse_date("2026-13-01").is_err(),
            "impossible month rejected"
        );
        let d = parse_date("2026-07-29").unwrap();
        assert_eq!(d, NaiveDate::from_ymd_opt(2026, 7, 29).unwrap());
    }
}
