//! The login service, part 2: the sessions, the step-up and the
//! setup material. The
//! seed-provider failure logs fixed text only.

// Test code fails loudly on broken preconditions (same reason as the api tests' allow).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code fails loudly on broken preconditions; R6's ban is for library code"
)]

mod auth_support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use auth_support::{
    CountingRepo, FixedSeed, PASSWORD, code_now, failures, harness, recovery_codes, recovery_key,
    seed,
};
use jiff::SignedDuration;
use letopis_core::ports::{Clock, WebAuthRepo};
use letopis_testkit::fixtures::ts;
use letopis_testkit::{FakeClock, MemoryStore};
use letopis_web::auth::error::AuthError;
use letopis_web::auth::password::{PasswordParams, hash_password, verify_password};
use letopis_web::auth::recovery::{self, RecoveryKey};
use letopis_web::auth::service::AuthService;
use letopis_web::auth::session::{Issued, LoginError, SeedProvider};
use letopis_web::auth::setup::{Material, new_material};
use letopis_web::auth::token::hash_token;
use letopis_web::auth::totp::{Seed, code_at, step_of};
use zeroize::ZeroizeOnDrop;

/// The wipe assertion: the type derives `ZeroizeOnDrop`, so its secret
/// bytes are wiped when it drops (the derive is the wipe, not a hand-written
/// marker beside it).
fn zeroizes<T: ZeroizeOnDrop>() {}

/// The login secrets wipe on drop: the TOTP seed, the issued token, the setup
/// material and the recovery key all derive `ZeroizeOnDrop`.
#[test]
fn login_secrets_are_wiped_on_drop() {
    zeroizes::<Seed>();
    zeroizes::<Issued>();
    zeroizes::<Material>();
    zeroizes::<RecoveryKey>();
}

/// A seed provider whose error carries a marker: the service must log fixed
/// text and never the provider's error message.
struct MarkerSeed;

#[async_trait]
impl SeedProvider for MarkerSeed {
    async fn seed(&self) -> Result<Option<Seed>, String> {
        Err("seed unavailable: SEEDMARKER-7c1f".to_string())
    }
}

/// A buffer a tracing subscriber writes into (for the log test): collects every
/// line the capture sees.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        // A poisoned lock still holds the bytes written before the panic.
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl LogBuffer {
    /// The captured log, one entry per line.
    fn lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// A seed-provider failure is logged as fixed text: the provider's error never
/// reaches the log, so no secret can leak through it.
#[test]
fn a_seed_provider_failure_logs_fixed_text_and_never_the_error() {
    let buffer = LogBuffer::default();
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_max_level(tracing::Level::WARN)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("the runtime builds");
        runtime.block_on(async {
            let store = Arc::new(MemoryStore::new());
            let clock = Arc::new(FakeClock::new());
            store
                .put_web_credentials(
                    &hash_password(PASSWORD, &PasswordParams::for_tests())
                        .expect("hash the test password"),
                    &[],
                    clock.now(),
                )
                .await
                .expect("seed the credentials");
            let service = AuthService::new(store, Arc::new(MarkerSeed), clock)
                .with_params(PasswordParams::for_tests());
            assert_eq!(
                service.login(PASSWORD, "111111").await,
                Err(LoginError::Unavailable)
            );
        });
    });
    let logs = buffer.lines();
    assert!(
        logs.iter()
            .any(|line| line.contains("web: seed provider error")),
        "the failure warns: {logs:?}"
    );
    assert!(
        !logs.iter().any(|line| line.contains("SEEDMARKER")),
        "the provider error leaked into the log: {logs:?}"
    );
}

/// A short password is refused before any hashing work (the length rule, not a
/// word list).
#[test]
fn new_material_refuses_a_short_password() {
    let err = new_material("short one", &PasswordParams::for_tests(), &recovery_key())
        .expect_err("10 chars is short");
    assert!(matches!(err, AuthError::WeakPassword));
}

