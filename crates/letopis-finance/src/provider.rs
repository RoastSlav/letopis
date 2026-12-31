//! The provider-independent surface: what the rest of the plugin knows about a bank-data
//! provider. Enable Banking's types never leave `eb/`.

use std::time::Duration;

use async_trait::async_trait;
use jiff::Timestamp;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::Value;

/// Why a provider call failed. Never carries a response body, a token or a session id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    /// Too many calls; try again after the delay, when the provider said how long.
    #[error("rate limited by the provider")]
    RateLimited {
        /// The provider's `Retry-After`, when it sent one.
        retry_after: Option<Duration>,
    },
    /// The user's consent ran out.
    #[error("the bank consent has expired")]
    ConsentExpired,
    /// The consent was closed or revoked, or the session no longer exists.
    #[error("the bank consent was revoked or closed")]
    ConsentRevoked,
    /// The saved continuation key is no longer accepted; the walk must start again.
    #[error("the continuation key was not accepted")]
    WrongContinuation,
    /// The application's key or token is not accepted.
    #[error("the application credentials are not accepted")]
    CredentialsInvalid,
    /// The application is not active.
    #[error("the application is not active")]
    ApplicationInactive,
    /// The bank cannot be reached.
    #[error("the bank is unavailable")]
    InstitutionUnavailable,
    /// A failure that may pass; try again later.
    #[error("temporary failure: {0}")]
    Transient(String),
    /// A request the provider will not accept, or an answer that makes no sense.
    #[error("invalid exchange: {0}")]
    Invalid(String),
}

/// The user's Enable Banking application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    /// The application's name.
    pub name: String,
    /// Whether the application may call the API.
    pub active: bool,
    /// `PRODUCTION` or `SANDBOX`, as the provider says.
    pub environment: String,
    /// Countries the application may reach.
    pub countries: Vec<String>,
    /// Redirect URLs registered on the application.
    pub redirect_urls: Vec<String>,
}

/// A bank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Institution {
    /// The bank's name, as the provider knows it.
    pub name: String,
    /// Its country.
    pub country: String,
    /// The longest consent the bank allows, in seconds.
    pub max_consent_secs: Option<i64>,
}

/// A request to start the user's consent at a bank.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthRequest {
    /// The bank's name.
    pub institution: String,
    /// The bank's country.
    pub country: String,
    /// Where the bank sends the user back.
    pub redirect_url: String,
    /// An opaque value the bank returns on the redirect.
    pub state: String,
    /// When the consent should end.
    pub valid_until: Timestamp,
}

/// Where to send the user to consent.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthStart {
    /// The bank's authorisation page.
    pub url: String,
}

/// An account the consent covers. The full IBAN never leaves the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderAccount {
    /// The provider's id for the account, valid while the session is authorised.
    pub uid: String,
    /// The account's name.
    pub name: Option<String>,
    /// Its currency.
    pub currency: Option<String>,
    /// The IBAN with the middle hidden: first 4, one `•` per hidden character, last 4.
    pub iban_masked: Option<String>,
    /// SHA-256 hex of the IBAN without spaces, upper-cased.
    pub iban_hash: Option<String>,
    /// The provider's account type, as sent.
    pub kind_raw: Option<String>,
    /// The provider's id that is stable across sessions.
    pub identification_hash: Option<String>,
}

/// A new session and its accounts.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionInfo {
    /// The session id (a secret: never logged).
    pub session_id: String,
    /// When the consent ends.
    pub valid_until: Option<Timestamp>,
    /// The accounts the consent covers.
    pub accounts: Vec<ProviderAccount>,
}

/// A session's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStatus {
    /// The provider's status word, as sent (`AUTHORIZED`, `REVOKED`, ...).
    pub status: String,
    /// When the consent ends.
    pub valid_until: Option<Timestamp>,
    /// The account ids the session now holds.
    pub account_uids: Vec<String>,
}

