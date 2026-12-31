//! A stand-in hub for the chat's browser check: seeds a two-day
//! conversation and answers messages. The picture it sends is generated here —
//! no path from outside.

use std::sync::Arc;

use async_trait::async_trait;
use letopis_core::chat::{
    AnswerLine, Button, ButtonAction, ChannelRef, Inbound, LineKind, Outbound,
};
use letopis_core::ids::ProposalId;
use letopis_core::ports::{ChatGateway, Clock, InboundHandler};
use letopis_core::proposal::ProposalDecision;
use letopis_web::WebState;
use letopis_web::chat::AppChat;
use letopis_web::chat::AppInbound;

use crate::stateful::Stateful;
use crate::support;

/// An opaque 320×200 PNG, built here so the server needs no file: the bytes of
/// a valid RGB image in two colours, so the page checks see how a picture lays
/// out.
const PNG: [u8; 718] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 1, 64, 0, 0, 0, 200, 8, 2,
    0, 0, 0, 22, 102, 175, 252, 0, 0, 2, 149, 73, 68, 65, 84, 120, 218, 237, 211, 65, 9, 0, 0, 12,
    3, 177, 250, 55, 189, 137, 232, 175, 4, 78, 193, 65, 114, 137, 134, 243, 96, 60, 15, 0, 22,
    192, 2, 88, 0, 11, 96, 1, 44, 128, 1, 22, 192, 2, 88, 0, 11, 96, 1, 44, 128, 1, 22, 192, 2, 88,
    0, 11, 96, 1, 44, 128, 1, 22, 192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 48, 192, 2, 88, 0, 11, 96,
    1, 44, 128, 5, 48, 192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 48, 192, 2, 88, 0, 11, 96, 1, 44, 128,
    5, 48, 192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0,
    6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11,
    96, 1, 44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1,
    44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 242, 0, 96, 1, 44, 128,
    5, 176, 0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176,
    0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 3, 44, 128, 5, 176, 0, 22,
    192, 2, 88, 0, 3, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 3, 44, 128, 5, 176, 0, 22, 192, 2, 88,
    0, 3, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 11, 96, 128, 5, 176, 0, 22, 192, 2, 88, 0, 11, 96,
    128, 5, 176, 0, 22, 192, 2, 88, 0, 11, 96, 128, 5, 176, 0, 22, 192, 2, 88, 0, 11, 96, 128, 61,
    0, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11,
    96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 150, 1, 0, 11, 96, 1, 44,
    128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5,
    176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0,
    22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192,
    2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 3, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0,
    3, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 3, 44, 128, 5, 176, 0, 22, 192, 2, 88, 0, 3, 236, 1,
    192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 48, 192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 48, 192, 2, 88,
    0, 11, 96, 1, 44, 128, 5, 48, 192, 2, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96,
    1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128,
    5, 176, 0, 6, 88, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0,
    22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192,
    0, 11, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 24, 96, 1, 44, 128, 5, 176, 0, 22, 192, 2, 24,
    96, 1, 44, 128, 5, 176, 0, 86, 211, 3, 239, 223, 20, 152, 239, 205, 31, 52, 0, 0, 0, 0, 73, 69,
    78, 68, 174, 66, 96, 130,
];

/// The scripted chat: reacts to a message, answers it, and sends the picture
/// when the text starts with "pic".
pub struct Scripted {
    gateway: Arc<AppChat>,
    png: String,
}

/// The proposal card's buttons: one accept, one reject with markup.
fn proposal() -> Vec<Button> {
    let id = ProposalId::new();
    [
        ("Accept", ProposalDecision::Accept),
        ("Reject <b>x</b>", ProposalDecision::Reject),
    ]
    .into_iter()
    .map(|(l, a)| Button {
        label: l.into(),
        action: ButtonAction::Proposal { id, action: a },
    })
    .collect()
}

