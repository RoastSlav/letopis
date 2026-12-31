//! The check step's word: folding the fixes into the receipt the filing
//! sent, and the one question message. Reads `CheckCapture`'s `deps` from the parent
//! module.

use super::{CheckCapture, CheckNote};
use crate::process::ReceiptNote;
use letopis_core::capture::Capture;
use letopis_core::change::{AppliedRun, UndoTarget};
use letopis_core::chat::{Button, ButtonAction, ChannelRef, Outbound};

impl CheckCapture {
    /// The check step's word: the fixes fold into the receipt the
    /// filing sent — one edit, no new message — and only a question gets a message of
    /// its own. The question arrives already filtered for rule R12 and capped (see
    /// `filter_question` in the parent). With no receipt to fold into (a CLI capture, a
    /// failed send, an older payload), the fixes go as the old single message, and a
    /// question rides with them. A failed edit falls back to that message,
    /// and the fold is skipped when the filing run was already undone. Silent when
    /// nothing changed and no question.
    pub(super) async fn speak(
        &self,
        capture: &Capture,
        question: Option<String>,
        outcome: Option<&(AppliedRun, Vec<CheckNote>)>,
        receipt: Option<&ReceiptNote>,
        filing_undone: bool,
    ) {
        let Some(channel) = capture.reply_channel() else {
            return; // nothing to reply to (a CLI capture).
        };
        let fix_lines: Vec<String> = outcome
            .map(|(_, notes)| notes.iter().map(CheckNote::line).collect())
            .unwrap_or_default();
        let question = question.as_deref().map(str::trim).filter(|q| !q.is_empty());
        // The fixes fold into the receipt: edit it, send nothing new. Skipped when the
        // filing run was already undone.
        let mut folded = false;
        if !fix_lines.is_empty()
            && !filing_undone
            && let Some(receipt) = receipt
        {
            let mut lines = vec![receipt.text.clone()];
            lines.extend(fix_lines.iter().cloned());
            let mut outbound = Outbound::text(receipt.message.channel.clone(), lines.join("\n"));
            outbound.buttons = receipt.buttons.clone();
            if let Some((run, _)) = outcome {
                outbound.buttons.push(Button {
                    label: "Undo check".to_string(),
                    action: ButtonAction::Undo(UndoTarget::Run(run.run)),
                });
            }
            match self.deps.chat.edit(&receipt.message, outbound).await {
                Ok(()) => folded = true,
                // The edit failed (the message was deleted, or the
                // folded text is over the platform's length limit) — deliver the fix
                // lines as a message instead of dropping them.
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "could not fold the check fixes into the receipt; sending them instead"
                    );
                }
            }
        }
        // A question is the only message the step sends on its own. The fixes ride it
        // when they did not land in the receipt (no receipt, a failed edit, or an
        // undone filing) — or go as the old single message when there is no question
        // either.
        if question.is_some() || (!folded && !fix_lines.is_empty()) {
            let mut lines: Vec<String> = if !folded && !fix_lines.is_empty() {
                fix_lines.clone()
            } else {
                Vec::new()
            };
            if let Some(question) = question {
                lines.push(format!("? {question}"));
            }
            self.send_check_message(channel, lines, outcome).await;
        }
    }

    /// Sends one check message with an "Undo check" button for the check run, when
    /// there was one; a send failure is logged, not fatal — the run is in the log.
    async fn send_check_message(
        &self,
        channel: &str,
        lines: Vec<String>,
        outcome: Option<&(AppliedRun, Vec<CheckNote>)>,
    ) {
        let mut outbound = Outbound::text(ChannelRef(channel.to_string()), lines.join("\n"));
        if let Some((run, _)) = outcome {
            outbound.buttons.push(Button {
                label: "Undo check".to_string(),
                action: ButtonAction::Undo(UndoTarget::Run(run.run)),
            });
        }
        if let Err(e) = self.deps.chat.send(outbound).await {
            tracing::error!(error = %e, "could not send the check message to the chat");
        }
    }
}
