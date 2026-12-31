//! Enable Banking's wire shapes (unknown fields ignored) and their mapping to the
//! provider-independent types.

use jiff::Timestamp;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::provider::{Application, Institution, ProviderAccount, ProviderError, SessionStatus};

#[derive(Deserialize)]
pub(super) struct WireApplication {
    #[serde(default)]
    name: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    environment: String,
    #[serde(default)]
    countries: Vec<String>,
    #[serde(default)]
    redirect_urls: Vec<String>,
}

impl From<WireApplication> for Application {
    fn from(w: WireApplication) -> Self {
        Self {
            name: w.name,
            active: w.active,
            environment: w.environment,
            countries: w.countries,
            redirect_urls: w.redirect_urls,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct WireAspsps {
    #[serde(default)]
    aspsps: Vec<WireAspsp>,
}

#[derive(Deserialize)]
struct WireAspsp {
    name: String,
    #[serde(default)]
    country: String,
    maximum_consent_validity: Option<i64>,
}

impl WireAspsps {
    pub(super) fn into_institutions(self) -> Vec<Institution> {
        self.aspsps
            .into_iter()
            .map(|a| Institution {
                name: a.name,
                country: a.country,
                max_consent_secs: a.maximum_consent_validity,
            })
            .collect()
    }
}

#[derive(Deserialize)]
pub(super) struct WireAuthStart {
    pub(super) url: String,
}

#[derive(Deserialize)]
struct WireAccess {
    valid_until: Option<Timestamp>,
}

#[derive(Deserialize)]
pub(super) struct WireSessionCreated {
    pub(super) session_id: String,
    access: Option<WireAccess>,
    #[serde(default)]
    pub(super) accounts: Vec<WireAccount>,
}

impl WireSessionCreated {
    pub(super) fn valid_until(&self) -> Option<Timestamp> {
        self.access.as_ref().and_then(|a| a.valid_until)
    }
}

#[derive(Deserialize)]
pub(super) struct WireSession {
    #[serde(default)]
    status: String,
    access: Option<WireAccess>,
    #[serde(default)]
    accounts_data: Vec<WireAccountData>,
}

#[derive(Deserialize)]
struct WireAccountData {
    uid: Option<String>,
}

impl From<WireSession> for SessionStatus {
    fn from(w: WireSession) -> Self {
        Self {
            status: w.status,
            valid_until: w.access.and_then(|a| a.valid_until),
            account_uids: w.accounts_data.into_iter().filter_map(|a| a.uid).collect(),
        }
    }
}

#[derive(Deserialize)]
struct WireAccountId {
    iban: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct WireAccount {
    uid: Option<String>,
    identification_hash: Option<String>,
    account_id: Option<WireAccountId>,
    name: Option<String>,
    currency: Option<String>,
    cash_account_type: Option<String>,
}

/// An IBAN as the provider hashes and masks it: no spaces, upper case.
fn normalise(iban: &str) -> String {
    iban.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_uppercase()
}

/// SHA-256 hex of the normalised IBAN.
pub(super) fn iban_hash(iban: &str) -> String {
    hex::encode(Sha256::digest(normalise(iban).as_bytes()))
}

/// First 4, one `•` per hidden character, last 4. Too short to hide anything: all hidden.
pub(super) fn mask_iban(iban: &str) -> String {
    let chars: Vec<char> = normalise(iban).chars().collect();
    if chars.len() <= 8 {
        return "•".repeat(chars.len());
    }
    let hidden = chars.len() - 8;
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}{}{tail}", "•".repeat(hidden))
}

impl WireAccount {
    pub(super) fn into_account(self) -> Result<ProviderAccount, ProviderError> {
        let uid = self
            .uid
            .ok_or_else(|| ProviderError::Invalid("an account came without an id".into()))?;
        let iban = self
            .account_id
            .and_then(|a| a.iban)
            .filter(|i| !i.trim().is_empty());
        Ok(ProviderAccount {
            uid,
            name: self.name,
            currency: self.currency,
            iban_masked: iban.as_deref().map(mask_iban),
            iban_hash: iban.as_deref().map(iban_hash),
            kind_raw: self.cash_account_type,
            identification_hash: self.identification_hash,
        })
    }
}
