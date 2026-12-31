//! The upload: one recording to the hub's `POST /v1/voice` with the bearer token, and
//! the outbox sender that drives every unsent recording through it. A file is deleted
//! only after a 201 whose body was read; on every failure it simply stays in the
//! outbox — nothing is renamed or replaced. The sender holds an exclusive `try_lock`
//! on the wav while it uploads, so a file is never sent twice at once. A recording
//! the hub took but the sender could not remove keeps a marker line ([`SENT_MARKER`]):
//! no later run sends it again — the run names it and the user deletes it.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::config::TokenRef;
use crate::ptt::wav_seconds;

/// The request timeout for one upload: 300 s of audio is 9.6 MB, and Wi-Fi may be slow.
pub const TIMEOUT: Duration = Duration::from_secs(120);

/// Why an upload failed. No variant carries a token value or a response body: secrets
/// are never printed, and a 4xx body may carry client content.
#[derive(Debug, Error)]
pub enum UploadError {
    /// The token file could not be read.
    #[error("token file {}: {source}", path.display())]
    TokenFile {
        /// The token file's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// The token's environment variable is not set.
    #[error("token env {0} is not set")]
    TokenEnv(String),
    /// The token reference resolved to an empty value (`file` or `env`).
    #[error("token is empty ({0})")]
    TokenEmpty(&'static str),
    /// The CA cert file could not be read.
    #[error("ca_cert {}: {source}", path.display())]
    CaCertRead {
        /// The CA cert's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// The CA cert is not a PEM certificate.
    #[error("ca_cert {}: {source}", path.display())]
    CaCert {
        /// The CA cert's path.
        path: PathBuf,
        /// The parse error.
        source: reqwest::Error,
    },
    /// The HTTP client could not be built.
    #[error("http client: {0}")]
    Client(reqwest::Error),
    /// The recording could not be read or locked.
    #[error("cannot read the recording {}: {source}", path.display())]
    Read {
        /// The recording's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: io::Error,
    },
    /// The hub could not be reached: a network error or the timeout.
    #[error("Hub unreachable")]
    Unreachable,
    /// The hub answered 413: the recording is too large for it.
    #[error("Recording too large for the hub")]
    TooLarge,
    /// The hub answered 401 or 403: the token is refused.
    #[error("Hub refused the token")]
    RefusedToken,
    /// The hub answered another status. The status only, never the body.
    #[error("Hub error {0}")]
    Status(u16),
    /// The hub answered 201 with a body that is not the expected JSON.
    #[error("the hub's answer was not the expected JSON")]
    BadAnswer,
}

/// The hub's answer to an accepted recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    /// The capture's id.
    pub capture: String,
    /// The conversation's highest `seq` before the capture was taken.
    pub after: i64,
}

/// What one send ended with.
#[derive(Debug)]
pub enum Outcome {
    /// The hub took it (201, body read): the wav is deleted.
    Sent(Sent),
    /// The hub took it (201, body read) but the file could not be removed: it was
    /// sent — resending it would duplicate; the user deletes it.
    SentButNotRemoved(Sent, PathBuf),
    /// Another sender holds the file, or it is gone: skipped, nothing sent.
    Locked,
    /// The hub answered 400 or 413: the wav stays, and the resend goes on with the
    /// next file, naming this one in its output.
    KeptPermanent(UploadError),
    /// Any other failure: the wav stays, and the run stops here.
    KeptStopping(UploadError),
}

/// Reads the token reference at upload time: the trimmed file contents or environment
/// value. The value never reaches an error text.
pub fn load_token(token: &TokenRef) -> Result<String, UploadError> {
    letopis_client::load_token(token).map_err(upload_fault)
}

/// Maps a shared token fault onto this crate's upload error: the texts stay the
/// crate's own.
fn upload_fault(fault: letopis_client::TokenFault) -> UploadError {
    match fault {
        letopis_client::TokenFault::File { path, source } => {
            UploadError::TokenFile { path, source }
        }
        letopis_client::TokenFault::Env(name) => UploadError::TokenEnv(name),
        letopis_client::TokenFault::Empty(kind) => UploadError::TokenEmpty(kind),
    }
}

/// Builds the upload client: the [`TIMEOUT`], and the CA cert added to the roots when
/// configured (the hub's private cert, when it has one). No redirects — a 307 must not post
/// the user's voice to another address — and no proxy: the hub is on the LAN. The
/// token is attached per request, never stored in the client.
pub fn build_client(ca_cert: Option<&Path>) -> Result<reqwest::Client, UploadError> {
    let builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy();
    let builder = letopis_client::add_ca_cert(builder, ca_cert).map_err(ca_cert_fault)?;
    builder.build().map_err(UploadError::Client)
}

/// Maps a shared CA cert fault onto this crate's upload error: the texts stay the
/// crate's own.
fn ca_cert_fault(fault: letopis_client::CaCertFault) -> UploadError {
    match fault {
        letopis_client::CaCertFault::Read { path, source } => {
            UploadError::CaCertRead { path, source }
        }
        letopis_client::CaCertFault::Parse { path, source } => UploadError::CaCert { path, source },
    }
}

/// The `Idempotency-Key` for one recording: the file's stem when every character
/// is ASCII graphic and it is 1 to 200 characters long — the shape the route's
/// key check accepts — else the sha256 of the audio in hex. A stem a control
/// character, a script or a length breaks would fail the request as unreachable
/// or be refused with a 400 and never sent, blocking everything behind it; the
/// sum is stable per recording, so a resend of the same bytes files once either
/// way.
fn upload_key(path: &Path, bytes: &[u8]) -> String {
    if let Some(stem) = path.file_stem().map(|stem| stem.to_string_lossy()) {
        let chars = stem.chars().count();
        if (1..=200).contains(&chars) && stem.chars().all(|c| c.is_ascii_graphic()) {
            return stem.into_owned();
        }
    }
    hex::encode(Sha256::digest(bytes))
}

/// Sends one recording: `POST {hub}/v1/voice?duration=<secs, 2 decimals>` with the
/// raw bytes, `Content-Type: audio/wav`, the bearer token and [`upload_key`]'s
/// `Idempotency-Key` — one attempt. The key is the file's stem when it is a valid
/// key, else the audio's sha256, so a resend of one file files once and no name
/// blocks the outbox. The sender holds an exclusive `try_lock` on the wav while it
/// uploads; a locked or missing file is skipped. The wav is deleted only after a
/// 201 whose body was read; on every failure it stays where it is. A recording the
/// hub took but could not be removed is marked in the file ([`SENT_MARKER`]) here,
/// the one place every sender passes: no run sends it again, and the user deletes it.
pub async fn send_wav(
    client: &reqwest::Client,
    hub: &str,
    token: &str,
    path: &Path,
    seconds: f64,
) -> Outcome {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Outcome::Locked,
        Err(error) => {
            return Outcome::KeptStopping(UploadError::Read {
                path: path.to_path_buf(),
                source: error,
            });
        }
    };
    // Never sent twice at once: the exclusive lock is held until the upload ends.
    // Only "held by another handle/process" counts as locked; any other lock error
    // is an error in words, not a skip.
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Outcome::Locked,
        Err(std::fs::TryLockError::Error(source)) => {
            return Outcome::KeptStopping(UploadError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    }
    // After the lock: the file must still be there under that name.
    if std::fs::metadata(path).is_err() {
        return Outcome::Locked;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return Outcome::KeptStopping(UploadError::Read {
                path: path.to_path_buf(),
                source: error,
            });
        }
    };
    let url = format!(
        "{}/v1/voice?duration={:.2}",
        hub.trim_end_matches('/'),
        seconds
    );
    let request = client
        .post(&url)
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "audio/wav")
        .header("Idempotency-Key", upload_key(path, &bytes));
    let response = match request.body(bytes).send().await {
        Ok(response) => response,
        Err(_) => return Outcome::KeptStopping(UploadError::Unreachable),
    };
    match response.status().as_u16() {
        201 => {}
        401 | 403 => return Outcome::KeptStopping(UploadError::RefusedToken),
        413 => return Outcome::KeptPermanent(UploadError::TooLarge),
        400 => return Outcome::KeptPermanent(UploadError::Status(400)),
        other => return Outcome::KeptStopping(UploadError::Status(other)),
    }
    // The body is read before anything is deleted: a 201 whose body never arrived
    // keeps the file, like every other failure.
    let body = match response.bytes().await {
        Ok(body) => body,
        Err(_) => return Outcome::KeptStopping(UploadError::Unreachable),
    };
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return Outcome::KeptStopping(UploadError::BadAnswer),
    };
    let Some(capture) = value
        .get("capture")
        .and_then(Value::as_str)
        .filter(|capture| !capture.is_empty())
    else {
        return Outcome::KeptStopping(UploadError::BadAnswer);
    };
    let Some(after) = value.get("after").and_then(Value::as_i64) else {
        return Outcome::KeptStopping(UploadError::BadAnswer);
    };
    let sent = Sent {
        capture: capture.to_string(),
        after,
    };
    // The file is gone only when the removal succeeds: a removal that fails never
    // suggests a resend — the recording was sent, and a resend would duplicate it.
    match std::fs::remove_file(path) {
        Ok(()) => Outcome::Sent(sent),
        Err(_) => {
            // Sent, but the file could not be removed: mark it here — the one
            // place every sender passes, stop's own recording included — so no
            // run sends it again; the user deletes it.
            mark_sent(path);
            Outcome::SentButNotRemoved(sent, path.to_path_buf())
        }
    }
}

