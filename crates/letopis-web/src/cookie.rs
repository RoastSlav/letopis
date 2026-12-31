//! The session cookie: the `__Host-` prefixed session cookie and a
//! hand-written reader for it. No cookie crate — the cookie has one fixed shape
//! the browser sets and the server reads back.

use axum::http::HeaderMap;
use axum::http::header::COOKIE;

/// The cookie name. The `__Host-` prefix makes the browser require `Secure`,
/// no `Domain` and `Path=/` — all three are set on every cookie here.
const NAME: &str = "__Host-letopis_session";

/// The cookie's `Max-Age`: 30 days, the absolute session lifetime.
const MAX_AGE_SECS: u32 = 2_592_000;

/// The longest cookie value read: 128 bytes, the same shape rule
/// [`crate::auth::sessions`] applies to a token before it reaches the store.
const MAX_VALUE_LEN: usize = 128;

/// The cookie for a fresh session: the token, then the `__Host-` rules.
pub fn session_cookie(token: &str) -> String {
    format!("{NAME}={token}; Max-Age={MAX_AGE_SECS}; Path=/; Secure; HttpOnly; SameSite=Strict")
}

/// The cookie that clears the session: the same attributes, `Max-Age=0`, an
/// empty value.
pub fn clear_cookie() -> String {
    format!("{NAME}=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict")
}

/// The session token in the request's cookies: the FIRST cookie of the exact
/// name across every `Cookie` header wins; a value over [`MAX_VALUE_LEN`] bytes
/// or with a non-hex character is `None` (the token is 64 lowercase hex).
pub fn read_token(headers: &HeaderMap) -> Option<String> {
    let mut found: Option<&str> = None;
    'headers: for value in headers.get_all(COOKIE) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for pair in value.split(';') {
            let pair = pair.trim();
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            if name.trim() == NAME {
                found = Some(value.trim());
                break 'headers;
            }
        }
    }
    let value = found?;
    if value.len() > MAX_VALUE_LEN || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_string())
}
