//! Following the hub's answer: after a successful upload, poll
//! `GET /v1/voice/{capture}?after=<seq>` every second for at most 90 s and show what
//! the hub heard and answered in desktop notifications. The loop ends at a terminal
//! status once one more poll returned nothing new, at the deadline ("Still working;
//! see the chat page"), or after three network failures in a row (silently). Hub text
//! reaches notifications only — never a log file or stdout.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::cli::Flow;

/// How many characters of hub text a notice shows.
pub const MAX_CHARS: usize = 200;

/// How long the loop waits between polls, how long it runs at most, and how many
/// network failures in a row it tolerates. Tests shorten
/// the defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Waits {
    /// Time between two polls.
    pub poll: Duration,
    /// How long the whole loop runs at most.
    pub deadline: Duration,
    /// Poll failures in a row the loop tolerates before it ends silently.
    pub max_failures: u32,
}

impl Default for Waits {
    /// The default waits: 1 s polls, 90 s at most, 3 failures in a row.
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            deadline: Duration::from_secs(90),
            max_failures: 3,
        }
    }
}

/// How the follow loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The status went terminal and one more poll returned nothing new.
    Done,
    /// The deadline passed; the "Still working" notice was shown.
    Deadline,
    /// The failures ran out; the loop ended silently.
    GaveUp,
    /// A newer recording replaced this follower; the loop ended silently.
    Superseded,
}

/// How long one poll request may take at most: the deadline bounds the loop, and
/// every request and sleep gets the lesser of the time left and this cap.
const REQUEST_CAP: Duration = Duration::from_secs(10);