/// The material: 8 distinct codes whose keyed hashes match, the URI
/// carrying the seed, the password hash verifying, and a `Debug` that prints
/// nothing.
#[test]
fn new_material_makes_a_seed_codes_and_a_uri() {
    let key = recovery_key();
    let material =
        new_material(PASSWORD, &PasswordParams::for_tests(), &key).expect("the material");
    assert_eq!(material.recovery_codes.len(), 8);
    let unique: std::collections::HashSet<&String> = material.recovery_codes.iter().collect();
    assert_eq!(unique.len(), 8, "the codes must be distinct");
    for (i, code) in material.recovery_codes.iter().enumerate() {
        assert_eq!(
            material.recovery_hashes[i],
            recovery::hash_keyed(&key, code).expect("the MAC builds")
        );
    }
    assert!(material.otpauth_uri.contains(&material.seed_base32));
    assert_eq!(material.seed.bytes().len(), 20);
    assert!(verify_password(PASSWORD, &material.password_hash));
    assert_eq!(format!("{material:?}"), "Material(..)");
}

/// A live session authenticates: the view carries the row's hashes and
/// deadlines, and the token itself stays out of the view.
#[tokio::test]
async fn a_live_session_authenticates() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let view = h
        .service
        .authenticate(&issued.token)
        .await
        .expect("authenticate")
        .expect("live");
    assert_eq!(view.token_hash, hash_token(&issued.token));
    assert_eq!(view.csrf_token, issued.view.csrf_token);
    assert_eq!(view.expires_at, issued.view.expires_at);
    assert!(!view.show_sensitive);
}

/// An unknown token answers `None` and nothing is deleted.
#[tokio::test]
async fn an_unknown_token_does_not() {
    let h = harness().await;
    assert_eq!(h.service.authenticate(&"ab".repeat(32)).await, Ok(None));
    assert!(h.store.list_web_sessions().await.expect("list").is_empty());
}

/// An empty or over-long token never reaches the store (the counting wrapper);
/// exactly at the cap the lookup happens and finds nothing.
#[tokio::test]
async fn an_empty_or_huge_token_does_not_reach_the_store() {
    let counting = Arc::new(CountingRepo::new(Arc::new(MemoryStore::new())));
    let service = AuthService::new(
        counting.clone(),
        Arc::new(FixedSeed),
        Arc::new(FakeClock::new()),
    )
    .with_params(PasswordParams::for_tests());
    assert_eq!(service.authenticate("").await, Ok(None));
    assert_eq!(service.authenticate(&"x".repeat(129)).await, Ok(None));
    assert_eq!(counting.session_lookups(), 0);
    assert_eq!(service.authenticate(&"x".repeat(128)).await, Ok(None));
    assert_eq!(counting.session_lookups(), 1);
}

/// Twelve hours idle ends the session — at exactly the deadline — and the row
/// is deleted on the way out.
#[tokio::test]
async fn idle_for_12_hours_ends_the_session_and_deletes_it() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    h.clock.advance(SignedDuration::from_secs(12 * 3600));
    assert_eq!(h.service.authenticate(&issued.token).await, Ok(None));
    assert!(
        h.store
            .web_session(&hash_token(&issued.token))
            .await
            .expect("read")
            .is_none()
    );
}

/// Activity extends the idle deadline: used at 11 h and again at 22 h the
/// session lives; 13 h later it is dead.
#[tokio::test]
async fn activity_extends_the_idle_deadline() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let hour = SignedDuration::from_secs(3600);
    h.clock.advance(SignedDuration::from_secs(11 * 3600));
    assert!(
        h.service
            .authenticate(&issued.token)
            .await
            .expect("auth")
            .is_some()
    );
    h.clock.advance(11 * hour);
    assert!(
        h.service
            .authenticate(&issued.token)
            .await
            .expect("auth")
            .is_some()
    );
    h.clock.advance(13 * hour);
    assert_eq!(h.service.authenticate(&issued.token).await, Ok(None));
}

/// Thirty days end the session whatever the activity: the absolute deadline
/// wins over the touched idle one.
#[tokio::test]
async fn thirty_days_end_it_whatever_the_activity() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let six_hours = SignedDuration::from_secs(6 * 3600);
    // Touched every six hours (inside the idle window) for 29 days and 18 h:
    // alive the whole way.
    for _ in 0..119 {
        h.clock.advance(six_hours);
        assert!(
            h.service
                .authenticate(&issued.token)
                .await
                .expect("auth")
                .is_some()
        );
    }
    h.clock.advance(six_hours); // 30 days since creation: the absolute deadline
    assert_eq!(h.service.authenticate(&issued.token).await, Ok(None));
}

