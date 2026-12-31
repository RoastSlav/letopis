//! The provider trust tests, split out of `tests.rs` so every
//! file of the module stays under the line rule.

use std::sync::Arc;

use super::*;
use letopis_core::admin::ProviderView;
use letopis_testkit::FakeClock;

/// The apply falls back to the start flags when the written key is gone:
/// trust, apply, undo, apply — the card stands untrusted again,
/// the way the real restart reads the config the undo restored.
#[tokio::test]
async fn trust_undo_apply_stands_untrusted_again() {
    let admin = Arc::new(FakeAdmin::default());
    let clock = Arc::new(FakeClock::new());
    admin.set_providers(Ok(vec![ProviderView {
        name: "homebox".into(),
        up: true,
        trusted: false,
        detail: None,
        local: true,
        host: None,
        model: None,
    }]));
    let state = Stateful::new(admin, clock).await;
    state.trust_provider("homebox", true).await.unwrap();
    state.apply_settings().await.unwrap();
    assert!(
        state.providers().await.unwrap()[0].trusted,
        "the apply stands the trust"
    );
    let history = state.settings_history(10).await.unwrap();
    let change = history[0].id.clone();
    let undo = state.undo_setting(&change).await.unwrap();
    assert!(
        matches!(undo, AdminReply::Done(_)),
        "the undo of the trust stands: {undo:?}"
    );
    state.apply_settings().await.unwrap();
    assert!(
        !state.providers().await.unwrap()[0].trusted,
        "the card stands untrusted again after the second apply"
    );
}

/// The trust guard: a settings write, a redo of an undone
/// trust and an undo of an untrust all refuse the change that would newly
/// trust a provider, with the real guard's words.
#[tokio::test]
async fn the_trust_guard_refuses_new_trust() {
    let (admin, clock) = super::tests::seeded();
    let state = Stateful::new(admin, clock).await;
    let words = "settings: that would make homebox trusted with sensitive data: trust it on the AI connections page";
    let direct = state
        .set_setting("providers.homebox.trusted", "true")
        .await
        .unwrap();
    assert!(
        matches!(direct, AdminReply::Refused(ref text) if text == words),
        "the direct write refuses: {direct:?}"
    );
    // The trust command stands; its undo restores the written false and goes,
    // and the redo of that undo would newly trust, so it refuses.
    state.trust_provider("homebox", true).await.unwrap();
    let history = state.settings_history(10).await.unwrap();
    let trust_row = history[0].id.clone();
    let undo = state.undo_setting(&trust_row).await.unwrap();
    assert!(
        matches!(undo, AdminReply::Done(_)),
        "the trust's undo stands: {undo:?}"
    );
    let history = state.settings_history(10).await.unwrap();
    let undo_row = history[0].id.clone();
    let redo = state.undo_setting(&undo_row).await.unwrap();
    assert!(
        matches!(redo, AdminReply::Refused(ref text) if text == words),
        "the redo of the undone trust refuses: {redo:?}"
    );
    // An undo of an untrust would newly trust too, so it refuses.
    state.trust_provider("homebox", true).await.unwrap();
    state.untrust_provider("homebox").await.unwrap();
    let history = state.settings_history(10).await.unwrap();
    let untrust_row = history[0].id.clone();
    let undo_untrust = state.undo_setting(&untrust_row).await.unwrap();
    assert!(
        matches!(undo_untrust, AdminReply::Refused(ref text) if text == words),
        "the undo of the untrust refuses: {undo_untrust:?}"
    );
}

/// The guard reads the start flags too (a): a provider the running
/// hub trusts and holds no written key for stands trusted, so writing `true`
/// for it passes; a provider the start list does not name still refuses.
#[tokio::test]
async fn a_provider_trusted_at_start_passes_the_guard() {
    let admin = Arc::new(FakeAdmin::default());
    let clock = Arc::new(FakeClock::new());
    admin.set_providers(Ok(vec![ProviderView {
        name: "codex".into(),
        up: true,
        trusted: true,
        detail: None,
        local: false,
        host: None,
        model: None,
    }]));
    let state = Stateful::new(admin, clock).await;
    let started = state
        .set_setting("providers.codex.trusted", "true")
        .await
        .unwrap();
    assert!(
        matches!(started, AdminReply::Done(_)),
        "the started provider's write passes: {started:?}"
    );
    let ghost = state
        .set_setting("providers.ghost.trusted", "true")
        .await
        .unwrap();
    assert!(
        matches!(ghost, AdminReply::Refused(_)),
        "a provider the hub does not name refuses: {ghost:?}"
    );
}
