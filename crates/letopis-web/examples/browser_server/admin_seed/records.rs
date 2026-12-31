//! The record-side seed data for the browser server: the secret names,
//! plugins and preview, the model and API calls, the unprocessed captures and
//! the passive records.

use letopis_core::change::{ChangeSet, RunKind};
use letopis_core::item::Sensitivity;
use letopis_core::ports::{Clock, KnowledgeWrite};

use crate::support;

/// The canned secret names, plugins and preview, plus the
/// long-titled and filler items.
pub(crate) async fn plugins(app: &support::App) {
    use letopis_core::admin::{PluginApprovalState as A, PluginJobView, PluginView, SecretName};
    let now = app.clock.now();
    let mut many = ChangeSet::new(RunKind::User, None);
    many.ops.push(letopis_testkit::fixtures::create(
        letopis_core::item::ItemKind::Task,
        &format!("Long title {}", "with many words that goes on ".repeat(3)),
        &["a-rather-long-topic-name-to-wrap", "admin"],
    ));
    many.ops.push(letopis_testkit::fixtures::create(
        letopis_core::item::ItemKind::Note,
        &"Unbroken".repeat(14),
        &["admin"],
    ));
    for i in 0..40 {
        many.ops.push(letopis_testkit::fixtures::create(
            letopis_core::item::ItemKind::Note,
            &format!("Filler note {i}"),
            &["filler"],
        ));
    }
    app.store.apply(many, now).await.expect("many");
    let day = |d: &str| -> jiff::Timestamp { d.parse().unwrap() };
    app.admin.set_secret_names(Ok(vec![
        SecretName {
            name: "discord_token".into(),
            created_at: day("2025-11-01T10:00:00Z"),
            updated_at: day("2026-12-08T09:59:00Z"),
        },
        SecretName {
            name: "web_totp".into(),
            created_at: day("2026-12-01T10:00:00Z"),
            updated_at: day("2026-12-01T10:00:00Z"),
        },
        SecretName {
            name: "a_very_long_secret_name_".repeat(4),
            created_at: day("2024-01-01T10:00:00Z"),
            updated_at: day("2024-02-01T10:00:00Z"),
        },
    ]));
    // No secret value is planted for the secrets check: the port
    // has no field for a value, so a planted string stays in the fake and cannot
    // reach any page — its absence check cannot fail. The `LEAKY-SECRET-VALUE`
    // and `LEAKY-ITEM` strings the tokens section holds are the real check.
    let pv = |name: &str, enabled: bool, approval: A, problem: Option<&str>| PluginView {
        name: name.into(),
        version: Some("1.2.0".into()),
        enabled,
        approval,
        secrets: vec![("bank_key".into(), true), ("missing_key".into(), false)],
        network: vec!["api.enablebanking.com".into(), "<b>evil.example</b>".into()],
        jobs: vec![
            PluginJobView {
                name: "sync".into(),
                every_minutes: 60,
                last: Some(letopis_core::admin::JobRun { ok: true, at: now }),
            },
            PluginJobView {
                name: "never-ran".into(),
                every_minutes: 1440,
                last: None,
            },
        ],
        problem: problem.map(Into::into),
    };
    app.admin.set_plugins(Ok(vec![
        pv("finance", true, A::Approved, None),
        pv("notes", false, A::NotApproved, None),
        pv("idle-one", false, A::Approved, None),
        pv("changed-one", true, A::Changed, None),
        pv("broken-on", true, A::Unreadable("cannot read".into()), Some("cannot read plugin.toml")),
        pv("<script>alert(1)</script>", false, A::Unreadable("cannot read the file <i>x</i>".into()), Some("TOML parse error at line 3, column 7\n  |\n3 | name finance\n  |      ^\nexpected `=`")),
    ]));
    app.admin.set_preview(Ok(letopis_core::admin::AdminReply::Done(letopis_core::admin::PluginPreview {
        name: "notes".into(),
        version: "1.2.0".into(),
        description: "Reads <b>notes</b> from a folder and files them, with a rather long description that goes on for a while".into(),
        program: "/home/letopis/plugins/notes/target/release/a-long-program-name/letopis-notes".into(),
        sensitive: true,
        secrets: vec!["bank_key".into(), "missing_key".into()],
        network: vec!["api.example.org".into(), "<script>alert(1)</script>".into()],
        jobs: vec![PluginJobView { name: "sync".into(), every_minutes: 60, last: None }],
        command: vec!["letopis-notes".into(), "--folder".into(), "My Notes; rm -rf /".into(), "<i>x</i>".into()],
        tools: vec!["list_notes".into(), "Unbroken".repeat(16)],
        commands: vec!["notes".into()],
        digest: "ab12".repeat(16),
    })));
}