/// `last_seen_at` moves at most once a minute: the two calls ten seconds apart
/// after a touch do not move it again.
#[tokio::test]
async fn touch_happens_at_most_once_a_minute() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    // Ten seconds in: inside the window, no touch.
    h.clock.advance(SignedDuration::from_secs(10));
    assert!(
        h.service
            .authenticate(&issued.token)
            .await
            .expect("auth")
            .is_some()
    );
    // At 60 s the window elapsed: this call touches.
    h.clock.advance(SignedDuration::from_secs(50));
    assert!(
        h.service
            .authenticate(&issued.token)
            .await
            .expect("auth")
            .is_some()
    );
    // Ten seconds after the touch: inside the window again, no touch.
    h.clock.advance(SignedDuration::from_secs(10));
    assert!(
        h.service
            .authenticate(&issued.token)
            .await
            .expect("auth")
            .is_some()
    );
    let stored = h
        .store
        .web_session(&hash_token(&issued.token))
        .await
        .expect("read")
        .expect("the session row");
    assert_eq!(
        stored.last_seen_at,
        h.clock
            .now()
            .checked_sub(SignedDuration::from_secs(10))
            .expect("no overflow"),
        "the touch happened once, at the 60-second call"
    );
}

/// Logging out deletes the session; an unknown token — including the empty one
/// — is not an error.
#[tokio::test]
async fn logout_deletes_and_is_idempotent() {
    let h = harness().await;
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    h.service.logout(&issued.token).await.expect("logout");
    assert!(
        h.store
            .web_session(&hash_token(&issued.token))
            .await
            .expect("read")
            .is_none()
    );
    h.service.logout(&issued.token).await.expect("logout again");
    h.service
        .logout("")
        .await
        .expect("an empty token logs out nothing");
}

/// The sensitive switch is per session and defaults off.
#[tokio::test]
async fn show_sensitive_is_per_session_and_defaults_off() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("first login");
    h.clock.advance(SignedDuration::from_secs(30));
    let second = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("second login");
    assert!(!first.view.show_sensitive && !second.view.show_sensitive);
    assert!(
        h.service
            .set_show_sensitive(&first.view.token_hash, true)
            .await
            .expect("set")
    );
    assert!(
        h.service
            .authenticate(&first.token)
            .await
            .expect("auth")
            .expect("live")
            .show_sensitive
    );
    assert!(
        !h.service
            .authenticate(&second.token)
            .await
            .expect("auth")
            .expect("live")
            .show_sensitive
    );
    // An unknown hash switches nothing.
    assert!(
        !h.service
            .set_show_sensitive("ffff", true)
            .await
            .expect("set")
    );
}

/// A fresh code rotates the session: the new token works, the old one does not,
/// `created_at`, `expires_at` and `show_sensitive` stay, `stepup_until` is now
/// plus five minutes and the CSRF token changed.
#[tokio::test]
async fn step_up_with_a_fresh_code_rotates_the_session() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    h.clock.advance(SignedDuration::from_secs(30));
    // The sensitivity switch survives the rotation.
    assert!(
        h.service
            .set_show_sensitive(&first.view.token_hash, true)
            .await
            .expect("set")
    );
    let rotated = h
        .service
        .step_up(&first.token, &code_now(&h.clock))
        .await
        .expect("step up");
    assert_ne!(rotated.token, first.token);
    assert_ne!(rotated.view.csrf_token, first.view.csrf_token);
    // The old token stops working at once; the new one is live.
    assert_eq!(h.service.authenticate(&first.token).await, Ok(None));
    assert!(
        h.service
            .authenticate(&rotated.token)
            .await
            .expect("auth")
            .is_some()
    );
    let stored = h
        .store
        .web_session(&hash_token(&rotated.token))
        .await
        .expect("read")
        .expect("the session row");
    let created = ts("2026-12-08T10:00:00Z"); // the fake clock's start: the login
    assert_eq!(stored.created_at, created);
    assert_eq!(
        stored.expires_at,
        created
            .checked_add(SignedDuration::from_secs(30 * 24 * 3600))
            .expect("no overflow")
    );
    assert!(stored.show_sensitive);
    assert_eq!(stored.last_seen_at, h.clock.now());
    assert_eq!(
        stored.stepup_until,
        Some(
            h.clock
                .now()
                .checked_add(SignedDuration::from_secs(5 * 60))
                .expect("no overflow")
        )
    );
}

