//! The router: fallbacks, back-offs and sensitivity pins against scripted providers,
//! a recording call log and a fake clock.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: clippy.toml's allow-unwrap-in-tests does not cover tests/ helpers"
)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::{RecordingLog, answer};
use jiff::SignedDuration;
use letopis_core::{
    error::ModelError,
    item::Sensitivity,
    model::{Cost, ImageInput, ModelRequest, ModelResponse, Role, Usage},
    ports::Models,
};
use letopis_llm::{Provider, ProviderError, ReasoningBudget, Router};
use letopis_testkit::FakeClock;

/// A provider that answers from a script: each call takes the next result, the last one
/// repeats. Records how often it was called.
struct Scripted {
    name: String,
    local: bool,
    /// `None`: trusted exactly when local.
    trust: Option<bool>,
    images: bool,
    results: Mutex<Vec<Result<ModelResponse, ProviderError>>>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(name: &str, local: bool, results: Vec<Result<ModelResponse, ProviderError>>) -> Self {
        Self {
            name: name.into(),
            local,
            trust: None,
            images: true,
            results: Mutex::new(results),
            calls: AtomicUsize::new(0),
        }
    }

    fn trusted_as(mut self, trusted: bool) -> Self {
        self.trust = Some(trusted);
        self
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Provider for Scripted {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_local(&self) -> bool {
        self.local
    }
    fn trusted(&self) -> bool {
        self.trust.unwrap_or(self.local)
    }

    fn supports_images(&self) -> bool {
        self.images
    }

    async fn complete(
        &self,
        _req: &ModelRequest,
        _budget: Option<&ReasoningBudget>,
    ) -> Result<ModelResponse, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut results = self.results.lock().unwrap();
        if results.is_empty() {
            return Err(ProviderError::Unreachable("script exhausted".into()));
        }
        if results.len() > 1 {
            results.remove(0)
        } else {
            results[0].clone()
        }
    }
}

fn down(name: &str) -> Result<ModelResponse, ProviderError> {
    Err(ProviderError::Unreachable(format!("{name} is down")))
}

/// A router over the `chat` chain, with a fake clock the test can advance.
fn build(
    providers: Vec<Arc<dyn Provider>>,
    chain: Vec<String>,
    log: Arc<RecordingLog>,
    clock: Arc<FakeClock>,
) -> Router {
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, chain);
    Router::new(providers, chains, HashMap::new(), log, clock).unwrap()
}

/// 4. The first provider fails, the second answers; both attempts are recorded.
#[tokio::test]
async fn falls_down_the_chain() {
    let a = Arc::new(Scripted::new("a", true, vec![down("a")]));
    let b = Arc::new(Scripted::new("b", true, vec![answer("b")]));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![a.clone(), b.clone()],
        vec!["a".into(), "b".into()],
        log.clone(),
        Arc::new(FakeClock::new()),
    );

    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from b");
    assert_eq!(response.provider, "b");

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok);
    assert_eq!(calls[0].provider, "a");
    assert_eq!(calls[0].model, "");
    assert!(calls[0].error.is_some());
    assert!(calls[1].ok);
    assert_eq!(calls[1].provider, "b");
    assert_eq!(calls[1].model, "b-model");
}

