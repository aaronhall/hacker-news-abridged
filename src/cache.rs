//! Per-day cache module. The cache is the source of truth for finished
//! digests: `output/<date>.json` isMirrored from `.cache/<date>.json`. A
//! pre-existing cache triggers an overwrite prompt (default No/abort); a
//! non-interactive environment hard-exits referencing the cache file so a
//! cron re-run can't silently clobber existing work.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::NaiveDate;
use dialoguer::Confirm;

use crate::model::DayDigest;

/// Abstraction over the "do you want to overwrite?" interaction, so unit
/// tests inject canned answers without spawning a TUI.
pub trait Prompt: Send + Sync {
    /// Returns true if the operator confirmed overwriting the cache for `day`.
    fn confirm_overwrite(&self, day: NaiveDate, existing: &Path) -> bool;
}

/// Production prompter using `dialoguer::Confirm`. Default answer is **No**.
pub struct DialoguerPrompt;

impl Prompt for DialoguerPrompt {
    fn confirm_overwrite(&self, day: NaiveDate, existing: &Path) -> bool {
        if !std::io::stdin().is_terminal() {
            tracing::error!(%day, cache = %existing.display(), "cache exists and stdin is not a TTY; aborting");
            return false;
        }
        Confirm::new()
            .with_prompt(format!(
                "Cache for {day} already exists at {}\nOverwrite and re-summarize all stories?",
                existing.display()
            ))
            .default(false)
            .interact()
            .unwrap_or(false)
    }
}

/// A stub prompter for tests that returns a fixed boolean, regardless of input.
#[allow(dead_code)]
pub struct StubPrompt(pub bool);

impl Prompt for StubPrompt {
    fn confirm_overwrite(&self, _day: NaiveDate, _existing: &Path) -> bool {
        self.0
    }
}

/// Filesystem-backed per-day cache.
pub struct Cache {
    dir: PathBuf,
    prompt: Box<dyn Prompt>,
}

impl Cache {
    pub fn new(dir: PathBuf, prompt: Box<dyn Prompt>) -> Self {
        Self { dir, prompt }
    }

    fn path(&self, day: NaiveDate) -> PathBuf {
        self.dir.join(format!("{}.json", day.format("%Y-%m-%d")))
    }

    /// True if a finished cache for `day` exists. Used to trigger the prompt.
    pub fn exists(&self, day: NaiveDate) -> Option<PathBuf> {
        let p = self.path(day);
        p.is_file().then_some(p)
    }

    /// If a cache exists, run the overwrite prompt and return the decision.
    /// Returns `Ok(true)` if it's safe to proceed (either no cache existed,
    /// or the operator confirmed overwrite). Returns `Ok(false)` only when
    /// the operator explicitly declined (calling code should the  abort silently).
    pub fn check_or_prompt(&self, day: NaiveDate) -> Result<bool> {
        match self.exists(day) {
            Some(p) => {
                if self.prompt.confirm_overwrite(day, &p) {
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            None => Ok(true),
        }
    }

    /// Atomically write the digest to `<dir>/<day>.json` via a `.tmp` rename,
    /// so a crash mid-write never leaves a half-formed cache.
    pub fn save(&self, digest: &DayDigest) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("creating cache dir {}", self.dir.display()))?;
        let final_path = self.path(digest.date);
        let tmp_path = final_path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(digest).context("serializing digest")?;
        std::fs::write(&tmp_path, json)
            .with_context(|| format!("writing {}", tmp_path.display()))?;
        std::fs::rename(&tmp_path, &final_path).with_context(|| {
            format!(
                "renaming {} -> {}",
                tmp_path.display(),
                final_path.display()
            )
        })?;
        Ok(final_path)
    }

