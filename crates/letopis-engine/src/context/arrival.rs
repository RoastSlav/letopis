//! How a capture arrived, in words, for the filing and answer prompts.

use letopis_core::capture::{Capture, CaptureKind, CaptureSource};

/// How the message arrived, in words: "a voice message on Discord", "typed on the command
/// line", "imported from <file>".
pub(crate) fn arrival(capture: &Capture) -> String {
    match capture.input.source {
        CaptureSource::Import => match capture.input.imported_from.as_deref() {
            Some(from) => format!("imported from {from}"),
            None => "imported from old history".to_string(),
        },
        CaptureSource::Plugin => {
            let plugin = capture
                .input
                .channel
                .as_deref()
                .and_then(|channel| channel.strip_prefix("plugin:"))
                .unwrap_or("unknown");
            format!(
                "sent by the {plugin} plugin with data from an outside service (not the \
                 owner's words)"
            )
        }
        source => {
            let what = match capture.input.kind {
                CaptureKind::Text => "typed",
                CaptureKind::Voice => "a voice message",
                CaptureKind::Image => "an image",
            };
            let where_ = match source {
                CaptureSource::Discord => "on Discord",
                CaptureSource::Telegram => "on Telegram",
                CaptureSource::Cli => "on the command line",
                CaptureSource::Import => "",
                CaptureSource::Plugin => "",
                CaptureSource::Api => "to an assistant app (relayed over the API)",
                CaptureSource::App => "in the Letopis app",
                CaptureSource::ApiNote => {
                    return "a note an assistant app wrote about the owner (the app's own \
                            conclusion, not the owner's words)"
                        .to_string();
                }
            };
            format!("{what} {where_}").trim().to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;
    use letopis_core::capture::{CaptureStatus, Enrichment, NewCapture};
    use letopis_core::ids::CaptureId;
    use letopis_core::item::Sensitivity;

    fn capture(source: CaptureSource) -> Capture {
        Capture {
            id: CaptureId::new(),
            input: NewCapture {
                source,
                kind: CaptureKind::Text,
                raw_text: "x".to_string(),
                files: Vec::new(),
                said_at: Timestamp::UNIX_EPOCH,
                channel: None,
                imported_from: None,
                sensitivity: Sensitivity::Normal,
            },
            enrichment: Enrichment::default(),
            status: CaptureStatus::Pending,
            error: None,
            saved_at: Timestamp::UNIX_EPOCH,
            processed_at: None,
        }
    }

    #[test]
    fn api_sources_say_who_wrote_the_words() {
        assert_eq!(
            arrival(&capture(CaptureSource::Api)),
            "typed to an assistant app (relayed over the API)"
        );
        assert_eq!(
            arrival(&capture(CaptureSource::ApiNote)),
            "a note an assistant app wrote about the owner (the app's own conclusion, not the owner's words)"
        );
        assert_eq!(
            arrival(&capture(CaptureSource::Discord)),
            "typed on Discord"
        );
    }

    /// The web chat is where the user typed or spoke: the prompt says so plainly.
    #[test]
    fn an_app_capture_says_where() {
        assert_eq!(
            arrival(&capture(CaptureSource::App)),
            "typed in the Letopis app"
        );
        let mut voice = capture(CaptureSource::App);
        voice.input.kind = CaptureKind::Voice;
        assert_eq!(arrival(&voice), "a voice message in the Letopis app");
    }

    #[test]
    fn a_plugin_capture_says_which_plugin_and_that_it_is_not_the_owner() {
        let mut plugin = capture(CaptureSource::Plugin);
        plugin.input.channel = Some("plugin:mail".to_string());
        assert_eq!(
            arrival(&plugin),
            "sent by the mail plugin with data from an outside service (not the owner's words)"
        );
    }
}