#[async_trait]
impl InboundHandler for Scripted {
    async fn handle(&self, event: Inbound) {
        match event {
            Inbound::Message {
                channel,
                message,
                text,
                files,
                ..
            } => {
                let _ = self.gateway.react(&message, "👀").await;
                if text.starts_with("slow") {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
                let mut out = Outbound::text(
                    channel.clone(),
                    format!(
                        "You wrote {} characters and {} file(s): {}",
                        text.chars().count(),
                        files.len(),
                        files
                            .iter()
                            .map(|f| {
                                format!(
                                    "{} {} bytes, {:?}s voice={}",
                                    f.mime,
                                    f.bytes.len(),
                                    f.duration_secs,
                                    f.voice
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                );
                if text.starts_with("card") {
                    out = Outbound::text(channel.clone(), "Is this one project?");
                    out.buttons = proposal();
                }
                if text.starts_with("pic") {
                    out = Outbound::text(channel, "Here is the picture");
                    out.images = vec![self.png.clone()];
                }
                let _ = self.gateway.send(out).await;
                let _ = self.gateway.unreact(&message, "👀").await;
                let _ = self.gateway.react(&message, "✅").await;
            }
            Inbound::Button { message, .. } => {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                let _ = self
                    .gateway
                    .edit(
                        &message,
                        Outbound::text(message.channel.clone(), "Done: accepted"),
                    )
                    .await;
            }
            Inbound::Command { .. } => {}
        }
    }
}

/// The app with the chat; `seed` fills the conversation, `longchat` adds the
/// older messages the long-chat check needs. The state is built over the
/// stateful admin port: `support::app_with_chat` hard-wires
/// the fake's admin, so the helper is wired here instead.
pub async fn with_chat(
    app: &support::App,
    stateful: Arc<Stateful>,
    seed: bool,
    longchat: bool,
) -> support::App {
    let files = Arc::new(support::TestFiles::default());
    let sha = files
        .put(PNG.to_vec(), "image/png", Some("p.png"))
        .await
        .expect("put the picture")
        .sha256;
    let gateway = Arc::new(AppChat::new(app.store.clone(), app.clock.clone()));
    let ch = ChannelRef::owner("app");
    if seed {
        use letopis_core::ports::{AppDirection, AppOutbox, NewAppMessage};
        let now = app.clock.now();
        let msg = |direction, text: &str| NewAppMessage {
            channel: ch.clone(),
            direction,
            text: text.into(),
            buttons: vec![],
            lines: vec![],
            images: vec![],
            reply_to: None,
        };
        let ago = |h: i64| now - jiff::SignedDuration::from_hours(h);
        if longchat {
            for i in 0..130i64 {
                app.store
                    .add_app_message(
                        msg(
                            if i % 3 == 0 {
                                AppDirection::In
                            } else {
                                AppDirection::Out
                            },
                            &format!("Long ago {i}"),
                        ),
                        now - jiff::SignedDuration::from_mins(60 * 24 * 9 - i * 3),
                    )
                    .await
                    .expect("m");
            }
        }
        for i in 0..8 {
            app.store
                .add_app_message(
                    msg(
                        if i % 2 == 0 {
                            AppDirection::In
                        } else {
                            AppDirection::Out
                        },
                        &format!("Older message {i}"),
                    ),
                    ago(40 - i),
                )
                .await
                .expect("m");
        }
        app.store
            .add_app_message(
                msg(
                    AppDirection::In,
                    "<script>alert(1)</script> & \"quotes\"\nsecond line",
                ),
                ago(3),
            )
            .await
            .expect("m");
        app.store
            .add_app_message(
                msg(
                    AppDirection::Out,
                    &format!(
                        "https://example.org/{} and Cyrillic: Здравей",
                        "very-long-path-".repeat(12)
                    ),
                ),
                ago(3),
            )
            .await
            .expect("m");
        let mut lines = msg(AppDirection::Out, "");
        lines.lines = vec![
            AnswerLine {
                kind: LineKind::Stored,
                text: "The passport expires in March.".into(),
            },
            AnswerLine {
                kind: LineKind::Estimate,
                text: "about two weeks".into(),
            },
            AnswerLine {
                kind: LineKind::Idea,
                text: "book the photo first".into(),
            },
        ];
        app.store.add_app_message(lines, ago(2)).await.expect("m");
        let mut pic = msg(AppDirection::Out, "A picture");
        pic.images = vec![sha.clone()];
        app.store.add_app_message(pic, ago(1)).await.expect("m");
        let mut card = msg(AppDirection::Out, "Rename the passport task?");
        card.buttons = proposal();
        app.store.add_app_message(card, now).await.expect("m");
    }
    let inbound = Arc::new(AppInbound::new(
        app.store.clone(),
        Arc::new(Scripted { gateway, png: sha }),
        app.clock.clone(),
    ));
    let mut deps = support::deps(app.store.clone(), app.clock.clone());
    deps.files = files;
    let state = WebState::new(deps, app.service.clone(), stateful).with_chat(inbound);
    let router = letopis_web::router(state.clone());
    support::App {
        router,
        state,
        store: app.store.clone(),
        clock: app.clock.clone(),
        service: app.service.clone(),
        admin: app.admin.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::PNG;

    /// The picture the server serves is a real 320×200 PNG:
    /// the IHDR header carries the size the page checks lay out.
    #[test]
    fn the_picture_is_320_by_200() {
        assert_eq!(&PNG[0..8], b"\x89PNG\r\n\x1a\n", "the PNG signature");
        let width = u32::from_be_bytes(PNG[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(PNG[20..24].try_into().unwrap());
        assert_eq!((width, height), (320, 200), "the IHDR width and height");
    }
}
