//! Article main-text extraction.
//!
//! We don't pull in a `readability` crate (the popular one wants to do its
//! own HTTP, conflicting with our retry-aware [`crate::fetch::HttpClient`]).
//! Instead we parse the already-fetched HTML with `scraper`, locate the most
//! specific article container, strip obvious boilerplate, and walk the
//! remaining subtree to plain text with `\n\n` at block boundaries. The result
//! is truncated to `max_chars` before being sent to the summarizer.
//!
//! [`extract`] is a pure function on `&str` so it unit-tests cleanly without
//! any network or HTTP plumbing.

use std::collections::HashSet;

use anyhow::Result;
use scraper::{ElementRef, Selector};

/// Extracted article text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// Plain-text body, paragraphs separated by `\n\n`, no HTML, no images.
    pub text: String,
}

/// Parse `html` and return the article's main text (or an error if nothing
/// extractable is found). `max_chars` truncates the payload before it reaches
/// the summarizer.
pub fn extract(html: &str, max_chars: usize) -> Result<Extracted> {
    let document = scraper::Html::parse_document(html);
    let main = pick_main_element(&document)?;

    // Skip set: descendants of any boilerplate element *inside* our chosen
    // main subtree (script/style/nav/etc.).
    let strip = Selector::parse(
        "script, style, noscript, nav, header, footer, aside, form, iframe, \
         svg, button, .ad, .advert, .ads, .promo, .newsletter, .comments, \
         .related, .share, .social, .sidebar, .byline, .author-bio, figcaption",
    )
    .unwrap();

    let mut skip: HashSet<ego_tree::NodeId> = HashSet::new();
    for el in main.select(&strip) {
        for d in el.descendants() {
            skip.insert(d.id());
        }
        skip.insert(el.id());
    }

    let mut out = String::with_capacity(html.len());
    walk(&main, &skip, &mut out);

    let text = normalize_whitespace(&out);
    if text.trim().is_empty() {
        anyhow::bail!("no article text found (paywall / JS-only / non-text)");
    }
    let text = truncate_at_boundary(&text, max_chars);
    Ok(Extracted { text })
}

/// Pick the element most likely to contain the article body, preferring
/// explicit semantic containers and falling back to `<body>`.
fn pick_main_element(document: &scraper::Html) -> Result<ElementRef<'_>> {
    let candidates = [
        "article main",
        "main article",
        "article",
        "main",
        "div[role=main]",
        "div.main",
        "div.post-body",
        "div.entry-content",
        "div.article-body",
        "div[itemprop=articleBody]",
        "div.content",
        "body",
    ];
    for sel_str in candidates {
        let sel = match Selector::parse(sel_str) {
            Ok(s) => s,
            Err(_) => continue,
        };
        if let Some(el) = document.select(&sel).next() {
            return Ok(el);
        }
    }
    anyhow::bail!("no <body> or main-content element found")
}

fn walk(
    node: &ego_tree::NodeRef<'_, scraper::node::Node>,
    skip: &HashSet<ego_tree::NodeId>,
    out: &mut String,
) {
    use scraper::node::Node;
    if skip.contains(&node.id()) {
        return;
    }
    match node.value() {
        Node::Text(t) => out.push_str(t),
        Node::Element(el) => {
            let block = is_block(el.name());
            if block && !out.is_empty() && !out.ends_with("\n\n") {
                if out.ends_with('\n') {
                    out.push('\n');
                } else {
                    out.push_str("\n\n");
                }
            }
            for child in node.children() {
                walk(&child, skip, out);
            }
            if block && !out.ends_with('\n') {
                out.push('\n');
            }
        }
        _ => {}
    }
}

fn is_block(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "article"
            | "section"
            | "li"
            | "ul"
            | "ol"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "br"
            | "blockquote"
            | "pre"
            | "td"
            | "tr"
            | "table"
            | "hr"
            | "figure"
    )
}

/// Collapse runs of whitespace; ensure paragraphs separated by `\n\n`.
fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0u8;
    for line in s.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank = blank.saturating_add(1);
            continue;
        }
        if !out.is_empty() && blank >= 1 {
            out.push_str("\n\n");
        }
        let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        out.push_str(&collapsed);
        blank = 0;
    }
    out.trim().to_string()
}

/// Truncate at a word boundary near `max_chars`; append an ellipsis when cut.
fn truncate_at_boundary(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut end = max_chars;
    let bytes = s.as_bytes();
    while end > 0
        && bytes
            .get(end)
            .copied()
            .is_some_and(|b| !b" \n".contains(&b))
    {
        end -= 1;
    }
    let truncated = s.get(..end.min(s.len())).unwrap_or(s);
    format!("{truncated}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(body: &str) -> String {
        format!("<html><head><title>T</title></head><body>{body}</body></html>")
    }

    #[test]
    fn extracts_from_article_tag() {
        let html = wrap("<article><p>Hello world.</p><p>Second paragraph.</p></article>");
        let e = extract(&html, 1_000).unwrap();
        assert!(e.text.contains("Hello world."));
        assert!(e.text.contains("Second paragraph."));
        assert!(
            e.text.contains("\n\n"),
            "paragraphs separated by blank line: {:?}",
            e.text
        );
    }

    #[test]
    fn prefers_article_over_body() {
        let html =
            wrap("<nav>Home About</nav><h1>Title</h1><article><p>Real content.</p></article>");
        let e = extract(&html, 1_000).unwrap();
        assert!(e.text.contains("Real content."));
        assert!(!e.text.contains("Home"), "nav stripped: {:?}", e.text);
    }

    #[test]
    fn strips_script_style_nav_footer() {
        let html = wrap(
            "<script>alert('x')</script><style>.x{}</style>\
             <nav>Home</nav><main><p>Body text.</p></main><footer>© 2026</footer>",
        );
        let e = extract(&html, 1_000).unwrap();
        assert!(e.text.contains("Body text."));
        assert!(!e.text.contains("alert"));
        assert!(!e.text.contains("Home"));
        assert!(!e.text.contains("©"), "footer stripped: {:?}", e.text);
    }

    #[test]
    fn error_on_empty_or_js_only() {
        let html = wrap("<div id='root'></div><script>hydrate()</script>");
        let e = extract(&html, 1_000).unwrap_err();
        assert!(format!("{e}").contains("no article text"));
    }

    #[test]
    fn truncates_at_word_boundary_with_ellipsis() {
        let s = "alpha bravo charlie delta echo foxtrot golf";
        let t = truncate_at_boundary(s, 20);
        assert!(t.ends_with('…'), "got {t}");
        assert!(t.chars().count() <= 22);
    }

    #[test]
    fn no_truncation_under_limit() {
        let s = "short content";
        assert_eq!(truncate_at_boundary(s, 100), s);
    }

    #[test]
    fn normalize_collapses_whitespace_runs() {
        let s = "one\n\n\n\ntwo   three   \n\nfour";
        let n = normalize_whitespace(s);
        assert_eq!(n, "one\n\ntwo three\n\nfour");
    }
}
