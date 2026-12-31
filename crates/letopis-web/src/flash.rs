//! The one-shot flash message: a short text a redirecting page carries
//! to the page it lands on, as a `__Host-` cookie. The cookie carries text only —
//! never a token, never a typed secret value — and dies after one read: the
//! session middleware clears it on every response that did not set a new one.

use axum::http::HeaderMap;
use axum::http::header::{COOKIE, LOCATION, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::percent;
use crate::undo::UndoId;

/// The cookie's name. The `__Host-` prefix makes the browser require `Secure`,
/// no `Domain` and `Path=/` — all three are set on every cookie here.
const NAME: &str = "__Host-letopis_flash";

/// The cookie's `Max-Age`: 60 seconds, long enough for the redirect it rides.
const MAX_AGE_SECS: u32 = 60;

/// The most characters of text the cookie carries, cut before encoding.
const MAX_TEXT_CHARS: usize = 300;

/// Which kind of message a flash is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashKind {
    /// A success, shown by the page in green.
    Ok,
    /// A refusal or a failure, shown by the page in red.
    Error,
    /// Something needs attention, shown by the page in amber:
    /// the warning kinds of the inbox's presses, the same the panel wore.
    Warn,
    /// A note — something that stands, not something that happened — shown
    /// by the page without a role or a hidden word.
    Note,
}

/// One flash message: its kind, its text and the undo its cookie carries. The
/// text is plain words the page renders escaped; it never carries a token or a
/// typed secret value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    /// The kind: ok or error.
    pub kind: FlashKind,
    /// The message, cut to [`MAX_TEXT_CHARS`] characters before it was encoded.
    pub text: String,
    /// The undo the cookie carries: a typed id, `None` when the
    /// cookie carries none, its part is bad, or the kind is not `Ok`.
    pub undo: Option<UndoId>,
}

impl FlashKind {
    /// The cookie's one-letter marker for the kind.
    fn marker(self) -> char {
        match self {
            Self::Ok => 'o',
            Self::Error => 'e',
            Self::Warn => 'w',
            Self::Note => 'n',
        }
    }
}

/// The `303` redirect that carries a flash: `Location: to`, plus the
/// `__Host-letopis_flash` cookie (`<kind>.<percent-encoded text>`,
/// `Max-Age=60; Path=/; Secure; HttpOnly; SameSite=Strict`). The text is cut to
/// [`MAX_TEXT_CHARS`] characters before it is encoded.
#[must_use]
pub fn redirect(to: &str, kind: FlashKind, text: &str) -> Response {
    redirect_undo(to, kind, text, None)
}

/// [`redirect`], with the undo part: when `undo` is `Some`, the
/// cookie carries `!<undo part>` after the encoded text. `!` never occurs in
/// the percent-encoded text, so the reader's split on `!` is unambiguous.
#[must_use]
pub fn redirect_undo(to: &str, kind: FlashKind, text: &str, undo: Option<UndoId>) -> Response {
    let cut: String = text.chars().take(MAX_TEXT_CHARS).collect();
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(to) {
        headers.insert(LOCATION, value);
    }
    let part = undo.map_or_else(String::new, |undo| format!("!{}", undo.part()));
    let cookie = format!(
        "{NAME}={}.{}{part}; Max-Age={MAX_AGE_SECS}; Path=/; Secure; HttpOnly; SameSite=Strict",
        kind.marker(),
        percent::encode(&cut)
    );
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        headers.insert(SET_COOKIE, value);
    }
    response
}

/// The cookie that clears the flash: the same attributes, `Max-Age=0`, an empty
/// value.
#[must_use]
pub fn clear_cookie() -> String {
    format!("{NAME}=; Max-Age=0; Path=/; Secure; HttpOnly; SameSite=Strict")
}

/// The flash a request carries: the FIRST cookie of the exact name across every
/// `Cookie` header. A value that is not `<o|e|w|n>.<percent-encoded text>` is
/// `None`; the decoded text is lossy over invalid UTF-8. The undo part stands behind a `!` after the encoded text, may follow an `o` only,
/// and a bad part drops the part only — the message still reads.
#[must_use]
pub fn read(headers: &HeaderMap) -> Option<Flash> {
    let raw = first_cookie(headers)?;
    let (head, part) = match raw.split_once('!') {
        Some((head, part)) => (head, Some(part)),
        None => (raw, None),
    };
    let (marker, encoded) = head.split_once('.')?;
    let kind = match marker {
        "o" => FlashKind::Ok,
        "e" => FlashKind::Error,
        "w" => FlashKind::Warn,
        "n" => FlashKind::Note,
        _ => return None,
    };
    // A second `!` in the part makes it forged; the part drops, the text stays.
    let undo = match (kind, part) {
        (FlashKind::Ok, Some(part)) if !part.contains('!') => UndoId::parse(part),
        _ => None,
    };
    Some(Flash {
        kind,
        text: decode(encoded)?,
        undo,
    })
}

