//! The admin-side seed data for the browser server: the topic pages,
//! the first passive records, the proposals, the settings sections and their
//! history, the providers and clients. The secret names, plugins, model and
//! API calls, the unprocessed captures and the rest of the passive records
//! live in [`records`].

use letopis_core::change::{ChangeOp, ChangeSet, RunKind};
use letopis_core::item::Sensitivity;
use letopis_core::ports::{Clock, KnowledgeWrite};

use crate::support;

mod records;

/// Fill the fake admin and the store's admin-side data: the topic pages, the
/// first passive records, the proposals, the settings sections and history,
/// the providers and clients — and, through [`records`], the plugins, the model
/// and API calls, the unprocessed captures and the rest of the passive
/// records. `ids` carries the items the first run created, as read
/// off that run's result.
pub async fn fill(app: &support::App, ids: &crate::seed::Ids) {
    let now = app.clock.now();
    {
        use letopis_core::pages::{PageBlock, PageScope, PageSection};
        use letopis_core::passive::{NewPassiveRecord, PassiveKind};
        use letopis_core::ports::{PageRead, PassiveRepo};
        for (q, scope, sens, blocks) in [
            (
                "What is on the shopping list?",
                PageScope::Topic {
                    topic: letopis_testkit::fixtures::topic("groceries"),
                },
                Sensitivity::Normal,
                vec![PageSection {
                    name: "To buy".into(),
                    blocks: vec![
                        PageBlock::new("oat milk, see the note", vec![ids.oat]),
                        PageBlock::new("the hidden thing", vec![ids.secret]),
                    ],
                }],
            ),
            (
                "SECRET-PAGE-QUESTION",
                PageScope::Topic {
                    topic: letopis_testkit::fixtures::topic("secret-topic"),
                },
                Sensitivity::Sensitive,
                vec![PageSection {
                    name: "Secret".into(),
                    blocks: vec![PageBlock::new("SECRET-BLOCK", vec![ids.secret])],
                }],
            ),
            // The two-source block: a normal page over a normal
            // topic whose block stands on two normal items, so the page renders
            // the folded `details.sources` the crawl measures — the other two
            // pages are hidden (a sensitive source and a sensitive scope) or
            // carry no blocks at all.
            (
                "What is on the market list?",
                PageScope::Topic {
                    topic: letopis_testkit::fixtures::topic("market"),
                },
                Sensitivity::Normal,
                vec![PageSection {
                    name: "From the market".into(),
                    blocks: vec![PageBlock::new(
                        "Oat milk and the passport, side by side",
                        vec![ids.oat, ids.passport],
                    )],
                }],
            ),
        ] {
            let mut set = ChangeSet::new(RunKind::Page, None);
            set.ops.push(ChangeOp::CreatePage {
                question: q.to_string(),
                scope: scope.clone(),
                built_in: None,
                sensitivity: sens,
                reason: "seed".into(),
            });
            app.store.apply(set, now).await.expect("page");
            let created = app
                .store
                .page_by_scope(&scope)
                .await
                .expect("read")
                .expect("page");
            let mut fill = ChangeSet::new(RunKind::Page, None);
            fill.ops.push(ChangeOp::UpdatePage {
                id: created.id,
                question: None,
                sections: blocks,
                sensitivity: sens,
                archived: false,
                refreshed_at: Some(now),
                reason: "seed".into(),
            });
            app.store.apply(fill, now).await.expect("fill");
        }
        let recs = vec![
            NewPassiveRecord {
                kind: PassiveKind::Visit,
                key: "v1".into(),
                title: "Rust book chapter 10".into(),
                location: "https://doc.rust-lang.org/book/ch10-00.html".into(),
                text: "Generic types, traits and lifetimes".into(),
                at: "2026-12-07T18:30:00Z".parse().unwrap(),
                meta: serde_json::json!({}),
            },
            NewPassiveRecord {
                kind: PassiveKind::File,
                key: "f1".into(),
                title: "budget.ods".into(),
                location: "/home/me/Documents/budget.ods".into(),
                text: "".into(),
                at: "2026-12-06T09:00:00Z".parse().unwrap(),
                meta: serde_json::json!({}),
            },
            NewPassiveRecord {
                kind: PassiveKind::Visit,
                key: "v2".into(),
                title: "<script>x</script> page".into(),
                location: "javascript:alert(1)".into(),
                text: "<b>bold</b>".into(),
                at: "2026-12-05T10:00:00Z".parse().unwrap(),
                meta: serde_json::json!({}),
            },
        ];
        app.store
            .upsert_passive("desktop", &recs, now)
            .await
            .expect("passive");
    }
    {
        use letopis_core::ports::ProposalRepo;
        use letopis_core::proposal::{NewProposal, ProposalKind};
        let mut c1 = ChangeSet::new(RunKind::Tidy, None);
        c1.ops.push(ChangeOp::Update {
            id: ids.passport,
            patch: letopis_core::change::ItemPatch {
                title: Some("Renew the passport <i>soon</i>".into()),
                ..Default::default()
            },
            reason: "the dream found it".into(),
        });
        let mut c2 = ChangeSet::new(RunKind::Tidy, None);
        c2.ops.push(ChangeOp::Update {
            id: ids.secret,
            patch: letopis_core::change::ItemPatch {
                title: Some("SECRET-RENAMED".into()),
                ..Default::default()
            },
            reason: "SECRET-REASON".into(),
        });
        // The two spare ideas: note-only proposals for the
        // reject and the not-now presses, with no change to apply.
        let c3 = ChangeSet::new(RunKind::Tidy, None);
        let c4 = ChangeSet::new(RunKind::Tidy, None);
        for (kind, summary, evidence, change, sens) in [
            (
                ProposalKind::Link,
                "Rename the passport task <b>x</b>",
                vec![ids.passport, ids.oat],
                c1,
                Sensitivity::Normal,
            ),
            (
                ProposalKind::Link,
                "SECRET-PROPOSAL-SUMMARY",
                vec![ids.oat],
                c2,
                Sensitivity::Normal,
            ),
            (
                ProposalKind::Stale,
                "Reject the spare idea",
                vec![ids.oat],
                c3,
                Sensitivity::Normal,
            ),
            (
                ProposalKind::Contradiction,
                "Defer the spare idea",
                vec![ids.oat],
                c4,
                Sensitivity::Normal,
            ),
        ] {
            app.store
                .add_proposal(
                    NewProposal {
                        kind,
                        summary: summary.into(),
                        evidence,
                        change,
                        sensitivity: sens,
                        source_run: None,
                    },
                    now,
                )
                .await
                .expect("proposal");
        }
        letopis_engine::attention::record_ask(
            &app.state.deps,
            letopis_core::attention::AskSurface::Review,
            Some(ids.passport),
            None,
            None,
        )
        .await
        .expect("ask");
    }
    admin_sections(app);
    history_and_diffs(app);
    providers(app);
    clients(app);
    records::plugins(app).await;
    records::model_and_api_calls(app).await;
    records::unprocessed_captures(app).await;
    records::passive_records(app).await;
}

