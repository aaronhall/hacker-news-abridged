//! Configuration: TOML primary + environment overrides.
//!
//! Resolution order for the config file itself:
//!   1. `--config` CLI flag (handled in `main.rs`)
//!   2. `$XDG_CONFIG_HOME/hacker-news-abridged/config.toml`
//!   3. `./config.toml`
//!
//! Field-level precedence once a file is loaded: ENV wins over TOML.
//! Env keys are uppercase, dotted-with-double-underscore, prefixed `HNA_`
//! (so e.g. config `summarizer.model` is overridable via `HNA_SUMMARIZER__MODEL`).
//! `out_dir`, `cache_dir`, `concurrency`, `max_pages` live at the root
//! (e.g. `HNA_CONCURRENCY`).
//!
//! The OpenRouter API key is *only* read from `std::env::var("OPENROUTER_API_KEY")` —
//! it never appears in TOML. The application shells out to nothing; the
//! operator is expected to wrap invocations with `sops exec-env .env.sops`.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use figment::providers::{Env, Format, Serialized, Toml};
use figment::Figment;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub out_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub concurrency: usize,
    pub max_pages: usize,
    pub summarizer: SummarizerConfig,
    pub source: SourceConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SummarizerConfig {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub max_input_chars: usize,
    pub max_tokens: u32,
    pub temperature: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceConfig {
    pub hn: HnSourceConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HnSourceConfig {
    pub base_url: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("output"),
            cache_dir: PathBuf::from(".cache"),
            concurrency: 6,
            max_pages: 3,
            summarizer: SummarizerConfig::default(),
            source: SourceConfig::default(),
        }
    }
}

impl Default for SummarizerConfig {
    fn default() -> Self {
        Self {
            provider: "openai".into(),
            model: "meta-llama/llama-3.3-70b-instruct".into(),
            base_url: "https://openrouter.ai/api/v1/chat/completions".into(),
            max_input_chars: 16_000,
            max_tokens: 256,
            temperature: 0.3,
        }
    }
}

impl Default for HnSourceConfig {
    fn default() -> Self {
        Self {
            base_url: "https://news.ycombinator.com/front".into(),
        }
    }
}

/// Resolve the config file path per CLI flag > XDG > `./config.toml`,
/// returning `None` if no candidate exists (caller falls back to defaults).
pub fn resolve_config_path(cli_overrides: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = cli_overrides {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
        return None;
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(xdg).join("hacker-news-abridged/config.toml");
        if p.is_file() {
            return Some(p);
        }
    }
    let local = PathBuf::from("config.toml");
    if local.is_file() {
        return Some(local);
    }
    None
}

/// Load merged config (TOML + env overrides). Defaults are filled in by
/// `figment`/`serde(default)` first; explicit TOML replaces defaults;
/// env replaces TOML.
pub fn load(config_path: Option<&Path>) -> Result<Config> {
    let figment = Figment::from(Serialized::defaults(Config::default()));
    let figment = if let Some(path) = config_path {
        figment.merge(Toml::file(path))
    } else {
        figment
    };
    let figment = figment.merge(Env::prefixed("HNA_").split("__"));
    let cfg: Config = figment
        .extract()
        .map_err(|e| anyhow!("config load failed: {e}"))?;
    validate(&cfg)?;
    Ok(cfg)
}

fn validate(cfg: &Config) -> Result<()> {
    if cfg.concurrency == 0 {
        return Err(anyhow!("concurrency must be >= 1"));
    }
    if cfg.max_pages == 0 {
        return Err(anyhow!("max_pages must be >= 1"));
    }
    if cfg.summarizer.max_input_chars == 0 {
        return Err(anyhow!("summarizer.max_input_chars must be >= 1"));
    }
    if cfg.summarizer.max_tokens == 0 {
        return Err(anyhow!("summarizer.max_tokens must be >= 1"));
    }
    Ok(())
}

/// Fetch the OpenRouter API key from the environment, with a clear error
/// recipe for the expected `sops exec-env` wrapper.
pub fn require_api_key() -> Result<String> {
    std::env::var("OPENROUTER_API_KEY")
        .context("OPENROUTER_API_KEY is not set")
        .map_err(|e| {
            anyhow!(
                "{e}\nRun hna via: `sops exec-env .env.sops -- hna ...`\n\
             where .env.sops contains a line like: OPENROUTER_API_KEY=sk-or-v1-..."
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    fn write_tmp(content: &str) -> tempfile::NamedTempFile {
        let f = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(f.path(), content).unwrap();
        f
    }

    #[test]
    #[serial]
    fn defaults_are_sensible() {
        let c = Config::default();
        assert_eq!(c.out_dir, PathBuf::from("output"));
        assert_eq!(c.cache_dir, PathBuf::from(".cache"));
        assert_eq!(c.concurrency, 6);
        assert_eq!(c.max_pages, 3);
        assert_eq!(c.summarizer.model, "meta-llama/llama-3.3-70b-instruct");
        assert_eq!(
            c.summarizer.base_url,
            "https://openrouter.ai/api/v1/chat/completions"
        );
        assert_eq!(c.source.hn.base_url, "https://news.ycombinator.com/front");
    }

    #[test]
    #[serial]
    fn toml_overrides_defaults() {
        let toml = write_tmp(
            r#"
            out_dir     = "digests"
            concurrency = 12
            [summarizer]
            model = "anthropic/claude-3.5-haiku"
            [source.hn]
            base_url = "https://example.test/front"
            "#,
        );
        let c = load(Some(toml.path())).unwrap();
        assert_eq!(c.out_dir, PathBuf::from("digests"));
        assert_eq!(c.concurrency, 12);
        assert_eq!(c.summarizer.model, "anthropic/claude-3.5-haiku");
        assert_eq!(c.source.hn.base_url, "https://example.test/front");
        // unset still defaulted
        assert_eq!(c.max_pages, 3);
    }

    #[test]
    #[serial]
    fn env_overrides_toml_and_defaults() {
        // Use a unique value to detect collisions across tests.
        unsafe {
            std::env::set_var("HNA_CONCURRENCY", "42");
            std::env::set_var("HNA_SUMMARIZER__MODEL", "google/gemini-2.5-flash");
        }
        let toml = write_tmp(r#"concurrency = 12"#);
        let c = load(Some(toml.path())).unwrap();
        assert_eq!(c.concurrency, 42, "env should win");
        assert_eq!(c.summarizer.model, "google/gemini-2.5-flash");
        unsafe {
            std::env::remove_var("HNA_CONCURRENCY");
            std::env::remove_var("HNA_SUMMARIZER__MODEL");
        }
    }

    #[test]
    #[serial]
    fn rejects_zero_concurrency() {
        let toml = write_tmp(r#"concurrency = 0"#);
        let e = load(Some(toml.path())).unwrap_err();
        assert!(e.to_string().contains("concurrency"));
    }

    #[test]
    #[serial]
    fn api_key_error_recipe_mentions_sops_exec_env() {
        unsafe { std::env::remove_var("OPENROUTER_API_KEY") };
        let e = require_api_key().unwrap_err();
        let msg = format!("{e}");
        assert!(msg.contains("sops exec-env"), "missing sops hint: {msg}");
        assert!(
            msg.contains("OPENROUTER_API_KEY"),
            "missing key name: {msg}"
        );
    }
}
