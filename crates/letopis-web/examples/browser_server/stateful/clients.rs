//! The clients side of the stateful admin port: the API
//! clients as the list reads them. Every mutator changes the list the reads
//! return — a new client stands on the reloaded page with its token reply
//! naming that client, a revocation, a scope change and a trust change stand
//! too. The refusals follow the real port's stated rules: a taken name, an
//! unknown or revoked client.

use std::collections::BTreeSet;
use std::sync::Mutex;

use jiff::Timestamp;
use letopis_core::admin::{AdminReply, ClientView, NewClientToken};
use letopis_core::api_client::Scope;
use letopis_core::ports::AdminError;

use crate::support::FAKE_CLIENT_TOKEN;

/// The clients state: the list the page reads.
pub struct Clients {
    list: Mutex<Vec<ClientView>>,
}

impl Clients {
    /// New over the fake's canned clients.
    pub fn new(list: Vec<ClientView>) -> Clients {
        Clients {
            list: Mutex::new(list),
        }
    }

    /// Every client, as it stands after the writes.
    pub fn list(&self) -> Vec<ClientView> {
        self.list.lock().unwrap().clone()
    }

    /// Add a client: the list grows and the token reply names that client. A
    /// taken name — any existing name, revoked included — is a refusal.
    pub fn add(
        &self,
        name: &str,
        trusted: bool,
        scopes: &BTreeSet<Scope>,
        now: Timestamp,
    ) -> Result<AdminReply<NewClientToken>, AdminError> {
        let mut list = self.list.lock().unwrap();
        if list.iter().any(|client| client.name == name) {
            return Ok(AdminReply::Refused(format!(
                "a client named {name} already exists"
            )));
        }
        list.push(ClientView {
            name: name.into(),
            trusted,
            scopes: scopes.clone(),
            created_at: now,
            revoked_at: None,
            last_call: None,
        });
        Ok(AdminReply::Done(NewClientToken::new(
            name,
            FAKE_CLIENT_TOKEN,
        )))
    }

    /// Revoke the live client of this name: it leaves the live list's reach.
    /// Unknown or already revoked is a refusal, as the real port's doc words it.
    /// The last call stands: the real revoke writes the
    /// revocation only, and the list reads the latest call from the calls.
    pub fn revoke(&self, name: &str, now: Timestamp) -> Result<AdminReply<String>, AdminError> {
        let mut list = self.list.lock().unwrap();
        let Some(client) = list
            .iter_mut()
            .find(|client| client.name == name && client.revoked_at.is_none())
        else {
            return Ok(AdminReply::Refused(format!(
                "nothing revoked: no live client named {name}"
            )));
        };
        client.revoked_at = Some(now);
        Ok(AdminReply::Done(format!("revoked {name}")))
    }

    /// Add and remove scopes of the live client; the reply holds the scopes it
    /// now holds. Unknown, revoked and an empty result are refusals — and a
    /// refused call changes nothing: the real
    /// `change_scopes` computes the new set on a copy and writes only when it
    /// stands and differs.
    pub fn scopes(
        &self,
        name: &str,
        add: &[Scope],
        remove: &[Scope],
    ) -> Result<AdminReply<BTreeSet<Scope>>, AdminError> {
        let mut list = self.list.lock().unwrap();
        let Some(client) = list
            .iter_mut()
            .find(|client| client.name == name && client.revoked_at.is_none())
        else {
            return Ok(AdminReply::Refused(format!("no live client named {name}")));
        };
        let mut fresh = client.scopes.clone();
        fresh.extend(add.iter().cloned());
        fresh.retain(|scope| !remove.contains(scope));
        if fresh.is_empty() {
            return Ok(AdminReply::Refused(
                "a client needs at least one scope".into(),
            ));
        }
        if fresh != client.scopes {
            client.scopes = fresh.clone();
        }
        Ok(AdminReply::Done(fresh))
    }

    /// Set whether the live client is trusted; the answer is the real port's
    /// words: what it is now, or that it already is —
    /// and the same value writes nothing. Unknown or revoked is a refusal.
    pub fn trust(&self, name: &str, trusted: bool) -> Result<AdminReply<String>, AdminError> {
        let mut list = self.list.lock().unwrap();
        let Some(client) = list
            .iter_mut()
            .find(|client| client.name == name && client.revoked_at.is_none())
        else {
            return Ok(AdminReply::Refused(format!("no live client named {name}")));
        };
        if client.trusted == trusted {
            let qualifier = if trusted { "" } else { "not " };
            return Ok(AdminReply::Done(format!(
                "{name} is already {qualifier}trusted"
            )));
        }
        client.trusted = trusted;
        let words = if trusted { "now" } else { "no longer" };
        Ok(AdminReply::Done(format!("{name} is {words} trusted")))
    }
}