/// The canned settings sections: every layer, every kind,
/// the long names and the hostile ones.
fn admin_sections(app: &support::App) {
    use letopis_core::admin::{
        BootstrapKind, KeyLayer, KeyView, SectionSource, SectionView, ValueKind, ValueType,
    };
    let k = |path: &str,
             value: &str,
             kind: ValueKind,
             layer: KeyLayer,
             ty: ValueType,
             items: &[&str]| KeyView {
        path: path.into(),
        value: value.into(),
        kind,
        layer,
        ty,
        items: items.iter().map(|i| i.to_string()).collect(),
    };
    app.admin.set_sections(Ok(vec![
        SectionView {
            name: "general".into(),
            source: SectionSource::File,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("general.time_zone", "Europe/Sofia", ValueKind::Plain, KeyLayer::File, ValueType::Text, &[]),
                k("general.note", "<script>alert(1)</script>", ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[]),
            ],
        },
        SectionView {
            name: "providers".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("providers.codex.model", "gpt-5", ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[]),
                k("providers.codex.timeout", "30", ValueKind::Plain, KeyLayer::Env, ValueType::Number, &[]),
                k("providers.codex.enabled", "true", ValueKind::Plain, KeyLayer::Db, ValueType::Bool, &[]),
            ],
        },
        SectionView {
            name: "schedule".into(),
            source: SectionSource::DbAndFile,
            bootstrap: BootstrapKind::Partly,
            keys: vec![k("schedule.morning", "08:30", ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[])],
        },
        SectionView {
            name: "budget".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![k("budget.monthly_usd", "3", ValueKind::Plain, KeyLayer::Db, ValueType::Number, &[])],
        },
        SectionView { name: "database".into(), source: SectionSource::File, bootstrap: BootstrapKind::Whole, keys: vec![] },
        SectionView {
            name: "tokens".into(),
            source: SectionSource::File,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("tokens.token", "secret:discord_token", ValueKind::Reference, KeyLayer::File, ValueType::Text, &[]),
                k("tokens.backup", "LEAKY-SECRET-VALUE", ValueKind::Hidden, KeyLayer::File, ValueType::List, &["LEAKY-ITEM"]),
            ],
        },
        SectionView {
            name: "roles".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("roles.quick_pass", "[..]", ValueKind::Plain, KeyLayer::Db, ValueType::List, &["codex", "homebox", "cloud"]),
                k("roles.a_very_long_role_name_that_wraps", "[]", ValueKind::Plain, KeyLayer::Db, ValueType::List, &[]),
            ],
        },
        SectionView {
            name: "reasoning".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![k("reasoning.quick_pass.effort", "high", ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[])],
        },
        SectionView {
            name: "collector".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("collector.laptop.firefox.enabled", "true", ValueKind::Plain, KeyLayer::Db, ValueType::Bool, &[]),
                k("collector.laptop.firefox.exclude_hosts", "[..]", ValueKind::Plain, KeyLayer::Db, ValueType::List, &["bank.bg", "<b>evil.example</b>"]),
                k("collector.laptop.folders.enabled", "true", ValueKind::Plain, KeyLayer::Db, ValueType::Bool, &[]),
                k("collector.laptop.folders.paths", "[..]", ValueKind::Plain, KeyLayer::Db, ValueType::List, &["~/Documents", "/home/me/a-very-long-folder-name-that-goes-on-and-on/with-another-long-part/Бележки и планове/2026"]),
                k("collector.laptop.folders.max_files", "50000", ValueKind::Plain, KeyLayer::Db, ValueType::Number, &[]),
                k("collector.laptop.folders.follow_symlinks", "maybe", ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[]),
                k("collector.old-desktop.firefox.enabled", "false", ValueKind::Plain, KeyLayer::Db, ValueType::Bool, &[]),
            ],
        },
        SectionView {
            name: "odd".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: ["my key", "a@b:ю", "ключ за всичко", "k🎉", "x\"><img src=x onerror=alert(1)>", "a # b = [c]", "very_long_key_name_without_any_break_that_goes_on_and_on_and_on_and_on_and_on_until_the_end"]
                .iter()
                .enumerate()
                .map(|(i, n)| k(&format!("odd.{n}"), &format!("value {i}"), ValueKind::Plain, KeyLayer::Db, ValueType::Text, &[]))
                .collect(),
        },
        SectionView {
            name: "vault".into(),
            source: SectionSource::Db,
            bootstrap: BootstrapKind::No,
            keys: vec![
                k("vault.exclude", "[\"drafts\"]", ValueKind::Plain, KeyLayer::Db, ValueType::List, &["drafts", "private"]),
                k("vault.meta", "[{ x = 1 }]", ValueKind::Plain, KeyLayer::Db, ValueType::Complex, &[]),
            ],
        },
    ]));
}

