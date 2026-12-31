//! The hub's eval wiring: the quick-pass config fingerprint,
//! the startup check that queues a golden-set run when the fingerprint changed,
//! and the scratch-store factory the eval job runs cases on. The job itself is
//! the engine's [`EvalJob`](letopis_engine::eval::EvalJob); serve.rs registers
//! it and calls [`check_on_start`].

use std::sync::Arc;

use letopis_config::{Config, Provider as ConfigProvider};
use letopis_core::job::{JobKind, NewJob};
use letopis_engine::deps::Deps;
use letopis_engine::error::EngineError;
use letopis_engine::eval;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// The binary may not depend on the engine directly (R1), so the golden-set
// runner's pieces `letopis eval` needs travel through the hub.
pub use letopis_engine::eval::{EvalReport, is_below, render_json, render_table, run};

/// Reads golden cases from a JSON file (a `Vec<GoldenCase>`).
///
/// # Errors
///
/// Returns an error when the file cannot be read or parsed.
pub fn load_cases(path: &std::path::Path) -> Result<Vec<letopis_core::golden::GoldenCase>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("reading golden cases from {}: {e}", path.display()))?;
    serde_json::from_str(&text)
        .map_err(|e| format!("parsing golden cases from {}: {e}", path.display()))
}

/// The `kv` key the quick-pass fingerprint lives under.
pub const FINGERPRINT_KEY: &str = "eval:fingerprint";

/// The fewest golden cases a run needs before a config change queues one: a
/// set of one or two says too little to gate on.
pub const MIN_CASES: usize = 3;

/// The quick-pass config fingerprint: the quick-pass chain's
/// providers with their models **and reasoning config**, the per-role reasoning
/// budgets, plus the quick-pass prompt's hash. When it changes, the golden set
/// runs again — a model, a reasoning switch, a reasoning budget or a prompt
/// change is exactly what the gate is for.
#[must_use]
pub fn fingerprint(config: &Config) -> Value {
    let mut providers = serde_json::Map::new();
    for name in &config.roles.quick_pass {
        let entry = match config.providers.get(name) {
            // The model and how reasoning is switched on: both change how the
            // quick pass files. `ReasoningStyle` has no `Serialize`, so the
            // fingerprint carries its stable debug name.
            Some(ConfigProvider::OpenAi {
                model, reasoning, ..
            }) => json!({
                "model": model,
                "reasoning": format!("{reasoning:?}"),
            }),
            // The Codex CLI has no reasoning config of its own.
            Some(ConfigProvider::Codex { model, .. }) => json!({
                "model": model,
                "reasoning": Value::Null,
            }),
            None => Value::Null,
        };
        providers.insert(name.clone(), entry);
    }
    // The per-role reasoning budgets: a budget change alters how
    // a role reasons, so the golden set runs again. `ReasoningBudget` has no
    // `Serialize`, so the fingerprint carries its two numbers.
    let mut reasoning = serde_json::Map::new();
    for (role, budget) in &config.reasoning {
        reasoning.insert(
            role.clone(),
            json!({
                "max_output_tokens": budget.max_output_tokens,
                "timeout_secs": budget.timeout_secs,
            }),
        );
    }
    let mut hasher = Sha256::new();
    hasher.update(letopis_engine::quick_pass::prompt_template().as_bytes());
    let prompt = hex::encode(hasher.finalize());

    // Mentions: same effective chain rule as the router (defaults to quick_pass).
    let mentions_chain = if config.roles.mentions.is_empty() {
        config.roles.quick_pass.clone()
    } else {
        config.roles.mentions.clone()
    };
    let mut mentions_hasher = Sha256::new();
    mentions_hasher.update(letopis_engine::mentions::prompt_template().as_bytes());
    let mentions_prompt = hex::encode(mentions_hasher.finalize());
    json!({
        "providers": providers,
        "reasoning": reasoning,
        "prompt": prompt,
        "mentions_chain": mentions_chain,
        "mentions_prompt": mentions_prompt,
    })
}

