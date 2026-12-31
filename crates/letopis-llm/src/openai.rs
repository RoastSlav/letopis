//! An OpenAI-compatible chat provider: any HTTP API that speaks `/chat/completions`
//! (local llama.cpp/vLLM, OpenRouter…).

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use letopis_core::model::{
    Cost, ModelRequest, ModelResponse, RerankInput, RerankScore, Role, Usage,
};
use serde_json::{Value, json};

use crate::provider::{Provider, ProviderError, ReasoningBudget};
use crate::text::{head, strip_think};

/// How a provider switches reasoning on and off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningStyle {
    /// `chat_template_kwargs.enable_thinking` — local Qwen builds.
    Qwen,
    /// `reasoning.enabled` — OpenRouter.
    OpenRouter,
    /// The provider has no switch; nothing is sent.
    None,
}

/// One `[providers.<name>]` block of `letopis.example.toml`.
#[derive(Clone)]
pub struct OpenAiSettings {
    /// The configured name, recorded with every call.
    pub name: String,
    /// Provider root, e.g. `http://192.168.1.10:8080/v1`.
    pub base_url: String,
    /// Bearer key, when the server wants one.
    pub api_key: Option<String>,
    /// The model id.
    pub model: String,
    /// Local providers are free.
    pub local: bool,
    /// Whether `Sensitive` requests may reach it.
    pub trusted: bool,
    /// How to switch reasoning.
    pub reasoning: ReasoningStyle,
    /// Whether it can look at images.
    pub vision: bool,
    /// Request timeout when no reasoning budget is given.
    pub timeout_secs: u64,
}

/// Debug never prints the API key.
impl std::fmt::Debug for OpenAiSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiSettings")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("local", &self.local)
            .field("reasoning", &self.reasoning)
            .field("vision", &self.vision)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

/// A chat provider for any OpenAI-compatible HTTP API.
#[derive(Clone)]
pub struct OpenAiProvider {
    settings: OpenAiSettings,
    client: reqwest::Client,
}

/// Debug never prints the API key.
impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("settings", &self.settings)
            .field("client", &self.client)
            .finish()
    }
}

impl OpenAiProvider {
    /// Builds a provider from its settings.
    pub fn new(settings: OpenAiSettings) -> Result<Self, ProviderError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(settings.timeout_secs))
            .build()
            .map_err(|e| ProviderError::Unreachable(format!("http client: {e}")))?;
        Ok(Self { settings, client })
    }

    /// The request body for one turn.
    fn body(&self, req: &ModelRequest, budget: Option<&ReasoningBudget>) -> Value {
        let mut body = json!({
            "model": self.settings.model,
            "messages": messages(req),
            "temperature": if req.json { 0.2 } else { 0.5 },
        });
        // A JSON grammar would cut reasoning short, so the two never travel together.
        if req.json && !req.reasoning {
            body["response_format"] = json!({ "type": "json_object" });
        }
        // The reasoning switch is always sent, on or off, so the model's default never
        // leaks into a call that asked for one or the other.
        match self.settings.reasoning {
            ReasoningStyle::Qwen => {
                body["chat_template_kwargs"] = json!({ "enable_thinking": req.reasoning });
            }
            ReasoningStyle::OpenRouter => {
                body["reasoning"] = json!({ "enabled": req.reasoning });
            }
            ReasoningStyle::None => {}
        }
        // The budget is for reasoning; a call without reasoning keeps the model's own limit.
        if let Some(budget) = budget
            && req.reasoning
        {
            body["max_tokens"] = json!(budget.max_output_tokens);
        }
        body
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn name(&self) -> &str {
        &self.settings.name
    }

    fn model(&self) -> &str {
        &self.settings.model
    }

    fn is_local(&self) -> bool {
        self.settings.local
    }

    fn trusted(&self) -> bool {
        self.settings.trusted
    }

    /// OpenRouter is the provider whose body carries `usage.cost` per call, so it
    /// is always priced: the OpenRouter reasoning style is how
    /// the configuration marks such an endpoint today.
    fn reports_cost(&self) -> bool {
        matches!(self.settings.reasoning, ReasoningStyle::OpenRouter)
    }

    fn supports_images(&self) -> bool {
        self.settings.vision
    }

    /// Any OpenAI-compatible HTTP API can speak the `/rerank` endpoint:
    /// whether the endpoint behind it really does is the configuration's question.
    fn supports_rerank(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        req: &ModelRequest,
        budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        // A rerank call is not a chat turn: it goes to `/rerank`.
        if req.role == Role::Rerank {
            return self.rerank(req).await;
        }
        let url = format!(
            "{}/chat/completions",
            self.settings.base_url.trim_end_matches('/')
        );
        // The budget's timeout is for reasoning as well.
        let timeout_secs = match budget {
            Some(b) if req.reasoning => b.timeout_secs,
            _ => self.settings.timeout_secs,
        };
        let timeout = Duration::from_secs(timeout_secs);
        let value = self
            .post_json(&url, &self.body(req, budget), timeout)
            .await?;
        finish(&self.settings, value)
    }
}

