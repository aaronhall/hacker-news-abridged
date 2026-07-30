//! OpenAI-compatible chat-completions summarizer (default: OpenRouter).
//!
//! ```jsonc
//! POST {base_url}
//!   Authorization: Bearer $OPENROUTER_API_KEY
//!   { "model", "messages":[{role:"system",...},{role:"user",...}],
//!     "max_tokens", "temperature" }
//! ```
//! The system prompt enforces a concise 1–2 paragraph neutral summary.
//! Returning an `Err` (`SummarizeFailed` upstream) is fine; orchestration
//! still emits the entry with the error recorded.

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::summarize::Summarizer;

const SYSTEM_PROMPT: &str = "\
You are an editorial summarizer for a daily tech-news digest. Read the article \
text and write a 1-2 paragraph summary that captures what the article is about \
and its most important claims or findings. Stay factual and neutral. Do not \
add marketing language, do not refer to \"the article\" or \"the author\", do \
not include headers or lists. Output plain prose only.";

#[derive(Debug, Clone)]
pub struct OpenAiCompatible {
    base_url: String,
    model: String,
    api_key: String,
    max_tokens: u32,
    temperature: f32,
    http: reqwest::Client,
}

impl OpenAiCompatible {
    pub fn new(
        base_url: String,
        model: String,
        api_key: String,
        max_tokens: u32,
        temperature: f32,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("reqwest client build must not fail");
        Self {
            base_url,
            model,
            api_key,
            max_tokens,
            temperature,
            http,
        }
    }

    fn build_body(&self, article_text: &str) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": SYSTEM_PROMPT },
                { "role": "user",   "content": article_text },
            ],
            "max_tokens": self.max_tokens,
            "temperature": self.temperature,
        })
    }
}

#[async_trait]
impl Summarizer for OpenAiCompatible {
    async fn summarize(&self, article_text: &str) -> Result<String> {
        let body = self.build_body(article_text);
        let resp = self
            .http
            .post(&self.base_url)
            .bearer_auth(&self.api_key)
            .header("HTTP-Referer", "https://github.com/hacker-news-abridged")
            .header("X-Title", "hacker-news-abridged")
            .json(&body)
            .send()
            .await
            .with_context(|| format!("POST {}", self.base_url))?;

        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("summarizer HTTP {status}: {text}"));
        }

        let parsed: ChatResponse = resp
            .json()
            .await
            .with_context(|| "decoding chat-completions response")?;
        let summary = parsed
            .choices
            .first()
            .map(|c| c.message.content.clone())
            .ok_or_else(|| anyhow!("summarizer response had no choices.content"))?;
        Ok(summary.trim().to_string())
    }
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    message: Message,
}

#[derive(Debug, Deserialize, Serialize)]
struct Message {
    content: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn summarizer(uri: &str) -> OpenAiCompatible {
        OpenAiCompatible::new(
            format!("{uri}/chat/completions"),
            "test-model".into(),
            "test-key".into(),
            256,
            0.3,
        )
    }

    #[tokio::test]
    async fn sends_bearer_auth_and_returns_content() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": { "content": "Paragraph one.\n\nParagraph two." }}]
            })))
            .mount(&server)
            .await;

        let s = summarizer(&server.uri());
        let out = s.summarize("some article body text").await.unwrap();
        assert!(out.contains("Paragraph one."));
        assert!(out.contains("Paragraph two."));
    }

    #[tokio::test]
    async fn propagates_401_as_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_string("nope"))
            .mount(&server)
            .await;
        let s = summarizer(&server.uri());
        let e = s.summarize("x").await.unwrap_err();
        assert!(format!("{e}").contains("401"));
    }

    #[tokio::test]
    async fn errors_on_missing_choices() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": []
            })))
            .mount(&server)
            .await;
        let s = summarizer(&server.uri());
        let e = s.summarize("x").await.unwrap_err();
        assert!(format!("{e}").contains("no choices"));
    }

    #[test]
    fn build_body_includes_system_and_user() {
        let s = OpenAiCompatible::new("https://x".into(), "m".into(), "k".into(), 256, 0.3);
        let body = s.build_body("text");
        assert_eq!(body["model"], "m");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "text");
        assert_eq!(body["max_tokens"], 256);
        assert!(body["temperature"].as_f64().unwrap() - 0.3 < 1e-6);
        let sys = body["messages"][0]["content"].as_str().unwrap();
        assert!(
            sys.contains("1-2 paragraph"),
            "system prompt should constrain length"
        );
        assert!(sys.contains("neutral"));
    }
}
