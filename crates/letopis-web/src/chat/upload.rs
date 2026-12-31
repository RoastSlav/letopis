//! The upload and the file routes: `POST /chat/upload` takes one file as
//! `multipart/form-data` — the caption and the recording's length are fields of the
//! form, never of the URL, so a proxy's access log never carries the user's words —
//! and `GET /chat/file/{sha}` serves an answer's picture. Nothing here is logged but
//! the route, the status and a byte count (no file name, no caption, no
//! message text).

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::Extension;
use axum::extract::Multipart;
use axum::extract::Path;
use axum::extract::State;
use axum::extract::multipart::Field;
use axum::extract::multipart::MultipartRejection;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use letopis_core::chat::InboundFile;
use letopis_core::error::FileError;
use letopis_engine::api_writes::MAX_TEXT_CHARS;

use crate::chat::json;
use crate::csrf;
use crate::session_mw::Current;
use crate::state::WebState;

/// The upload's body limit: the file's [`MAX_FILE_BYTES`] plus 64 KiB for the rest
/// of the form. Going over either one is the same `413`.
const UPLOAD_BODY_LIMIT: usize = MAX_FILE_BYTES + 64 * 1024;

/// The file's own cap: 12 MiB.
const MAX_FILE_BYTES: usize = 12 * 1024 * 1024;

/// The 413 of a file over the cap, and of a form over the body limit: one sentence
/// for both, so the answer never says which cap was hit.
const OVER_LIMIT: &str = "file is over 12 MiB";

/// The file name a part without one gets.
const DEFAULT_FILE_NAME: &str = "file";

/// The longest file name, in characters.
const MAX_NAME_CHARS: usize = 120;

/// The longest recording, in seconds.
const MAX_DURATION_SECS: f64 = 600.0;

/// The longest a recording's length may be written: a number from 0 to
/// [`MAX_DURATION_SECS`] needs at most that many characters.
const MAX_DURATION_CHARS: usize = 32;

/// The longest the message key may be written: a UUID is 36 characters.
const MAX_KEY_CHARS: usize = 36;

/// The structured types the intake reads as documents (`enrich.rs`): the rest of the
/// accepted mimes are `audio/`, `image/` and `text/`.
const DOCUMENT_TYPES: &[&str] = &["application/json", "application/xml", "application/x-yaml"];

/// One form's parts, read: the file with its name and mime, the caption and the
/// recording's length as it was written, and the message key.
struct Form {
    /// The file part's name.
    name: String,
    /// The part's content type, empty when the part carries none.
    mime: String,
    /// The file's bytes.
    bytes: Vec<u8>,
    /// The caption, as typed; `None` when the form carries no caption field.
    caption: Option<String>,
    /// The recording's length, as written; `None` when the field is absent.
    duration: Option<String>,
    /// The browser's message key, as written; `None` when the field is absent.
    key: Option<String>,
}

/// The two routes of this module, with the upload's own body limit.
pub fn routes() -> Router<WebState> {
    Router::new().route("/chat/file/{sha}", get(file)).merge(
        Router::new()
            .route("/chat/upload", post(upload))
            .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT)),
    )
}

/// `POST /chat/upload`: one `multipart/form-data` form — the field `file` (exactly
/// one, its name and content type from the part), `caption`, `duration` and `key`, text fields, all optional. The file goes through the same intake as a
/// typed message (helper), the caption as its text. A missing or a second
/// `file`, a repeated or an unknown field, a broken body, a name, a caption, a
/// duration or a key the rules refuse is `400`; a mime the intake cannot use is
/// `415`; a file over [`MAX_FILE_BYTES`] or a form over the body limit is the same
/// `413`.
async fn upload(
    State(state): State<WebState>,
    Extension(current): Extension<Current>,
    headers: HeaderMap,
    body: Result<Multipart, MultipartRejection>,
) -> Response {
    if csrf::check(&current, json::csrf_header(&headers)).is_err() {
        return json::stale();
    }
    let Some(inbound) = state.chat() else {
        return json::not_running();
    };
    let Ok(body) = body else {
        return json::bad_body();
    };
    let mut form = match read_form(body).await {
        Ok(form) => form,
        Err(refused) => return refused,
    };
    let name = match name(&form) {
        Ok(name) => name,
        Err(refused) => return refused,
    };
    let duration = match duration(&form) {
        Ok(duration) => duration,
        Err(refused) => return refused,
    };
    let key = match crate::chat::routes::message_key(form.key) {
        Ok(key) => key,
        Err(refused) => return refused,
    };
    if form.bytes.is_empty() {
        return json::error(StatusCode::BAD_REQUEST, "the file is empty");
    }
    let Some(mime) = mime(&form.mime) else {
        return json::error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "that file type is not accepted",
        );
    };
    let file = InboundFile {
        name: Some(name),
        mime: mime.clone(),
        bytes: std::mem::take(&mut form.bytes),
        voice: mime.starts_with("audio/"),
        duration_secs: duration,
    };
    let size = file.bytes.len();
    let caption = form.caption.unwrap_or_default();
    let inbound = inbound.clone();
    let channel = json::channel();
    let row = match tokio::spawn(async move {
        inbound
            .send(&channel, &caption, vec![file], key.as_deref())
            .await
    })
    .await
    {
        Ok(Ok(row)) => row,
        Ok(Err(error)) => return crate::chat::routes::send_failure(&error),
        Err(_) => {
            return crate::chat::routes::task_died("upload", "could not save the message");
        }
    };
    tracing::debug!(size, "web: chat upload");
    json::created(json::message_json(&row))
}