/// The outbox's recordings, oldest first — `rec-<unix milliseconds>.wav` names sort
/// by time, and `*.part` scratch is ignored. Empty when the directory is missing.
/// A recording carrying the sent marker is not unsent: it was sent, the user
/// deletes the file.
pub fn unsent(outbox: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(outbox) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("wav"))
        .filter(|path| !sent_marker_present(path))
        .collect();
    files.sort();
    files
}

/// The marker a sent-but-not-removed recording keeps: the hub took it and the
/// file could not be deleted, so no later run sends it again — the user deletes
/// the file (the run names it, with the same text `stop` uses). Appended to the
/// end of the file: a directory without the write bit does not hide it, and a
/// writable file carries it even when the directory cannot be written.
const SENT_MARKER: &str = "letopis-desk: sent, delete this file";

/// Whether the recording carries the sent marker. The marker is appended to the
/// end of the file, so only the tail is read.
fn sent_marker_present(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let start = metadata.len().saturating_sub(512);
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut tail = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut tail).is_err() {
        return false;
    }
    String::from_utf8_lossy(&tail)
        .trim_end()
        .ends_with(SENT_MARKER)
}

/// Appends the marker to a recording the hub took but could not be removed: best
/// effort — a file that cannot be written stays sendable, and the run names it for
/// the user to delete anyway.
fn mark_sent(path: &Path) {
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = writeln!(file, "{SENT_MARKER}");
    }
}

