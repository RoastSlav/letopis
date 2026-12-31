//! The Bot API client. The URL holds the bot token (`.../bot<token>/<method>`), so a URL is
//! never logged or put into an error: every `reqwest::Error` goes through `without_url()`
//! first, and messages name the method only.

use std::time::Duration;

use letopis_core::error::ChatError;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::MAX_FILE_BYTES;
use super::types::{Envelope, FileInfo};

/// Long-poll wait the server holds a `getUpdates` call for, in seconds.
pub const POLL_TIMEOUT_SECS: u64 = 30;
/// The request timeout of a long poll: above the wait, so a quiet poll is not a failure.
const POLL_REQUEST_TIMEOUT: Duration = Duration::from_secs(40);
/// The request timeout of every other call.
const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// A client for one bot. The base URL is a constructor argument so tests point it at a mock.
#[derive(Clone)]
pub struct BotApi {
    client: reqwest::Client,
    /// `https://api.telegram.org`, without a trailing slash.
    base: String,
    token: String,
}

impl std::fmt::Debug for BotApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotApi")
            .field("base", &self.base)
            .field("token", &"***")
            .finish()
    }
}

#[derive(Serialize)]
struct GetUpdates<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<i64>,
    timeout: u64,
    allowed_updates: &'a [&'a str],
}

