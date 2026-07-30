//! Hacker News "past day" front-page scraper.
//!
//! Endpoint: `https://news.ycombinator.com/front?day=YYYY-MM-DD[&p=N]`.
//! Each page is the same shape as the live front page: rows of `.athing`
//! + sibling `.subtext`. We collect every story (Ask HN text posts,
//! Show HN projects, external links, the lot) and let orchestration sort
//! by `points` desc and trim to `--limit`. Stories without an external URL
//! surfaced here become [`crate::model::EntryStatus::NoExternalLink`] entries.
//!
//! Parsing `parse(html, _) -> Vec<Story>` is a pure function so it can be
//! unit-tested against saved HTML fixtures with no network.

use anyhow::{Context, Result};
use chrono::NaiveDate;
use scraper::{ElementRef, Selector};
use url::Url;

use crate::model::Story;
use crate::source::{SourceCtx, StorySource};

// `HttpClient` is only referenced transitively via `SourceCtx`.

/// Source implementation for `https://news.ycombinator.com/front?day=…`.
#[derive(Debug, Clone)]
pub struct HackerNewsFront {
    pub base_url: String,
}

impl HackerNewsFront {
    pub fn new(base_url: String) -> Self {
        Self { base_url }
    }
}

#[async_trait::async_trait]
impl StorySource for HackerNewsFront {
    fn name(&self) -> &'static str {
        "hn_front"
    }

    async fn stories_for(&self, day: NaiveDate, ctx: &SourceCtx<'_>) -> Result<Vec<Story>> {
        let day_str = day.format("%Y-%m-%d").to_string();
        let mut all = Vec::new();
        let mut page = 1u32;
        while page as usize <= ctx.max_pages {
            let url = if page == 1 {
                format!("{base}?day={day}", base = self.base_url, day = day_str)
            } else {
                format!(
                    "{base}?day={day}&p={page}",
                    base = self.base_url,
                    day = day_str,
                    page = page
                )
            };
            tracing::info!(page = page, %url, "fetching HN day page");
            let body = match ctx.http.get_text(&url).await {
                Ok(b) => b,
                Err(e) => {
                    if page == 1 {
                        return Err(e.context("fetching first HN day page"));
                    }
                    tracing::warn!(page = page, error = %e, "later page fetch failed; stopping pagination");
                    break;
                }
            };
            let mut parsed = parse(&body).context("parsing HN day page")?;
            let more = parsed.more;
            all.append(&mut parsed.stories);
            tracing::info!(
                page,
                stories_on_page = parsed.stories.len(),
                total = all.len(),
                "scraped HN front page"
            );
            if !more {
                break;
            }
            page += 1;
        }
        tracing::info!(total = all.len(), "finished scraping HN");
        Ok(all)
    }
}

/// Parsed result of a single page: stories + whether a "More" link was found
/// (drives further pagination).
pub struct PagedStories {
    pub stories: Vec<Story>,
    pub more: bool,
}

/// Pure parser: given an HN front-day page, extract every story row.
///
/// Selectors (stable across HN's design as of 2026):
/// - story root row: `tr.athing` (current pages also carry `submission` class)
/// - title link: `span.titleline > a` (older pages used `a.titlelink` / `.storylink`; accept all)
/// - subtext row: the `td.subtext` that follows each `.athing` row in document order
///
/// We pair `.athing` rows with `.subtext` cells by document order — HN renders
/// exactly one subtext row per athing (including Ask-HN text posts, whose
/// subtext uses "discuss" instead of "N comments").
pub fn parse(html: &str) -> Result<PagedStories> {
    let document = scraper::Html::parse_document(html);

    let athing_sel = Selector::parse("tr.athing").unwrap();
    let subtext_sel = Selector::parse("td.subtext").unwrap();
    let morelink = Selector::parse("a.morelink").unwrap();
    let titlelink_sel = Selector::parse("span.titleline > a").unwrap();
    let titlelink_legacy = Selector::parse("a.titlelink, a.storylink").unwrap();
    let sitestr_sel = Selector::parse("span.sitestr").unwrap();
    let score_sel = Selector::parse("span.score").unwrap();
    let hnuser_sel = Selector::parse("a.hnuser").unwrap();
    let anchor_sel = Selector::parse("a").unwrap();

    let more = document.select(&morelink).next().is_some();
    let mut subtext_iter = document.select(&subtext_sel);

    let mut out = Vec::new();
    for row in document.select(&athing_sel) {
        let id = match row.value().attr("id").map(str::to_string) {
            Some(i) => i,
            None => continue, // malformed row, skip
        };

        let title_anchor = row
            .select(&titlelink_sel)
            .next()
            .or_else(|| row.select(&titlelink_legacy).next());

        let (title, ext_url, site) = match title_anchor {
            Some(a) => {
                let title = a.text().collect::<String>().trim().to_string();
                let url = parse_url(&a);
                let site = row
                    .select(&sitestr_sel)
                    .next()
                    .map(|e| e.text().collect::<String>().trim().to_string())
                    .unwrap_or_default();
                (title, url, site)
            }
            None => continue, // not a story row
        };

        let sub = subtext_iter.next();
        let (points, author, comments) = match sub {
            Some(s) => {
                let points = s
                    .select(&score_sel)
                    .next()
                    .and_then(|e| {
                        e.text()
                            .collect::<String>()
                            .split_whitespace()
                            .next()
                            .and_then(|p| p.parse().ok())
                    })
                    .unwrap_or(0);
                let author = s
                    .select(&hnuser_sel)
                    .next()
                    .map(|e| e.text().collect::<String>().trim().to_string())
                    .unwrap_or_default();
                let comments = s
                    .select(&anchor_sel)
                    .find(|a| a.text().collect::<String>().contains("comments"))
                    .and_then(|a| {
                        a.text()
                            .collect::<String>()
                            .split_whitespace()
                            .next()
                            .and_then(|p| p.parse().ok())
                    })
                    .unwrap_or(0);
                (points, author, comments)
            }
            None => (0, String::new(), 0),
        };

        out.push(Story {
            id,
            title,
            url: ext_url,
            site,
            points,
            author,
            comments,
        });
    }

    Ok(PagedStories { stories: out, more })
}

