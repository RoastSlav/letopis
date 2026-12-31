//! The `/__refuse/{action}` control: one action armed, and the
//! next call of that action refuses with the canned words below, once. The
//! action names are the port's own method names — the route arms whatever the
//! caller passes, and a mutator takes only its own name.

use std::sync::Mutex;

/// The canned words the armed refusal carries.
pub const TEXT: &str = "the hub refused the change";

/// The one armed action, if any.
pub struct Refuse {
    next: Mutex<Option<String>>,
}

impl Refuse {
    /// New with nothing armed.
    pub fn new() -> Refuse {
        Refuse {
            next: Mutex::new(None),
        }
    }

    /// Arm `action`: the next call of that action refuses.
    pub fn arm(&self, action: &str) {
        *self.next.lock().unwrap() = Some(action.to_string());
    }

    /// The canned refusal words when `action` is armed; takes the arm, so the
    /// refusal stands for that one call only.
    pub fn take(&self, action: &str) -> Option<String> {
        let mut next = self.next.lock().unwrap();
        if next.as_deref() == Some(action) {
            *next = None;
            return Some(TEXT.to_string());
        }
        None
    }
}
