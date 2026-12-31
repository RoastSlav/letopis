//! The Discord listener: one gateway shard, the user's DMs and
//! interactions in, `Inbound` events out to the [`InboundHandler`]. Reconnects
//! are twilight's job; this loop only logs and forwards.

use std::sync::Arc;
use std::time::Duration;

use letopis_core::chat::Inbound;
use letopis_core::ports::InboundHandler;
use twilight_gateway::{Event, EventTypeFlags, Intents, Shard, ShardId, StreamExt as _};
use twilight_model::gateway::payload::incoming::{InteractionCreate, MessageCreate, Ready};

use crate::{commands, convert};

/// One attachment may not exceed this many bytes (25 MB, Discord's free cap).
const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

/// The whole attachment download (send and body) may not take longer than this.
const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(120);

/// The download client: one timeout for the whole download, so a stalled
/// attachment can never hold the listener for ever.
fn attachment_client(timeout: Duration) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder().timeout(timeout).build()
}

/// The events the listener cares about; everything else is skipped by the
/// gateway before it reaches us.
fn wanted() -> EventTypeFlags {
    EventTypeFlags::READY | EventTypeFlags::MESSAGE_CREATE | EventTypeFlags::INTERACTION_CREATE
}

/// Runs the Discord shard until `shutdown` resolves. Only the user's DMs and
/// the user's interactions are forwarded; anything else is logged at debug and
/// dropped.
pub struct DiscordListener;

impl DiscordListener {
    /// Runs the shard: `token` logs in, `owner_id` is the only user listened
    /// to, `handler` receives what arrives, and `shutdown` ends the run.
    ///
    /// Returns when the shard closes for good or `shutdown` resolves.
    pub async fn run(
        token: &str,
        owner_id: u64,
        handler: Arc<dyn InboundHandler>,
        shutdown: impl std::future::Future<Output = ()>,
    ) {
        let http = Arc::new(twilight_http::Client::new(token.to_string()));
        // One client for every attachment download: a new client per attachment
        // throws away the connection pool. The timeout is on the client, not the
        // request, so a stalled download ends instead of hanging.
        let client = match attachment_client(ATTACHMENT_TIMEOUT) {
            Ok(client) => Arc::new(client),
            Err(e) => {
                tracing::error!(error = %e, "discord: the attachment HTTP client cannot be built");
                return;
            }
        };
        let intents = Intents::DIRECT_MESSAGES | Intents::MESSAGE_CONTENT;
        let mut shard = Shard::new(ShardId::ONE, token.to_string(), intents);
        tokio::pin!(shutdown);
        let mut commands_registered = false;
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => {
                    tracing::info!("discord: shutting down the listener");
                    return;
                }
                next = shard.next_event(wanted()) => {
                    let Some(event) = next else {
                        tracing::info!("discord: the shard closed for good");
                        return;
                    };
                    match event {
                        Err(e) => tracing::warn!(error = %e, "discord: receive error, twilight will reconnect"),
                        Ok(Event::GatewayClose(frame)) => {
                            tracing::info!(code = frame.as_ref().map(|f| f.code), "discord: gateway closed, reconnecting");
                        }
                        Ok(Event::Ready(ready)) => {
                            tracing::info!(user = %ready.user.name, "discord: ready");
                            if !commands_registered {
                                commands_registered = true;
                                register_commands(&http, &ready).await;
                            }
                        }
                        Ok(Event::MessageCreate(create)) => {
                            message(&handler, &create, owner_id, &client).await;
                        }
                        Ok(Event::InteractionCreate(create)) => {
                            interaction(&handler, &create, owner_id).await;
                        }
                        Ok(_) => {}
                    }
                }
            }
        }
    }
}

/// Registers the global slash commands once, on the first ready.
async fn register_commands(http: &twilight_http::Client, ready: &Ready) {
    let commands = commands::slash_commands();
    match http
        .interaction(ready.application.id)
        .set_global_commands(&commands)
        .await
    {
        Ok(_) => tracing::info!(count = commands.len(), "discord: slash commands registered"),
        Err(e) => tracing::warn!(error = %e, "discord: could not register slash commands"),
    }
}