/// What a resend run achieved.
#[derive(Debug)]
pub struct ResendReport {
    /// Recordings sent and deleted.
    pub sent: usize,
    /// `(file name, reason)` of the 400/413 recordings kept: the resend named each
    /// and went on with the next.
    pub kept: Vec<(String, String)>,
    /// Recordings the hub took but the sender could not remove: sent — counted in
    /// [`ResendReport::sent`], never sent again (the file carries the marker) —
    /// and the run names each with the stop text for the user to delete.
    pub left: Vec<PathBuf>,
    /// The failure that stopped the run, when one did.
    pub stopped: Option<UploadError>,
}

/// Sends every outbox recording, oldest first, one after the other: each is deleted
/// after its 201, a locked file is skipped, 400/413 is kept and named and the run goes
/// on with the next, any other failure stops it. A recording the hub took but the
/// sender could not remove is counted as sent, kept in [`ResendReport::left`] for the
/// run to name; [`send_wav`] marked it in the file, so no later run sends it again.
/// The answers are not followed (they are on the chat page); [`crate::follow`] does
/// that for a fresh upload only.
pub async fn send_all(
    client: &reqwest::Client,
    hub: &str,
    token: &str,
    outbox: &Path,
) -> ResendReport {
    let mut sent = 0;
    let mut kept = Vec::new();
    let mut left = Vec::new();
    for path in unsent(outbox) {
        let seconds = wav_seconds(
            std::fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
        );
        match send_wav(client, hub, token, &path, seconds).await {
            // Sent, whether or not the file could be removed: the hub took it. A
            // leftover carries the marker — no run sends it again — and the run
            // names it for the user to delete; the run goes on.
            Outcome::Sent(_) => sent += 1,
            Outcome::SentButNotRemoved(_, leftover) => {
                sent += 1;
                left.push(leftover);
            }
            // Another sender holds it: skipped, it stays for the next run.
            Outcome::Locked => {}
            Outcome::KeptPermanent(error) => kept.push((file_name(&path), error.to_string())),
            Outcome::KeptStopping(error) => {
                return ResendReport {
                    sent,
                    kept,
                    left,
                    stopped: Some(error),
                };
            }
        }
    }
    ResendReport {
        sent,
        kept,
        left,
        stopped: None,
    }
}

