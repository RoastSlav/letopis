//! The web login operations: init, reset, sessions, revoke. Each
//! returns the finished text; nothing is logged and no error text is ever
//! `format!`ed from a password, seed, code or hash. The setup text is
//! the one place a seed and recovery codes appear: the CLI prints it once and
//! never logs it. The password is never part of any text.

use letopis_core::error::StoreError;
use letopis_core::ports::{Clock, SecretRepo, WebAuthRepo};
use letopis_web::auth::error::AuthError;
use letopis_web::auth::password::check_new_password;
use letopis_web::auth::setup::{Material, new_material};

use crate::error::HubError;
use crate::secret_box::MasterKey;
use crate::web_seed::SEED_SECRET;

/// The password parameters the CLI passes; re-exported here so the `letopis`
/// binary (which may not depend on `letopis-web`, R1) reaches the type through
/// the hub.
pub use letopis_web::auth::password::PasswordParams;

/// The error that says how to make a master key, as `secret_ops` words it.
const NO_KEY: &str = "no master key: run 'letopis secret init-key <path>' and add the printed [secrets] lines to the config file";
/// The error for a password under the length rule.
const WEAK_PASSWORD: &str = "the password must be at least 12 characters";
/// The fixed text when the setup cannot be completed: never a cause, never a
/// secret (shares it with the recovery-key refusal).
const SETUP_FAILED: &str = "cannot set up the web login";

/// The master key, or the error that says how to make one.
fn require_key(key: Option<&MasterKey>) -> Result<&MasterKey, HubError> {
    key.ok_or_else(|| HubError::Secret(NO_KEY.to_string()))
}

/// `letopis web init`: refuses when the login is already set up, then seals the
/// fresh seed and stores it first, the password hash and recovery codes second.
/// The password is checked before anything is sealed or written.
///
/// # Errors
///
/// [`HubError::Secret`] when already set up, when no master key is named, when
/// the password breaks the length rule, when the seed cannot be sealed, or when
/// the credentials write fails (the seed then exists alone);
/// [`HubError::Database`] on store failure.
pub async fn init(
    store: &(impl WebAuthRepo + SecretRepo),
    key: Option<&MasterKey>,
    clock: &dyn Clock,
    params: &PasswordParams,
    password: &str,
) -> Result<String, HubError> {
    if store.web_credentials().await?.is_some() {
        return Err(HubError::Secret(
            "the web login is already set up; use 'letopis web reset' to replace it".to_string(),
        ));
    }
    setup(store, key, clock, params, password, false).await
}

/// `letopis web reset`: the same as [`init`], but refuses when the login is not
/// set up. Replaces seed, password and recovery codes, resets the throttle and
/// the TOTP step, and — inside `put_web_credentials` — deletes every session.
/// The credentials go first and the sealed seed second: a failed seed write then
/// leaves the OLD seed working with the NEW password until reset is rerun (the
/// error says so), never a new seed nobody was shown.
///
/// # Errors
///
/// Like [`init`], plus [`HubError::Secret`] when nothing is set up yet.
pub async fn reset(
    store: &(impl WebAuthRepo + SecretRepo),
    key: Option<&MasterKey>,
    clock: &dyn Clock,
    params: &PasswordParams,
    password: &str,
) -> Result<String, HubError> {
    if store.web_credentials().await?.is_none() {
        return Err(HubError::Secret(
            "the web login is not set up; run 'letopis web init'".to_string(),
        ));
    }
    setup(store, key, clock, params, password, true).await
}

/// The shared body of init and reset: check, seal, store both, then the setup
/// text (`ended_sessions` adds the reset's closing line). Reset stores the
/// credentials FIRST and the sealed seed SECOND — a failed seed write leaves the
/// old seed working with the new password; init keeps its order (seed first),
/// there is no old seed to fall back to.
async fn setup(
    store: &(impl WebAuthRepo + SecretRepo),
    key: Option<&MasterKey>,
    clock: &dyn Clock,
    params: &PasswordParams,
    password: &str,
    ended_sessions: bool,
) -> Result<String, HubError> {
    let key = require_key(key)?;
    if check_new_password(password).is_err() {
        return Err(HubError::Secret(WEAK_PASSWORD.to_string()));
    }
    // The recovery codes are hashed under the key derived from the master key; the web crate never sees the master key itself. A key that
    // cannot be derived answers the fixed text and stores nothing — never a
    // zeroed key `init` would hash the codes under too.
    let Some(recovery_key) = key.recovery_key() else {
        return Err(HubError::Secret(SETUP_FAILED.to_string()));
    };
    let material = new_material(password, params, &recovery_key).map_err(|err| match err {
        AuthError::WeakPassword => HubError::Secret(WEAK_PASSWORD.to_string()),
        // Hash and random failures say nothing useful here; the text is fixed.
        _ => HubError::Secret(SETUP_FAILED.to_string()),
    })?;
    let now = clock.now();
    let sealed = key.seal(SEED_SECRET, &material.seed_base32, now)?;
    if ended_sessions {
        store
            .put_web_credentials(&material.password_hash, &material.recovery_hashes, now)
            .await
            .map_err(half_set_up)?;
        store.put_secret(&sealed).await.map_err(half_set_up)?;
    } else {
        store.put_secret(&sealed).await?;
        store
            .put_web_credentials(&material.password_hash, &material.recovery_hashes, now)
            .await
            .map_err(half_set_up)?;
    }
    Ok(setup_text(&material, ended_sessions))
}