/// The user's DM: download the attachments (up to [`MAX_ATTACHMENT_BYTES`]
/// each), then hand the message to the handler.
async fn message(
    handler: &Arc<dyn InboundHandler>,
    event: &MessageCreate,
    owner_id: u64,
    client: &reqwest::Client,
) {
    let Some(mut inbound) = convert::message_inbound(event, owner_id) else {
        tracing::debug!(
            author = event.message.author.id.get(),
            "discord: ignoring a message that is not the owner's DM"
        );
        return;
    };
    let mut files = Vec::new();
    for attachment in &event.message.attachments {
        if attachment.size > MAX_ATTACHMENT_BYTES {
            tracing::warn!(
                size = attachment.size,
                "discord: attachment too large; dropped"
            );
            continue;
        }
        match download(client, &attachment.url, MAX_ATTACHMENT_BYTES).await {
            Ok(bytes) => {
                let voice = convert::is_voice(&event.message, attachment);
                files.push(convert::attachment_file(attachment, bytes, voice));
            }
            Err(e) => tracing::warn!(error = %e, "discord: attachment download failed"),
        }
    }
    if let Inbound::Message { files: slot, .. } = &mut inbound {
        *slot = files;
    }
    handler.handle(inbound).await;
}

/// The user's slash command or button press, decoded by [`convert`].
async fn interaction(handler: &Arc<dyn InboundHandler>, event: &InteractionCreate, owner_id: u64) {
    let interaction = &event.0;
    let inbound = convert::command_inbound(interaction, owner_id)
        .or_else(|| convert::button_inbound(interaction, owner_id));
    let Some(inbound) = inbound else {
        tracing::debug!(
            kind = ?interaction.kind,
            "discord: ignoring an interaction that is not the owner's command or button"
        );
        return;
    };
    handler.handle(inbound).await;
}