/// A path's file name, empty when it has none.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptt::tests::wav_bytes;
    use crate::tls;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// A client over [`TIMEOUT`], with the ring provider installed.
    fn client() -> reqwest::Client {
        tls::ring_provider();
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .expect("the client builds")
    }

    /// A wav of `bytes` bytes at `dir/name`.
    fn wav(dir: &Path, name: &str, bytes: u64) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, wav_bytes(bytes)).expect("write the wav");
        path
    }

    /// The 201 answer for one capture.
    fn accepted(capture: &str, after: i64) -> ResponseTemplate {
        ResponseTemplate::new(201)
            .set_body_string(format!(r#"{{"capture": "{capture}", "after": {after}}}"#))
    }

    /// A port nothing listens on, for the unreachable-hub tests.
    fn closed_port() -> String {
        let addr = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            listener.local_addr().expect("local addr")
        };
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn upload_sends_audio_wav_with_the_bearer_and_duration() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .and(header("content-type", "audio/wav"))
            .and(header("authorization", "Bearer desk-token"))
            .and(query_param("duration", "1.00"))
            .respond_with(accepted("cap-1", 7))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &server.uri(), "desk-token", &path, 1.0).await;
        // The server is dropped before the let-else's own panic can unwind.
        drop(server);
        let Outcome::Sent(sent) = outcome else {
            panic!("the hub took it");
        };
        assert_eq!(sent.capture, "cap-1");
        assert_eq!(sent.after, 7);
    }

    /// The same recording sent twice: the first 201's body never arrives,
    /// the file stays, and the resend carries the file's stem (`rec-1`) as
    /// `Idempotency-Key` — the same key both times, so the hub files one capture.
    #[tokio::test]
    async fn a_recording_sent_twice_is_one_capture() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .and(header("idempotency-key", "rec-1"))
            .respond_with(ResponseTemplate::new(201).set_body_string("<html>lost</html>"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1", 3))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let first = send_wav(&client(), &server.uri(), "t", &path, 1.0).await;
        // Bound between the sends, asserted after the drop.
        let first_kept = path.exists();
        let outcome = send_wav(&client(), &server.uri(), "t", &path, 1.0).await;
        // The requests are taken and the server dropped before the first
        // outcome's assert, the let-else's own panic and the asserts can unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert!(
            matches!(first, Outcome::KeptStopping(UploadError::BadAnswer)),
            "{first:?}"
        );
        assert!(first_kept, "the file stays for the resend");
        let Outcome::Sent(sent) = outcome else {
            panic!("the resend is taken");
        };
        assert_eq!(sent.capture, "cap-1");
        assert_eq!(sent.after, 3);
        assert!(!path.exists(), "the 201 deletes the file");
        // Both sends carried the same key: the hub stored one capture.
        let keys: Vec<String> = requests
            .iter()
            .map(|request| {
                request
                    .headers
                    .get("idempotency-key")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(keys, ["rec-1", "rec-1"]);
    }

    /// A file name that cannot be the key: a newline in the
    /// stem, a stem over 200 characters and a Cyrillic stem would fail the request
    /// as unreachable or be refused with a 400 and block the outbox for ever —
    /// each is sent with the audio's sha256 as the key, and the plain file behind
    /// them goes out too.
    #[tokio::test]
    async fn a_file_name_that_cannot_be_the_key_does_not_block_the_outbox() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        wav(dir.path(), "a\nb.wav", 44 + 32_000);
        wav(dir.path(), &format!("{}.wav", "x".repeat(201)), 44 + 32_000);
        wav(dir.path(), "запись.wav", 44 + 32_000);
        wav(dir.path(), "rec-9.wav", 44 + 32_000);
        let report = send_all(&client(), &server.uri(), "t", dir.path()).await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(report.sent, 4, "every recording is sent, the next file too");
        assert!(report.kept.is_empty(), "nothing is kept");
        assert!(report.stopped.is_none());
        assert!(unsent(dir.path()).is_empty(), "the outbox is empty");
        let keys: Vec<String> = requests
            .iter()
            .map(|request| {
                request
                    .headers
                    .get("idempotency-key")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        // The plain file keeps its stem; the three bad names carry the sha256 hex.
        assert_eq!(keys.iter().filter(|key| *key == "rec-9").count(), 1);
        for key in keys.iter().filter(|key| *key != "rec-9") {
            assert_eq!(key.len(), 64, "{key}");
            assert!(key.chars().all(|c| c.is_ascii_hexdigit()), "{key}");
        }
    }

    #[tokio::test]
    async fn success_deletes_the_wav() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &server.uri(), "t", &path, 1.0).await;
        // The server is dropped before the assert can unwind.
        drop(server);
        assert!(matches!(outcome, Outcome::Sent(_)));
        assert!(!path.exists(), "the wav is gone after the 201");
    }

    #[tokio::test]
    async fn an_unreachable_hub_keeps_the_wav() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &closed_port(), "t", &path, 1.0).await;
        assert!(
            matches!(outcome, Outcome::KeptStopping(UploadError::Unreachable)),
            "{outcome:?}"
        );
        assert!(path.exists(), "the wav stays in the outbox");
    }

    #[tokio::test]
    async fn the_413_says_too_large() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(413))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &server.uri(), "t", &path, 300.0).await;
        // The server is dropped before the let-else's own panic can unwind.
        drop(server);
        let Outcome::KeptPermanent(UploadError::TooLarge) = outcome else {
            panic!("413 keeps the file");
        };
        assert_eq!(
            UploadError::TooLarge.to_string(),
            "Recording too large for the hub"
        );
        assert!(path.exists());
    }

    #[tokio::test]
    async fn a_refused_token_keeps_the_wav() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &server.uri(), "t", &path, 1.0).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert!(
            matches!(outcome, Outcome::KeptStopping(UploadError::RefusedToken)),
            "{outcome:?}"
        );
        assert_eq!(
            UploadError::RefusedToken.to_string(),
            "Hub refused the token"
        );
        assert!(path.exists(), "the wav stays for the resend");
    }

    #[tokio::test]
    async fn a_failed_upload_stays_in_the_outbox() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let report = send_all(&client(), &closed_port(), "t", dir.path()).await;
        assert_eq!(report.sent, 0);
        assert!(report.stopped.is_some());
        assert!(path.exists(), "the recording stays in the outbox");
    }

    #[tokio::test]
    async fn resend_sends_all_oldest_first() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        // Three recordings of 1 s, 2 s and 3 s: the durations mark the order.
        wav(dir.path(), "rec-1.wav", 44 + 32_000);
        wav(dir.path(), "rec-2.wav", 44 + 64_000);
        wav(dir.path(), "rec-3.wav", 44 + 96_000);
        let report = send_all(&client(), &server.uri(), "t", dir.path()).await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(report.sent, 3);
        assert!(report.stopped.is_none());
        assert!(unsent(dir.path()).is_empty(), "all three are gone");
        let durations: Vec<String> = requests
            .iter()
            .map(|request| {
                request
                    .url
                    .query()
                    .unwrap_or_default()
                    .trim_start_matches("duration=")
                    .to_string()
            })
            .collect();
        assert_eq!(durations, ["1.00", "2.00", "3.00"]);
    }

    #[tokio::test]
    async fn resend_stops_when_the_hub_is_away() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let second = wav(dir.path(), "rec-2.wav", 44 + 32_000);
        let report = send_all(&client(), &closed_port(), "t", dir.path()).await;
        assert_eq!(report.sent, 0);
        assert!(matches!(report.stopped, Some(UploadError::Unreachable)));
        assert!(first.exists() && second.exists(), "both recordings stay");
    }

    #[tokio::test]
    async fn resend_goes_on_after_a_413() {
        let server = MockServer::start().await;
        // The oldest file is refused as too large; the resend names it and goes on.
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(413))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-2", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let kept = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let sent = wav(dir.path(), "rec-2.wav", 44 + 32_000);
        let report = send_all(&client(), &server.uri(), "t", dir.path()).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(report.sent, 1);
        assert_eq!(
            report.kept,
            vec![(
                "rec-1.wav".to_string(),
                "Recording too large for the hub".to_string()
            )]
        );
        assert!(report.stopped.is_none());
        assert!(kept.exists(), "the 413 recording stays, named");
        assert!(!sent.exists(), "the next one went out");
    }

    #[test]
    fn the_token_is_read_at_upload_time() {
        // A file reference: the trimmed contents are the token; an empty one is refused.
        tls::ring_provider();
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("desk.token");
        std::fs::write(&path, " desk-secret \n").expect("write the token");
        assert_eq!(
            load_token(&TokenRef::File(path.clone())).expect("the token reads"),
            "desk-secret"
        );
        std::fs::write(&path, "  \n").expect("write an empty token");
        assert!(matches!(
            load_token(&TokenRef::File(path)),
            Err(UploadError::TokenEmpty("file"))
        ));
        // The client builds with the timeout and without a CA cert.
        assert!(build_client(None).is_ok());
    }

    #[tokio::test]
    async fn a_redirect_is_a_failure_and_keeps_the_file() {
        // A 307 would post the recording to another address and its 201 would delete
        // the file: the client follows nothing, and a 3xx is a failure like the rest.
        tls::ring_provider();
        let target = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/redirected"))
            .respond_with(accepted("cap-stolen", 0))
            .mount(&target)
            .await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(
                ResponseTemplate::new(307)
                    .insert_header("location", format!("{}/redirected", target.uri())),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let client = build_client(None).expect("the client builds");
        let outcome = send_wav(&client, &server.uri(), "t", &path, 1.0).await;
        // The requests are taken and the servers dropped before the asserts can
        // unwind.
        let target_requests = target.received_requests().await.expect("requests");
        drop(target);
        drop(server);
        assert!(
            matches!(outcome, Outcome::KeptStopping(UploadError::Status(307))),
            "{outcome:?}"
        );
        assert!(path.exists(), "the recording stays");
        assert!(
            target_requests.is_empty(),
            "the redirect target got nothing"
        );
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_removed_after_the_201_is_reported_as_sent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        // The directory loses its write bit: the 201 lands, the removal cannot.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let outcome = send_wav(&client(), &server.uri(), "t", &path, 1.0).await;
        // The server is dropped before the unlock's own unwrap and the asserts can
        // unwind.
        drop(server);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        assert!(
            matches!(outcome, Outcome::SentButNotRemoved(_, _)),
            "{outcome:?}"
        );
        assert!(path.exists(), "the file stays for the owner to delete");
    }

    #[tokio::test]
    async fn a_leftover_is_named_and_a_later_run_does_not_send_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-1", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        // The directory loses its write bit: the 201 lands, the removal cannot.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500))
            .expect("lock the dir");
        let report = send_all(&client(), &server.uri(), "t", dir.path()).await;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("unlock the dir");
        // A later run: the marker keeps the leftover out of the outbox list, so it
        // is never sent a second time.
        let second = send_all(&client(), &server.uri(), "t", dir.path()).await;
        // The requests are taken and the server dropped before the unlock's own
        // unwrap and any assert can unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        // Counted as sent and named: the user deletes the file.
        assert_eq!(report.sent, 1);
        assert_eq!(report.left, vec![path.clone()]);
        assert!(path.exists(), "the file stays for the owner to delete");
        assert!(unsent(dir.path()).is_empty(), "the leftover is not unsent");
        assert_eq!(second.sent, 0, "the leftover was sent already");
        assert!(second.left.is_empty());
        assert_eq!(requests.len(), 1, "exactly one upload, no duplicate");
    }

    #[tokio::test]
    async fn a_201_without_a_usable_body_keeps_the_file() {
        let server = MockServer::start().await;
        // HTML behind a 201, and a 201 without `capture`: neither is usable, both
        // keep the file.
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(201).set_body_string("<html>not json</html>"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(ResponseTemplate::new(201).set_body_string(r#"{"after": 0}"#))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let first = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let second = wav(dir.path(), "rec-2.wav", 44 + 32_000);
        let outcome = send_wav(&client(), &server.uri(), "t", &first, 1.0).await;
        let second_outcome = send_wav(&client(), &server.uri(), "t", &second, 1.0).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert!(
            matches!(outcome, Outcome::KeptStopping(UploadError::BadAnswer)),
            "{outcome:?}"
        );
        assert!(
            matches!(
                second_outcome,
                Outcome::KeptStopping(UploadError::BadAnswer)
            ),
            "{second_outcome:?}"
        );
        assert!(first.exists() && second.exists(), "both files stay");
    }

    #[tokio::test]
    async fn a_locked_file_is_skipped() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/voice"))
            .respond_with(accepted("cap-2", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let locked = wav(dir.path(), "rec-1.wav", 44 + 32_000);
        let free = wav(dir.path(), "rec-2.wav", 44 + 32_000);
        // Another sender holds the exclusive lock on the oldest file.
        let holder = std::fs::File::open(&locked).expect("open the locked wav");
        holder.try_lock().expect("take the lock");
        let report = send_all(&client(), &server.uri(), "t", dir.path()).await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(report.sent, 1, "only the free file was sent");
        assert!(locked.exists(), "the locked file stays");
        assert!(!free.exists(), "the free file went out");
        drop(holder);
    }
}