/// Cuts `text` to at most `max` characters on a character boundary, adding `…` when
/// it cut something.
pub fn cut(text: &str, max: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Whether `status` is one the hub will not leave: filed, checked or failed.
fn terminal(status: &str) -> bool {
    matches!(status, "filed" | "checked" | "failed")
}

/// Follows one capture from `after`: polls until the deadline, a terminal status with
/// one empty poll after it (the poll before it terminal too, so an answer written just
/// after is still shown), [`Waits::max_failures`] failures in a row, or the marker file
/// naming another capture (a newer recording replaced this follower). Each new message
/// and the first transcript are shown through `flow` as answer notices, cut to
/// [`MAX_CHARS`]; hub text never goes anywhere else. Every request and sleep is capped
/// at the time left and [`REQUEST_CAP`], so the deadline bounds one request too.
#[allow(
    clippy::too_many_arguments,
    reason = "the poll needs the connection, the target, the marker and the waits; splitting them into a struct would only move the arguments"
)]
pub async fn follow(
    client: &reqwest::Client,
    hub: &str,
    token: &str,
    capture: &str,
    after: i64,
    follow_file: &Path,
    flow: &mut Flow<'_>,
    waits: &Waits,
) -> End {
    let deadline = tokio::time::Instant::now() + waits.deadline;
    let mut seq = after;
    let mut heard = false;
    let mut failures = 0;
    let mut prev_terminal = false;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            flow.tell_answer("Still working; see the chat page");
            return End::Deadline;
        }
        // Only the newest follower lives: the marker names this follower's capture.
        if let Ok(id) = std::fs::read_to_string(follow_file)
            && id.trim() != capture
        {
            return End::Superseded;
        }
        let url = format!(
            "{}/v1/voice/{capture}?after={seq}",
            hub.trim_end_matches('/')
        );
        // A transport error, a timeout, a non-2xx answer or a body that is not JSON
        // all count as one poll failure; the allowed run ends the loop silently.
        let value: Value = match client
            .get(&url)
            .bearer_auth(token)
            .timeout(left.min(REQUEST_CAP))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => match response.bytes().await {
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                Err(_) => Value::Null,
            },
            _ => Value::Null,
        };
        if value.is_null() {
            failures += 1;
            if failures >= waits.max_failures {
                return End::GaveUp;
            }
            tokio::time::sleep(waits.poll.min(left)).await;
            continue;
        }
        failures = 0;
        let mut fresh = false;
        // The transcript, once, when it first appears.
        if let Some(text) = value.get("transcript").and_then(Value::as_str)
            && !heard
        {
            heard = true;
            fresh = true;
            flow.tell_answer(format!("Heard: {}", cut(text, MAX_CHARS)));
        }
        // Each new message, once: only `seq` past what was already seen.
        if let Some(messages) = value.get("messages").and_then(Value::as_array) {
            for message in messages {
                let message_seq = message.get("seq").and_then(Value::as_i64).unwrap_or(0);
                if message_seq > seq {
                    if let Some(text) = message.get("text").and_then(Value::as_str) {
                        fresh = true;
                        flow.tell_answer(cut(text, MAX_CHARS));
                    }
                    seq = message_seq;
                }
            }
        }
        if let Some(current) = value.get("seq").and_then(Value::as_i64) {
            seq = seq.max(current);
        }
        // A terminal status ends the loop once one more poll returned nothing new —
        // and that poll's predecessor was terminal too, so an answer written just
        // after a terminal-looking answer is still shown.
        let status = value
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let status_terminal = terminal(status);
        if status_terminal && !fresh && prev_terminal {
            return End::Done;
        }
        prev_terminal = status_terminal;
        tokio::time::sleep(waits.poll.min(left)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Flow;
    use crate::notify::{Gated, KEY_ANSWER, RecordingNotifier};
    use crate::tls;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The test waits: 1 ms polls, a generous deadline, 3 failures.
    fn waits() -> Waits {
        Waits {
            poll: Duration::from_millis(1),
            deadline: Duration::from_secs(5),
            max_failures: 3,
        }
    }

    /// A flow over a recording notifier, notifications on.
    fn flow(recorder: &RecordingNotifier) -> Flow<'_> {
        Flow::new(Gated::new(recorder, true))
    }

    /// The client with the ring provider installed.
    fn client() -> reqwest::Client {
        tls::ring_provider();
        reqwest::Client::new()
    }

    /// One poll answer.
    fn answer(
        status: &str,
        transcript: Option<&str>,
        messages: &str,
        seq: i64,
    ) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_string(format!(
            r#"{{"status": "{status}", "transcript": {}, "messages": {messages}, "seq": {seq}}}"#,
            transcript.unwrap_or("null")
        ))
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        // 300 multibyte characters: the cut is 200 characters plus `…`, valid UTF-8.
        let text = "Ω".repeat(300);
        let cut_text = cut(&text, MAX_CHARS);
        assert_eq!(cut_text.chars().count(), MAX_CHARS + 1);
        assert!(cut_text.ends_with('…'));
        assert!(cut_text.starts_with("ΩΩΩ"));
        // Shorter text passes through unchanged.
        assert_eq!(cut("short", MAX_CHARS), "short");
        assert_eq!(
            cut(&"Ω".repeat(MAX_CHARS), MAX_CHARS),
            "Ω".repeat(MAX_CHARS)
        );
    }

    #[tokio::test]
    async fn follow_shows_the_transcript_and_new_messages_once_each() {
        let server = MockServer::start().await;
        // First poll: pending, a transcript and one message. Then terminal: the loop
        // ends one empty poll later; each text was shown exactly once.
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer(
                "pending",
                Some("\"hello\""),
                r#"[{"seq": 1, "text": "m1"}]"#,
                1,
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer("filed", None, "[]", 2))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("follow"), "cap-1").expect("write the marker");
        let notifier = RecordingNotifier::new();
        let end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&notifier),
            &waits(),
        )
        .await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(end, End::Done);
        let notices = notifier.notices();
        let bodies: Vec<String> = notices.iter().map(|n| n.body.clone()).collect();
        assert_eq!(bodies, ["Heard: hello", "m1"]);
        // Every hub text is an answer notice: it replaces answers, never a status.
        assert!(notices.iter().all(|n| n.key == KEY_ANSWER));
        // The polls' `after` advanced: 0, then the first answer's seq, then its own.
        let after: Vec<String> = requests
            .iter()
            .map(|request| request.url.query().unwrap_or_default().to_string())
            .collect();
        assert_eq!(after, ["after=0", "after=1", "after=2"]);
    }

    #[tokio::test]
    async fn follow_stops_at_a_terminal_status() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer("pending", None, "[]", 0))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer("filed", None, "[]", 0))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("follow"), "cap-1").expect("write the marker");
        let notifier = RecordingNotifier::new();
        let end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&notifier),
            &waits(),
        )
        .await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(end, End::Done);
        assert!(notifier.notices().is_empty());
        // pending, filed, and the one empty poll that ends it.
        assert_eq!(requests.len(), 3);
    }

    #[tokio::test]
    async fn follow_gives_up_after_three_network_failures() {
        let server = MockServer::start().await;
        // Every poll fails at the hub: three in a row end the loop, silently.
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("follow"), "cap-1").expect("write the marker");
        let notifier = RecordingNotifier::new();
        let end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&notifier),
            &waits(),
        )
        .await;
        // The requests are taken and the server dropped before the asserts can
        // unwind.
        let requests = server.received_requests().await.expect("requests");
        drop(server);
        assert_eq!(end, End::GaveUp);
        assert!(notifier.notices().is_empty(), "the loop ends silently");
        assert_eq!(requests.len(), 3);
    }

    #[tokio::test]
    async fn the_deadline_bounds_one_request() {
        let server = MockServer::start().await;
        // An answer that takes 300 ms: the request gets the time left (under the
        // 100 ms deadline), times out, and the loop ends at the deadline — it does
        // not wait the request out and call the capture filed.
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(
                        r#"{"status": "filed", "transcript": null, "messages": [], "seq": 0}"#,
                    )
                    .set_delay(Duration::from_millis(300)),
            )
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("follow"), "cap-1").expect("write the marker");
        let notifier = RecordingNotifier::new();
        let waits = Waits {
            poll: Duration::from_millis(5),
            deadline: Duration::from_millis(100),
            max_failures: 10,
        };
        let start = tokio::time::Instant::now();
        let end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&notifier),
            &waits,
        )
        .await;
        // The elapsed time is taken before the drop, so the bound times the
        // follow and not the server's verify.
        let elapsed = start.elapsed();
        // The server is dropped before the asserts can unwind.
        drop(server);
        // The elapsed time proves the bound: the request is cut at the deadline
        // (100 ms), not waited out (300 ms). Without the per-request timeout the
        // loop still ends at the deadline — after the slow answer arrived and said
        // filed — so the end alone proves nothing.
        assert!(
            elapsed < Duration::from_millis(250),
            "the request was waited out: {elapsed:?}"
        );
        assert_eq!(end, End::Deadline);
        let bodies: Vec<String> = notifier.notices().into_iter().map(|n| n.body).collect();
        assert_eq!(bodies, ["Still working; see the chat page"]);
    }

    #[tokio::test]
    async fn a_long_message_is_cut_in_the_loop() {
        let server = MockServer::start().await;
        // A 300-character answer: the loop shows it cut, 200 characters plus `…`.
        let long = "Ω".repeat(300);
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer(
                "pending",
                None,
                &format!(r#"[{{"seq": 1, "text": "{long}"}}]"#),
                1,
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-1"))
            .respond_with(answer("filed", None, "[]", 1))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("follow"), "cap-1").expect("write the marker");
        let notifier = RecordingNotifier::new();
        let end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&notifier),
            &waits(),
        )
        .await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(end, End::Done);
        let notices = notifier.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].body.chars().count(), MAX_CHARS + 1);
        assert!(notices[0].body.ends_with('…'));
        assert!(notices[0].body.starts_with("ΩΩΩ"));
    }

    #[tokio::test]
    async fn only_the_newest_follower_lives() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-2"))
            .respond_with(answer(
                "pending",
                None,
                r#"[{"seq": 1, "text": "m-new"}]"#,
                1,
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/voice/cap-2"))
            .respond_with(answer("filed", None, "[]", 1))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        // The marker names the newest recording: the old follower ends silently…
        std::fs::write(dir.path().join("follow"), "cap-2").expect("write the marker");
        let old_notifier = RecordingNotifier::new();
        let old_end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-1",
            0,
            &dir.path().join("follow"),
            &mut flow(&old_notifier),
            &waits(),
        )
        .await;
        let old_requests = server.received_requests().await.expect("requests");
        // …while the newest one lives and shows everything after its own `after`.
        let new_notifier = RecordingNotifier::new();
        let new_end = follow(
            &client(),
            &server.uri(),
            "t",
            "cap-2",
            0,
            &dir.path().join("follow"),
            &mut flow(&new_notifier),
            &waits(),
        )
        .await;
        // The server is dropped before the asserts can unwind.
        drop(server);
        assert_eq!(old_end, End::Superseded);
        assert!(old_notifier.notices().is_empty());
        assert!(old_requests.is_empty());
        assert_eq!(new_end, End::Done);
        let bodies: Vec<String> = new_notifier.notices().into_iter().map(|n| n.body).collect();
        assert_eq!(bodies, ["m-new"]);
    }
}
