//! The stateful fake's own tests: one per group, moved
//! out of `mod.rs` so the module stays under the 500-line rule.

use std::sync::Arc;

use super::*;
use letopis_core::admin::{
    BootstrapKind, KeyLayer, KeyView, PluginApprovalState, SectionSource, ValueKind, ValueType,
};
use letopis_core::api_client::default_scopes;

/// A fake with the four small canned answers the stateful tests move: one
/// settings section with one number, the collector section with one key,
/// one client, one untrusted provider and one not-approved plugin.
pub(super) fn seeded() -> (Arc<FakeAdmin>, Arc<FakeClock>) {
    let admin = Arc::new(FakeAdmin::default());
    let clock = Arc::new(FakeClock::new());
    let key = |path: &str, value: &str, ty: ValueType| KeyView {
        path: path.into(),
        value: value.into(),
        kind: ValueKind::Plain,
        layer: KeyLayer::Db,
        ty,
        items: Vec::new(),
    };
    let section = |name: &str, keys: Vec<KeyView>| SectionView {
        name: name.into(),
        source: SectionSource::Db,
        bootstrap: BootstrapKind::No,
        keys,
    };
    admin.set_sections(Ok(vec![
        section(
            "budget",
            vec![
                key("budget.monthly_usd", "3", ValueType::Number),
                KeyView {
                    path: "budget.from_env".into(),
                    value: "30".into(),
                    kind: ValueKind::Plain,
                    layer: KeyLayer::Env,
                    ty: ValueType::Number,
                    items: Vec::new(),
                },
            ],
        ),
        section(
            "collector",
            vec![key(
                "collector.laptop.firefox.enabled",
                "true",
                ValueType::Bool,
            )],
        ),
        section(
            "providers",
            vec![key("providers.homebox.trusted", "false", ValueType::Bool)],
        ),
    ]));
    admin.set_clients(Ok(vec![ClientView {
        name: "hermes".into(),
        trusted: true,
        scopes: default_scopes(),
        created_at: clock.now(),
        revoked_at: None,
        last_call: Some(clock.now()),
    }]));
    admin.set_providers(Ok(vec![ProviderView {
        name: "homebox".into(),
        up: true,
        trusted: false,
        detail: None,
        local: true,
        host: None,
        model: None,
    }]));
    admin.set_plugins(Ok(vec![PluginView {
        name: "notes".into(),
        version: Some("1.2.0".into()),
        enabled: false,
        approval: PluginApprovalState::NotApproved,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        problem: None,
    }]));
    (admin, clock)
}

/// A saved setting stands on the read, the history and the pending count
/// move, and the undo restores the old value.
#[tokio::test]
async fn a_saved_setting_stands_and_an_undo_restores_it() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let reply = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    assert!(
        matches!(reply, AdminReply::Done(_)),
        "the write went through"
    );
    let sections = state.sections().await.unwrap();
    let budget = sections
        .iter()
        .find(|entry| entry.name == "budget")
        .unwrap();
    let saved = budget
        .keys
        .iter()
        .find(|k| k.path == "budget.monthly_usd")
        .unwrap();
    assert_eq!(saved.value, "4.5", "the saved value stands on the read");
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        1,
        "the change waits for a restart"
    );
    let history = state.settings_history(10).await.unwrap();
    assert_eq!(history.len(), 1, "the history holds the write");
    let change = history[0].id.clone();
    let undo = state.undo_setting(&change).await.unwrap();
    assert!(matches!(undo, AdminReply::Done(_)), "the undo went through");
    let sections = state.sections().await.unwrap();
    let budget = sections
        .iter()
        .find(|entry| entry.name == "budget")
        .unwrap();
    let saved = budget
        .keys
        .iter()
        .find(|k| k.path == "budget.monthly_usd")
        .unwrap();
    assert_eq!(saved.value, "3", "the undo restored the old value");
}

/// The pending count is not a write counter: it counts the
/// leaves differing from the sections the start snapshot holds, the collector
/// excluded — set plus undo is zero, a same-value save is zero, a collector
/// save is zero, and the apply snapshots the current leaves.
#[tokio::test]
async fn the_pending_count_counts_leaves_not_writes() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "nothing waits at the start"
    );
    let done = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    let AdminReply::Done(done) = done else {
        panic!("the write went through");
    };
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        1,
        "the differing leaf waits"
    );
    let change = done.change.expect("the change row").to_string();
    state.undo_setting(&change).await.unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "set and undone: nothing waits"
    );
    state.set_setting("budget.monthly_usd", "3").await.unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "the same value changes no leaf"
    );
    state
        .set_setting("collector.tabletop", "{ firefox = { enabled = true } }")
        .await
        .unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "the collector waits for no restart"
    );
    state.set_setting("budget.monthly_usd", "9").await.unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        1,
        "a real write waits"
    );
    state.apply_settings().await.unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "the apply snapshots the current leaves"
    );
}