/// The form's parts, read in the order they come: `caption`, `duration` and `key`
/// are text, `file` is the one file. A text field is read in chunks and its read
/// stops as soon as it passes its own cap, so a long caption never fills memory.
async fn read_form(mut body: Multipart) -> Result<Form, Response> {
    let mut name: Option<String> = None;
    let mut mime = String::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut caption: Option<String> = None;
    let mut duration: Option<String> = None;
    let mut key: Option<String> = None;
    while let Some(mut field) = body.next_field().await.map_err(field_failure)? {
        match field.name() {
            Some("caption") => {
                if caption.is_some() {
                    return Err(repeated("caption"));
                }
                caption = Some(match text_of(&mut field, MAX_TEXT_CHARS).await {
                    Ok(text) => text,
                    Err(TextError::Overlong) => return Err(caption_overlong()),
                    Err(TextError::Refused(refused)) => return Err(refused),
                });
            }
            Some("duration") => {
                if duration.is_some() {
                    return Err(repeated("duration"));
                }
                duration = Some(match text_of(&mut field, MAX_DURATION_CHARS).await {
                    Ok(text) => text,
                    Err(TextError::Overlong) => return Err(duration_refused()),
                    Err(TextError::Refused(refused)) => return Err(refused),
                });
            }
            Some("key") => {
                if key.is_some() {
                    return Err(repeated("key"));
                }
                key = Some(match text_of(&mut field, MAX_KEY_CHARS).await {
                    Ok(text) => text,
                    Err(TextError::Overlong) => return Err(key_refused()),
                    Err(TextError::Refused(refused)) => return Err(refused),
                });
            }
            Some("file") => {
                if name.is_some() {
                    return Err(repeated("file"));
                }
                name = Some(
                    field
                        .file_name()
                        .filter(|file_name| !file_name.is_empty())
                        .unwrap_or(DEFAULT_FILE_NAME)
                        .to_string(),
                );
                mime = field.content_type().unwrap_or_default().to_string();
                bytes = file_bytes(&mut field).await?;
            }
            _ => return Err(json::bad_body()),
        }
    }
    let Some(name) = name else {
        return Err(json::error(StatusCode::BAD_REQUEST, "a file is missing"));
    };
    Ok(Form {
        name,
        mime,
        bytes,
        caption,
        duration,
        key,
    })
}

/// One text field's value: the bytes first, then one decode at the end, so a chunk
/// that ends inside a character cannot corrupt it. The read
/// stops as soon as the bytes pass `max_chars * 4` — more than `max_chars` characters
/// can need — and the character count is checked on the trimmed text, as `send` does.
/// Bytes that are not UTF-8 are the broken body's `400`.
async fn text_of(field: &mut Field<'_>, max_chars: usize) -> Result<String, TextError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(field_failure)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > max_chars.saturating_mul(4) {
            return Err(TextError::Overlong);
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| TextError::Refused(json::bad_body()))?;
    if text.trim().chars().count() > max_chars {
        return Err(TextError::Overlong);
    }
    Ok(text)
}

/// The file part's bytes, read in chunks, `Err` with the `413` as soon as they pass
/// [`MAX_FILE_BYTES`].
async fn file_bytes(field: &mut Field<'_>) -> Result<Vec<u8>, Response> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(field_failure)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > MAX_FILE_BYTES {
            return Err(json::error(StatusCode::PAYLOAD_TOO_LARGE, OVER_LIMIT));
        }
    }
    Ok(bytes)
}

/// A part that could not be read: over the body limit is the `413` of
/// [`OVER_LIMIT`], anything else the `400` — multer's own text never reaches the
/// page.
fn field_failure(error: axum::extract::multipart::MultipartError) -> Response {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        return json::error(StatusCode::PAYLOAD_TOO_LARGE, OVER_LIMIT);
    }
    json::bad_body()
}

