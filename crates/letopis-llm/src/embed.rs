//! Text embeddings through an OpenAI-compatible `/embeddings` endpoint.

use std::time::Duration;

use async_trait::async_trait;
use letopis_core::{error::ModelError, ports::Embedder};
use serde_json::{Value, json};

/// An embedder speaking the OpenAI `/embeddings` API.
#[derive(Clone)]
pub struct OpenAiEmbedder {
    base_url: String,
    model: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

/// Debug never prints the API key.
impl std::fmt::Debug for OpenAiEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiEmbedder")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("client", &self.client)
            .finish()
    }
}

impl OpenAiEmbedder {
    /// New embedder. `base_url` is the provider root, e.g. `http://host:8081/v1`;
    /// `api_key` when the server wants a bearer token.
    pub fn new(
        base_url: String,
        model: String,
        api_key: Option<String>,
        timeout_secs: u64,
    ) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .map_err(|e| ModelError::Call(format!("http client: {e}")))?;
        Ok(Self {
            base_url,
            model,
            api_key,
            client,
        })
    }
}

#[async_trait]
impl Embedder for OpenAiEmbedder {
    /// The model's name, stored with every vector.
    fn model(&self) -> &str {
        &self.model
    }

    /// One vector per text, in the order of `texts`.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        let url = format!("{}/embeddings", self.base_url.trim_end_matches('/'));
        let mut request = self
            .client
            .post(&url)
            .json(&json!({ "model": self.model, "input": texts }));
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ModelError::Call(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            return Err(ModelError::Call(format!(
                "HTTP {status}: {}",
                crate::text::head(&detail)
            )));
        }
        let value: Value = response
            .json()
            .await
            .map_err(|e| ModelError::BadResponse(format!("body: {e}")))?;
        parse_vectors(&value, texts.len())
    }
}

/// `data[i].embedding`, placed by `index`, so the order follows the input texts even when
/// the server answers out of order.
fn parse_vectors(value: &Value, count: usize) -> Result<Vec<Vec<f32>>, ModelError> {
    let data = value["data"]
        .as_array()
        .ok_or_else(|| ModelError::BadResponse("no data in the response".to_string()))?;
    let mut slots: Vec<Option<Vec<f32>>> = vec![None; count];
    for (position, entry) in data.iter().enumerate() {
        let index = entry["index"].as_u64().unwrap_or(position as u64);
        let numbers = entry["embedding"]
            .as_array()
            .ok_or_else(|| ModelError::BadResponse("an embedding is missing".to_string()))?;
        let mut vector = Vec::with_capacity(numbers.len());
        for number in numbers {
            let Some(number) = number.as_f64() else {
                return Err(ModelError::BadResponse(
                    "an embedding holds a non-number".to_string(),
                ));
            };
            vector.push(number as f32);
        }
        if vector.is_empty() {
            return Err(ModelError::BadResponse("an empty embedding".to_string()));
        }
        let slot = slots.get_mut(index as usize).ok_or_else(|| {
            ModelError::BadResponse(format!("embedding index {index} is out of range"))
        })?;
        *slot = Some(vector);
    }
    let mut vectors = Vec::with_capacity(slots.len());
    for slot in slots {
        vectors.push(
            slot.ok_or_else(|| ModelError::BadResponse("a text got no embedding".to_string()))?,
        );
    }
    Ok(vectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Debug output never carries the API key.
    #[test]
    fn debug_redacts_the_api_key() {
        crate::ring_provider();

        let embedder = OpenAiEmbedder::new(
            "http://127.0.0.1:9/v1".into(),
            "embeddinggemma-300m".into(),
            Some("sk-super-secret".into()),
            30,
        )
        .unwrap();
        let logged = format!("{embedder:?}");
        assert!(!logged.contains("sk-super-secret"));
        assert!(logged.contains("embeddinggemma-300m"));
    }
}