/// Whether the request carries the flash cookie at all, however malformed: the
/// session middleware clears it on every response that did not set a new one.
#[must_use]
pub fn present(headers: &HeaderMap) -> bool {
    first_cookie(headers).is_some()
}

/// Whether a response sets the flash cookie itself: any `Set-Cookie` value
/// starting with the cookie's name. The middleware appends the clearing cookie
/// only when this is false.
#[must_use]
pub fn response_sets(response: &Response) -> bool {
    let prefix = format!("{NAME}=");
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .any(|value| value.to_str().is_ok_and(|value| value.starts_with(&prefix)))
}

/// The value of the first cookie of the exact name across every `Cookie`
/// header, trimmed; `None` when no cookie carries it.
fn first_cookie(headers: &HeaderMap) -> Option<&str> {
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
    found
}

/// Percent-decode: `%XX` becomes its byte; a `%` not followed by two hex digits
/// makes the whole value malformed (`None`). The result is lossy over invalid
/// UTF-8.
fn decode(encoded: &str) -> Option<String> {
    let bytes = encoded.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' if at + 2 < bytes.len() => {
                out.push(hex(bytes[at + 1])? << 4 | hex(bytes[at + 2])?);
                at += 3;
            }
            b'%' => return None,
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// One hex digit as its value, upper or lower case; `None` for anything else.
fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::LOCATION;
    use letopis_core::ids::{ChangeId, RunId};
    use std::str::FromStr;

    /// A `HeaderMap` carrying one `Cookie` header.
    fn headers_with(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            COOKIE,
            HeaderValue::from_str(cookie).expect("the test cookie is valid"),
        );
        headers
    }

    /// The flash cookie's value in a redirect response: between the name and
    /// the first `;`.
    fn cookie_value(response: &Response) -> String {
        let cookie = response.headers()[SET_COOKIE]
            .to_str()
            .expect("ascii cookie");
        let rest = cookie
            .strip_prefix("__Host-letopis_flash=")
            .expect("the flash cookie");
        rest.split(';').next().expect("a value").to_string()
    }

    /// 1. The redirect is a `303` with every cookie attribute: the `__Host-`
    ///    prefix, `Max-Age=60`, `Path=/`, `Secure`, `HttpOnly`, `SameSite=Strict`,
    ///    no `Domain`; the error kind carries its own marker.
    #[test]
    fn redirect_is_a_303_with_a_scoped_cookie() {
        let response = redirect("/settings", FlashKind::Ok, "saved");
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[LOCATION], "/settings");
        assert_eq!(
            response.headers()[SET_COOKIE]
                .to_str()
                .expect("ascii cookie"),
            "__Host-letopis_flash=o.saved; Max-Age=60; Path=/; Secure; HttpOnly; SameSite=Strict"
        );
        let error = redirect("/settings", FlashKind::Error, "no");
        assert!(
            error.headers()[SET_COOKIE]
                .to_str()
                .expect("ascii cookie")
                .starts_with("__Host-letopis_flash=e."),
            "the error kind carries its marker"
        );
        let warn = redirect("/inbox", FlashKind::Warn, "careful");
        assert!(
            warn.headers()[SET_COOKIE]
                .to_str()
                .expect("ascii cookie")
                .starts_with("__Host-letopis_flash=w."),
            "the warning kind carries its marker"
        );
    }

    /// 2. `read` decodes the text; the redirect cuts it to 300 characters first.
    #[test]
    fn read_decodes_the_text_and_cuts_it_to_300() {
        let response = redirect("/settings", FlashKind::Ok, &"x".repeat(400));
        let value = cookie_value(&response);
        assert_eq!(value.matches('x').count(), 300);
        let flash = read(&headers_with(&format!("__Host-letopis_flash={value}")))
            .expect("the cookie reads back");
        assert_eq!(flash.kind, FlashKind::Ok);
        assert_eq!(flash.text, "x".repeat(300));
    }

    /// 3. A hostile text round-trips: `;`, `=`, `<`, `"`, a newline and
    ///    non-ASCII come back whole, and none of them survives raw in the cookie.
    #[test]
    fn a_hostile_text_round_trips() {
        let hostile = "a;b=c<d>\"e\nf é";
        let response = redirect("/settings", FlashKind::Error, hostile);
        let value = cookie_value(&response);
        for raw in [';', '=', '<', '>', '"', '\n'] {
            assert!(!value.contains(raw), "{value}");
        }
        let flash = read(&headers_with(&format!("__Host-letopis_flash={value}")))
            .expect("the hostile text round-trips");
        assert_eq!(flash.kind, FlashKind::Error);
        assert_eq!(flash.text, hostile);
    }

    /// 4. A value of bad shape — no dot, an unknown marker, a broken escape —
    ///    reads as `None`; a cookie of another name never matches.
    #[test]
    fn read_refuses_bad_shapes() {
        for cookie in [
            "__Host-letopis_flash=garbage",
            "__Host-letopis_flash=x.y",
            "__Host-letopis_flash=o.%zz",
            "__Host-letopis_flash=o.%2",
            "__Host-letopis_flash=",
            "__Host-letopis_session=o.saved",
        ] {
            assert!(read(&headers_with(cookie)).is_none(), "{cookie}");
        }
    }

    /// 5. The undo part round-trips: the redirect carries
    ///    `!setting:<uuid>` after the encoded text, and `read` gives it back as
    ///    the typed id beside the text. a run's undo rides the
    ///    same way, `!run:<uuid>`.
    #[test]
    fn the_undo_part_round_trips() {
        let undo =
            UndoId::Setting(ChangeId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6").unwrap());
        let response = redirect_undo("/settings", FlashKind::Ok, "saved", Some(undo.clone()));
        let value = cookie_value(&response);
        assert!(value.starts_with("o.saved!setting:"), "{value}");
        let flash = read(&headers_with(&format!("__Host-letopis_flash={value}")))
            .expect("the cookie reads back");
        assert_eq!(flash.kind, FlashKind::Ok);
        assert_eq!(flash.text, "saved");
        assert_eq!(flash.undo, Some(undo));

        let run = UndoId::Run(RunId::from_str("019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f7").unwrap());
        let response = redirect_undo("/inbox", FlashKind::Ok, "accepted", Some(run.clone()));
        let value = cookie_value(&response);
        assert!(value.starts_with("o.accepted!run:"), "{value}");
        let flash = read(&headers_with(&format!("__Host-letopis_flash={value}")))
            .expect("the cookie reads back");
        assert_eq!(flash.undo, Some(run));
    }

    /// 6. A forged undo part drops the part only, never the message: a wrong shape, a path, an extra `:x`, a second `!` and an
    ///    unknown kind all read the text with no undo; the part may follow an
    ///    `o` only, so after `e`, `w` or `n` it is dropped too.
    #[test]
    fn a_forged_undo_part_is_dropped() {
        for suffix in [
            "!setting",
            "!setting:",
            "!setting:not-a-uuid",
            "!setting:/log",
            "!setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6:x",
            "!run",
            "!run:",
            "!run:not-a-uuid",
            "!x!setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6",
        ] {
            let flash = read(&headers_with(&format!(
                "__Host-letopis_flash=o.saved{suffix}"
            )))
            .expect("the message reads");
            assert_eq!(flash.text, "saved");
            assert_eq!(flash.undo, None, "{suffix}");
        }
        for marker in ['e', 'w', 'n'] {
            let flash = read(&headers_with(&format!(
                "__Host-letopis_flash={marker}.saved!setting:019b2c6e-7b0a-7c5d-8e4f-a1b2c3d4e5f6"
            )))
            .expect("the message reads");
            assert_eq!(flash.undo, None, "after {marker} the part drops");
        }
    }

    /// 7. An old cookie without the part still reads: the kind
    ///    and the text come back, no undo.
    #[test]
    fn an_old_cookie_without_the_part_still_reads() {
        let flash = read(&headers_with("__Host-letopis_flash=o.saved")).expect("reads");
        assert_eq!(flash.kind, FlashKind::Ok);
        assert_eq!(flash.text, "saved");
        assert_eq!(flash.undo, None);
    }
}