/// The startup check: if the quick-pass fingerprint changed and
/// there are at least [`MIN_CASES`] golden cases, queue an eval job (its
/// unique key is the fingerprint's hash, so a restart never doubles it); the
/// new fingerprint is stored either way, so the change is consumed. With
/// fewer cases the change passes without a run — there is nothing to measure
/// yet. The gate reads [`golden_count`](letopis_core::ports::GoldenRepo::golden_count),
/// not the whole case list: the number is all the check needs. Two attempts:
/// a job that comes back a second time is not re-run; it tells the user and
/// finishes, releasing the key.
///
/// # Errors
///
/// [`EngineError::Store`] when a `kv` read or write, the case count or the
/// queue fails.
pub async fn check_on_start(deps: &Deps, config: &Config) -> Result<(), EngineError> {
    let fingerprint = fingerprint(config);
    let stored = deps.store.kv_get(FINGERPRINT_KEY).await?;
    if stored.as_ref() == Some(&fingerprint) {
        return Ok(());
    }
    let cases = deps.store.golden_count().await?;
    if cases >= MIN_CASES as u32 {
        let mut hasher = Sha256::new();
        hasher.update(fingerprint.to_string().as_bytes());
        let key = format!("eval:auto:{}", hex::encode(hasher.finalize()));
        match deps
            .store
            .enqueue(NewJob {
                kind: JobKind::eval(),
                payload: json!({}),
                run_at: deps.clock.now(),
                unique_key: Some(key),
                max_attempts: 2,
            })
            .await?
        {
            Some(_) => {
                tracing::info!("the quick-pass config changed; a golden-set run is queued");
            }
            None => {
                tracing::debug!("a golden-set run is already queued");
            }
        }
    } else {
        tracing::info!(
            cases,
            "the quick-pass config changed; fewer than {MIN_CASES} golden cases, no run queued"
        );
    }
    deps.store.kv_set(FINGERPRINT_KEY, &fingerprint).await?;
    Ok(())
}