/// 8. Everyone fails: `Unavailable` listing both names.
#[tokio::test]
async fn all_fail_unavailable() {
    let a = Arc::new(Scripted::new("a", true, vec![down("a")]));
    let b = Arc::new(Scripted::new("b", true, vec![down("b")]));
    let router = build(
        vec![a, b],
        vec!["a".into(), "b".into()],
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );

    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    match error {
        ModelError::Unavailable { tried, .. } => {
            assert_eq!(tried.len(), 2);
            assert!(tried[0].starts_with("a: "), "{tried:?}");
            assert!(tried[1].starts_with("b: "), "{tried:?}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

/// 9. A chain naming an unknown provider fails at construction, and the
///    refusal never repeats the typed name.
#[test]
fn unknown_provider_in_chain() {
    let a = Arc::new(Scripted::new("a", true, vec![answer("a")]));
    let built = Router::new(
        vec![a],
        HashMap::from([(Role::Chat, vec!["nope".to_string()])]),
        HashMap::new(),
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );
    let error = match built {
        Ok(_) => panic!("expected an error for the unknown provider"),
        Err(error) => error,
    };
    match error {
        ModelError::Call(text) => {
            assert_eq!(
                text,
                "the chat chain names a provider that is not configured"
            );
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

/// 5. The failed provider is skipped while it is backed off, and tried again after.
#[tokio::test]
async fn backed_off_provider_is_skipped_then_tried() {
    let clock = Arc::new(FakeClock::new());
    let a = Arc::new(Scripted::new("a", true, vec![down("a")]));
    let b = Arc::new(Scripted::new("b", true, vec![answer("b")]));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![a.clone(), b.clone()],
        vec!["a".into(), "b".into()],
        log.clone(),
        clock.clone(),
    );

    // First call: a fails (a two-minute back-off), b answers.
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    // Second call: a is skipped, b answers.
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    {
        let calls = log.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[2].provider, "a");
        let error = calls[2].error.as_deref().unwrap();
        assert!(
            error.starts_with("skipped: backed off until "),
            "got {error:?}"
        );
        assert_eq!(calls[2].model, "");
        assert_eq!(calls[2].duration_ms, 0);
    }
    assert_eq!(a.call_count(), 1, "a was skipped, not called");

    // status() says the same: a is down, b is up.
    let status = router.status().await;
    assert_eq!(status.len(), 2);
    assert!(!status[0].up);
    assert!(
        status[0]
            .detail
            .as_deref()
            .unwrap()
            .starts_with("backed off until ")
    );
    assert!(status[1].up);
    assert!(status[1].detail.is_none());

    // Three minutes later the back-off has ended: a is tried again (and fails again,
    // this time for four minutes), b answers.
    clock.advance(SignedDuration::try_from_mins(3).unwrap());
    router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(a.call_count(), 2);
}

/// 7. OutOfQuota with a retry hint backs off for exactly that long.
#[tokio::test]
async fn quota_backoff_is_exact() {
    let clock = Arc::new(FakeClock::new());
    let a = Arc::new(Scripted::new(
        "a",
        true,
        vec![
            Err(ProviderError::OutOfQuota {
                retry_after_secs: Some(600),
            }),
            answer("a"),
        ],
    ));
    let router = build(
        vec![a.clone()],
        vec!["a".into()],
        Arc::new(RecordingLog::default()),
        clock.clone(),
    );

    // The quota failure backs off for ten minutes.
    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    // One second short of ten minutes: still skipped.
    clock.advance(SignedDuration::new(599, 0));
    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    match error {
        ModelError::Unavailable { tried, .. } => {
            assert_eq!(tried.len(), 1);
            assert!(tried[0].starts_with("a: backed off until "), "{tried:?}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
    assert_eq!(a.call_count(), 1);

    // The next second: tried again, and now it answers.
    clock.advance(SignedDuration::new(1, 0));
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from a");
    assert_eq!(a.call_count(), 2);
}

/// 6. A sensitive request skips the cloud provider without calling it.
#[tokio::test]
async fn sensitive_skips_cloud() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let local = Arc::new(Scripted::new("local", true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![cloud.clone(), local.clone()],
        vec!["cloud".into(), "local".into()],
        log.clone(),
        Arc::new(FakeClock::new()),
    );

    let mut request = ModelRequest::new(Role::Chat, "sys", "hi");
    request.sensitivity = Sensitivity::Sensitive;
    let response = router.complete(request).await.unwrap();

    assert_eq!(response.text, "from local");
    assert_eq!(cloud.call_count(), 0, "the cloud provider was never called");
    assert_eq!(local.call_count(), 1);

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok);
    assert_eq!(calls[0].provider, "cloud");
    assert_eq!(
        calls[0].error.as_deref(),
        Some("skipped: sensitive request, model not trusted")
    );
    assert_eq!(calls[0].model, "");
    assert_eq!(calls[0].duration_ms, 0);
    assert!(calls[1].ok);
    assert_eq!(calls[1].provider, "local");
}

/// A sensitive request to the chain `names`, answered by the router.
async fn sensitive(
    providers: Vec<Arc<dyn Provider>>,
    names: &[&str],
) -> Result<ModelResponse, ModelError> {
    let router = build(
        providers,
        names.iter().map(|n| (*n).to_string()).collect(),
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );
    let mut request = ModelRequest::new(Role::Chat, "sys", "hi");
    request.sensitivity = Sensitivity::Sensitive;
    router.complete(request).await
}

/// A local provider the user has not trusted is skipped for sensitive requests.
#[tokio::test]
async fn sensitive_skips_an_untrusted_local_provider() {
    let a = Arc::new(Scripted::new("a", true, vec![answer("a")]).trusted_as(false));
    let b = Arc::new(Scripted::new("b", true, vec![answer("b")]));
    let response = sensitive(vec![a.clone(), b], &["a", "b"]).await.unwrap();
    assert_eq!(response.text, "from b");
    assert_eq!(a.call_count(), 0);
}

/// A trusted cloud provider (the Codex case) receives sensitive requests.
#[tokio::test]
async fn sensitive_reaches_a_trusted_cloud_provider() {
    let cloud = Arc::new(Scripted::new("codex", false, vec![answer("codex")]).trusted_as(true));
    let response = sensitive(vec![cloud.clone()], &["codex"]).await.unwrap();
    assert_eq!(response.text, "from codex");
    assert_eq!(cloud.call_count(), 1);
}

/// With nothing trusted the request is unavailable and says why.
#[tokio::test]
async fn sensitive_with_nothing_trusted_is_unavailable() {
    let a = Arc::new(Scripted::new("a", true, vec![answer("a")]).trusted_as(false));
    let b = Arc::new(Scripted::new("b", false, vec![answer("b")]));
    let error = sensitive(vec![a, b], &["a", "b"]).await.unwrap_err();
    match error {
        ModelError::Unavailable { tried, .. } => assert_eq!(
            tried,
            vec![
                "a: sensitive request, model not trusted",
                "b: sensitive request, model not trusted"
            ]
        ),
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

/// A normal request ignores trust.
#[tokio::test]
async fn a_normal_request_ignores_trust() {
    let a = Arc::new(Scripted::new("a", false, vec![answer("a")]).trusted_as(false));
    let router = build(
        vec![a.clone()],
        vec!["a".into()],
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from a");
}

/// An image request skips a provider that cannot look at images.
#[tokio::test]
async fn images_skip_a_blind_provider() {
    let mut blind = Scripted::new("blind", true, vec![answer("blind")]);
    blind.images = false;
    let blind = Arc::new(blind);
    let seer = Arc::new(Scripted::new("seer", true, vec![answer("seer")]));
    let router = build(
        vec![blind.clone(), seer.clone()],
        vec!["blind".into(), "seer".into()],
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );

    let mut request = ModelRequest::new(Role::Chat, "sys", "look");
    request.images = vec![ImageInput {
        mime: "image/png".into(),
        bytes: vec![1, 2, 3],
    }];
    let response = router.complete(request).await.unwrap();

    assert_eq!(response.text, "from seer");
    assert_eq!(blind.call_count(), 0, "the blind provider was never called");
}

/// 4. A reasoning timeout does not back the provider off: the plain fallback that the
/// caller tries next still reaches it.
#[tokio::test]
async fn reasoning_timeout_does_not_back_off() {
    let a = Arc::new(Scripted::new(
        "a",
        true,
        vec![Err(ProviderError::Timeout), answer("a")],
    ));
    let mut budgets = HashMap::new();
    budgets.insert(
        Role::Chat,
        ReasoningBudget {
            max_output_tokens: 100,
            timeout_secs: 5,
        },
    );
    let mut chains = HashMap::new();
    chains.insert(Role::Chat, vec!["a".to_string()]);
    let router = Router::new(
        vec![a.clone()],
        chains,
        budgets,
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    )
    .unwrap();

    // A reasoning request: a times out.
    let mut reasoning = ModelRequest::new(Role::Chat, "sys", "hi");
    reasoning.reasoning = true;
    let error = router.complete(reasoning).await.unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    // The next plain request calls a again (it is not backed off), and it answers.
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from a");
    assert_eq!(a.call_count(), 2);
}

/// An answer cut off at the output limit sets no back-off — the provider
/// is not down, like a reasoning timeout. A back-off an earlier failure set ends on
/// its own; the cut-off neither extends it nor adds one, so the next request reaches
/// the provider right away. The earlier failure's back-off is set first,
/// so the test pins the cut-off path's behaviour against a real back-off state
/// instead of passing on an empty one.
#[tokio::test]
async fn cut_off_does_not_back_off() {
    // The script: a timeout (an earlier failure that backs a off), then a cut-off
    // answer, then the plain answer.
    let a = Arc::new(Scripted::new(
        "a",
        true,
        vec![
            Err(ProviderError::Timeout),
            Err(ProviderError::CutOff {
                model: "a-model".into(),
                usage: Usage {
                    input_tokens: Some(3),
                    output_tokens: Some(4),
                    cost: Cost::Unknown,
                },
            }),
            answer("a"),
        ],
    ));
    let clock = Arc::new(FakeClock::new());
    let router = build(
        vec![a.clone()],
        vec!["a".into()],
        Arc::new(RecordingLog::default()),
        clock.clone(),
    );

    // 1. An earlier failure: a times out and is backed off for two minutes.
    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));
    assert!(!router.status().await[0].up, "the timeout backed a off");

    // 2. The back-off ends. The next answer is cut off at the output limit: like a
    // reasoning timeout it sets no back-off — the provider is not down.
    clock.advance(SignedDuration::try_from_mins(3).unwrap());
    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));
    assert!(router.status().await[0].up, "the cut-off set no back-off");

    // 3. The next request reaches a right away — no back-off in the way — and it
    // answers.
    let response = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap();
    assert_eq!(response.text, "from a");
    assert_eq!(a.call_count(), 3);
}

/// A plain (non-reasoning) attempt cut off at the output limit behaves
/// like any other provider failure: the next provider is tried, the call ends
/// `Unavailable`, neither attempt is recorded as ok, and the chain is walked once —
/// a cut-off answer does not loop.
#[tokio::test]
async fn a_plain_cut_off_tries_the_next_provider_once() {
    let cut = |name: &str| -> Result<ModelResponse, ProviderError> {
        Err(ProviderError::CutOff {
            model: format!("{name}-model"),
            usage: Usage {
                input_tokens: Some(2),
                output_tokens: Some(9),
                cost: Cost::Unknown,
            },
        })
    };
    let a = Arc::new(Scripted::new("a", true, vec![cut("a")]));
    let b = Arc::new(Scripted::new("b", true, vec![cut("b")]));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![a.clone(), b.clone()],
        vec!["a".into(), "b".into()],
        log.clone(),
        Arc::new(FakeClock::new()),
    );

    // A plain request: a is cut off, b is tried next and is cut off too.
    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    match error {
        ModelError::Unavailable { tried, .. } => {
            assert_eq!(tried.len(), 2);
            assert!(tried[0].starts_with("a: cut off"), "{tried:?}");
            assert!(tried[1].starts_with("b: cut off"), "{tried:?}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }

    // Each provider was tried once — no loop — and both rows are not ok.
    assert_eq!(a.call_count(), 1);
    assert_eq!(b.call_count(), 1);
    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].ok);
    assert!(!calls[1].ok);
}

/// A cut-off attempt is logged with the model that spent the money: the row names
/// the `CutOff`'s model, not the empty string every other failed attempt keeps.
#[tokio::test]
async fn a_cut_off_call_is_logged_with_its_model() {
    let solo = Arc::new(Scripted::new(
        "solo",
        true,
        vec![Err(ProviderError::CutOff {
            model: "cut-model".into(),
            usage: Usage {
                input_tokens: Some(5),
                output_tokens: Some(11),
                cost: Cost::Unknown,
            },
        })],
    ));
    let log = Arc::new(RecordingLog::default());
    let router = build(
        vec![solo.clone()],
        vec!["solo".into()],
        log.clone(),
        Arc::new(FakeClock::new()),
    );

    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, ModelError::Unavailable { .. }));

    let calls = log.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(!calls[0].ok);
    assert_eq!(calls[0].provider, "solo");
    assert_eq!(calls[0].model, "cut-model", "the cut-off names its model");
    assert!(calls[0].error.is_some());
    let usage = calls[0]
        .usage
        .as_ref()
        .expect("the cut-off carries its usage");
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(5), Some(11))
    );
}

/// Duplicate provider names and empty chains fail at construction.
#[test]
fn duplicate_names_and_empty_chains_are_rejected() {
    let a = Arc::new(Scripted::new("a", true, vec![answer("a")]));
    let a_again = Arc::new(Scripted::new("a", true, vec![answer("a")]));
    let built = Router::new(
        vec![a, a_again],
        HashMap::from([(Role::Chat, vec!["a".to_string()])]),
        HashMap::new(),
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );
    let error = match built {
        Ok(_) => panic!("expected an error for the duplicate name"),
        Err(error) => error,
    };
    match error {
        ModelError::Call(message) => {
            assert_eq!(message, "duplicate provider name a");
        }
        other => panic!("expected Call, got {other:?}"),
    }

    let built = Router::new(
        vec![Arc::new(Scripted::new("a", true, vec![answer("a")]))],
        HashMap::from([(Role::Chat, Vec::new())]),
        HashMap::new(),
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    );
    let error = match built {
        Ok(_) => panic!("expected an error for the empty chain"),
        Err(error) => error,
    };
    match error {
        ModelError::Call(message) => {
            assert_eq!(message, "role chat has no providers");
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

/// A role with no chain is a configuration error, not "no model available".
#[tokio::test]
async fn role_without_chain_is_a_call_error() {
    let a = Arc::new(Scripted::new("a", true, vec![answer("a")]));
    // Only a `check` chain is configured; asking for `chat` is a mistake.
    let mut chains = HashMap::new();
    chains.insert(Role::Check, vec!["a".to_string()]);
    let router = Router::new(
        vec![a],
        chains,
        HashMap::new(),
        Arc::new(RecordingLog::default()),
        Arc::new(FakeClock::new()),
    )
    .unwrap();

    let error = router
        .complete(ModelRequest::new(Role::Chat, "sys", "hi"))
        .await
        .unwrap_err();
    match error {
        ModelError::Call(message) => {
            assert!(
                message.contains("no providers configured for role chat"),
                "{message}"
            );
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

/// A Grader request built Sensitive is refused outright — the
/// grader's samples are all Normal, so a Sensitive request is a bug, not a
/// routing question: no provider is tried, nothing is recorded.
#[tokio::test]
async fn a_sensitive_grader_request_is_refused() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let local = Arc::new(Scripted::new("local", true, vec![answer("local")]));
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Grader, vec!["cloud".to_string(), "local".to_string()]);
    let router = Router::new(
        vec![cloud.clone(), local.clone()],
        chains,
        HashMap::new(),
        log.clone(),
        Arc::new(FakeClock::new()),
    )
    .unwrap();

    let mut request = ModelRequest::new(Role::Grader, "sys", "grade");
    request.sensitivity = Sensitivity::Sensitive;
    let error = router.complete(request).await.unwrap_err();
    match error {
        ModelError::Call(message) => {
            assert!(
                message.contains("grader request must be Normal"),
                "{message}"
            );
        }
        other => panic!("expected Call, got {other:?}"),
    }
    assert_eq!(cloud.call_count(), 0, "no provider was tried");
    assert_eq!(local.call_count(), 0);
    assert!(log.calls.lock().unwrap().is_empty(), "nothing was recorded");
}

/// The same router with a Normal Grader request: the chain serves it (the guard
/// only refuses Sensitive).
#[tokio::test]
async fn a_normal_grader_request_goes_through() {
    let cloud = Arc::new(Scripted::new("cloud", false, vec![answer("cloud")]));
    let log = Arc::new(RecordingLog::default());
    let mut chains = HashMap::new();
    chains.insert(Role::Grader, vec!["cloud".to_string()]);
    let router = Router::new(
        vec![cloud],
        chains,
        HashMap::new(),
        log,
        Arc::new(FakeClock::new()),
    )
    .unwrap();

    let response = router
        .complete(ModelRequest::new(Role::Grader, "sys", "grade"))
        .await
        .unwrap();
    assert_eq!(response.text, "from cloud");
}