impl OpenAiProvider {
    /// The `/rerank` call: the endpoint shape Cohere, Jina, vLLM and TEI
    /// all speak a variant of. The payload travels in the request's `user` as a
    /// [`RerankInput`]; the answer is the scores normalised to a JSON array of
    /// [`RerankScore`], whatever shape the endpoint answered with.
    async fn rerank(&self, req: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let input: RerankInput = serde_json::from_str(&req.user)
            .map_err(|e| ProviderError::BadResponse(format!("the rerank payload: {e}")))?;
        let url = format!("{}/rerank", self.settings.base_url.trim_end_matches('/'));
        let body = json!({
            "model": self.settings.model,
            "query": input.query,
            "documents": input.documents,
        });
        let value = self
            .post_json(&url, &body, Duration::from_secs(self.settings.timeout_secs))
            .await?;
        // `results[]` with `relevance_score` (Cohere, Jina, vLLM), or a bare array with
        // `score` (TEI). A row without a usable index or score is skipped.
        let rows: &[Value] = value["results"]
            .as_array()
            .or_else(|| value.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut scores: Vec<RerankScore> = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(index) = row["index"].as_u64().and_then(|i| usize::try_from(i).ok()) else {
                continue;
            };
            let Some(score) = row["relevance_score"]
                .as_f64()
                .or_else(|| row["score"].as_f64())
                .filter(|score| score.is_finite())
                .map(|score| score as f32)
            else {
                continue;
            };
            scores.push(RerankScore { index, score });
        }
        if scores.is_empty() {
            return Err(ProviderError::BadResponse(
                "no rerank scores in the response".to_string(),
            ));
        }
        let text = serde_json::to_string(&scores)
            .map_err(|e| ProviderError::BadResponse(format!("the scores: {e}")))?;
        Ok(ModelResponse {
            text,
            provider: self.settings.name.clone(),
            model: value["model"]
                .as_str()
                .unwrap_or(self.settings.model.as_str())
                .to_string(),
            usage: Usage {
                input_tokens: tokens(&value["usage"], "prompt_tokens"),
                output_tokens: tokens(&value["usage"], "completion_tokens"),
                cost: cost(self.settings.local, &value["usage"]),
            },
        })
    }

    /// Posts `body` as JSON to `url` with a per-call timeout and the bearer key when
    /// one is set, and parses the JSON answer. A non-success status is the
    /// [`status_error`]; a body that is not JSON is a bad response, and a timeout is
    /// [`ProviderError::Timeout`].
    async fn post_json(
        &self,
        url: &str,
        body: &Value,
        timeout: Duration,
    ) -> Result<Value, ProviderError> {
        let mut request = self.client.post(url).json(body).timeout(timeout);
        if let Some(key) = &self.settings.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(classify)?;
        if !response.status().is_success() {
            return Err(status_error(response).await);
        }
        response.json().await.map_err(|e| {
            if e.is_timeout() {
                ProviderError::Timeout
            } else {
                ProviderError::BadResponse(format!("body: {e}"))
            }
        })
    }
}

/// The error of a non-success status: 429 is a quota wait, a 4xx is a refusal, a 5xx is
/// unreachable. The body's head travels in the message for the log.
async fn status_error(response: reqwest::Response) -> ProviderError {
    let status = response.status();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let detail = response.text().await.unwrap_or_default();
    match status.as_u16() {
        429 => ProviderError::OutOfQuota {
            retry_after_secs: retry_after,
        },
        400..=499 => ProviderError::Refused(format!("HTTP {}: {}", status.as_u16(), head(&detail))),
        _ => ProviderError::Unreachable(format!("HTTP {}: {}", status.as_u16(), head(&detail))),
    }
}

