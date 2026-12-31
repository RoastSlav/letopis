//! The undo tests, split out of `tests.rs` so every
//! file of the module stays under the line rule.

use super::tests::seeded;
use super::*;
use letopis_core::admin::AdminReply;

/// One key's value as it stands in the sections.
async fn value_of(state: &Stateful, path: &str) -> String {
    state
        .sections()
        .await
        .unwrap()
        .iter()
        .flat_map(|section| section.keys.clone())
        .find(|key| key.path == path)
        .map_or_else(String::new, |key| key.value)
}

/// Redo stands in a section whose seed order was not sorted:
/// the change, its undo and the undo of that undo all read the section as it
/// stands, so `Settings::new` sorts every section's keys and the records keep
/// one order.
#[tokio::test]
async fn redo_stands_in_an_unsorted_section() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let done = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    let AdminReply::Done(done) = done else {
        panic!("the write went through");
    };
    let change = done.change.expect("the change row").to_string();
    let undo = state.undo_setting(&change).await.unwrap();
    assert!(
        matches!(undo, AdminReply::Done(_)),
        "the undo went through: {undo:?}"
    );
    assert_eq!(value_of(&state, "budget.monthly_usd").await, "3");
    let history = state.settings_history(10).await.unwrap();
    let undo_row = history[0].id.clone();
    let redo = state.undo_setting(&undo_row).await.unwrap();
    assert!(
        matches!(redo, AdminReply::Done(_)),
        "the undo of the undo goes in an unsorted section: {redo:?}"
    );
    assert_eq!(value_of(&state, "budget.monthly_usd").await, "4.5");
}

/// Undo follows the real rules: the section must stand as the
/// change left it — else the real refusal's words — an undo row can itself be
/// undone, the value going back the way the change had left it, and the lookup
/// and the undo's own words are the real ones.
#[tokio::test]
async fn undo_follows_the_real_rules() {
    let (admin, clock) = seeded();
    let state = Stateful::new(admin, clock).await;
    let first = state
        .set_setting("budget.monthly_usd", "4.5")
        .await
        .unwrap();
    let AdminReply::Done(first) = first else {
        panic!("the write went through");
    };
    let a = first.change.expect("the change row").to_string();
    let second = state.set_setting("budget.monthly_usd", "7").await.unwrap();
    let AdminReply::Done(second) = second else {
        panic!("the write went through");
    };
    let b = second.change.expect("the change row").to_string();
    let stale = state.undo_setting(&a).await.unwrap();
    assert!(
        matches!(
            stale,
            AdminReply::Refused(ref text)
                if text == "settings: section changed since; undo the newer change first"
        ),
        "the section-changed refusal stands: {stale:?}"
    );
    let undo_b = state.undo_setting(&b).await.unwrap();
    let AdminReply::Done(text) = undo_b else {
        panic!("the undo went through: {undo_b:?}");
    };
    // the word says what happened, never a change id.
    assert_eq!(text, "Undone. It takes effect after a restart.");
    assert_eq!(value_of(&state, "budget.monthly_usd").await, "4.5");
    let history = state.settings_history(10).await.unwrap();
    let undo_row = history[0].id.clone();
    let redo = state.undo_setting(&undo_row).await.unwrap();
    assert!(
        matches!(redo, AdminReply::Done(_)),
        "the undo of the undo goes: {redo:?}"
    );
    assert_eq!(
        value_of(&state, "budget.monthly_usd").await,
        "7",
        "the redo stands the value the change had left"
    );
    let short = state.undo_setting("abc").await.unwrap();
    assert!(
        matches!(
            short,
            AdminReply::Refused(ref text)
                if text == "settings: give at least 6 characters of the change id"
        ),
        "the short-id words stand: {short:?}"
    );
    let unknown = state.undo_setting("zz9zz9").await.unwrap();
    assert!(
        matches!(
            unknown,
            AdminReply::Refused(ref text) if text == "settings: no change ends with zz9zz9"
        ),
        "the unknown-id words stand: {unknown:?}"
    );
}
