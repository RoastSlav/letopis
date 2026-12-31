//! The chat's end-to-end flow: the user's message goes in, the
//! hub's receipt and its answer card come back through the polling route, a press on
//! the card's button changes that row and spends its buttons — all over the HTTP
//! routes, a memory store and a scripted handler.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{CONTENT_TYPE, COOKIE};
use axum::http::{HeaderValue, Method, StatusCode};
use letopis_core::chat::{Button, ButtonAction, Inbound, Outbound};
use letopis_core::ids::ProposalId;
use letopis_core::ports::{ChatGateway, InboundHandler};
use letopis_core::proposal::ProposalDecision;
use serde_json::Value;
use support::{App, TestFiles, app, app_with_chat, body_text, login, send};

/// The scripted handler: for a message, a receipt and an answer with one proposal
/// button; for a press on that card, the card's own edit — the decision text and no
/// buttons (the hub's proposal press is tested in; here only the route's
/// half of the flow).
struct Scripted {
    gateway: Arc<letopis_web::chat::AppChat>,
}

#[async_trait]
impl InboundHandler for Scripted {
    async fn handle(&self, event: Inbound) {
        match event {
            Inbound::Message { channel, .. } => {
                let _ = self
                    .gateway
                    .send(Outbound::text(channel.clone(), "saved"))
                    .await;
                let mut answer = Outbound::text(channel, "the answer");
                answer.buttons = vec![Button {
                    label: "Accept".to_string(),
                    action: ButtonAction::Proposal {
                        id: ProposalId::new(),
                        action: ProposalDecision::Accept,
                    },
                }];
                let _ = self.gateway.send(answer).await;
            }
            Inbound::Button { message, .. } => {
                let _ = self
                    .gateway
                    .edit(
                        &message,
                        Outbound::text(message.channel.clone(), "accepted"),
                    )
                    .await;
            }
            Inbound::Command { .. } => {}
        }
    }
}

/// A session's cookie and CSRF token.
async fn session(app: &App) -> (String, String) {
    login(app).await
}

/// A request with the session cookie and the JSON routes' CSRF header.
fn request(token: &str, csrf: &str, method: Method, uri: &str, body: Body) -> Request {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-letopis_session={token}")).unwrap(),
        )
        .header("x-csrf-token", HeaderValue::from_str(csrf).unwrap())
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .unwrap()
}

/// One request through the app: the answer's status and its JSON body.
async fn call(
    app: &App,
    token: &str,
    csrf: &str,
    method: Method,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = send(
        &app.router,
        request(token, csrf, method, uri, Body::from(body.to_string())),
    )
    .await;
    let status = response.status();
    let text = body_text(response).await;
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"));
    (status, value)
}

/// The whole flow: a message, the receipt and the answer card, a press, and the card
/// changed with its buttons gone.
#[tokio::test]
async fn a_message_a_card_and_a_press_flow_through_the_polling_route() {
    let base = app().await;
    let gateway = Arc::new(letopis_web::chat::AppChat::new(
        base.store.clone(),
        base.clock.clone(),
    ));
    let app = app_with_chat(
        &base,
        Arc::new(Scripted { gateway }),
        Arc::new(TestFiles::default()),
    );
    let (token, csrf) = session(&app).await;
    // 1. The user's message: stored, and the handler's rows written behind it.
    let (status, value) = call(
        &app,
        &token,
        &csrf,
        Method::POST,
        "/chat/send",
        serde_json::json!({ "text": "buy milk" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(value["message"]["text"], "buy milk");
    // 2. The poll: the message, the receipt and the answer with its button.
    let (status, value) = call(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = value["messages"].as_array().unwrap().clone();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["text"], "buy milk");
    assert_eq!(rows[1]["text"], "saved");
    let card = &rows[2];
    assert_eq!(card["text"], "the answer");
    assert_eq!(card["buttons"].as_array().unwrap().len(), 1);
    let button = card["buttons"][0]["id"].as_str().unwrap().to_string();
    let seq = value["seq"].as_i64().unwrap();
    // 3. The press on the card's button.
    let (status, _) = call(
        &app,
        &token,
        &csrf,
        Method::POST,
        "/chat/press",
        serde_json::json!({ "message": card["id"], "button": button }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    // 4. The poll from the previous seq: the card row changed, its buttons gone.
    let (status, value) = call(
        &app,
        &token,
        &csrf,
        Method::GET,
        &format!("/chat/messages?after={seq}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = value["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "only the changed row came back");
    assert_eq!(rows[0]["id"], card["id"]);
    assert_eq!(rows[0]["text"], "accepted");
    assert_eq!(rows[0]["buttons"], Value::Array(Vec::new()));
    assert!(rows[0]["seq"].as_i64().unwrap() > seq);
    // The conversation holds all four rows now, in order.
    let (status, value) = call(
        &app,
        &token,
        &csrf,
        Method::GET,
        "/chat/messages",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows: Vec<String> = value["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        rows,
        ["buy milk", "saved", "accepted"],
        "the edited card keeps its place"
    );
}