    /// Load a previously-saved digest (for `--skip-summarize`-style re-render).
    #[allow(dead_code)]
    pub fn load(&self, day: NaiveDate) -> Result<DayDigest> {
        let p = self.path(day);
        let raw = std::fs::read_to_string(&p)
            .with_context(|| format!("reading cache {}", p.display()))?;
        let digest: DayDigest =
            serde_json::from_str(&raw).with_context(|| format!("parsing cache {}", p.display()))?;
        Ok(digest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DigestEntry, Story};
    use url::Url;

    fn tmp_cache(stub: bool) -> (tempfile::TempDir, Cache) {
        let td = tempfile::tempdir().unwrap();
        let cache = Cache::new(td.path().to_path_buf(), Box::new(StubPrompt(stub)));
        (td, cache)
    }

    fn sample_digest() -> DayDigest {
        let story = Story {
            id: "1".into(),
            title: "T".into(),
            url: Some(Url::parse("https://x.com/a").unwrap()),
            site: "x.com".into(),
            points: 1,
            author: "u".into(),
            comments: 0,
        };
        DayDigest {
            date: NaiveDate::from_ymd_opt(2026, 7, 29).unwrap(),
            source: "test".into(),
            entries: vec![DigestEntry::ok(story, "Summary.".into())],
        }
    }

    #[test]
    fn save_then_load_roundtrips() {
        let (_td, cache) = tmp_cache(true);
        let digest = sample_digest();
        cache.save(&digest).unwrap();
        let back = cache.load(digest.date).unwrap();
        assert_eq!(digest, back);
    }

    #[test]
    fn exists_detects_saved_cache() {
        let (_td, cache) = tmp_cache(true);
        let day = NaiveDate::from_ymd_opt(2026, 7, 29).unwrap();
        assert!(cache.exists(day).is_none());
        cache.save(&sample_digest()).unwrap();
        assert!(cache.exists(day).is_some());
    }

    #[test]
    fn prompt_yes_allows_overwrite() {
        let (_td, cache) = tmp_cache(true /* StubPrompt confirms */);
        let day = NaiveDate::from_ymd_opt(2026, 7, 29).unwrap();
        cache.save(&sample_digest()).unwrap();
        assert!(
            cache.check_or_prompt(day).unwrap(),
            "yes prompt should allow overwrite"
        );
    }

    #[test]
    fn prompt_no_returns_false_without_panic() {
        let (_td, cache) = tmp_cache(false /* StubPrompt declines */);
        let day = NaiveDate::from_ymd_opt(2026, 7, 29).unwrap();
        cache.save(&sample_digest()).unwrap();
        assert!(
            !cache.check_or_prompt(day).unwrap(),
            "no prompt should deny overwrite"
        );
    }

    #[test]
    fn prompt_unused_when_no_cache() {
        let (_td, cache) = tmp_cache(false /* declining */);
        let day = NaiveDate::from_ymd_opt(2026, 7, 30).unwrap();
        assert!(
            cache.check_or_prompt(day).unwrap(),
            "no cache => proceed regardless"
        );
    }

    #[test]
    fn temp_staging_leaves_no_partial_on_replacement() {
        // Save twice and ensure only the final file remains (no .tmp leftover).
        let (_td, cache) = tmp_cache(true);
        let mut digest = sample_digest();
        cache.save(&digest).unwrap();
        digest.entries[0].summary = Some("New summary.".into());
        cache.save(&digest).unwrap();
        let dir = std::fs::read_dir(&cache.dir).unwrap();
        let mut files = 0;
        for entry in dir {
            let _ = entry.unwrap();
            files += 1;
        }
        assert_eq!(files, 1, "only the final .json should remain, no .tmp");
        let back = cache.load(digest.date).unwrap();
        assert_eq!(back.entries[0].summary.as_deref(), Some("New summary."));
    }

    #[test]
    fn load_missing_cache_errors() {
        let (_td, cache) = tmp_cache(true);
        let day = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let e = cache.load(day).unwrap_err();
        assert!(format!("{e}").contains("reading cache"));
    }

    #[test]
    fn corrupt_cache_load_errors() {
        let (_td, cache) = tmp_cache(true);
        let day = NaiveDate::from_ymd_opt(2026, 7, 30).unwrap();
        std::fs::create_dir_all(&cache.dir).unwrap();
        std::fs::write(cache.path(day), "not json").unwrap();
        let e = cache.load(day).unwrap_err();
        assert!(format!("{e}").contains("parsing cache"));
    }
}