/// The two messages: system, then user. With images the user content is an array of a
/// text part and one `image_url` part per image.
fn messages(req: &ModelRequest) -> Value {
    let user: Value = if req.images.is_empty() {
        json!(req.user)
    } else {
        let mut parts = vec![json!({ "type": "text", "text": req.user })];
        for image in &req.images {
            let url = format!(
                "data:{};base64,{}",
                image.mime,
                base64::engine::general_purpose::STANDARD.encode(&image.bytes)
            );
            parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
        }
        json!(parts)
    };
    json!([
        { "role": "system", "content": req.system },
        { "role": "user", "content": user },
    ])
}

/// The answer out of a successful body: text without `<think>` blocks, usage and cost.
/// A body whose `finish_reason` is `"length"` was cut off at the output limit — not a
/// success with partial text: reasoning counts against the same limit,
/// so the answer may be cut mid-sentence or missing entirely. The router treats it
/// like a reasoning timeout. The usage and the model are parsed first and travel with
/// the cut-off error: the tokens were spent, and the reported cost must reach the
/// month's budget total even though the answer never arrived.
fn finish(settings: &OpenAiSettings, value: Value) -> Result<ModelResponse, ProviderError> {
    let usage_obj = &value["usage"];
    let usage = Usage {
        input_tokens: tokens(usage_obj, "prompt_tokens"),
        output_tokens: tokens(usage_obj, "completion_tokens"),
        cost: cost(settings.local, usage_obj),
    };
    let model = value["model"]
        .as_str()
        .unwrap_or(settings.model.as_str())
        .to_string();
    if value["choices"][0]["finish_reason"].as_str() == Some("length") {
        return Err(ProviderError::CutOff { model, usage });
    }
    let content = value["choices"][0]["message"]["content"]
        .as_str()
        .ok_or_else(|| ProviderError::BadResponse("no choices[0].message.content".to_string()))?;
    let text = strip_think(content);
    if text.is_empty() {
        return Err(ProviderError::BadResponse("empty text".to_string()));
    }
    Ok(ModelResponse {
        text,
        provider: settings.name.clone(),
        model,
        usage,
    })
}

/// One usage count, when the body has it.
fn tokens(usage: &Value, field: &str) -> Option<u32> {
    usage[field].as_u64().and_then(|n| u32::try_from(n).ok())
}

/// The body's `usage.cost` (OpenRouter, in USD) in millionths when it is there —
/// never discarded, even for a local provider: a provider that
/// reports what a call cost keeps saying so. A negative or non-finite number is
/// not a price: it falls through as `Unknown`. `Free` when local
/// and nothing was reported; else unknown.
fn cost(local: bool, usage: &Value) -> Cost {
    if let Some(usd) = usage["cost"]
        .as_f64()
        .filter(|usd| usd.is_finite() && *usd >= 0.0)
    {
        // `as u64` saturates, so a runaway number lands on the top instead of
        // wrapping; `price_call` clamps reported costs to the BIGINT top.
        return Cost::MicroUsd((usd * 1_000_000.0).round() as u64);
    }
    if local {
        return Cost::Free;
    }
    Cost::Unknown
}

/// A send error: timeouts are timeouts, everything else means the provider is unreachable.
fn classify(err: reqwest::Error) -> ProviderError {
    if err.is_timeout() {
        ProviderError::Timeout
    } else {
        ProviderError::Unreachable(err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_with_key() -> OpenAiSettings {
        OpenAiSettings {
            name: "qwen".into(),
            base_url: "http://127.0.0.1:9/v1".into(),
            api_key: Some("sk-super-secret".into()),
            model: "m".into(),
            local: true,
            trusted: true,
            reasoning: ReasoningStyle::Qwen,
            vision: true,
            timeout_secs: 30,
        }
    }

    /// Debug output never carries the API key, on the settings or on the provider.
    #[test]
    fn debug_redacts_the_api_key() {
        crate::ring_provider();

        let logged = format!("{:?}", settings_with_key());
        assert!(!logged.contains("sk-super-secret"));
        assert!(logged.contains("qwen"));

        let provider = OpenAiProvider::new(settings_with_key()).unwrap();
        let logged = format!("{provider:?}");
        assert!(!logged.contains("sk-super-secret"));
        assert!(logged.contains("qwen"));
    }
}
