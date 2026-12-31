//! The ntfy notifier: one-way pushes over HTTP — a POST to `<url>/<topic>` with a
//! `Title` header, a `Priority` (`default` or `high`), the body as plain text, and a bearer
//! token when one is set.

use async_trait::async_trait;
use letopis_core::chat::{Push, PushPriority};
use letopis_core::error::ChatError;
use letopis_core::ports::Notifier;
use std::time::Duration;

/// Timeout for one push request.
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);

/// Sends pushes to an ntfy server: one POST per push, no subscription, no history.
pub struct NtfyNotifier {
    client: reqwest::Client,
    url: String,
    topic: String,
    token: Option<String>,
}

impl NtfyNotifier {
    /// A notifier for `<url>/<topic>`, sending `Authorization: Bearer <token>` when a
    /// token is set. The reqwest client is built here, so a crypto provider must be
    /// installed first (the hub installs one; R10).
    ///
    /// # Errors
    ///
    /// [`ChatError::Temporary`] when the HTTP client cannot be built.
    pub fn new(url: String, topic: String, token: Option<String>) -> Result<Self, ChatError> {
        let client = reqwest::Client::builder()
            .timeout(PUSH_TIMEOUT)
            .build()
            .map_err(|e| ChatError::Temporary(format!("ntfy client: {e}")))?;
        Ok(Self {
            client,
            url,
            topic,
            token,
        })
    }
}

#[async_trait]
impl Notifier for NtfyNotifier {
    /// Sends one push. Every failure — network or HTTP status — is
    /// [`ChatError::Temporary`]: a push is a nicety, worth retrying, never worth giving
    /// up on a message.
    async fn push(&self, push: &Push) -> Result<(), ChatError> {
        let endpoint = format!("{}/{}", self.url.trim_end_matches('/'), self.topic);
        let priority = match push.priority {
            PushPriority::High => "high",
            PushPriority::Normal => "default",
        };
        // A header value from bytes, not from the string: the http crate only allows
        // opaque (non-ASCII) bytes through the byte constructors, and titles may be
        // Cyrillic. `header_safe` has removed every control character, so this cannot
        // fail; the error is mapped all the same.
        let title = reqwest::header::HeaderValue::from_bytes(header_safe(&push.title).as_bytes())
            .map_err(|e| ChatError::Temporary(format!("ntfy title: {e}")))?;
        let request = self
            .client
            .post(&endpoint)
            .header("Title", title)
            .header("Priority", priority)
            .header(reqwest::header::CONTENT_TYPE, "text/plain; charset=utf-8");
        let request = match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        };
        let response = request
            .body(push.body.clone())
            .send()
            .await
            .map_err(|e| ChatError::Temporary(format!("ntfy: {e}")))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(ChatError::Temporary(format!(
                "ntfy answered HTTP {}",
                response.status()
            )))
        }
    }
}

/// A title fit for a header: HTTP forbids control characters, so they become spaces.
/// Non-ASCII stays as it is — header values carry opaque bytes.
fn header_safe(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
