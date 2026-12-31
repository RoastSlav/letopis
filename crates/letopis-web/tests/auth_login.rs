//! The login service, part 1: the happy path — password plus TOTP,
//! the claimed step, session rotation. Also the refusals, the
//! throttle and the recovery codes to this file.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod auth_support;
mod support;

use std::sync::Arc;

use auth_support::{
    BrokenSeed, FailingRepo, FixedSeed, NoSeed, PASSWORD, WRONG_PASSWORD, code_now, failures,
    harness, keyed_harness, lock_after_five_failures, recovery_codes, recovery_key, seed,
};
use axum::http::StatusCode;
use jiff::SignedDuration;
use letopis_core::ports::{Clock, WebAuthRepo};
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::password::PasswordParams;
use letopis_web::auth::service::AuthService;
use letopis_web::auth::session::LoginError;
use letopis_web::auth::token::hash_token;
use letopis_web::auth::totp::{code_at, step_of};

#[tokio::test]
async fn login_with_password_and_totp_issues_a_session() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let stored = h
        .store
        .web_session(&hash_token(&issued.token))
        .await
        .expect("store read")
        .expect("the session row");
    // The store holds the hash, not the token.
    assert_eq!(stored.token_hash, hash_token(&issued.token));
    assert_ne!(stored.token_hash, issued.token);
    // The view is stepped up and shows nothing sensitive.
    assert!(issued.view.stepped_up(h.clock.now()));
    assert!(!issued.view.show_sensitive);
    assert_eq!(stored.csrf_token, issued.view.csrf_token);
}

#[tokio::test]
async fn login_claims_the_totp_step() {
    let h = harness().await;
    let code = code_now(&h.clock);
    h.service.login(PASSWORD, &code).await.expect("first login");
    // The same code a second later, in the same step, is a replay.
    h.clock.advance(SignedDuration::from_secs(1));
    assert_eq!(
        h.service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Refused)
    );
}

#[tokio::test]
async fn a_code_one_step_old_still_works_once_and_a_step_older_than_that_does_not() {
    let h = harness().await;
    let step = step_of(h.clock.now().as_second());
    let seed = seed();
    let key = seed.bytes();
    // Two steps old: outside the window, refused.
    assert_eq!(
        h.service.login(PASSWORD, &code_at(key, step - 2)).await,
        Err(LoginError::Refused)
    );
    // One step old: inside the window, works once.
    let old = code_at(key, step - 1);
    h.service
        .login(PASSWORD, &old)
        .await
        .expect("the one-step-old code works once");
    // The clock moves within the step; the claimed step is a replay now.
    h.clock.advance(SignedDuration::from_secs(5));
    assert_eq!(
        h.service.login(PASSWORD, &old).await,
        Err(LoginError::Refused)
    );
}

#[tokio::test]
async fn login_rotation_is_a_fresh_token_every_time() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("first login");
    // A fresh step for the second login (the first step is claimed).
    h.clock.advance(SignedDuration::from_secs(30));
    let second = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("second login");
    assert_ne!(first.token, second.token);
    assert_ne!(first.view.csrf_token, second.view.csrf_token);
    assert_ne!(first.view.token_hash, second.view.token_hash);
}

#[tokio::test]
async fn a_wrong_password_is_refused() {
    let h = harness().await;
    assert_eq!(
        h.service.login(WRONG_PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Refused)
    );
}

#[tokio::test]
async fn a_wrong_code_is_refused() {
    let h = harness().await;
    let seed = seed();
    let step = step_of(h.clock.now().as_second());
    // A code five steps ahead: outside any candidate window.
    assert_eq!(
        h.service
            .login(PASSWORD, &code_at(seed.bytes(), step + 5))
            .await,
        Err(LoginError::Refused)
    );
}

/// A code with spaces works once: the field accepts them, the
/// service strips them before the check; the step is claimed like any other.
#[tokio::test]
async fn a_code_with_spaces_works_once() {
    let h = harness().await;
    let code = code_now(&h.clock);
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    h.service
        .login(PASSWORD, &spaced)
        .await
        .expect("the spaced code works");
    // The same code again, in the same step: a replay.
    assert_eq!(
        h.service.login(PASSWORD, &spaced).await,
        Err(LoginError::Refused)
    );
}

/// A TOTP code with a dash works once (it replaces a
/// recovery-code dash test — recovery codes already accept dashes): the dash
/// goes before the check, and the step is claimed like any other.
#[tokio::test]
async fn a_totp_code_with_a_dash_works_once() {
    let h = harness().await;
    let code = code_now(&h.clock);
    let dashed = format!("{}-{}", &code[..3], &code[3..]);
    h.service
        .login(PASSWORD, &dashed)
        .await
        .expect("the dashed code works");
    // The same code again, in the same step: a replay.
    assert_eq!(
        h.service.login(PASSWORD, &dashed).await,
        Err(LoginError::Refused)
    );
}

