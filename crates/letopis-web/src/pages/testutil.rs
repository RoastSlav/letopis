//! Test-only helpers shared by the pages' tests: the bare session view the
//! sensitivity and standing rules tests build over. One copy for the pages, so the
//! shape stays in one place. Test-only by design: the module compiles under
//! `cfg(test)` only.

use crate::auth::session::SessionView;
use crate::session_mw::Current;
use jiff::Timestamp;

/// A bare session view with the flag set — the pages' [`Current`] shape.
pub fn current(show_sensitive: bool) -> Current {
    Current {
        view: SessionView {
            token_hash: "hash".to_string(),
            csrf_token: "csrf".to_string(),
            show_sensitive,
            stepup_until: None,
            expires_at: Timestamp::UNIX_EPOCH,
        },
        token: String::new(),
        flash: None,
        waiting: None,
        pending: None,
    }
}
