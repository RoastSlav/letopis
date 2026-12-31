//! The flash words' tests, split out of `tests.rs` so
//! every file of the module stays under the line rule.

use super::tests::seeded;
use super::*;

/// The flash texts are the real ones: set, unset
/// (both "nothing to unset" cases) and the collector's next-run tail, copied
/// from the real hub's words — what happened, never a change id.
#[tokio::test]
async fn the_flash_words_are_the_real_ones() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let set = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    let AdminReply::Done(set) = set else {
        panic!("the write went through");
    };
    assert_eq!(
        set.text, "Saved budget.monthly_usd. It takes effect after a restart.",
        "the set's real words"
    );
    let unset = state.unset_setting("budget.monthly_usd").await.unwrap();
    let AdminReply::Done(unset) = unset else {
        panic!("the removal went through");
    };
    assert_eq!(
        unset.text,
        "Removed the saved value of budget.monthly_usd. It takes effect after a restart.",
        "the unset's real words"
    );
    let missing = state.unset_setting("budget.nope").await.unwrap();
    let AdminReply::Done(missing) = missing else {
        panic!("the read went through");
    };
    assert_eq!(
        missing.text, "budget.nope is not stored; nothing to unset",
        "the not-stored words stand"
    );
    assert_eq!(missing.change, None, "nothing was written");
    let in_file = state.unset_setting("budget.from_env").await.unwrap();
    let AdminReply::Done(in_file) = in_file else {
        panic!("the read went through");
    };
    assert_eq!(
        in_file.text, "budget.from_env is only in the file; nothing to unset",
        "the only-in-the-file words stand"
    );
    let collector = state
        .set_setting("collector.tabletop", "{ firefox = { enabled = true } }")
        .await
        .unwrap();
    let AdminReply::Done(collector) = collector else {
        panic!("the write went through");
    };
    assert!(
        collector
            .text
            .ends_with(". The collector picks this up on its next run."),
        "the collector's next-run tail stands: {}",
        collector.text
    );
}

/// A section that stands nowhere answers the not-stored words, not a refusal
/// (b): the real unset takes the section out of the stored map,
/// finds nothing in it and answers `Done` with no change row — nothing is
/// logged and nothing waits for a restart.
#[tokio::test]
async fn a_missing_section_answers_the_not_stored_words() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let reply = state.unset_setting("nothing.here").await.unwrap();
    let AdminReply::Done(done) = reply else {
        panic!("a missing section answers Done, not a refusal");
    };
    assert_eq!(
        done.text, "nothing.here is not stored; nothing to unset",
        "the not-stored words stand"
    );
    assert_eq!(done.change, None, "nothing was written");
    assert_eq!(
        state.settings_history(10).await.unwrap().len(),
        0,
        "nothing was logged"
    );
    assert_eq!(
        state.pending_settings_changes().await.unwrap(),
        0,
        "nothing waits for a restart"
    );
}

/// The client trust's real words: now / no longer, already,
/// and the same value writes nothing.
#[tokio::test]
async fn the_client_trust_words_are_the_real_ones() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let same = state.set_client_trusted("hermes", true).await.unwrap();
    assert!(
        matches!(same, AdminReply::Done(ref text) if text == "hermes is already trusted"),
        "the already-trusted words stand: {same:?}"
    );
    let off = state.set_client_trusted("hermes", false).await.unwrap();
    assert!(
        matches!(off, AdminReply::Done(ref text) if text == "hermes is no longer trusted"),
        "the no-longer words stand: {off:?}"
    );
    let on = state.set_client_trusted("hermes", true).await.unwrap();
    assert!(
        matches!(on, AdminReply::Done(ref text) if text == "hermes is now trusted"),
        "the now words stand: {on:?}"
    );
    let ghost = state.set_client_trusted("ghost", true).await.unwrap();
    assert!(
        matches!(ghost, AdminReply::Refused(_)),
        "an unknown client refuses: {ghost:?}"
    );
}

/// The plugin's real words: the approve nudges an
/// off plugin to turn it on, the on one starts after the restart, and the
/// enable says `Saved`, as the real set does.
#[tokio::test]
async fn the_plugin_words_are_the_real_ones() {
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
    let approved = state.plugin_approve("notes", "d1").await.unwrap();
    assert!(
        matches!(approved, AdminReply::Done(ref text)
            if text == "approved notes; turn it on and restart to start it"),
        "the off plugin's nudge stands: {approved:?}"
    );
    let enabled = state.plugin_set_enabled("notes", true).await.unwrap();
    let AdminReply::Done(enabled) = enabled else {
        panic!("the plugin was enabled");
    };
    assert_eq!(
        enabled.text, "Saved plugins.notes.enabled. It takes effect after a restart.",
        "the enable's real words"
    );
    let approved_on = state.plugin_approve("notes", "d1").await.unwrap();
    assert!(
        matches!(approved_on, AdminReply::Done(ref text)
            if text == "approved notes; it starts after a restart"),
        "the on plugin's words stand: {approved_on:?}"
    );
}

/// The refusals carry the real hub's prefixes: settings
/// refusals print as `settings: …`, plugin refusals as `plugin: …` with the
/// real unknown-plugin shape, and the trust confirmation and the client
/// refusals stay bare.
#[tokio::test]
async fn the_refusals_carry_the_real_prefixes() {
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
    let short = state.undo_setting("abc").await.unwrap();
    assert!(
        matches!(
            short,
            AdminReply::Refused(ref text)
                if text == "settings: give at least 6 characters of the change id"
        ),
        "the short id's prefix: {short:?}"
    );
    let unknown = state.undo_setting("zz9zz9").await.unwrap();
    assert!(
        matches!(
            unknown,
            AdminReply::Refused(ref text) if text == "settings: no change ends with zz9zz9"
        ),
        "the unknown id's prefix: {unknown:?}"
    );
    let unknown_provider = state.trust_provider("ghost", true).await.unwrap();
    assert!(
        matches!(
            unknown_provider,
            AdminReply::Refused(ref text) if text == "settings: no provider named ghost"
        ),
        "the unknown provider's prefix: {unknown_provider:?}"
    );
    let unconfirmed = state.trust_provider("homebox", false).await.unwrap();
    assert!(
        matches!(
            unconfirmed,
            AdminReply::Refused(ref text) if text == "trusting needs confirmation"
        ),
        "the trust confirmation stays bare: {unconfirmed:?}"
    );
    state.plugin_preview("notes").await.unwrap();
    let stale = state.plugin_approve("notes", "d2").await.unwrap();
    assert!(
        matches!(
            stale,
            AdminReply::Refused(ref text)
                if text == "plugin: the plugin's files changed since you reviewed them; review it again"
        ),
        "the stale digest's prefix: {stale:?}"
    );
    let ghost = state.plugin_approve("ghost", "d1").await.unwrap();
    assert!(
        matches!(
            ghost,
            AdminReply::Refused(ref text)
                if text == "plugin: `ghost`: cannot read plugin.toml: entity not found"
        ),
        "the unknown plugin's words: {ghost:?}"
    );
    let client = state.revoke_client("ghost").await.unwrap();
    assert!(
        matches!(
            client,
            AdminReply::Refused(ref text) if text == "nothing revoked: no live client named ghost"
        ),
        "the client refusal stays bare: {client:?}"
    );
}