#[tokio::test]
async fn an_uninitialised_login_is_refused_like_a_wrong_password() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FakeClock::new());
    let service = AuthService::new(store, Arc::new(FixedSeed), clock.clone())
        .with_params(PasswordParams::for_tests());
    let uninitialised = service.login(PASSWORD, &code_now(&clock)).await;
    let h = harness().await;
    let wrong = h.service.login(WRONG_PASSWORD, &code_now(&h.clock)).await;
    // The one answer is the same, whatever the reason.
    assert_eq!(uninitialised, wrong);
    assert_eq!(uninitialised, Err(LoginError::Refused));
}

#[tokio::test]
async fn no_seed_is_refused() {
    let h = harness().await;
    let service = AuthService::new(h.store.clone(), Arc::new(NoSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests());
    assert_eq!(
        service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Refused)
    );
}

#[tokio::test]
async fn five_failures_lock_for_15_minutes() {
    let h = harness().await;
    let until = lock_after_five_failures(&h).await;
    assert_eq!(
        until,
        h.clock
            .now()
            .checked_add(SignedDuration::from_secs(15 * 60))
            .expect("no overflow")
    );
    // The lock holds even with the right password and code.
    assert_eq!(
        h.service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Locked { until })
    );
    assert_eq!(
        failures(&h).await,
        0,
        "the count reset when the lock engaged"
    );
}

#[tokio::test]
async fn a_locked_attempt_does_not_extend_the_lock() {
    let h = harness().await;
    let until = lock_after_five_failures(&h).await;
    assert_eq!(
        h.service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Locked { until })
    );
    let after = h
        .store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row");
    assert_eq!(
        after.locked_until,
        Some(until),
        "a locked attempt records nothing"
    );
}

#[tokio::test]
async fn the_lock_ends_and_the_count_restarts() {
    let h = harness().await;
    lock_after_five_failures(&h).await;
    h.clock.advance(SignedDuration::from_secs(15 * 60 + 1));
    h.service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("the lock ended");
    let creds = h
        .store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row");
    assert_eq!(creds.failed, 0);
    assert_eq!(creds.locked_until, None);
}

#[tokio::test]
async fn a_successful_login_clears_earlier_failures() {
    let h = harness().await;
    for _ in 0..2 {
        assert_eq!(
            h.service.login(WRONG_PASSWORD, "111111").await,
            Err(LoginError::Refused)
        );
    }
    assert_eq!(failures(&h).await, 2);
    h.service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let creds = h
        .store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row");
    assert_eq!(creds.failed, 0);
    assert_eq!(creds.locked_until, None);
}

#[tokio::test]
async fn failures_persist_across_service_instances() {
    let h = harness().await;
    let until = lock_after_five_failures(&h).await;
    // A second service on the same store: the throttle lives in the store.
    let second = AuthService::new(h.store.clone(), Arc::new(FixedSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests());
    assert_eq!(
        second.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Locked { until })
    );
}

#[tokio::test]
async fn a_right_code_with_a_wrong_password_does_not_burn_the_step() {
    let h = harness().await;
    let code = code_now(&h.clock);
    assert_eq!(
        h.service.login(WRONG_PASSWORD, &code).await,
        Err(LoginError::Refused)
    );
    // The step was not burned: the right password with the same code logs in.
    h.service
        .login(PASSWORD, &code)
        .await
        .expect("the step survives a wrong password");
}

