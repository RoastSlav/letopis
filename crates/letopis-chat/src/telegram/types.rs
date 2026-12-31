//! The parts of the Bot API's JSON that Letopis reads. Unknown fields are ignored.

use serde::Deserialize;

/// One entry of a `getUpdates` answer.
#[derive(Debug, Clone, Deserialize)]
pub struct Update {
    /// The update's id; the next poll asks for `update_id + 1`.
    pub update_id: i64,
    /// A new message, when the update is one.
    pub message: Option<Message>,
    /// A press of an inline button, when the update is one.
    pub callback_query: Option<CallbackQuery>,
}

/// A press of an inline button.
#[derive(Debug, Clone, Deserialize)]
pub struct CallbackQuery {
    /// The id `answerCallbackQuery` takes.
    pub id: String,
    /// Who pressed.
    pub from: User,
    /// The message the button is under. An inaccessible (too old) one has a date of 0.
    pub message: Option<Message>,
    /// The button's `callback_data`.
    pub data: Option<String>,
}

/// A Telegram message.
#[derive(Debug, Clone, Deserialize)]
pub struct Message {
    /// The message id, unique within its chat.
    pub message_id: i64,
    /// Unix seconds.
    pub date: i64,
    /// The sender (absent in channels).
    pub from: Option<User>,
    /// The chat it was sent in.
    pub chat: Chat,
    /// The text of a text message.
    pub text: Option<String>,
    /// The caption of a media message.
    pub caption: Option<String>,
    /// A voice note.
    pub voice: Option<Voice>,
    /// An audio file.
    pub audio: Option<Audio>,
    /// A photo, as several sizes.
    pub photo: Option<Vec<PhotoSize>>,
    /// Any other file.
    pub document: Option<Document>,
}

/// A Telegram user.
#[derive(Debug, Clone, Deserialize)]
pub struct User {
    /// The user id.
    pub id: i64,
}

/// A Telegram chat.
#[derive(Debug, Clone, Deserialize)]
pub struct Chat {
    /// The chat id (a private chat's id equals the user's id).
    pub id: i64,
    /// `private`, `group`, `supergroup` or `channel`.
    #[serde(rename = "type")]
    pub kind: String,
}

/// A voice note (OGG/Opus).
#[derive(Debug, Clone, Deserialize)]
pub struct Voice {
    /// The id `getFile` takes.
    pub file_id: String,
    /// Length in seconds.
    pub duration: Option<f64>,
    /// MIME type.
    pub mime_type: Option<String>,
    /// Size in bytes.
    pub file_size: Option<u64>,
}

/// An audio file.
#[derive(Debug, Clone, Deserialize)]
pub struct Audio {
    /// The id `getFile` takes.
    pub file_id: String,
    /// Length in seconds.
    pub duration: Option<f64>,
    /// MIME type.
    pub mime_type: Option<String>,
    /// File name.
    pub file_name: Option<String>,
    /// Size in bytes.
    pub file_size: Option<u64>,
}

/// One size of a photo.
#[derive(Debug, Clone, Deserialize)]
pub struct PhotoSize {
    /// The id `getFile` takes.
    pub file_id: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Size in bytes.
    pub file_size: Option<u64>,
}

/// A general file.
#[derive(Debug, Clone, Deserialize)]
pub struct Document {
    /// The id `getFile` takes.
    pub file_id: String,
    /// File name.
    pub file_name: Option<String>,
    /// MIME type.
    pub mime_type: Option<String>,
    /// Size in bytes.
    pub file_size: Option<u64>,
}

/// The answer of `getFile`: where to download from.
#[derive(Debug, Clone, Deserialize)]
pub struct FileInfo {
    /// The path under the file base URL (absent when the file is too big).
    pub file_path: Option<String>,
}

/// The Bot API's envelope around every answer.
#[derive(Debug, Deserialize)]
pub(crate) struct Envelope<T> {
    /// Whether the call worked.
    pub ok: bool,
    /// The answer when it did.
    pub result: Option<T>,
    /// The reason when it did not.
    pub description: Option<String>,
}
