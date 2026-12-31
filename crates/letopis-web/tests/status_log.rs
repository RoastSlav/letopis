//! The start page's failed-read log capture.
//! It lives apart from the page tests on purpose: the log capture
//! needs the handler's call sites to register under a guard's interest (a
//! callsite's cached interest is process-wide, and a test running without a guard
//! can cache it disabled for good); every test here installs its own guard, in
//! this file's own process — the same shape as `settings_log.rs`.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::http::{Method, StatusCode};
use letopis_core::change::{ChangeOp, ChangeSet, ItemDraft, RunKind};
use letopis_core::error::StoreError;
use letopis_core::item::{ItemKind, Sensitivity};
use letopis_core::ports::{AdminError, Clock, KnowledgeWrite};
use letopis_testkit::{Hook, HookedStore};
use support::{App, app, app_with_store, cookie_form, login, send};

/// A buffer a tracing subscriber writes into: collects every line the capture
/// sees (the same shape as the settings' log tests).
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    /// The captured log, one entry per line.
    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
            .lines()
            .map(str::to_string)
            .collect()
    }
    /// Empty the buffer, so the test counts one request's lines.
    fn clear(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// File one task titled `title`, due on `due`, at `sensitivity`.
async fn file_task(app: &App, title: &str, due: &str, sensitivity: Sensitivity) {
    let mut draft = ItemDraft::new(ItemKind::Task, title);
    draft.due = Some(due.parse().expect("the date parses"));
    draft.sensitivity = sensitivity;
    let mut set = ChangeSet::new(RunKind::Filing, None);
    set.ops = vec![ChangeOp::Create {
        draft,
        reason: "test fixture".into(),
    }];
    app.store
        .apply(set, app.clock.now())
        .await
        .expect("the set applies");
}

/// one warn per failed read, right after the join, with
/// the error's kind only — never an item's text. All five reads fail here; the
/// one request under test answers them with exactly five lines.
#[test]
fn failed_reads_are_logged_once_each_without_their_text() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the runtime builds");
        runtime.block_on(async {
            let app = app().await;
            file_task(&app, "Call Ivan", "2026-12-08", Sensitivity::Normal).await;
            app.admin
                .set_status(Err(AdminError("the store is down".to_string())));
            app.admin.set_fail(&["plugins"]);
            app.admin
                .set_monthly_budget(Err(AdminError("no budget".to_string())));
            let store = Arc::new(HookedStore::new(app.store.clone(), |name| {
                if matches!(name, "open_proposals" | "asks_since" | "list_items") {
                    Hook::Fail(StoreError::Backend("down in this test".into()))
                } else {
                    Hook::Pass
                }
            }));
            let hooked = app_with_store(&app, store);
            let (token, _csrf) = login(&hooked).await;
            buffer.clear();
            let response = send(&hooked.router, cookie_form(&token, Method::GET, "/", "")).await;
            assert_eq!(response.status(), StatusCode::OK);
            let lines = buffer.lines();
            let failed: Vec<String> = lines
                .iter()
                .filter(|line| line.contains("read failed"))
                .cloned()
                .collect();
            assert_eq!(failed.len(), 5, "{lines:?}");
            for name in ["status", "today", "inbox count", "plugins", "budget"] {
                assert!(
                    failed
                        .iter()
                        .any(|line| line.contains(&format!("the {name} read failed"))),
                    "{lines:?}"
                );
            }
            // The error's kind stands in its line; no item's text does.
            assert!(
                failed.iter().any(|line| line.contains("the store is down")),
                "{lines:?}"
            );
            assert!(
                failed.iter().any(|line| line.contains("no budget")),
                "{lines:?}"
            );
            assert!(
                !lines.iter().any(|line| line.contains("Call Ivan")),
                "the item's text stays out of the log: {lines:?}"
            );
        });
    });
}