/// The canned settings history and diffs.
fn history_and_diffs(app: &support::App) {
    use letopis_core::admin::{ChangeKind, DiffLine, SettingsChangeDiff, SettingsChangeView};
    let now = app.clock.now();
    let ids = [
        "01a29600-0000-7000-8000-000000000001",
        "01a29600-0000-7000-8000-000000000002",
    ];
    app.admin.set_history(Ok(vec![
        SettingsChangeView {
            id: ids[1].into(),
            short_id: "01a29600".into(),
            at: now,
            by: "web".into(),
            section: "general".into(),
            kind: ChangeKind::Set,
        },
        SettingsChangeView {
            id: ids[0].into(),
            short_id: "01a295ff".into(),
            at: now,
            by: "cli".into(),
            section: "tokens".into(),
            kind: ChangeKind::Unset,
        },
    ]));
    app.admin.set_diffs(Ok(vec![
        SettingsChangeDiff {
            id: ids[1].into(),
            lines: vec![
                DiffLine::Added {
                    path: "providers.\"q.small\".trusted".into(),
                    value: "true".into(),
                },
                DiffLine::Changed {
                    path: "general.time_zone".into(),
                    from: "\"UTC\"".into(),
                    to: "\"<b>Europe/Sofia</b>\"".into(),
                },
            ],
        },
        SettingsChangeDiff {
            id: ids[0].into(),
            lines: vec![DiffLine::Removed {
                path: "tokens.backup".into(),
                value: "<literal hidden>".into(),
            }],
        },
    ]));
}