/// The step-up stays fresh for five minutes and no longer: at exactly the
/// deadline it is no longer stepped up.
#[tokio::test]
async fn step_up_expires_after_5_minutes() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    h.clock.advance(SignedDuration::from_secs(30));
    let rotated = h
        .service
        .step_up(&first.token, &code_now(&h.clock))
        .await
        .expect("step up");
    assert!(rotated.view.stepped_up(h.clock.now()));
    h.clock.advance(SignedDuration::from_secs(5 * 60));
    assert!(!rotated.view.stepped_up(h.clock.now()));
}

/// A code already used by the login must not work again at step-up: the user
/// waits for the next 30-second code, which then works and clears the failure.
#[tokio::test]
async fn step_up_refuses_a_replayed_code() {
    let h = harness().await;
    let code = code_now(&h.clock);
    let first = h.service.login(PASSWORD, &code).await.expect("login");
    assert_eq!(
        h.service.step_up(&first.token, &code).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 1);
    h.clock.advance(SignedDuration::from_secs(30));
    h.service
        .step_up(&first.token, &code_now(&h.clock))
        .await
        .expect("the next step's code works");
    assert_eq!(failures(&h).await, 0);
}

/// Recovery codes are not step-up material, and a wrong TOTP code is refused:
/// both feed the throttle, neither burns a recovery code, the session lives.
#[tokio::test]
async fn step_up_refuses_a_recovery_code_and_a_wrong_code() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    assert_eq!(
        h.service.step_up(&first.token, &recovery_codes()[0]).await,
        Err(LoginError::Refused)
    );
    let step = step_of(h.clock.now().as_second());
    assert_eq!(
        h.service
            .step_up(&first.token, &code_at(seed().bytes(), step + 5))
            .await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 2);
    assert_eq!(h.store.recovery_codes_left().await.expect("count"), 8);
    assert!(
        h.service
            .authenticate(&first.token)
            .await
            .expect("auth")
            .is_some()
    );
}

/// Step-up failures feed the same persisted throttle: five bad step-ups lock
/// the login too, and a locked step-up records nothing.
#[tokio::test]
async fn step_up_failures_feed_the_login_throttle() {
    let h = harness().await;
    let first = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    let step = step_of(h.clock.now().as_second());
    let wrong = code_at(seed().bytes(), step + 5);
    for _ in 0..5 {
        assert_eq!(
            h.service.step_up(&first.token, &wrong).await,
            Err(LoginError::Refused)
        );
    }
    let until = h
        .store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row")
        .locked_until
        .expect("the lock engaged");
    assert_eq!(
        h.service.login(PASSWORD, &code_now(&h.clock)).await,
        Err(LoginError::Locked { until })
    );
    assert_eq!(
        h.service.step_up(&first.token, &wrong).await,
        Err(LoginError::Locked { until })
    );
    // The locked attempts record nothing: the row keeps the count the lock
    // reset to zero and the lock it engaged at the fifth failure.
    let creds = h
        .store
        .web_credentials()
        .await
        .expect("credentials")
        .expect("the credentials row");
    assert_eq!(creds.failed, 0);
    assert_eq!(creds.locked_until, Some(until));
}

/// Step-up without a live session is refused — and feeds nothing.
#[tokio::test]
async fn step_up_without_a_session_is_refused() {
    let h = harness().await;
    assert_eq!(
        h.service
            .step_up(&"ab".repeat(32), &code_now(&h.clock))
            .await,
        Err(LoginError::Refused)
    );
    let issued = h
        .service
        .login(PASSWORD, &code_now(&h.clock))
        .await
        .expect("login");
    h.service.logout(&issued.token).await.expect("logout");
    assert_eq!(
        h.service.step_up(&issued.token, &code_now(&h.clock)).await,
        Err(LoginError::Refused)
    );
    assert_eq!(failures(&h).await, 0);
}
