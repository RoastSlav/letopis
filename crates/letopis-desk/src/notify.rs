//! Desktop notifications through `notify-send`: one fixed argv per notice (the app
//! name, an expiry, the private-synchronous hint, then `--` and the title and body as
//! separate argv entries), no shell, argv only (R3). When `[ptt] notify = false` or
//! `notify-send` is missing, nothing is shown and nothing fails.

use crate::spawn::Spawner;

/// The notification program: `notify-send`, the desk crate's only notify spawn site.
pub const NOTIFY_SEND: &str = "notify-send";
/// How long a notice's bubble stays, in milliseconds.
pub const EXPIRE_MS: u64 = 5000;
/// The replace keys of the bubbles: status notices replace each other under
/// `letopis-ptt`, answer notices under `letopis-answer` — an answer never eats a
/// status bubble, and a fresh recording's "Recording…" survives an old follower.
/// Status notices (recording, sent, errors) use this key.
pub const KEY_STATUS: &str = "letopis-ptt";
/// Answer notices (the transcript, the chat messages, "Still working") use this key:
/// they replace each other, never a status bubble.
pub const KEY_ANSWER: &str = "letopis-answer";

/// Escapes a notice body for the desktop: the bubble is read as markup, and
/// `notify-send` itself turns backslash sequences into characters — so double every
/// `\`, then `&` → `&amp;`, `<` → `&lt;`, `>` → `&gt;`. Hub text is data: after this
/// it arrives literally.
pub fn escape_body(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// One notification: the bubble's title and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// The bubble's title.
    pub title: String,
    /// The bubble's body.
    pub body: String,
    /// The replace key: [`KEY_STATUS`] or [`KEY_ANSWER`].
    pub key: &'static str,
}

/// Shows notifications. Never fails: a missing `notify-send` or a disabled notifier
/// shows nothing and is not an error.
pub trait Notifier: Send + Sync {
    /// Shows one notice.
    fn show(&self, notice: &Notice);
}

/// The real notifier: runs `notify-send` through the [`Spawner`] seam.
pub struct DesktopNotifier<'a> {
    spawner: &'a dyn Spawner,
}

impl<'a> DesktopNotifier<'a> {
    /// A notifier over `spawner`.
    pub fn new(spawner: &'a dyn Spawner) -> Self {
        Self { spawner }
    }

    /// The argv of one notice: the app name, the expiry and the hint first, then `--`
    /// always, then the title and the escaped body as separate entries — a text
    /// beginning with `-` is safe, markup and backslashes arrive literally, and no
    /// shell is involved.
    pub fn argv(notice: &Notice) -> Vec<String> {
        vec![
            "--app-name=Letopis".to_string(),
            format!("--expire-time={EXPIRE_MS}"),
            format!(
                "--hint=string:x-canonical-private-synchronous:{}",
                notice.key
            ),
            "--".to_string(),
            notice.title.clone(),
            escape_body(&notice.body),
        ]
    }
}

impl Notifier for DesktopNotifier<'_> {
    fn show(&self, notice: &Notice) {
        // A missing notify-send is ignored: the key press has no terminal, and a
        // missing notification program must never fail the command.
        let _ = self.spawner.run(NOTIFY_SEND, &Self::argv(notice));
    }
}

/// Wraps a notifier with an enabled flag: shows only when enabled (`[ptt] notify`).
pub struct Gated<'a> {
    inner: &'a dyn Notifier,
    enabled: bool,
}

impl<'a> Gated<'a> {
    /// A notifier that delegates to `inner` only when `enabled`.
    pub fn new(inner: &'a dyn Notifier, enabled: bool) -> Self {
        Self { inner, enabled }
    }
}

impl Notifier for Gated<'_> {
    fn show(&self, notice: &Notice) {
        if self.enabled {
            self.inner.show(notice);
        }
    }
}

/// A notifier that records every notice: the flow tests read them back and check
/// that no secret reached one.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct RecordingNotifier {
    notices: std::sync::Mutex<Vec<Notice>>,
}

#[cfg(test)]
impl RecordingNotifier {
    /// A fresh recorder.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The notices recorded so far, in order.
    pub(crate) fn notices(&self) -> Vec<Notice> {
        self.notices
            .lock()
            .expect("the recorder's mutex is not poisoned")
            .clone()
    }
}

#[cfg(test)]
impl Notifier for RecordingNotifier {
    fn show(&self, notice: &Notice) {
        self.notices
            .lock()
            .expect("the recorder's mutex is not poisoned")
            .push(notice.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptt::tests::{Call, FakeSpawner};
    use std::io;

    #[test]
    fn notify_builds_the_argv_without_a_shell() {
        let spawner = FakeSpawner::new(&[]);
        let notice = Notice {
            title: "-dash title".to_string(),
            body: "body".to_string(),
            key: KEY_STATUS,
        };
        DesktopNotifier::new(&spawner).show(&notice);
        let calls = spawner.calls();
        let [Call::Run(program, args)] = &calls[..] else {
            panic!("one run");
        };
        assert_eq!(program, NOTIFY_SEND);
        assert_eq!(
            args,
            &[
                "--app-name=Letopis".to_string(),
                "--expire-time=5000".to_string(),
                "--hint=string:x-canonical-private-synchronous:letopis-ptt".to_string(),
                "--".to_string(),
                "-dash title".to_string(),
                "body".to_string(),
            ]
        );
    }

    #[test]
    fn hub_text_arrives_literally() {
        // Markup and backslash sequences in the body are escaped, so the desktop shows
        // them exactly as the hub wrote them.
        let spawner = FakeSpawner::new(&[]);
        let notice = Notice {
            title: "Letopis".to_string(),
            body: "a & <b>c</b> \\074 \\n".to_string(),
            key: KEY_STATUS,
        };
        DesktopNotifier::new(&spawner).show(&notice);
        let calls = spawner.calls();
        let [Call::Run(_, args)] = &calls[..] else {
            panic!("one run");
        };
        assert_eq!(
            args.last(),
            Some(&"a &amp; &lt;b&gt;c&lt;/b&gt; \\\\074 \\\\n".to_string())
        );
    }

    #[test]
    fn notifications_off_runs_nothing() {
        let spawner = FakeSpawner::new(&[]);
        let notice = Notice {
            title: "t".to_string(),
            body: "b".to_string(),
            key: KEY_STATUS,
        };
        // The gate is the flow's: disabled means the inner notifier never sees it.
        let recorder = RecordingNotifier::new();
        Gated::new(&recorder, false).show(&notice);
        assert!(recorder.notices().is_empty());
        assert!(spawner.calls().is_empty());
    }

    #[test]
    fn a_missing_notify_send_is_not_an_error() {
        let spawner = FakeSpawner::with_errors(
            None,
            Some((io::ErrorKind::NotFound, "no such file".to_string())),
        );
        let notice = Notice {
            title: "t".to_string(),
            body: "b".to_string(),
            key: KEY_STATUS,
        };
        // The run was attempted; its error is ignored — nothing fails.
        DesktopNotifier::new(&spawner).show(&notice);
        assert_eq!(spawner.calls().len(), 1);
    }
}
