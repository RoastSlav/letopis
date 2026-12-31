//! One hooked store for tests: every port method runs a hook before delegating to an
//! inner [`MemoryStore`], so a test changes a few methods without repeating the whole
//! port list.
//!
//! The hook is a closure over the method name: [`Hook::Pass`] delegates, [`Hook::Fail`]
//! answers with the error, [`Hook::Run`] awaits a future (a gate) and then delegates.
//! [`HookedStore`] implements the 24 store traits the engine's `Store` bundles, so the
//! blanket impl makes it a `Store`; it does not implement `WebAuthRepo`. The method
//! bodies live in the part files below, one `impl` block per trait.

mod api_settings;
mod captures;
mod ledger;
mod prefs_jobs;
mod review_props;

use letopis_core::attention::Ask;
use letopis_core::error::StoreError;
use letopis_core::ports::ItemQuery;
use letopis_memory::MemoryStore;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// What a hooked store method does before delegating: pass through, fail with an
/// error, or await a future (a gate) and then delegate.
pub enum Hook {
    /// Delegate right away.
    Pass,
    /// Answer with this error; the inner store is not touched.
    Fail(StoreError),
    /// Await this future, then delegate.
    Run(Pin<Box<dyn Future<Output = ()> + Send>>),
}

/// A store over an inner [`MemoryStore`]: every port method calls the hook with its
/// name first, then delegates. A test changes the methods it cares about; everything
/// else behaves like the memory store.
pub struct HookedStore {
    inner: Arc<MemoryStore>,
    hook: Box<dyn Fn(&'static str) -> Hook + Send + Sync>,
    extra_asks: Mutex<Vec<Ask>>,
    queries: Mutex<Vec<ItemQuery>>,
}

impl HookedStore {
    /// A store over `inner` whose hook decides per method name; the closure is called
    /// with the method's name on every call.
    pub fn new(
        inner: Arc<MemoryStore>,
        hook: impl Fn(&'static str) -> Hook + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner,
            hook: Box::new(hook),
            extra_asks: Mutex::new(Vec::new()),
            queries: Mutex::new(Vec::new()),
        }
    }

    /// Every [`ItemQuery`] a `list_items` call passed, in call order: a test reads
    /// them to see which reads a service makes (the tidy pass must not read
    /// every item for its topic rows).
    pub fn item_queries(&self) -> Vec<ItemQuery> {
        self.queries.lock().unwrap().clone()
    }

    /// Runs the hook for `name`: pass, fail with the hook's error, or await the hook's
    /// future. Every port method starts with this before delegating.
    async fn before(&self, name: &'static str) -> Result<(), StoreError> {
        match (self.hook)(name) {
            Hook::Pass => Ok(()),
            Hook::Fail(error) => Err(error),
            Hook::Run(fut) => {
                fut.await;
                Ok(())
            }
        }
    }

    /// Hands `ask` back on every `asks_since` read: a ledger row whose subject the
    /// store does not know, for tests that seed asks without filing items.
    pub fn add_ask(&self, ask: Ask) {
        self.extra_asks.lock().unwrap().push(ask);
    }
}

#[cfg(test)]
mod tests {
    use super::{Hook, HookedStore};
    use crate::fixtures::text_capture;
    use jiff::Timestamp;
    use letopis_core::attention::{Ask, AskSurface};
    use letopis_core::error::StoreError;
    use letopis_core::ids::AskId;
    use letopis_core::ports::{AttentionRepo, CaptureRepo};
    use letopis_memory::MemoryStore;
    use std::sync::{Arc, Mutex};

    fn at() -> Timestamp {
        Timestamp::from_second(1_700_000_000).unwrap()
    }

    fn ask() -> Ask {
        Ask {
            id: AskId::new(),
            surface: AskSurface::Review,
            subject_item: None,
            subject_proposal: None,
            chat_message: None,
            asked_at: at(),
            answered_at: None,
            answer: None,
            expires_at: None,
        }
    }