/// The apply clears the forced count (c): the `/__pending/{n}`
/// route's answer stands over the real count until the apply, which leaves
/// nothing waiting — the forced answer goes with it and the leaves read again.
#[tokio::test]
async fn the_apply_clears_the_forced_pending_count() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    state.set_setting("budget.monthly_usd", "9").await.unwrap();
    state.set_pending(Ok(7));
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        7,
        "the forced count stands over the real one"
    );
    state.apply_settings().await.unwrap();
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "the apply clears the forced count"
    );
}

/// A collector write — the page's inline TOML table at `collector.<client>`,
/// its members holding their fields — appears as `collector.<client>.*`
/// keys.
#[tokio::test]
async fn a_collector_table_spreads_into_the_client_keys() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let reply = state
        .set_setting(
            "collector.tabletop",
            "{ firefox = { enabled = true, exclude_hosts = [\"a\"] } }",
        )
        .await
        .unwrap();
    assert!(
        matches!(reply, AdminReply::Done(_)),
        "the write went through: {reply:?}"
    );
    let sections = state.sections().await.unwrap();
    let collector = sections
        .iter()
        .find(|entry| entry.name == "collector")
        .unwrap();
    let enabled = collector
        .keys
        .iter()
        .find(|k| k.path == "collector.tabletop.firefox.enabled")
        .unwrap();
    assert_eq!(enabled.value, "true");
    assert_eq!(enabled.ty, ValueType::Bool);
    let hosts = collector
        .keys
        .iter()
        .find(|k| k.path == "collector.tabletop.firefox.exclude_hosts")
        .unwrap();
    assert_eq!(hosts.items, vec!["a".to_string()], "the list's items stand");
}

/// A new client stands on the read and its token reply names that client.
#[tokio::test]
async fn a_new_client_stands_and_its_token_names_it() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let reply = state
        .add_client("tablet", false, &default_scopes())
        .await
        .unwrap();
    let AdminReply::Done(token) = reply else {
        panic!("the client was added");
    };
    assert_eq!(token.name, "tablet", "the token reply names that client");
    let clients = state.clients().await.unwrap();
    assert!(
        clients.iter().any(|client| client.name == "tablet"),
        "the new client stands on the read"
    );
}

/// Provider trust is a settings write: it stands in history,
/// raises the pending bar and undoes like a settings write, but the providers
/// list's trusted flag flips only at the apply — the real port's `providers_view`
/// reads the running router, and the restart is the apply.
#[tokio::test]
async fn provider_trust_waits_for_the_apply() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let reply = state.trust_provider("homebox", true).await.unwrap();
    assert!(
        matches!(reply, AdminReply::Done(_)),
        "the trust write went through: {reply:?}"
    );
    assert_eq!(
        state.settings_history(10).await.unwrap().len(),
        1,
        "the trust stands in history"
    );
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        1,
        "the trust raises the bar"
    );
    let providers = state.providers().await.unwrap();
    assert!(!providers[0].trusted, "the card stands until the apply");
    let again = state.trust_provider("homebox", true).await.unwrap();
    assert!(
        matches!(again, AdminReply::Done(ref text) if text == "homebox is already trusted"),
        "a trusted provider answers the already-trusted words: {again:?}"
    );
    assert_eq!(
        state.settings_history(10).await.unwrap().len(),
        1,
        "the already-trusted answer writes nothing"
    );
    state.apply_settings().await.unwrap();
    let providers = state.providers().await.unwrap();
    assert!(providers[0].trusted, "the apply flips the card");
    let untrust = state.untrust_provider("homebox").await.unwrap();
    assert!(
        matches!(untrust, AdminReply::Done(_)),
        "the untrust write went through: {untrust:?}"
    );
    assert!(
        state.providers().await.unwrap()[0].trusted,
        "the card stands until the next apply"
    );
    state.apply_settings().await.unwrap();
    assert!(
        !state.providers().await.unwrap()[0].trusted,
        "the next apply flips it back"
    );
    let unconfirmed = state.trust_provider("homebox", false).await.unwrap();
    assert!(
        matches!(unconfirmed, AdminReply::Refused(_)),
        "trusting without confirmation refuses"
    );
    let unknown = state.trust_provider("ghost", true).await.unwrap();
    assert!(
        matches!(unknown, AdminReply::Refused(_)),
        "an unknown provider refuses"
    );
    let unknown_untrust = state.untrust_provider("ghost").await.unwrap();
    assert!(
        matches!(unknown_untrust, AdminReply::Refused(_)),
        "an unknown provider refuses the untrust too"
    );
}