#[tokio::test]
async fn the_password_is_checked_even_when_the_code_is_wrong() {
    let h = harness().await;
    let seed = seed();
    let step = step_of(h.clock.now().as_second());
    // A wrong code with the right password: exactly one failure.
    assert_eq!(
        h.service
            .login(PASSWORD, &code_at(seed.bytes(), step + 5))
            .await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 1);
    // A wrong password with the right code: exactly one more failure.
    assert_eq!(
        h.service.login(WRONG_PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 2);
}

#[tokio::test]
async fn store_errors_are_unavailable_not_refused() {
    let h = harness().await;
    let repo = Arc::new(FailingRepo::new(h.store.clone(), true));
    let service = AuthService::new(repo, Arc::new(FixedSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests());
    assert_eq!(
        service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Unavailable)
    );
    // A failing seed provider is `Unavailable` too.
    let service = AuthService::new(h.store.clone(), Arc::new(BrokenSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests());
    assert_eq!(
        service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Unavailable)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_attempts_cannot_beat_the_lock() {
    let h = harness().await;
    let service = Arc::new(h.service);
    let mut handles = Vec::new();
    for _ in 0..20 {
        let service = Arc::clone(&service);
        handles.push(tokio::spawn(async move {
            service.login(WRONG_PASSWORD, "111111").await
        }));
    }
    let mut refused = 0;
    let mut locked = 0;
    for handle in handles {
        match handle.await.expect("the task ran") {
            Err(LoginError::Refused) => refused += 1,
            Err(LoginError::Locked { .. }) => locked += 1,
            Ok(_) => panic!("a wrong password cannot log in"),
            Err(LoginError::Unavailable) => panic!("the store did not fail"),
        }
    }
    // The gate makes the attempts one at a time: five are refused, the lock
    // holds the other fifteen.
    assert_eq!(refused, 5);
    assert_eq!(locked, 15);
    // The 21st, with the right password and code, is locked too.
    let code = code_now(&h.clock);
    assert!(matches!(
        service.login(PASSWORD, &code).await,
        Err(LoginError::Locked { .. })
    ));
}

#[tokio::test]
async fn a_recovery_code_logs_in_once() {
    let h = harness().await;
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    let code = recovery_codes()[0].clone();
    h.service
        .login(PASSWORD, &code)
        .await
        .expect("the recovery code logs in");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
    // The code works once: the second use is refused, nothing more is burned.
    assert_eq!(
        h.service.login(PASSWORD, &code).await,
        Err(LoginError::Refused)
    );
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
}

#[tokio::test]
async fn a_recovery_login_is_not_stepped_up() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &recovery_codes()[0])
        .await
        .expect("login");
    assert!(!issued.view.stepped_up(h.clock.now()));
    let stored = h
        .store
        .web_session(&hash_token(&issued.token))
        .await
        .expect("read")
        .expect("the session row");
    assert_eq!(stored.stepup_until, None);
}

#[tokio::test]
async fn a_recovery_code_with_a_wrong_password_is_not_burned() {
    let h = harness().await;
    let code = recovery_codes()[1].clone();
    assert_eq!(
        h.service.login(WRONG_PASSWORD, &code).await,
        Err(LoginError::Refused)
    );
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    h.service
        .login(PASSWORD, &code)
        .await
        .expect("the code survives a wrong password");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
}

#[tokio::test]
async fn recovery_codes_work_with_any_case_dashes_and_spaces() {
    let h = harness().await;
    // The stored hash is of "0007-0008-0009-000a"; case and spacing change nothing.
    h.service
        .login(PASSWORD, " 0007-0008-0009-000A ")
        .await
        .expect("case and spacing do not change a code");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
}

#[tokio::test]
async fn an_unknown_recovery_code_counts_as_a_failure() {
    let h = harness().await;
    // A well-shaped code that is not stored: one failure, nothing burned.
    assert_eq!(
        h.service.login(PASSWORD, "ffff-ffff-ffff-ffff").await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 1);
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    // Padded input is not a code at all: refused, nothing burned.
    let padded = format!("{}zz", recovery_codes()[2]);
    assert_eq!(
        h.service.login(PASSWORD, &padded).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 2);
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
}

/// A keyed recovery code logs in once: the keyed lookup consumes it
/// and the plain lookup misses; the second use is refused and the login counts
/// one failure — one try per login, not one per lookup.
#[tokio::test]
async fn a_keyed_recovery_code_logs_in_once() {
    let h = keyed_harness().await;
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    let code = recovery_codes()[0].clone();
    h.service
        .login(PASSWORD, &code)
        .await
        .expect("the keyed code logs in");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
    // The code works once: the second use is refused, both lookups miss, and
    // the login counts one failure (not one per lookup).
    assert_eq!(
        h.service.login(PASSWORD, &code).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 1);
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
}

/// An old plain-hashed code still logs in once: with the key wired,
/// the keyed lookup misses and the plain lookup consumes it, so codes issued
/// before the keyed hash keep working until `letopis web reset`.
#[tokio::test]
async fn an_old_plain_hashed_code_still_logs_in_once() {
    let h = harness().await;
    let service = AuthService::new(h.store.clone(), Arc::new(FixedSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests())
        .with_recovery_key(recovery_key());
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    let code = recovery_codes()[0].clone();
    service
        .login(PASSWORD, &code)
        .await
        .expect("the old plain-hashed code logs in");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
    // The code works once: the second use is refused, one failure counted.
    assert_eq!(
        service.login(PASSWORD, &code).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 1);
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 7);
}

/// A keyed lookup that fails with a store error is the login's error: the plain lookup is not tried after it — a code could be burnt or
/// an error hidden — and nothing is burned.
#[tokio::test]
async fn a_keyed_lookup_store_error_is_the_login_error_and_the_plain_lookup_is_not_tried() {
    let h = keyed_harness().await;
    let repo = Arc::new(FailingRepo::new(h.store.clone(), false).with_fail_recovery());
    let service = AuthService::new(repo.clone(), Arc::new(FixedSeed), h.clock.clone())
        .with_params(PasswordParams::for_tests())
        .with_recovery_key(recovery_key());
    let code = recovery_codes()[0].clone();
    assert_eq!(
        service.login(PASSWORD, &code).await,
        Err(LoginError::Unavailable)
    );
    assert_eq!(repo.recovery_calls(), 1, "the plain lookup was not tried");
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
}

/// The refused login's fixed message wears the message component:
/// the 401 form page holds `<div class="msg msg-error" role="alert">` with
/// the fixed words inside — no new CSS, the component app.css already gives.
#[tokio::test]
async fn a_refused_login_uses_the_message_component() {
    let app = support::app().await;
    let response = support::send(
        &app.router,
        support::login_request("not the password", &support::code_now(&app.clock), "/"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let text = support::body_text(response).await;
    assert!(
        text.contains("<div class=\"msg msg-error\" role=\"alert\">"),
        "{text}"
    );
    assert!(text.contains("Wrong password or code."), "{text}");
}