/// The canned providers: up, down, trusted, local, long names.
fn providers(app: &support::App) {
    use letopis_core::admin::ProviderView;
    app.admin.set_providers(Ok(vec![
        ProviderView { name: "codex".into(), up: true, trusted: true, detail: None, local: false, host: None, model: Some("gpt-5".into()) },
        ProviderView { name: "homebox".into(), up: true, trusted: false, detail: Some("<b>slot busy</b>".into()), local: true, host: Some("127.0.0.1:11434".into()), model: Some("qwen4-35b".into()) },
        ProviderView { name: "cloud".into(), up: false, trusted: false, detail: Some("unreachable".into()), local: false, host: Some("api.example.org".into()), model: None },
        ProviderView { name: "a-provider-with-a-really-long-name-of-forty".into(), up: false, trusted: false, detail: Some("connection refused while asking the model list, tried three times and stopped after thirty seconds of waiting for an answer".into()), local: true, host: Some("a-very-long-host-name-in-the-home-network.example.lan:11434".into()), model: Some("some-very-long-model-name-with-many-parts-35b-instruct".into()) },
    ]));
}

/// The canned API clients: trusted, hostile names, revoked.
fn clients(app: &support::App) {
    use letopis_core::admin::ClientView;
    use letopis_core::api_client::Scope;
    let now = app.clock.now();
    let mk = |name: &str, trusted: bool, scopes: Vec<Scope>, revoked: bool| ClientView {
        name: name.into(),
        trusted,
        scopes: scopes.into_iter().collect(),
        created_at: now,
        revoked_at: if revoked { Some(now) } else { None },
        last_call: if revoked { None } else { Some(now) },
    };
    app.admin.set_clients(Ok(vec![
        mk("hermes", true, vec![Scope::Read, Scope::Write], false),
        mk(
            "<script>alert(1)</script>",
            false,
            vec![Scope::Collect],
            false,
        ),
        mk("laptop", true, vec![Scope::Collect], false),
        mk(
            "a-computer-with-a-really-long-name-40ch",
            false,
            vec![Scope::Collect],
            false,
        ),
        mk("old-phone", false, vec![Scope::Read], true),
    ]));
}
