//! The upload: batches of records to the hub's `POST /v1/collect`, with each source's
//! state advancing only after a batch was accepted. Batches hold at most
//! [`MAX_BATCH_RECORDS`] records and [`MAX_BATCH_BYTES`] serialized bytes (nginx's
//! default body limit is 1 MiB). A failed batch is retried `backoff.len()` times,
//! sleeping the injected backoff; a 401/403 stops the run with the scope message, any
//! other 4xx stops keeping the state. The token is read here, at upload time, and never
//! reaches an error text.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use thiserror::Error;

use crate::config::{CollectConfig, TokenRef};
use crate::state::StateError;

/// The most records one batch holds (the hub's limit).
pub const MAX_BATCH_RECORDS: usize = 500;
/// The most bytes one batch body holds; nginx's default body limit is 1 MiB.
pub const MAX_BATCH_BYTES: usize = 900 * 1024;
/// The request timeout for one batch.
const TIMEOUT: Duration = Duration::from_secs(30);

/// One collect record the upload can batch and serialize: every source's record type
/// implements it, turning itself into the hub's wire fields.
pub trait WireRecord: Clone {
    /// The record as the hub's `WireRecord` sees it: the collect fields only.
    fn wire(&self) -> Value;
}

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
        source: std::io::Error,
    },
    /// The token's environment variable is not set.
    #[error("token env {0} is not set")]
    TokenEnv(String),
    /// The token reference resolved to an empty value (`file` or `env`).
    #[error("token is empty ({0})")]
    TokenEmpty(&'static str),
    /// The hub answered 401 or 403: the token is not a collect client.
    #[error("token rejected — check the collect scope")]
    TokenRejected,
    /// The hub answered another 4xx: stop, keep the watermark. The status only.
    #[error("hub answered {0} for the batch; the watermark stays where it was")]
    Refused(u16),
    /// A network error ended every attempt for a batch.
    #[error("batch {batch} failed after {attempts} attempts: {source}")]
    Retried {
        /// The 1-based batch number.
        batch: usize,
        /// How many attempts were made.
        attempts: usize,
        /// The last network error.
        #[source]
        source: Box<reqwest::Error>,
    },
    /// The hub answered 5xx and every attempt failed. The status only.
    #[error("hub answered {status} for batch {batch} after {attempts} attempts")]
    ServerError {
        /// The 1-based batch number.
        batch: usize,
        /// The last status the hub answered.
        status: u16,
        /// How many attempts were made.
        attempts: usize,
    },
    /// The hub answered a 2xx whose body was not JSON.
    #[error("hub answered a non-JSON body for the batch")]
    BadAnswer,
    /// Saving the watermark after an accepted batch failed.
    #[error(transparent)]
    State(#[from] StateError),
    /// The CA cert file could not be read.
    #[error("ca_cert {}: {source}", path.display())]
    CaCertRead {
        /// The CA cert's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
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
    Client(#[source] reqwest::Error),
}

/// What an upload achieved: the batches sent and the hub's counts, summed.
#[derive(Debug, Default, PartialEq)]
pub struct UploadOutcome {
    /// Batches sent and accepted.
    pub batches: usize,
    /// Records sent.
    pub records: usize,
    /// The hub's `inserted` counts, summed.
    pub inserted: u64,
    /// The hub's `updated` counts, summed.
    pub updated: u64,
    /// The hub's `unchanged` counts, summed.
    pub unchanged: u64,
}

/// The hub's answer counts for one batch.
#[derive(Debug, Default)]
struct Counts {
    inserted: u64,
    updated: u64,
    unchanged: u64,
}

/// Uploads `records` in batches. After every accepted batch, `on_accepted` receives
/// that batch's records and updates the source's state; a failed batch leaves the state
/// where the last accepted one left it. Retries a failed batch `backoff.len()` times,
/// sleeping `backoff[i]` after attempt `i` — the CLI passes `[2s, 8s, 30s]`, tests
/// `[0, 0, 0]`.
///
/// # Errors
///
/// [`UploadError::TokenRejected`] on 401/403, [`UploadError::Refused`] on another 4xx,
/// [`UploadError::Retried`]/[`UploadError::ServerError`] when a batch exhausts its
/// attempts, [`UploadError::State`] when a state save fails, and the token/CA/client
/// variants when the upload cannot start.
pub async fn upload<R: WireRecord>(
    config: &CollectConfig,
    records: &[R],
    backoff: &[Duration],
    mut on_accepted: impl FnMut(&[R]) -> Result<(), StateError>,
) -> Result<UploadOutcome, UploadError> {
    if records.is_empty() {
        return Ok(UploadOutcome::default());
    }
    // The token is read at upload time (trimmed), never during config parsing.
    let token = load_token(&config.token)?;
    let client = build_client(
        config.ca_cert.as_deref(),
        reqwest::redirect::Policy::default(),
    )?;
    let url = format!("{}/v1/collect", config.hub.trim_end_matches('/'));
    let mut outcome = UploadOutcome::default();
    for (index, batch) in batches(records).into_iter().enumerate() {
        let answer = send_batch(&client, &url, &token, &batch, index + 1, backoff).await?;
        // The source's state advances only after the batch was accepted.
        on_accepted(&batch).map_err(UploadError::State)?;
        outcome.batches += 1;
        outcome.records += batch.len();
        outcome.inserted += answer.inserted;
        outcome.updated += answer.updated;
        outcome.unchanged += answer.unchanged;
    }
    Ok(outcome)
}

/// Reads the token reference at upload time: the trimmed file contents or environment
/// value. The value never reaches an error text. `pub(crate)`: the hub-settings fetch
/// uses it too, so there is no second copy.
pub(crate) fn load_token(token: &TokenRef) -> Result<String, UploadError> {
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

/// Builds the upload client: the 30 s timeout, the CA cert added to the roots when
/// configured (any PEM, including the proxy's self-signed `letopis-ca.crt` leaf), and the
/// redirect policy given — the upload follows the default, the hub-settings fetch
/// follows none. The token is attached per request, never stored in the client.
/// `pub(crate)`: the hub-settings fetch uses it too, so there is no second copy.
pub(crate) fn build_client(
    ca_cert: Option<&Path>,
    redirects: reqwest::redirect::Policy,
) -> Result<reqwest::Client, UploadError> {
    let builder = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(redirects);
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

/// Sends one batch, retrying network errors and 5xx answers `backoff.len()` times.
/// 401/403 and any other 4xx stop at once — the status only, never the body.
async fn send_batch<R: WireRecord>(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    batch: &[R],
    batch_number: usize,
    backoff: &[Duration],
) -> Result<Counts, UploadError> {
    let body = json!({ "records": batch.iter().map(WireRecord::wire).collect::<Vec<Value>>() });
    let attempts = backoff.len() + 1;
    let mut last = None;
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(backoff[attempt - 1]).await;
        }
        let response = match client.post(url).bearer_auth(token).json(&body).send().await {
            Ok(response) => response,
            Err(source) => {
                last = Some(UploadError::Retried {
                    batch: batch_number,
                    attempts,
                    source: Box::new(source),
                });
                continue;
            }
        };
        let status = response.status();
        if matches!(status.as_u16(), 401 | 403) {
            return Err(UploadError::TokenRejected);
        }
        if status.is_client_error() {
            return Err(UploadError::Refused(status.as_u16()));
        }
        if !status.is_success() {
            last = Some(UploadError::ServerError {
                batch: batch_number,
                status: status.as_u16(),
                attempts,
            });
            continue;
        }
        let text = match response.text().await {
            Ok(text) => text,
            Err(source) => {
                last = Some(UploadError::Retried {
                    batch: batch_number,
                    attempts,
                    source: Box::new(source),
                });
                continue;
            }
        };
        let value: Value = serde_json::from_str(&text).map_err(|_| UploadError::BadAnswer)?;
        return Ok(Counts {
            inserted: value.get("inserted").and_then(Value::as_u64).unwrap_or(0),
            updated: value.get("updated").and_then(Value::as_u64).unwrap_or(0),
            unchanged: value.get("unchanged").and_then(Value::as_u64).unwrap_or(0),
        });
    }
    // Every attempt failed; the last failure is the error and the watermark stays.
    match last {
        Some(error) => Err(error),
        None => Err(UploadError::BadAnswer), // unreachable: every attempt sets `last`
    }
}

/// Splits records into batches: at most [`MAX_BATCH_RECORDS`] records and at most
/// [`MAX_BATCH_BYTES`] serialized bytes each, in the order given.
fn batches<R: WireRecord>(records: &[R]) -> Vec<Vec<R>> {
    let mut batches = Vec::new();
    let mut batch: Vec<R> = Vec::new();
    let mut bytes = 0;
    for record in records {
        let size = serde_json::to_vec(&record.wire())
            .map(|bytes| bytes.len())
            .unwrap_or(0)
            + 1;
        if !batch.is_empty() && (batch.len() >= MAX_BATCH_RECORDS || bytes + size > MAX_BATCH_BYTES)
        {
            batches.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        batch.push(record.clone());
        bytes += size;
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FirefoxConfig, FoldersConfig};
    use crate::sources::firefox::{self, Record};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The hub's answer for an accepted batch.
    const OK_BODY: &str = r#"{"inserted": 5, "updated": 1, "unchanged": 2}"#;

    fn ok() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_string(OK_BODY)
    }

    /// One record with the given visit id; the date is the id, for easy assertions.
    fn record(id: i64) -> Record {
        Record {
            kind: "visit",
            key: format!("ff:prof:{id}"),
            title: None,
            location: format!("https://e.example/{id}"),
            at: "2024-11-15T00:00:00+00:00".to_string(),
            meta: json!({ "visit_type": 1 }),
            visit_id: id,
            visit_date_us: id,
        }
    }

    fn records(count: i64) -> Vec<Record> {
        (1..=count).map(record).collect()
    }

    /// A config for `server`: the token is a file in a temp home (never an env var —
    /// `set_var` is refused), no CA cert.
    fn fixture(server: &MockServer, token: &str) -> (CollectConfig, tempfile::TempDir) {
        let home = tempfile::tempdir().expect("home");
        let token_path = home.path().join("collect.token");
        std::fs::write(&token_path, format!("{token}\n")).expect("write token");
        let config = CollectConfig {
            hub: server.uri(),
            token: TokenRef::File(token_path),
            ca_cert: None,
            firefox: FirefoxConfig {
                enabled: true,
                root: None,
                profile: None,
                exclude_hosts: Vec::new(),
                keep_query: false,
            },
            folders: FoldersConfig::default(),
        };
        (config, home)
    }

    /// The mock for `POST /v1/collect` answering `template` at most `times` times.
    fn mock(template: ResponseTemplate, times: u64) -> Mock {
        Mock::given(method("POST"))
            .and(path("/v1/collect"))
            .respond_with(template)
            .up_to_n_times(times)
    }

    /// The record count of a received request's body.
    fn batch_size(request: &wiremock::Request) -> usize {
        let body: Value = serde_json::from_slice(&request.body).expect("body is JSON");
        body["records"].as_array().expect("records array").len()
    }

    #[tokio::test]
    async fn twelve_hundred_records_make_three_batches() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/collect"))
            .respond_with(ok())
            .mount(&server)
            .await;
        let (config, _home) = fixture(&server, "tok-one");
        let mut watermarks = Vec::new();
        let outcome = upload(&config, &records(1200), &[Duration::ZERO; 3], |batch| {
            watermarks.push(firefox::batch_watermark(batch));
            Ok(())
        })
        .await;
        // The requests are taken and the server dropped before any assert or the
        // result's own unwrap can panic: a `MockServer` dropped during a panic's
        // unwind parks in its verify and hangs the test binary.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let outcome = outcome.expect("upload");
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests.iter().map(batch_size).collect::<Vec<_>>(),
            [500, 500, 200]
        );
        assert_eq!(outcome.batches, 3);
        assert_eq!(outcome.records, 1200);
        assert_eq!(outcome.inserted, 15);
        assert_eq!(outcome.updated, 3);
        assert_eq!(outcome.unchanged, 6);
        // One watermark per accepted batch: the batch's highest visit id.
        assert_eq!(
            watermarks
                .iter()
                .map(|w| w.last_visit_id)
                .collect::<Vec<_>>(),
            [500, 1000, 1200]
        );
    }

    #[tokio::test]
    async fn a_500_on_batch_two_is_retried_then_accepted() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        mock(ok(), 1).mount(&server).await; // batch 1
        mock(ResponseTemplate::new(500), 1).mount(&server).await; // batch 2, first attempt
        mock(ok(), 1).mount(&server).await; // batch 2, retry
        mock(ok(), 1).mount(&server).await; // batch 3
        let (config, _home) = fixture(&server, "tok-two");
        let outcome = upload(&config, &records(1200), &[Duration::ZERO; 3], |_| Ok(())).await;
        let requests = server.received_requests().await.expect("requests");
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        drop(server);
        let outcome = outcome.expect("upload");
        assert_eq!(outcome.batches, 3);
        assert_eq!(outcome.records, 1200);
        assert_eq!(requests.len(), 4);
    }

    #[tokio::test]
    async fn a_failed_batch_three_leaves_the_watermark_at_batch_two() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        mock(ok(), 2).mount(&server).await; // batches 1 and 2
        mock(ResponseTemplate::new(500), u64::MAX)
            .mount(&server)
            .await; // batch 3, every attempt
        let (config, _home) = fixture(&server, "tok-three");
        let mut watermarks = Vec::new();
        let result = upload(&config, &records(1200), &[Duration::ZERO; 3], |batch| {
            watermarks.push(firefox::batch_watermark(batch));
            Ok(())
        })
        .await;
        // The server is dropped before the result's own unwrap can panic.
        drop(server);
        let err = result.expect_err("batch 3 fails every attempt");
        assert!(
            matches!(err, UploadError::ServerError { batch: 3, .. }),
            "{err:?}"
        );
        // Two batches accepted: the watermark sits at record 1000, batch 3 never moved it.
        assert_eq!(
            watermarks
                .iter()
                .map(|w| w.last_visit_id)
                .collect::<Vec<_>>(),
            [500, 1000]
        );
    }

    #[tokio::test]
    async fn a_403_stops_with_the_scope_message() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/collect"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let (config, _home) = fixture(&server, "tok-four");
        let result = upload(&config, &records(1), &[Duration::ZERO], |_| Ok(())).await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = result.expect_err("403 stops the run");
        let text = err.to_string();
        assert!(text.contains("token rejected"), "{text}");
        assert!(text.contains("collect scope"), "{text}");
        // A 4xx is never retried: exactly one request went out.
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn another_4xx_stops_and_keeps_the_watermark() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/collect"))
            .respond_with(ResponseTemplate::new(400).set_body_string("secret-body"))
            .mount(&server)
            .await;
        let (config, _home) = fixture(&server, "tok-five");
        let mut watermarks = Vec::new();
        let result = upload(&config, &records(1), &[Duration::ZERO], |batch| {
            watermarks.push(firefox::batch_watermark(batch));
            Ok(())
        })
        .await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = result.expect_err("400 stops the run");
        assert!(matches!(err, UploadError::Refused(400)), "{err:?}");
        // No watermark was saved, and neither the status nor the body is the error text.
        assert!(watermarks.is_empty());
        let text = err.to_string();
        assert!(text.contains("400"), "{text}");
        assert!(!text.contains("secret-body"), "{text}");
        // A 4xx is never retried: exactly one request went out.
        assert_eq!(requests.len(), 1);
    }

    #[tokio::test]
    async fn a_network_error_is_retried_per_the_backoff_list() {
        crate::tls::ring_provider();
        // A listener the test keeps: every connection is accepted and dropped
        // right away, so every attempt ends in a network error at once. The port
        // is the test's own for its whole run — no other mock server can take it
        // — and no attempt waits for the client's 30 s timeout.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                // Accept and drop: the connection ends before any answer.
                drop(stream);
            }
        });
        let home = tempfile::tempdir().expect("home");
        let token_path = home.path().join("collect.token");
        std::fs::write(&token_path, "tok-net\n").expect("write token");
        let config = CollectConfig {
            hub: format!("http://{addr}"),
            token: TokenRef::File(token_path),
            ca_cert: None,
            firefox: FirefoxConfig {
                enabled: true,
                root: None,
                profile: None,
                exclude_hosts: Vec::new(),
                keep_query: false,
            },
            folders: FoldersConfig::default(),
        };
        // Three backoff steps: four attempts, all refused.
        let err = upload(&config, &records(1), &[Duration::ZERO; 3], |_| Ok(()))
            .await
            .expect_err("every attempt is refused");
        assert!(
            matches!(err, UploadError::Retried { attempts: 4, .. }),
            "{err:?}"
        );
        // No backoff steps: one attempt only.
        let err = upload(&config, &records(1), &[], |_| Ok(()))
            .await
            .expect_err("the one attempt is refused");
        assert!(
            matches!(err, UploadError::Retried { attempts: 1, .. }),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn the_token_never_reaches_an_error_or_a_request_body() {
        crate::tls::ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/collect"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let (config, _home) = fixture(&server, "super-secret-token-value");
        let result = upload(&config, &records(1), &[Duration::ZERO], |_| Ok(())).await;
        // The requests are taken and the server dropped before the result's own
        // unwrap and the asserts can panic.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        let err = result.expect_err("403 stops");
        let text = format!("{err} {err:?}");
        assert!(
            !text.contains("super-secret-token-value"),
            "the token leaked into an error: {text}"
        );
        // The token rides in the Authorization header, never in a request body.
        for request in &requests {
            let body = String::from_utf8_lossy(&request.body);
            assert!(
                !body.contains("super-secret-token-value"),
                "the token leaked"
            );
        }
    }

    #[test]
    fn batches_respect_the_record_limit() {
        let batches = batches(&records(1200));
        assert_eq!(batches.len(), 3);
        for batch in &batches {
            assert!(batch.len() <= MAX_BATCH_RECORDS);
            let body = serde_json::to_vec(&json!({
                "records": batch.iter().map(WireRecord::wire).collect::<Vec<Value>>()
            }))
            .expect("serialize");
            assert!(body.len() <= MAX_BATCH_BYTES);
        }
    }

    #[test]
    fn batches_split_on_bytes_when_the_records_are_big() {
        // 600 records with 2,000-char locations: over the byte limit well before 500.
        let big: Vec<Record> = (1..=600)
            .map(|id| Record {
                location: format!("https://e.example/{}", "p".repeat(2_000)),
                ..record(id)
            })
            .collect();
        let batches = batches(&big);
        assert!(
            batches.len() >= 2,
            "600 big records need more than one batch"
        );
        for batch in &batches {
            assert!(batch.len() <= MAX_BATCH_RECORDS);
            let body = serde_json::to_vec(&json!({
                "records": batch.iter().map(WireRecord::wire).collect::<Vec<Value>>()
            }))
            .expect("serialize");
            assert!(body.len() <= MAX_BATCH_BYTES);
        }
    }
}
