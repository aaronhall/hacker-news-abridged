//! Shared async HTTP client with retries, a concurrency semaphore, and
//! polite defaults (desktop UA, gzip/brotli, 30s timeout). One client is
//! reused for source scraping and article fetching so connections are pooled.
//!
//! Exposes [`HttpClient::get_text`] (return raw body as `String`) and
//! [`HttpClient::get_bytes`] (return raw bytes — used by `extract`).
//! Both apply exponential backoff on 429 / 5xx up to [`MAX_RETRIES`].

use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, Context, Result};
use reqwest::{Client, StatusCode};
use tokio::sync::Semaphore;
use tracing::warn;

const MAX_RETRIES: u32 = 3;
const PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:128.0) Gecko/20100101 Firefox/128.0";

/// Reusable, rate-limited HTTP client. Cheap to clone — inner client and
/// semaphore live behind an `Arc`.
#[derive(Clone)]
pub struct HttpClient {
    inner: Client,
    gate: Arc<Semaphore>,
}

/// Tagged error variant for retryable HTTP conditions (429 / 5xx). Lifted
/// into the `anyhow::Error` chain so [`HttpClient::with_retry`] can detect
/// transient failures via downcast.
#[derive(Debug, thiserror::Error)]
#[error("retryable HTTP status {0}")]
pub struct Retryable(pub StatusCode);

impl HttpClient {
    /// Build with a concurrency cap. The UA is a realistic desktop Firefox
    /// string so HN and the linked publishers serve their normal HTML.
    pub fn new(concurrency: usize) -> Result<Self> {
        let inner = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(PER_REQUEST_TIMEOUT)
            .gzip(true)
            .brotli(true)
            .build()
            .map_err(|e| anyhow!("building http client: {e}"))?;
        Ok(Self {
            inner,
            gate: Arc::new(Semaphore::new(concurrency)),
        })
    }

    /// Fetch a URL and return the body as lossy UTF-8 text. Retries on 429/5xx.
    pub async fn get_text(&self, url: &str) -> Result<String> {
        let bytes = self.get_bytes(url).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Fetch a URL and return raw bytes. Retries on 429/5xx.
    pub async fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let _permit = self
            .gate
            .acquire()
            .await
            .map_err(|e| anyhow!("semaphore closed: {e}"))?;
        // Hold the permit for the whole retry sequence (don't release on backoff).
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let resp = match self.inner.get(url).send().await {
                Ok(r) => r,
                Err(e) => {
                    if is_network_transient(&e) && attempt <= MAX_RETRIES {
                        sleep_backoff(attempt, url, &e.to_string()).await;
                        continue;
                    }
                    return Err(e).with_context(|| format!("GET {url}"));
                }
            };
            let status = resp.status();
            if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                if attempt <= MAX_RETRIES {
                    sleep_backoff(attempt, url, &format!("HTTP {status}")).await;
                    continue;
                }
                return Err(Retryable(status)).with_context(|| {
                    format!(
                        "transient HTTP {status} persists after {MAX_RETRIES} retries for {url}"
                    )
                });
            }
            if !status.is_success() {
                return Err(anyhow!("HTTP {status} fetching {url}"));
            }
            let bytes = resp
                .bytes()
                .await
                .with_context(|| format!("reading body for {url}"))?;
            return Ok(bytes.to_vec());
        }
    }
}

fn is_network_transient(e: &reqwest::Error) -> bool {
    e.is_timeout() || e.is_connect() || e.is_request()
}

async fn sleep_backoff(attempt: u32, url: &str, why: &str) {
    let backoff = Duration::from_millis(250 * 2u64.pow(attempt.min(4)));
    warn!(attempt, %url, backoff_ms = backoff.as_millis() as u64, reason = why, "retrying");
    tokio::time::sleep(backoff).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn client() -> HttpClient {
        HttpClient::new(2).unwrap()
    }

    #[tokio::test]
    async fn fails_hard_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let c = client().await;
        let e = c
            .get_text(&format!("{}/x", server.uri()))
            .await
            .unwrap_err();
        assert!(format!("{e}").contains("404"), "got: {e}");
    }

    #[tokio::test]
    async fn exhausts_retries_on_persistent_500() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/b"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let c = client().await;
        let e = c
            .get_bytes(&format!("{}/b", server.uri()))
            .await
            .unwrap_err();
        assert!(format!("{e}").contains("500"), "got: {e}");
    }
}
