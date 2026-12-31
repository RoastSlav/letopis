//! Turning failed exchanges into [`ProviderError`]s. Nothing here keeps a response body, a
//! URL (they carry session and account ids) or the bearer token: a provider's error code is
//! kept only when it is a short identifier.

use std::time::Duration;

use serde_json::Value;

use crate::provider::ProviderError;

/// A transport failure (no response): the kind only, never the error text or URL.
pub(super) fn transport(e: reqwest::Error) -> ProviderError {
    let e = e.without_url();
    let what = if e.is_timeout() {
        "the request timed out"
    } else if e.is_connect() {
        "the connection failed"
    } else {
        "the request failed"
    };
    ProviderError::Transient(what.to_owned())
}

/// A code worth keeping: a short identifier of letters, digits and underscores.
fn identifier(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    (!s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then(|| s.to_owned())
}

/// The provider's error code: the body's `error`, else its `code`.
fn code_of(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    ["error", "code"]
        .iter()
        .find_map(|key| value.get(key).and_then(identifier))
}

/// The longest wait honoured, in seconds.
const MAX_RETRY_AFTER_SECS: u64 = 3600;

fn retry_after(header: Option<&str>) -> Option<Duration> {
    let secs = header?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)))
}

/// A non-success answer: status, the `Retry-After` header and the body.
pub(super) fn from_response(
    status: u16,
    retry_after_header: Option<&str>,
    body: &[u8],
) -> ProviderError {
    let code = code_of(body);
    let rate_limited = || ProviderError::RateLimited {
        retry_after: retry_after(retry_after_header),
    };
    match code.as_deref() {
        Some("ASPSP_RATE_LIMIT_EXCEEDED") => return rate_limited(),
        Some("WRONG_CONTINUATION_KEY") => return ProviderError::WrongContinuation,
        Some("EXPIRED_SESSION") => return ProviderError::ConsentExpired,
        Some("CLOSED_SESSION" | "REVOKED_SESSION" | "SESSION_DOES_NOT_EXIST") => {
            return ProviderError::ConsentRevoked;
        }
        Some(c @ ("ASPSP_TIMEOUT" | "ASPSP_ERROR")) => {
            return ProviderError::Transient(format!("the bank failed: {c}"));
        }
        _ => {}
    }
    match status {
        429 => rate_limited(),
        401 => ProviderError::CredentialsInvalid,
        403 => ProviderError::ApplicationInactive,
        408 | 500.. => ProviderError::Transient(format!("the provider answered {status}")),
        _ => ProviderError::Invalid(match code {
            Some(c) => format!("the provider answered {status}: {c}"),
            None => format!("the provider answered {status}"),
        }),
    }
}