/// The recorded model calls and API calls: sixty days of
/// role calls with their costs and outcomes, and three clients with their call
/// logs.
pub(crate) async fn model_and_api_calls(app: &support::App) {
    use letopis_core::api_client::{ApiCall, ApiClient, default_scopes, token_hash};
    use letopis_core::ids::{ApiClientId, RunId};
    use letopis_core::model::{Cost, ModelCall, Role, Usage};
    use letopis_core::ports::{ApiClientRepo, ModelCallLog};
    use letopis_core::pricing::CostSource;
    let now = app.clock.now();
    let models: [(Role, &str, &str, Cost, Option<CostSource>); 6] = [
        (
            Role::QuickPass,
            "codex",
            "gpt-5",
            Cost::Subscription,
            Some(CostSource::ProviderReported),
        ),
        (
            Role::Chat,
            "openrouter",
            "anthropic/a-very-long-model-name-that-goes-on-20261201-preview",
            Cost::MicroUsd(41_250),
            Some(CostSource::Litellm),
        ),
        (
            Role::Tidy,
            "homebox",
            "qwen4-35b",
            Cost::Free,
            Some(CostSource::Local),
        ),
        (
            Role::Vision,
            "openrouter",
            "<b>vision</b>",
            Cost::MicroUsd(730),
            Some(CostSource::ProviderReported),
        ),
        (
            Role::Check,
            "cloud",
            "unpriced-model",
            Cost::Unknown,
            Some(CostSource::Unpriced),
        ),
        (
            Role::Grader,
            "cloud",
            "grader",
            Cost::MicroUsd(12),
            Some(CostSource::Manual),
        ),
    ];
    for d in 0..60i64 {
        if d % 9 == 4 {
            continue;
        }
        let n = if d == 3 { 90 } else { 2 + (d * 7) % 13 };
        for i in 0..n {
            let (role, provider, model, cost, src) = models[((d + i) % 6) as usize];
            let ok = (d + i) % 11 != 0;
            let at = now
                - jiff::SignedDuration::from_hours(24 * d)
                - jiff::SignedDuration::from_secs(i * 60);
            let usage = ok.then(|| Usage {
                input_tokens: Some(1200 + (i as u32) * 317),
                output_tokens: Some(90 + (i as u32) * 11),
                cost,
            });
            app.store
                .record(&ModelCall {
                    id: RunId::new().0,
                    role,
                    provider: provider.into(),
                    model: model.into(),
                    ok,
                    error: (!ok).then(|| "SECRET-CALL-ERROR".to_string()),
                    usage,
                    cost_source: if ok { src } else { None },
                    duration_ms: 900,
                    sensitivity: Sensitivity::Normal,
                    at,
                })
                .await
                .expect("call");
        }
    }
    for (name, n) in [
        ("hermes", 1200i64),
        ("<script>alert(1)</script>", 3),
        ("a-long-client-name-for-the-table", 1),
    ] {
        let c = ApiClient {
            id: ApiClientId::new(),
            name: name.into(),
            trusted: false,
            scopes: default_scopes(),
            created_at: now,
            revoked_at: None,
        };
        app.store
            .add_api_client(&c, &token_hash(name))
            .await
            .expect("client");
        for i in 0..n {
            app.store
                .record_api_call(&ApiCall {
                    client: c.id,
                    at: now - jiff::SignedDuration::from_secs(i),
                    endpoint: "/v1/items".into(),
                    status: 200,
                    results: 0,
                })
                .await
                .expect("api call");
        }
    }
}

/// The saved unprocessed captures: four sources, one long,
/// one with markup.
pub(crate) async fn unprocessed_captures(app: &support::App) {
    use letopis_core::capture::{CaptureKind, CaptureSource, NewCapture};
    use letopis_core::ports::CaptureRepo;
    let now = app.clock.now();
    let texts = [
        (
            CaptureSource::Discord,
            "UNPROC-1 buy light bulbs for the hall".to_string(),
        ),
        (
            CaptureSource::Telegram,
            format!(
                "UNPROC-2 {} UNPROC-END",
                "a long message that goes on and on, ".repeat(9)
            ),
        ),
        (
            CaptureSource::Api,
            "UNPROC-3 <script>alert(1)</script> <b>bold</b>".to_string(),
        ),
        (
            CaptureSource::App,
            "UNPROC-4 the plumber comes on Friday".to_string(),
        ),
    ];
    for (n, (source, text)) in texts.into_iter().enumerate() {
        let at = now - jiff::SignedDuration::from_hours(30 * (n as i64 + 1));
        app.store
            .save_capture(
                NewCapture {
                    source,
                    kind: CaptureKind::Text,
                    raw_text: text,
                    files: vec![],
                    said_at: at,
                    channel: None,
                    imported_from: None,
                    sensitivity: Sensitivity::Normal,
                },
                at,
            )
            .await
            .expect("unprocessed capture");
    }
}

/// The saved passive records: a web page, a file, a chat,
/// and hostile places and titles.
pub(crate) async fn passive_records(app: &support::App) {
    use letopis_core::passive::{NewPassiveRecord, PassiveKind};
    use letopis_core::ports::PassiveRepo;
    let now = app.clock.now();
    let mk = |kind: PassiveKind, key: &str, title: &str, location: &str, text: &str, hours: i64| {
        NewPassiveRecord {
            kind,
            key: key.into(),
            title: title.into(),
            location: location.into(),
            text: text.into(),
            at: now - jiff::SignedDuration::from_hours(hours),
            meta: serde_json::json!({}),
        }
    };
    app.store
        .upsert_passive("laptop", &[
            mk(PassiveKind::Visit, "v1", "The farmers market opening hours", "https://example.org/market/opening-hours?day=saturday&lang=en&a-rather-long-query=yes-it-is-long", "Open on Saturday from 7 to 14. The market sells bread, cheese and vegetables.", 3),
            mk(PassiveKind::File, "f1", "market-list.md", "/home/someone/Documents/lists/market-list.md", "bread, cheese, apples for the market", 30),
            mk(PassiveKind::Chat, "c1", "", "chat export", "I will go to the market tomorrow morning", 55),
            mk(PassiveKind::Visit, "v2", "Hostile market <script>alert(1)</script>", "javascript:alert(document.cookie)", "market <b>bold</b>", 80),
            mk(PassiveKind::Visit, "v3", "Data market", "data:text/html,<script>alert(1)</script>", "market", 90),
        ], now)
        .await
        .expect("records");
}