    /// Pass delegates: the save lands in the inner store and comes back.
    #[tokio::test]
    async fn pass_delegates_to_the_inner_store() {
        let inner = Arc::new(MemoryStore::new());
        let store = HookedStore::new(inner.clone(), |_| Hook::Pass);
        let capture = store
            .save_capture(text_capture("matcha", at()), at())
            .await
            .unwrap();
        assert_eq!(capture.input.raw_text, "matcha");
        assert_eq!(
            inner
                .recent_captures(Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    /// Fail answers with the hook's error and touches nothing inside.
    #[tokio::test]
    async fn fail_answers_with_the_hooks_error() {
        let inner = Arc::new(MemoryStore::new());
        let store = HookedStore::new(inner.clone(), |name| {
            if name == "save_capture" {
                Hook::Fail(StoreError::Backend("down in this test".into()))
            } else {
                Hook::Pass
            }
        });
        let error = store
            .save_capture(text_capture("matcha", at()), at())
            .await
            .unwrap_err();
        assert!(matches!(error, StoreError::Backend(_)), "{error}");
        assert!(
            inner
                .recent_captures(Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Run awaits the gate, then delegates: the call holds until the gate opens, and
    /// the write lands after it.
    #[tokio::test]
    async fn run_waits_for_the_gate_then_delegates() {
        let inner = Arc::new(MemoryStore::new());
        let (started_tx, mut started_rx) = tokio::sync::mpsc::channel(1);
        let (open_tx, open_rx) = tokio::sync::oneshot::channel::<()>();
        let pending = Arc::new(Mutex::new(Some(open_rx)));
        let store = Arc::new(HookedStore::new(inner.clone(), move |name| {
            if name == "save_capture"
                && let Some(receiver) = pending.lock().unwrap().take()
            {
                let _ = started_tx.try_send(());
                return Hook::Run(Box::pin(async move {
                    let _ = receiver.await;
                }));
            }
            Hook::Pass
        }));
        let writing = {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .save_capture(text_capture("matcha", at()), at())
                    .await
                    .unwrap()
            })
        };
        started_rx.recv().await.unwrap();
        assert!(!writing.is_finished(), "the gate holds the call");
        open_tx.send(()).unwrap();
        let capture = writing.await.unwrap();
        assert_eq!(capture.input.raw_text, "matcha");
        assert_eq!(
            inner
                .recent_captures(Timestamp::UNIX_EPOCH, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    /// `add_ask` hands the ask back on `asks_since`; the inner store has none.
    #[tokio::test]
    async fn add_ask_shows_up_in_asks_since() {
        let inner = Arc::new(MemoryStore::new());
        let store = HookedStore::new(inner.clone(), |_| Hook::Pass);
        store.add_ask(ask());
        let asks = store.asks_since(Timestamp::UNIX_EPOCH).await.unwrap();
        assert_eq!(asks.len(), 1, "the extra ask comes back");
        assert_eq!(asks[0].surface, AskSurface::Review);
        assert!(
            inner
                .asks_since(Timestamp::UNIX_EPOCH)
                .await
                .unwrap()
                .is_empty(),
            "the inner store knows nothing"
        );
    }

    /// Every port method the hooked store implements runs its own hook: each method's
    /// body — from its `async fn` line to the next `async fn` or the end of the impl —
    /// holds exactly one `self.before(` and it names the method. The count is the one
    /// number: 139 methods over the 24 store traits (`letopis-engine`'s `Store`);
    /// `before` itself is not a port method. The files are read from `src/hooked/` at
    /// test time, so a new file is never left out.
    #[test]
    fn every_port_method_runs_its_hook() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/hooked");
        let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
            .collect();
        files.sort();
        assert!(
            !files.is_empty(),
            "no hooked source files found in {}",
            dir.display()
        );

        let mut methods: Vec<(String, String)> = Vec::new();
        let mut current: Option<(String, String)> = None;
        let mut in_impl = false;
        let mut depth = 0;
        for path in &files {
            let source = std::fs::read_to_string(path).unwrap();
            for line in source.lines() {
                let trimmed = line.trim();
                if !in_impl {
                    if trimmed.starts_with("impl ") && trimmed.ends_with('{') {
                        in_impl = true;
                        depth = 1; // the impl line's own brace
                    }
                    continue;
                }
                if let Some(rest) = trimmed.strip_prefix("async fn ") {
                    let name = rest.split('(').next().unwrap().trim().to_string();
                    if name != "before" {
                        if let Some(done) = current.take() {
                            methods.push(done);
                        }
                        current = Some((name, String::new()));
                    } else {
                        current = None; // `before` is not a port method: its body goes nowhere
                    }
                }
                if let Some((_, body)) = current.as_mut() {
                    body.push_str(line);
                    body.push('\n');
                }
                depth += trimmed.matches('{').count() as i32 - trimmed.matches('}').count() as i32;
                if depth <= 0 {
                    if let Some(done) = current.take() {
                        methods.push(done);
                    }
                    in_impl = false;
                }
            }
        }
        assert_eq!(
            methods.len(),
            139,
            "the hooked store covers the whole Store"
        );
        for (name, body) in &methods {
            assert_eq!(
                body.matches("self.before(").count(),
                1,
                "{name} runs its hook more than once"
            );
            assert!(
                body.contains(&format!("self.before(\"{name}\")")),
                "{name} does not run its own hook"
            );
        }
    }
}