/// The fixed text for a half-written setup: run reset to replace it. The store
/// error is dropped — never a secret byte, never a store message.
fn half_set_up(_err: StoreError) -> HubError {
    HubError::Secret(
        "the web login is half set up; run 'letopis web reset' to replace it".to_string(),
    )
}

/// The one-time setup block: the seed and the otpauth URI, then the recovery
/// codes. The only text that carries a seed or a code, printed once by the CLI.
fn setup_text(material: &Material, ended_sessions: bool) -> String {
    let mut text = String::new();
    text.push_str("web login set up\n");
    text.push_str("authenticator key (type it into your app, or open the link):\n");
    text.push_str(&format!(
        "  {}\n  {}\n",
        material.seed_base32, material.otpauth_uri
    ));
    text.push_str(
        "recovery codes (each works once; keep them somewhere safe, they are not shown again):\n",
    );
    for code in &material.recovery_codes {
        text.push_str(&format!("  {code}\n"));
    }
    if ended_sessions {
        text.push_str("All web sessions were ended.\n");
    }
    text
}

/// `letopis web sessions`: one line per session, newest first — the first 8
/// characters of the token hash, created, last seen and expires in UTC, and
/// "stepped up" while the step-up is still fresh — then how many recovery codes
/// are left. Never the full hash.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn sessions(store: &impl WebAuthRepo, clock: &dyn Clock) -> Result<String, HubError> {
    let now = clock.now();
    let all = store.list_web_sessions().await?;
    let mut text = String::new();
    if all.is_empty() {
        text.push_str("no web sessions\n");
    }
    for session in &all {
        let mut line = format!(
            "{}  created {}  last seen {}  expires {}",
            session
                .token_hash
                .get(..8)
                .unwrap_or(session.token_hash.as_str()),
            session.created_at.strftime("%Y-%m-%d %H:%M:%SZ"),
            session.last_seen_at.strftime("%Y-%m-%d %H:%M:%SZ"),
            session.expires_at.strftime("%Y-%m-%d %H:%M:%SZ"),
        );
        if session.stepup_until.is_some_and(|until| until > now) {
            line.push_str("  stepped up");
        }
        text.push_str(&line);
        text.push('\n');
    }
    let left = store.recovery_codes_left().await?;
    text.push_str(&format!("recovery codes left: {left}\n"));
    Ok(text)
}

/// The plural of the session count in a finished text.
fn sessions_word(count: u64) -> &'static str {
    if count == 1 {
        "web session"
    } else {
        "web sessions"
    }
}

/// `letopis web revoke <prefix>`: deletes the sessions whose token hash starts
/// with `prefix`, and says how many ended. Zero matches is an error.
///
/// # Errors
///
/// [`HubError::Secret`] for a prefix that is not at least 6 lowercase hex
/// characters, or when no session matches; [`HubError::Database`] on store
/// failure.
pub async fn revoke(store: &impl WebAuthRepo, prefix: &str) -> Result<String, HubError> {
    let valid = prefix.len() >= 6
        && prefix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !valid {
        return Err(HubError::Secret(
            "give at least 6 hex characters of the session id".to_string(),
        ));
    }
    let count = store.delete_web_sessions_with_prefix(prefix).await?;
    if count == 0 {
        return Err(HubError::Secret(
            "no web session starts with that".to_string(),
        ));
    }
    Ok(format!("ended {count} {}\n", sessions_word(count)))
}

/// `letopis web revoke --all`: deletes every session and says how many ended.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn revoke_all(store: &impl WebAuthRepo) -> Result<String, HubError> {
    let count = store.delete_all_web_sessions().await?;
    Ok(format!("ended {count} {}\n", sessions_word(count)))
}
