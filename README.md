# hacker-news-abridged

<img src="images/screenshot.png" alt="Alt Text" width="600">

Scrape the previous day's top Hacker News stories, follow each link, and emit a
daily digest of 1–2 paragraph summaries as both cache (JSON) and Markdown.

Default provider is **OpenRouter** using the free
`meta-llama/llama-3.3-70b-instruct` model. Summarizer and scraper are
trait-based, you can extend to different model providers or sources.

## Pipeline

1. Fetch `https://news.ycombinator.com/front?day=YYYY-MM-DD` (paginated up to
   `--max-pages`) and parse the `.athing`/`.subtext` rows.
2. Sort by points desc, keep the top `--limit` (default 10).
3. For each story: fetch the linked article (with retries + a concurrency
   semaphore), extract main text (strip boilerplate via CSS selectors +
   block-aware DOM walk), then summarize via the configured OpenAI-compatible
   chat-completions endpoint.
4. Write `.cache/<date>.json` (canonical; overwrite-prompted) and mirror to
   `output/<date>.{json,md}`.

Failures are recorded per story, not fatal: a paywalled article, unreachable
link, or summarizer error becomes a digest entry with a `_[note: …]_` annotation
so the digest is still complete.

## Setup

### 1. Get an OpenRouter API key

Create an account at <https://openrouter.ai>, generate a key, then store it in a
SOPS-encrypted `.env.sops` file in this repo's root:

```
OPENROUTER_API_KEY=sk-or-v1-...
```

### 2. Configure SOPS

`.sops.yaml` at the repo root tells SOPS which encryption backend to use. With
`age`, the file looks like:

```yaml
creation_rules:
  - path_regex: \.env\.sops$
    age: age1YOURPUBLICKEY
```

(You set up `.sops.yaml` and the age identity yourself — the project never
touches it.) See <https://getsops.io> for installation and key generation.

Encrypt the env file:

```
sops --encrypt --in-place .env.sops
```

### 3. Copy the example config (optional)

```
cp config.example.toml config.toml
```

The defaults work as-is for OpenRouter + Llama 3.3 70B + the HN front page.
Override `summarizer.model`, `summarizer.base_url`, `concurrency`, `max_pages`,
etc. as needed. The API key is **never** read from TOML.

## Run

Always wrap invocations with `sops exec-env` so `OPENROUTER_API_KEY` lands in
the process environment:

```
sops exec-env .env.sops -- cargo run --release -- --
# or after `cargo install --path .`:
sops exec-env .env.sops -- hna --date 2026-07-29 --limit 10
```

With no `--date`, the run targets yesterday in your local timezone.

### Outputs

| Path                     | Purpose                                |
| ------------------------ | -------------------------------------- |
| `.cache/YYYY-MM-DD.json` | Canonical digest (overwrite-prompted). |
| `output/YYYY-MM-DD.json` | Mirrored JSON for downstream tooling.  |
| `output/YYYY-MM-DD.md`   | Markdown for human consumption.        |

### Re-running a date

If `.cache/<date>.json` exists, an interactive prompt asks whether to overwrite
and re-summarize all stories (default **No**, which aborts). In a
non-interactive environment the program refuses, telling you to delete or move
the cache file first; this prevents cron from silently clobbering finished
digests.

## CLI

```
hna [OPTIONS]
      --date YYYY-MM-DD     Default: yesterday (local tz).
      --limit N             Top-N stories by points (default 10).
      --max-pages N         HN pages to walk, each ~30 stories (default 3).
      --concurrency N       Article fetch + summarize workers (default 6).
      --out-dir DIR         Output directory (default `output`).
      --model ID            Override summarizer model (e.g. `openai/gpt-4o-mini`).
      --provider NAME       Impl key — only `openai` is shipped today.
      --config FILE         Explicit config path (else XDG / `./config.toml`).
  -v / -vv                  Verbose / trace logging.
```

## Tests

```
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Live smoke test (consumes real OpenRouter quota, free model):

```
sops exec-env .env.sops -- cargo run -- --date 2026-07-29 --limit 3
```

## Extending

- **RSS source.** Implement [`StorySource`](src/source/mod.rs) over the
  `feed-rs` crate and wire `--source rss --feed-url <url>` in `main.rs`. The
  pipeline is unchanged.