impl BotApi {
    /// A client for `token` against the Bot API at `base`.
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: base.trim_end_matches('/').to_string(),
            token: token.trim().to_string(),
        }
    }

    /// One long poll: the raw updates from `offset` on (all unconfirmed ones when `None`).
    /// They stay JSON so one update that does not parse cannot fail the whole batch: the
    /// poller reads each alone.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails; the text never holds the token.
    pub async fn get_updates(
        &self,
        offset: Option<i64>,
    ) -> Result<Vec<serde_json::Value>, ChatError> {
        let body = GetUpdates {
            offset,
            timeout: POLL_TIMEOUT_SECS,
            allowed_updates: &["message", "callback_query"],
        };
        self.call("getUpdates", &body, POLL_REQUEST_TIMEOUT).await
    }

    /// The download path of a file, from its id.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails, or [`ChatError::Refused`] when Telegram gives no path
    /// (the file is over the Bot API's limit).
    pub async fn get_file(&self, file_id: &str) -> Result<String, ChatError> {
        let body = serde_json::json!({ "file_id": file_id });
        let info: FileInfo = self.call("getFile", &body, CALL_TIMEOUT).await?;
        info.file_path
            .ok_or_else(|| ChatError::Refused("telegram: getFile gave no file path".to_string()))
    }

    /// The bytes behind a path from [`BotApi::get_file`], at most [`MAX_FILE_BYTES`].
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the download fails or the file is over the limit.
    pub async fn download(&self, file_path: &str) -> Result<Vec<u8>, ChatError> {
        let url = format!("{}/file/bot{}/{}", self.base, self.token, file_path);
        let mut response = self
            .client
            .get(url)
            .timeout(POLL_REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| transport("file download", e))?;
        let status = response.status();
        if !status.is_success() {
            return Err(status_error("file download", status.as_u16(), None));
        }
        let limit = MAX_FILE_BYTES;
        if response.content_length().is_some_and(|len| len > limit) {
            return Err(too_large());
        }
        // Stream with a running cap: a body with no (or a wrong) length is cut off at the
        // limit instead of being read whole.
        let mut bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| transport("file download", e))?
        {
            if bytes.len() as u64 + chunk.len() as u64 > limit {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Sends a plain-text message (no parse mode); used for short notices.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn send_plain(&self, chat_id: i64, text: &str) -> Result<(), ChatError> {
        let body = serde_json::json!({ "chat_id": chat_id, "text": text });
        let _: serde_json::Value = self.call("sendMessage", &body, CALL_TIMEOUT).await?;
        Ok(())
    }

    /// Shows the chat's "typing…" state (`sendChatAction` with the `typing` action).
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails; the text never holds the token.
    pub async fn send_typing(&self, chat_id: i64) -> Result<(), ChatError> {
        let body = serde_json::json!({ "chat_id": chat_id, "action": "typing" });
        let _: serde_json::Value = self.call("sendChatAction", &body, CALL_TIMEOUT).await?;
        Ok(())
    }

    /// Sends an HTML-formatted message and returns its id. `reply_to` threads it under an
    /// earlier message (sent without the thread when that message is gone); `markup` is an
    /// inline keyboard from [`inline_keyboard`].
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails: 4xx other than 429 is `Refused`, the rest `Temporary`.
    pub async fn send_message(
        &self,
        chat_id: i64,
        html: &str,
        reply_to: Option<i64>,
        markup: Option<serde_json::Value>,
    ) -> Result<i64, ChatError> {
        let mut body = serde_json::json!({
            "chat_id": chat_id,
            "text": html,
            "parse_mode": "HTML",
        });
        if let Some(markup) = markup {
            body["reply_markup"] = markup;
        }
        if let Some(id) = reply_to {
            body["reply_parameters"] = reply_parameters(id);
        }
        let sent: Sent = self.call("sendMessage", &body, CALL_TIMEOUT).await?;
        Ok(sent.message_id)
    }

    /// Sends a photo (no caption) and returns the message id.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn send_photo(
        &self,
        chat_id: i64,
        bytes: Vec<u8>,
        name: &str,
        reply_to: Option<i64>,
    ) -> Result<i64, ChatError> {
        let part = reqwest::multipart::Part::bytes(bytes).file_name(name.to_string());
        let mut form = reqwest::multipart::Form::new()
            .text("chat_id", chat_id.to_string())
            .part("photo", part);
        if let Some(id) = reply_to {
            form = form.text("reply_parameters", reply_parameters(id).to_string());
        }
        let url = format!("{}/bot{}/sendPhoto", self.base, self.token);
        let request = self.client.post(url).multipart(form).timeout(CALL_TIMEOUT);
        let sent: Sent = self.finish("sendPhoto", request).await?;
        Ok(sent.message_id)
    }

    /// Sets the reactions on a message to `emoji` (replacing the whole list), or clears
    /// them with `None`.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn set_reaction(
        &self,
        chat_id: i64,
        message_id: i64,
        emoji: Option<&str>,
    ) -> Result<(), ChatError> {
        let reaction: Vec<serde_json::Value> = emoji
            .map(|e| serde_json::json!({ "type": "emoji", "emoji": e }))
            .into_iter()
            .collect();
        let body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reaction": reaction,
        });
        let _: serde_json::Value = self.call("setMessageReaction", &body, CALL_TIMEOUT).await?;
        Ok(())
    }

    /// Replaces a message's text (HTML) and its inline keyboard (`markup` from
    /// [`inline_keyboard`]; an empty keyboard removes the buttons). "Message is not modified"
    /// counts as done.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn edit_message_text(
        &self,
        chat_id: i64,
        message_id: i64,
        html: &str,
        markup: serde_json::Value,
    ) -> Result<(), ChatError> {
        let body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": html,
            "parse_mode": "HTML",
            "reply_markup": markup,
        });
        self.edit_call("editMessageText", &body).await
    }

    /// Replaces only a message's inline keyboard, keeping its text. "Message is not modified"
    /// counts as done.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn edit_message_reply_markup(
        &self,
        chat_id: i64,
        message_id: i64,
        markup: serde_json::Value,
    ) -> Result<(), ChatError> {
        let body = serde_json::json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "reply_markup": markup,
        });
        self.edit_call("editMessageReplyMarkup", &body).await
    }

    /// An edit call: Telegram's "message is not modified" refusal means the message already
    /// looks as asked, which is success.
    async fn edit_call(&self, method: &str, body: &serde_json::Value) -> Result<(), ChatError> {
        let result: Result<serde_json::Value, ChatError> =
            self.call(method, body, CALL_TIMEOUT).await;
        match result {
            Ok(_) => Ok(()),
            Err(ChatError::Refused(m)) if m.contains("message is not modified") => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Answers a button press (stops the spinner); `text` shows as a short notice at the top
    /// of the chat (Telegram's limit is 200 characters).
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn answer_callback_query(
        &self,
        callback_id: &str,
        text: Option<&str>,
    ) -> Result<(), ChatError> {
        let mut body = serde_json::json!({ "callback_query_id": callback_id });
        if let Some(text) = text {
            body["text"] = text.into();
            body["show_alert"] = false.into();
        }
        let _: serde_json::Value = self
            .call("answerCallbackQuery", &body, CALL_TIMEOUT)
            .await?;
        Ok(())
    }

    /// Sets the bot's command menu to `(name, description)` pairs.
    ///
    /// # Errors
    ///
    /// [`ChatError`] when the call fails.
    pub async fn set_my_commands(&self, commands: &[(String, String)]) -> Result<(), ChatError> {
        let list: Vec<serde_json::Value> = commands
            .iter()
            .map(|(c, d)| serde_json::json!({ "command": c, "description": d }))
            .collect();
        let body = serde_json::json!({ "commands": list });
        let _: serde_json::Value = self.call("setMyCommands", &body, CALL_TIMEOUT).await?;
        Ok(())
    }

    /// One JSON call to `method`, returning the envelope's `result`.
    async fn call<B: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<T, ChatError> {
        let url = format!("{}/bot{}/{}", self.base, self.token, method);
        let request = self.client.post(url).json(body).timeout(timeout);
        self.finish(method, request).await
    }

    /// Sends `request` and reads the envelope.
    async fn finish<T: DeserializeOwned>(
        &self,
        method: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<T, ChatError> {
        let response = request.send().await.map_err(|e| transport(method, e))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| transport(method, e))?;
        let envelope: Option<Envelope<T>> = serde_json::from_str(&text).ok();
        match envelope {
            Some(Envelope {
                ok: true,
                result: Some(result),
                ..
            }) => Ok(result),
            Some(Envelope { description, .. }) => Err(status_error(
                method,
                status.as_u16(),
                description.as_deref(),
            )),
            None => Err(status_error(method, status.as_u16(), None)),
        }
    }
}

/// The `reply_markup` of rows of `(label, callback_data)` buttons: an inline keyboard. No rows
/// is the empty keyboard, which removes the buttons of an edited message.
pub fn inline_keyboard(rows: &[Vec<(String, String)>]) -> serde_json::Value {
    let rows: Vec<Vec<serde_json::Value>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|(text, data)| serde_json::json!({ "text": text, "callback_data": data }))
                .collect()
        })
        .collect();
    serde_json::json!({ "inline_keyboard": rows })
}

/// The `reply_parameters` object: thread under `message_id`, and send anyway when it is gone.
fn reply_parameters(message_id: i64) -> serde_json::Value {
    serde_json::json!({ "message_id": message_id, "allow_sending_without_reply": true })
}

/// The part of a sent message the gateway keeps.
#[derive(serde::Deserialize)]
struct Sent {
    message_id: i64,
}

/// The refusal for a file past the limit.
fn too_large() -> ChatError {
    ChatError::Refused("telegram: the file is larger than the limit".to_string())
}

/// A transport failure, with the URL (and so the token) stripped.
fn transport(method: &str, error: reqwest::Error) -> ChatError {
    ChatError::Temporary(format!("telegram {method}: {}", error.without_url()))
}

/// An answer that was not `ok`: 4xx other than 429 is a refusal, everything else may pass.
fn status_error(method: &str, status: u16, description: Option<&str>) -> ChatError {
    let detail = description.unwrap_or("no description");
    let message = format!("telegram {method}: HTTP {status}: {detail}");
    if (400..500).contains(&status) && status != 429 {
        ChatError::Refused(message)
    } else {
        ChatError::Temporary(message)
    }
}