/// Resolve the anchor.href. Returns `None` for self-referencing HN posts
/// (`item?id=…`) — these become `NoExternalLink` entries downstream.
fn parse_url(anchor: &ElementRef<'_>) -> Option<Url> {
    let href = anchor.value().attr("href")?.trim();
    if href.is_empty() {
        return None;
    }
    if href.starts_with("item?") {
        return None;
    }
    Url::parse(href).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const FIXTURE_PAGE: &str = include_str!("../../tests/fixtures/hn_front_sample.html");

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(format!("tests/fixtures/{name}"));
        std::fs::read_to_string(&path).unwrap_or_else(|_| {
            panic!("missing fixture {}", path.display());
        })
    }

    #[test]
    fn parses_first_page_stories_and_scores() {
        let PagedStories { stories, more } = parse(FIXTURE_PAGE).unwrap();
        assert!(more, "sample fixture should have a More link");
        assert!(
            stories.len() >= 5,
            "expected several stories, got {}",
            stories.len()
        );
        // The top item is the Show-HN about Gemma 4 (first row in the real fixture).
        let first = &stories[0];
        assert_eq!(first.points, 865);
        assert_eq!(first.author, "gitpusher42");
        assert_eq!(first.comments, 311);
        assert_eq!(first.site, "github.com/drumih");
        assert_eq!(
            first.title,
            "Show HN: Open-source engine running Gemma 4 26B in 2 GB RAM on any M-series Mac"
        );
        assert_eq!(first.id, "49098510");
        assert!(first
            .url
            .as_ref()
            .unwrap()
            .as_str()
            .contains("github.com/drumih/turbo-fieldfare"));
    }

    #[test]
    fn detects_self_posts_without_external_url() {
        let html = fixture("hn_front_ask.html");
        let PagedStories { stories, .. } = parse(&html).unwrap();
        let ask = stories
            .iter()
            .find(|s| s.title.starts_with("Ask HN"))
            .expect("Ask HN fixture present");
        assert!(
            ask.url.is_none(),
            "Ask HN text post should have no external url"
        );
        assert!(ask.site.is_empty(), "Ask HN text post should have no site");
        assert_eq!(ask.comments, 142);
    }

    #[test]
    fn pagination_more_link_drives_more_flag() {
        let html = fixture("hn_front_last_page.html");
        let PagedStories { more, stories } = parse(&html).unwrap();
        assert!(!more, "last page should not have a More link");
        assert!(!stories.is_empty(), "last page still has story rows");
    }

    #[test]
    fn parses_show_hn_with_external_link_as_story() {
        let PagedStories { stories, .. } = parse(FIXTURE_PAGE).unwrap();
        let show = stories
            .iter()
            .find(|s| s.title.contains("tabs for every HN link"))
            .unwrap();
        assert!(show.url.is_some());
        assert_eq!(show.site, "github.com/twalichiewicz");
        assert_eq!(show.points, 420);
    }

    #[test]
    fn empty_page_yields_no_stories() {
        let PagedStories { stories, more } = parse("<html><body></body></html>").unwrap();
        assert!(stories.is_empty());
        assert!(!more);
    }

    #[test]
    fn malformed_row_is_skipped_not_fatal() {
        let html = r#"
        <table>
          <tr class="athing" id="1"><td class="title"><span class="titleline"><a class="titlelink" href="https://x.com/y">X</a></span></td></tr>
          <tr><td class="subtext">
            <span class="score">10 points</span> by <a class="hnuser">u</a> | <a>5 comments</a>
          </td></tr>
          <tr class="athing"></tr>
        </table>"#;
        let PagedStories { stories, .. } = parse(html).unwrap();
        assert_eq!(stories.len(), 1, "empty athing should be skipped");
        assert_eq!(stories[0].title, "X");
        assert_eq!(stories[0].points, 10);
    }
}