/// Why a text field's read stopped: the part could not be read (the refusal the
/// caller answers), or the field passed its own cap while reading.
enum TextError {
    /// The part could not be read: the caller's own refusal.
    Refused(Response),
    /// The field passed its own cap.
    Overlong,
}

impl From<Response> for TextError {
    fn from(response: Response) -> Self {
        Self::Refused(response)
    }
}

/// A field the form carries twice: the `400` naming it.
fn repeated(field: &str) -> Response {
    json::error(StatusCode::BAD_REQUEST, &format!("{field} is repeated"))
}

/// The caption's cap: the `400` naming `caption`.
fn caption_overlong() -> Response {
    json::error(
        StatusCode::BAD_REQUEST,
        &format!("caption is over {MAX_TEXT_CHARS} characters"),
    )
}

/// The recording's length: the `400` naming `duration`.
fn duration_refused() -> Response {
    json::error(
        StatusCode::BAD_REQUEST,
        &format!("duration is not a number between 0 and {MAX_DURATION_SECS} seconds"),
    )
}

/// The message key's refusal: not a UUID, or longer than a UUID can be.
fn key_refused() -> Response {
    json::error(StatusCode::BAD_REQUEST, json::BAD_KEY)
}

/// `GET /chat/file/{sha}`: an answer's picture from the file store, only when its
/// bytes start with an image signature. The sha must be 64 lowercase hex characters
/// (the URL is never built from free text) and the store also holds audio
/// and documents, which this route never serves. A file the store does not hold, or
/// one that is not an image, is `404`; a store that failed is the fixed `500` with
/// the cause to the log.
async fn file(State(state): State<WebState>, Path(sha): Path<String>) -> Response {
    if state.chat().is_none() {
        return json::not_running();
    }
    if !json::is_sha(&sha) {
        return json::no_file();
    }
    match state.deps.files.get(&sha).await {
        Ok(bytes) => match json::image_type(&bytes) {
            Some(mime) => json::image_response(mime, bytes),
            None => json::no_file(),
        },
        Err(FileError::NotFound(_)) => json::no_file(),
        Err(error) => {
            tracing::warn!("web: chat file read failed: {error}");
            json::error(StatusCode::INTERNAL_SERVER_ERROR, "could not read the file")
        }
    }
}

/// The upload's file name: at most [`MAX_NAME_CHARS`] characters, none of them a
/// control character, `/` or `\` — a name may not fake a second line of the row or
/// a path. `400` naming `name` for anything else.
fn name(form: &Form) -> Result<String, Response> {
    if form.name.chars().count() > MAX_NAME_CHARS {
        return Err(json::error(
            StatusCode::BAD_REQUEST,
            &format!("name is over {MAX_NAME_CHARS} characters"),
        ));
    }
    if form
        .name
        .chars()
        .any(|c| c.is_control() || c == '/' || c == '\\')
    {
        return Err(json::error(
            StatusCode::BAD_REQUEST,
            "name has a character that is not allowed",
        ));
    }
    Ok(form.name.clone())
}

/// The recording's length: a finite number of seconds from 0 to
/// [`MAX_DURATION_SECS`]. Absent is `None` (the source said nothing); anything else
/// that is not that is the `400` naming `duration`.
fn duration(form: &Form) -> Result<Option<f64>, Response> {
    let Some(raw) = form.duration.as_deref() else {
        return Ok(None);
    };
    let secs: f64 = raw.trim().parse().map_err(|_| duration_refused())?;
    if !secs.is_finite() || !(0.0..=MAX_DURATION_SECS).contains(&secs) {
        return Err(duration_refused());
    }
    Ok(Some(secs))
}

/// The part's mime: cut at the first `;`, trimmed and lowercased, with the shape a
/// media type may have and one of the types the intake can use. `None` for a part
/// with no content type, a bad shape or a type it cannot use — the `415` of both.
fn mime(raw: &str) -> Option<String> {
    let mime = raw.split(';').next()?.trim().to_ascii_lowercase();
    if !shape(&mime) {
        return None;
    }
    let (kind, _) = mime.split_once('/')?;
    (matches!(kind, "audio" | "image" | "text") || DOCUMENT_TYPES.contains(&mime.as_str()))
        .then_some(mime)
}

/// Whether `mime` is `<type>/<subtype>`, both 1-64 characters of `[a-z0-9.+-]` and
/// starting with one of them: the shape checked by hand, no regex, no word list.
fn shape(mime: &str) -> bool {
    let Some((kind, subtype)) = mime.split_once('/') else {
        return false;
    };
    part(kind) && part(subtype)
}

/// One half of a media type: 1-64 characters, the first of `[a-z0-9]`, the rest of
/// `[a-z0-9.+-]`.
fn part(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
        && text.chars().count() <= 64
}
