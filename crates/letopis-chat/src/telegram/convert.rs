//! Pure mapping of a Telegram message into what the poller needs: who it is for, its text and
//! which files to download. No I/O here.

use jiff::Timestamp;
use letopis_core::chat::{ButtonAction, ChannelRef, Inbound, InteractionRef, MessageRef};

use super::channel_ref;
use super::types::{CallbackQuery, Message};

/// MIME type of a file whose type Telegram did not say.
const UNKNOWN_MIME: &str = "application/octet-stream";
/// Name of a file whose name Telegram did not say.
const UNKNOWN_NAME: &str = "file";
/// Telegram's voice notes are OGG/Opus.
const VOICE_MIME: &str = "audio/ogg";

/// One file to download for a message.
#[derive(Debug, Clone, PartialEq)]
pub struct Media {
    /// The id `getFile` takes.
    pub file_id: String,
    /// The size Telegram reports, when it does.
    pub size: Option<u64>,
    /// MIME type.
    pub mime: String,
    /// File name.
    pub name: String,
    /// A voice note (not just any audio file).
    pub voice: bool,
    /// Duration in seconds, for voice notes and audio.
    pub duration_secs: Option<f64>,
}

/// An owner's message, ready for downloading its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    /// The private chat, `telegram:<chat id>`.
    pub channel: ChannelRef,
    /// The message itself.
    pub message: MessageRef,
    /// The text, or the caption of a media message.
    pub text: String,
    /// When it was sent.
    pub at: Timestamp,
    /// The files to download.
    pub media: Vec<Media>,
}

/// The user's private-chat message as [`Parsed`]; `None` for anything else: another sender, a
/// group or channel, or a message
/// with neither text nor a file Letopis reads.
pub fn parse(message: &Message, owner_id: i64) -> Option<Parsed> {
    let from_owner = message.from.as_ref().is_some_and(|u| u.id == owner_id);
    if !from_owner || message.chat.kind != "private" {
        tracing::debug!("telegram: ignoring a message that is not the owner's private chat");
        return None;
    }
    let text = message
        .text
        .as_deref()
        .or(message.caption.as_deref())
        .unwrap_or_default()
        .to_string();
    let media = media_of(message);
    if text.trim().is_empty() && media.is_empty() {
        tracing::debug!("telegram: ignoring a message with no text or readable file");
        return None;
    }
    let at = Timestamp::from_second(message.date).ok()?;
    let channel = channel_ref(message.chat.id);
    Some(Parsed {
        message: MessageRef {
            channel: channel.clone(),
            id: message.message_id.to_string(),
        },
        channel,
        text,
        at,
        media,
    })
}

/// The files a message carries: a voice note, an audio file, the largest photo size, a document.
fn media_of(message: &Message) -> Vec<Media> {
    let mut out = Vec::new();
    if let Some(voice) = &message.voice {
        out.push(Media {
            file_id: voice.file_id.clone(),
            size: voice.file_size,
            mime: voice.mime_type.clone().unwrap_or_else(|| VOICE_MIME.into()),
            name: "voice.ogg".to_string(),
            voice: true,
            duration_secs: voice.duration,
        });
    }
    if let Some(audio) = &message.audio {
        out.push(Media {
            file_id: audio.file_id.clone(),
            size: audio.file_size,
            mime: audio
                .mime_type
                .clone()
                .unwrap_or_else(|| UNKNOWN_MIME.into()),
            name: audio
                .file_name
                .clone()
                .unwrap_or_else(|| UNKNOWN_NAME.into()),
            voice: false,
            duration_secs: audio.duration,
        });
    }
    let largest = message
        .photo
        .iter()
        .flatten()
        .max_by_key(|size| u64::from(size.width) * u64::from(size.height));
    if let Some(photo) = largest {
        out.push(Media {
            file_id: photo.file_id.clone(),
            size: photo.file_size,
            mime: "image/jpeg".to_string(),
            name: "photo.jpg".to_string(),
            voice: false,
            duration_secs: None,
        });
    }
    if let Some(document) = &message.document {
        out.push(Media {
            file_id: document.file_id.clone(),
            size: document.file_size,
            mime: document
                .mime_type
                .clone()
                .unwrap_or_else(|| UNKNOWN_MIME.into()),
            name: document
                .file_name
                .clone()
                .unwrap_or_else(|| UNKNOWN_NAME.into()),
            voice: false,
            duration_secs: None,
        });
    }
    out
}

/// What a button press turns into.
#[derive(Debug, Clone, PartialEq)]
pub enum Press {
    /// Not the user's, or not in the user's private chat: dropped without an answer.
    Ignore,
    /// The user's, but the button is no longer valid (unreadable data, or the message is gone
    /// or too old): answer the callback `id` with the notice and send nothing on.
    Invalid {
        /// The callback query to answer.
        id: String,
    },
    /// A button press for the handler.
    Button(Inbound),
}

/// A `callback_query` as a [`Press`]. The interaction is `telegram:<callback id>` with the
/// chat id as its token.
pub fn parse_callback(query: &CallbackQuery, owner_id: i64) -> Press {
    if query.from.id != owner_id {
        tracing::debug!("telegram: ignoring a button press from someone else");
        return Press::Ignore;
    }
    let invalid = || Press::Invalid {
        id: query.id.clone(),
    };
    let Some(message) = query
        .message
        .as_ref()
        .filter(|m| m.date != 0 && m.chat.kind == "private")
    else {
        return invalid();
    };
    let Some(action) = query.data.as_deref().and_then(ButtonAction::decode) else {
        return invalid();
    };
    let channel = channel_ref(message.chat.id);
    Press::Button(Inbound::Button {
        message: MessageRef {
            channel: channel.clone(),
            id: message.message_id.to_string(),
        },
        channel,
        action,
        interaction: InteractionRef {
            id: format!("telegram:{}", query.id),
            token: message.chat.id.to_string(),
        },
    })
}