/// Plugin approve and enable stand on the read; the enable change is undoable
/// and its diff is the plugin's `enabled` leaf, so the step-up question
/// answers true.
#[tokio::test]
async fn plugin_approve_and_enable_stand_on_the_read() {
    let (admin, clock) = seeded();
    admin.set_preview(Ok(AdminReply::Done(PluginPreview {
        name: String::new(),
        version: String::new(),
        description: String::new(),
        program: String::new(),
        command: Vec::new(),
        sensitive: false,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        tools: Vec::new(),
        commands: Vec::new(),
        digest: "d1".into(),
    })));
    let state = Stateful::new(admin, clock).await;
    state.plugin_preview("notes").await.unwrap();
    state.plugin_approve("notes", "d1").await.unwrap();
    let plugins = state.plugins().await.unwrap();
    assert_eq!(
        plugins[0].approval,
        PluginApprovalState::Approved,
        "the approval stands"
    );
    let reply = state.plugin_set_enabled("notes", true).await.unwrap();
    let AdminReply::Done(done) = reply else {
        panic!("the plugin was enabled");
    };
    let plugins = state.plugins().await.unwrap();
    assert!(plugins[0].enabled, "the enable stands");
    let change = done.change.expect("the change row").to_string();
    let needs = state.undo_needs_stepup(&change).await.unwrap();
    assert!(
        matches!(needs, AdminReply::Done(true)),
        "the enabled leaf asks the step-up question"
    );
    state.undo_setting(&change).await.unwrap();
    let plugins = state.plugins().await.unwrap();
    assert!(!plugins[0].enabled, "the undo flipped it back");
}

/// The stated refusals: a taken client name, an unknown client, an unknown
/// plugin and an unknown change id all refuse.
#[tokio::test]
async fn the_stated_refusals_stand() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let taken = state
        .add_client("hermes", false, &default_scopes())
        .await
        .unwrap();
    assert!(
        matches!(taken, AdminReply::Refused(_)),
        "a taken name refuses"
    );
    let ghost = state.revoke_client("ghost").await.unwrap();
    assert!(
        matches!(ghost, AdminReply::Refused(_)),
        "an unknown client refuses"
    );
    let unknown = state.plugin_approve("ghost", "ab12").await.unwrap();
    assert!(
        matches!(unknown, AdminReply::Refused(_)),
        "an unknown plugin refuses"
    );
    let no_change = state.undo_setting("nosuchid").await.unwrap();
    assert!(
        matches!(no_change, AdminReply::Refused(_)),
        "an unknown change refuses"
    );
}

/// A stale fingerprint: an approval that does not carry the digest the
/// review page last previewed for that plugin refuses with the real port's
/// words; the previewed digest goes through.
#[tokio::test]
async fn a_stale_fingerprint_is_refused() {
    let (admin, clock) = seeded();
    admin.set_preview(Ok(AdminReply::Done(PluginPreview {
        name: String::new(),
        version: String::new(),
        description: String::new(),
        program: String::new(),
        command: Vec::new(),
        sensitive: false,
        secrets: Vec::new(),
        network: Vec::new(),
        jobs: Vec::new(),
        tools: Vec::new(),
        commands: Vec::new(),
        digest: "d1".into(),
    })));
    let state = Stateful::new(admin, clock).await;
    state.plugin_preview("notes").await.unwrap();
    let stale = state.plugin_approve("notes", "d2").await.unwrap();
    assert!(
        matches!(stale, AdminReply::Refused(_)),
        "a stale digest refuses"
    );
    let fresh = state.plugin_approve("notes", "d1").await.unwrap();
    assert!(
        matches!(fresh, AdminReply::Done(_)),
        "the previewed digest goes"
    );
}

/// The armed refusal: the next call of the armed action refuses with the
/// canned words, once; the call after it goes through.
#[tokio::test]
async fn the_armed_refusal_stands_for_one_call() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    state.arm_refusal("set_setting");
    let armed = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    assert!(
        matches!(armed, AdminReply::Refused(ref text) if text == super::refuse::TEXT),
        "the armed call refuses with the canned words: {armed:?}"
    );
    let after = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    assert!(
        matches!(after, AdminReply::Done(_)),
        "the next call goes through"
    );
}