/// One attachment's bytes, with the size checked again after the download.
/// A `Content-Length` over the cap is refused before the body is read; the
/// body is otherwise streamed with `chunk()` and stopped as soon as the total
/// passes the cap. A signed attachment URL is secret-like: errors are stripped
/// of the URL (`without_url`) before they become text.
async fn download(client: &reqwest::Client, url: &str, max: u64) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?
        .error_for_status()
        .map_err(|e| e.without_url().to_string())?;
    if response.content_length().is_some_and(|len| len > max) {
        return Err("attachment is larger than the limit".to_string());
    }
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if bytes.len() as u64 + chunk.len() as u64 > max {
            return Err("attachment is larger than the limit".to_string());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Installs the rustls ring crypto provider for the process (reqwest is built
    /// with `rustls-no-provider`, R10), as `tests/ntfy.rs` does.
    #[allow(
        deprecated,
        reason = "ring has no post-quantum replacement; reqwest is built with rustls-no-provider (R10)"
    )]
    fn ring_provider() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    /// A body of `bytes` bytes of `x`: over the cap by one, or exactly at it.
    fn body(bytes: usize) -> String {
        "x".repeat(bytes)
    }

    /// A raw server answering one request with the exact bytes of `response` —
    /// full control over the headers and the framing, which a mock server cannot
    /// always give.
    fn raw_server(response: Vec<u8>) -> String {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // The request is dropped: read past the headers (the empty line ends them).
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            loop {
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line == "\r\n" {
                            break;
                        }
                        line.clear();
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.write_all(&response);
            let _ = stream.flush();
        });
        format!("http://127.0.0.1:{port}/raw")
    }

    /// A chunked HTTP response of the given chunks: no `Content-Length`, so only
    /// the streaming cap can catch the body.
    fn chunked_response(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut out = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for chunk in chunks {
            out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
        out
    }

    /// A body over the cap is refused: a `Content-Length` over the cap is refused
    /// before the body is read (the short body proves it), a chunked body with no
    /// length is caught by the streaming cap.
    #[tokio::test]
    async fn a_body_over_the_cap_is_refused() {
        ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body(65)))
            .mount(&server)
            .await;
        let client = attachment_client(Duration::from_secs(5)).unwrap();
        let result = download(&client, &format!("{}/big", server.uri()), 64).await;
        // The server is dropped before the result's own unwrap and the asserts can
        // panic.
        drop(server);
        let error = result.unwrap_err();
        assert_eq!(error, "attachment is larger than the limit");

        // A `Content-Length` over the cap with a body under it: refused before any
        // byte is read — without the check the stream would close mid-body and the
        // read would end in an incomplete-body error, not the cap refusal.
        let header = b"HTTP/1.1 200 OK\r\nContent-Length: 65\r\n\r\n".to_vec();
        let url = raw_server([header, b"xxxxxxxxxx".to_vec()].concat());
        let error = download(&client, &url, 64).await.unwrap_err();
        assert_eq!(error, "attachment is larger than the limit");

        let chunks: Vec<Vec<u8>> = (0..3).map(|_| body(40).into_bytes()).collect();
        let url = raw_server(chunked_response(&chunks));
        let error = download(&client, &url, 64).await.unwrap_err();
        assert_eq!(error, "attachment is larger than the limit");
    }

    /// A body exactly at the cap is returned whole, chunked or not.
    #[tokio::test]
    async fn a_body_at_the_cap_is_returned() {
        ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/exact"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body(64)))
            .mount(&server)
            .await;
        let client = attachment_client(Duration::from_secs(5)).unwrap();
        let result = download(&client, &format!("{}/exact", server.uri()), 64).await;
        // The server is dropped before the result's own unwrap and the asserts can
        // panic.
        drop(server);
        let bytes = result.unwrap();
        assert_eq!(bytes.len(), 64);
        assert_eq!(bytes, body(64).into_bytes());

        let chunks: Vec<Vec<u8>> = (0..2).map(|_| body(32).into_bytes()).collect();
        let bytes = download(&client, &raw_server(chunked_response(&chunks)), 64)
            .await
            .unwrap();
        assert_eq!(bytes.len(), 64);
    }

    /// A stalled download ends at the client's timeout, and its error text never
    /// carries the URL's path or query (a signed attachment URL is secret-like).
    #[tokio::test]
    async fn a_stalled_download_times_out() {
        ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;
        let client = attachment_client(Duration::from_secs(1)).unwrap();
        let url = format!("{}/slow?token=secret", server.uri());
        let result = tokio::time::timeout(Duration::from_secs(3), download(&client, &url, 1024))
            .await
            .expect("the download ended within the test's patience");
        // The server is dropped before the result's own unwrap and the assert can
        // panic.
        drop(server);
        let error = result.unwrap_err();
        assert!(
            !error.contains("/slow") && !error.contains("token=secret"),
            "the URL is not in the error: {error}"
        );
    }

    /// An expired signed link answers 403, and the status error never carries the
    /// URL's path or query (a signed attachment URL is secret-like).
    #[tokio::test]
    async fn a_403_error_never_carries_the_url() {
        ring_provider();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/gone"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let client = attachment_client(Duration::from_secs(5)).unwrap();
        let result = download(
            &client,
            &format!("{}/gone?token=secret", server.uri()),
            1024,
        )
        .await;
        // The server is dropped before the result's own unwrap and the assert can
        // panic.
        drop(server);
        let error = result.unwrap_err();
        assert!(
            !error.contains("/gone") && !error.contains("token=secret"),
            "the URL is not in the error: {error}"
        );
    }

    /// A body read that ends early (announced length, fewer bytes, closed stream)
    /// fails without the URL's path or query in its error.
    #[tokio::test]
    async fn a_short_body_error_never_carries_the_url() {
        ring_provider();
        // Announces 60 bytes, sends 10 and closes: the read ends mid-body.
        let response = b"HTTP/1.1 200 OK\r\nContent-Length: 60\r\n\r\nxxxxxxxxxx".to_vec();
        let url = format!("{}/gone?token=secret", raw_server(response));
        let client = attachment_client(Duration::from_secs(5)).unwrap();
        let error = download(&client, &url, 64).await.unwrap_err();
        assert!(
            !error.contains("/gone") && !error.contains("token=secret"),
            "the URL is not in the error: {error}"
        );
    }
}