/// One balance of an account.
#[derive(Debug, Clone, PartialEq)]
pub struct Balance {
    /// The provider's balance type, as sent.
    pub kind_raw: String,
    /// The amount, exact.
    pub amount: Decimal,
    /// Its currency.
    pub currency: String,
    /// The date the balance refers to.
    pub reference_date: Option<Date>,
    /// The entry as the provider sent it.
    pub raw: Value,
}

/// A transaction's state at the bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxStatus {
    /// Booked.
    Booked,
    /// Pending.
    Pending,
    /// Anything else.
    Other,
}

/// One transaction. IBANs in `raw` are masked.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderTransaction {
    /// The bank's reference for the entry.
    pub entry_reference: Option<String>,
    /// Booked, pending or other.
    pub status: TxStatus,
    /// The booking date.
    pub booking_date: Option<Date>,
    /// The value date.
    pub value_date: Option<Date>,
    /// The transaction date.
    pub transaction_date: Option<Date>,
    /// The amount: credits positive, debits negative.
    pub amount: Decimal,
    /// Its currency.
    pub currency: String,
    /// The other party: the creditor for debits, the debtor for credits.
    pub counterparty: Option<String>,
    /// SHA-256 hex of the other party's IBAN, by the same rule.
    pub counterparty_iban_hash: Option<String>,
    /// The remittance information, joined by a space.
    pub description: String,
    /// The entry as the provider sent it, IBANs masked.
    pub raw: Value,
}

/// What to ask for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TxQuery {
    /// First day wanted.
    pub date_from: Option<Date>,
    /// Last day wanted.
    pub date_to: Option<Date>,
    /// `default` or `longest`.
    pub strategy: Option<String>,
    /// Where the previous page stopped.
    pub continuation_key: Option<String>,
}

/// One page of transactions.
#[derive(Debug, Clone, PartialEq)]
pub struct TxPage {
    /// The transactions on this page.
    pub transactions: Vec<ProviderTransaction>,
    /// The key for the next page, when there is one.
    pub continuation_key: Option<String>,
}

/// A bank-data provider. Every call is a background call (no user present).
#[async_trait]
pub trait Provider: Send + Sync {
    /// The user's application.
    async fn application(&self) -> Result<Application, ProviderError>;
    /// The banks of a country.
    async fn aspsps(&self, country: &str) -> Result<Vec<Institution>, ProviderError>;
    /// Starts a consent.
    async fn start_auth(&self, request: AuthRequest) -> Result<AuthStart, ProviderError>;
    /// Exchanges the code from the redirect for a session.
    async fn create_session(&self, code: &str) -> Result<SessionInfo, ProviderError>;
    /// A session's state.
    async fn session(&self, id: &str) -> Result<SessionStatus, ProviderError>;
    /// Ends a session.
    async fn delete_session(&self, id: &str) -> Result<(), ProviderError>;
    /// One account's details.
    async fn account_details(&self, uid: &str) -> Result<ProviderAccount, ProviderError>;
    /// An account's balances.
    async fn balances(&self, uid: &str) -> Result<Vec<Balance>, ProviderError>;
    /// A page of an account's transactions.
    async fn transactions(&self, uid: &str, query: TxQuery) -> Result<TxPage, ProviderError>;
}

impl std::fmt::Debug for AuthRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthRequest")
            .field("institution", &self.institution)
            .field("country", &self.country)
            .field("redirect_url", &self.redirect_url)
            .field("state", &"<redacted>")
            .field("valid_until", &self.valid_until)
            .finish()
    }
}

impl std::fmt::Debug for AuthStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthStart")
            .field("url", &"<redacted>")
            .finish()
    }
}

impl std::fmt::Debug for SessionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionInfo")
            .field("session_id", &"<redacted>")
            .field("valid_until", &self.valid_until)
            .field("accounts", &self.accounts)
            .finish()
    }
}