/// The scratch-store factory for the eval job: a fresh in-memory
/// store per golden case — the real store is never touched by a run.
#[must_use]
pub fn scratch_stores() -> eval::ScratchStores {
    Arc::new(|| -> Arc<dyn letopis_engine::deps::Store> {
        Arc::new(letopis_memory::MemoryStore::new())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::Time;
    use jiff::tz::TimeZone;
    use letopis_config::{
        Answer, Budget, Config, Database, Discord, Dreaming, General, Pricing, Provider,
        ReasoningBudget, ReasoningStyle, Roles, Schedule, Secret, Speech, Vault,
    };
    use letopis_core::error::StoreError;
    use letopis_core::golden::{GoldenExpected, GoldenKind, NewGoldenCase};
    use letopis_core::item::{ItemKind, ItemStatus, Provenance, Sensitivity};
    use letopis_core::ports::{Clock, GoldenRepo, JobQueue, KvStore};
    use letopis_testkit::{FakeClock, Hook, HookedStore, MemoryStore, fixtures};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::testutil::deps;

    /// A minimal but complete config: one local provider named "qwen" on
    /// `model`, every role on it.
    fn config(model: &str) -> Config {
        config_with_reasoning(model, ReasoningStyle::None)
    }

    /// The same config with the provider's reasoning style set.
    fn config_with_reasoning(model: &str, reasoning: ReasoningStyle) -> Config {
        let mut providers = BTreeMap::new();
        providers.insert(
            "qwen".to_string(),
            Provider::OpenAi {
                base_url: "http://127.0.0.1:9/v1".to_string(),
                api_key: None,
                model: model.to_string(),
                local: true,
                trusted: true,
                reasoning,
                vision: false,
                timeout_secs: 30,
            },
        );
        Config {
            general: General {
                time_zone: TimeZone::get("Europe/Sofia").unwrap(),
                data_dir: PathBuf::from("/tmp/letopis-eval-test"),
            },
            database: Database {
                url: Secret::new("postgres://unused"),
            },
            channels: letopis_config::Channels::default(),
            telegram: None,
            discord: Discord {
                token: Secret::new("unused"),
                owner_id: 1,
            },
            ntfy: None,
            api: None,
            web: None,
            plugins: letopis_config::Plugins::default(),
            collector: letopis_config::Collector::default(),
            vault: Vault {
                dir: PathBuf::from("/tmp/letopis-eval-test/vault"),
            },
            speech: Speech {
                url: "http://127.0.0.1:9/v1/audio/transcriptions".to_string(),
                model: "whisper".to_string(),
                api_key: None,
            },
            embeddings: None,
            providers,
            roles: Roles {
                quick_pass: vec!["qwen".to_string()],
                check: vec!["qwen".to_string()],
                chat: vec!["qwen".to_string()],
                vision: vec!["qwen".to_string()],
                tidy: vec!["qwen".to_string()],
                grader: vec![],
                rerank: vec![],
                mentions: vec![],
            },
            reasoning: BTreeMap::new(),
            schedule: Schedule {
                morning: Time::new(8, 30, 0, 0).unwrap(),
                morning_on_first_message: false,
                evening_review: Time::new(19, 0, 0, 0).unwrap(),
            },
            dreaming: Dreaming {
                quiet_start: Time::new(1, 0, 0, 0).unwrap(),
                quiet_end: Time::new(6, 0, 0, 0).unwrap(),
                enabled: true,
                max_model_calls: 20,
                max_minutes: 60,
            },
            pricing: Pricing::default(),
            budget: Budget::default(),
            attention: letopis_config::Attention::default(),
            answer: Answer::default(),
            search: None,
        }
    }

    /// One golden case: a filing case with one expected task, titled by `n`.
    fn case(n: usize) -> NewGoldenCase {
        NewGoldenCase {
            kind: GoldenKind::Filing,
            capture_text: format!("remind me to fix the welder pump {n}"),
            conversation: Vec::new(),
            items: Vec::new(),
            expected: vec![GoldenExpected {
                kind: Some(ItemKind::Task),
                title: format!("Fix the welder pump {n}"),
                status: Some(ItemStatus::Open),
                due: None,
                repeat: None,
                topics: Vec::new(),
                project: None,
                person: None,
                provenance: Provenance::Extracted,
                strength: None,
                waiting_on: None,
                update_of: None,
            }],
            answer_note: None,
            sensitivity: Sensitivity::Normal,
            source_run: None,
        }
    }

    /// A fingerprint change queues the eval job once;
    /// unchanged queues nothing; a model change queues again.
    #[tokio::test]
    async fn a_fingerprint_change_queues_one_run_and_an_unchanged_one_queues_none() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FakeClock::at(fixtures::ts("2026-12-10T06:00:00Z")));
        let deps = deps(store.clone(), clock.clone(), "the check");
        for n in 0..3 {
            store
                .add_golden(case(n), fixtures::ts("2026-12-09T10:00:00Z"))
                .await
                .unwrap();
        }
        let first = config("qwen4-35b-a3b");
        // First start: nothing stored — the config "changed": a run is queued.
        check_on_start(&deps, &first).await.unwrap();
        assert_eq!(
            store.queued(&[JobKind::eval()], clock.now()).await.unwrap(),
            1
        );
        assert!(store.kv_get(FINGERPRINT_KEY).await.unwrap().is_some());
        // A restart with the same config: unchanged — nothing new.
        check_on_start(&deps, &first).await.unwrap();
        assert_eq!(
            store.queued(&[JobKind::eval()], clock.now()).await.unwrap(),
            1
        );
        // A model change: queued again.
        let changed = config("qwen4-35b-a3b-next");
        check_on_start(&deps, &changed).await.unwrap();
        assert_eq!(
            store.queued(&[JobKind::eval()], clock.now()).await.unwrap(),
            2
        );
    }

    /// With fewer than three cases the change is consumed without a run:
    /// there is nothing to measure yet.
    #[tokio::test]
    async fn with_fewer_cases_than_three_no_run_is_queued() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FakeClock::at(fixtures::ts("2026-12-10T06:00:00Z")));
        let deps = deps(store.clone(), clock.clone(), "the check");
        store
            .add_golden(case(0), fixtures::ts("2026-12-09T10:00:00Z"))
            .await
            .unwrap();
        store
            .add_golden(case(1), fixtures::ts("2026-12-09T10:00:00Z"))
            .await
            .unwrap();
        let config = config("qwen4-35b-a3b");
        check_on_start(&deps, &config).await.unwrap();
        assert_eq!(
            store.queued(&[JobKind::eval()], clock.now()).await.unwrap(),
            0
        );
        // The fingerprint is stored: the change is consumed.
        assert!(store.kv_get(FINGERPRINT_KEY).await.unwrap().is_some());
    }

    /// The startup check reads only the golden count: with a
    /// `HookedStore` that fails `golden_cases` — and cases in the store — the check
    /// still queues the run on the count alone. A check that read the case list
    /// again would fail on the hook's error.
    #[tokio::test]
    async fn the_check_reads_the_count_not_the_case_list() {
        let inner = Arc::new(MemoryStore::new());
        for n in 0..3 {
            inner
                .add_golden(case(n), fixtures::ts("2026-12-09T10:00:00Z"))
                .await
                .unwrap();
        }
        let store = Arc::new(HookedStore::new(inner.clone(), |name| {
            if name == "golden_cases" {
                Hook::Fail(StoreError::Backend(
                    "the check reads the count, not the list".into(),
                ))
            } else {
                Hook::Pass
            }
        }));
        let clock = Arc::new(FakeClock::at(fixtures::ts("2026-12-10T06:00:00Z")));
        let deps = deps(store, clock.clone(), "the check");

        check_on_start(&deps, &config("qwen4-35b-a3b"))
            .await
            .unwrap();

        assert_eq!(
            inner.queued(&[JobKind::eval()], clock.now()).await.unwrap(),
            1,
            "the run is queued on the count alone"
        );
        // The fingerprint is stored: the change is consumed.
        assert!(inner.kv_get(FINGERPRINT_KEY).await.unwrap().is_some());
    }

    /// The fingerprint covers the quick-pass chain's model: a different model
    /// is a different fingerprint; the same config is the same fingerprint.
    #[test]
    fn the_fingerprint_covers_the_model() {
        let first = fingerprint(&config("model-a"));
        let same = fingerprint(&config("model-a"));
        let changed = fingerprint(&config("model-b"));
        assert_eq!(first, same);
        assert_ne!(first, changed);
    }

    /// The fingerprint covers the provider's reasoning config too:
    /// switching reasoning on the same model is a config change the golden
    /// set runs for.
    #[test]
    fn the_fingerprint_covers_the_reasoning_config() {
        let off = fingerprint(&config_with_reasoning("model-a", ReasoningStyle::None));
        let on = fingerprint(&config_with_reasoning("model-a", ReasoningStyle::Qwen));
        let same = fingerprint(&config_with_reasoning("model-a", ReasoningStyle::None));
        assert_eq!(off, same);
        assert_ne!(off, on, "a reasoning switch changes the fingerprint");
    }

    /// The fingerprint covers the per-role reasoning budgets too:
    /// adding a budget for a role is a config change the golden set runs
    /// for.
    #[test]
    fn the_fingerprint_covers_the_reasoning_budgets() {
        let none = fingerprint(&config("model-a"));
        let budgeted = || {
            let mut config = config("model-a");
            config.reasoning.insert(
                "quick_pass".to_string(),
                ReasoningBudget {
                    max_output_tokens: 1000,
                    timeout_secs: 30,
                },
            );
            config
        };
        assert_ne!(
            none,
            fingerprint(&budgeted()),
            "a reasoning budget changes the fingerprint"
        );
        // Two configs with the same budget fingerprint the same.
        assert_eq!(
            fingerprint(&budgeted()),
            fingerprint(&budgeted()),
            "the same budget is the same fingerprint"
        );
    }

    #[test]
    fn mentions_chain_change_changes_fingerprint() {
        let mut a = config("m");
        a.roles.mentions = vec![];
        let mut b = config("m");
        b.roles.mentions = vec!["other".to_string()];
        assert_ne!(fingerprint(&a), fingerprint(&b));
    }

    #[test]
    fn mentions_prompt_hash_is_in_fingerprint() {
        let mut c = config("m");
        c.roles.mentions = vec![];
        let fp = fingerprint(&c);
        let mut hasher = Sha256::new();
        hasher.update(letopis_engine::mentions::prompt_template().as_bytes());
        let expected = hex::encode(hasher.finalize());
        assert_eq!(fp["mentions_prompt"], json!(expected));
        assert_eq!(fp["mentions_chain"], json!(["qwen"]));
    }
}
