//! The HTTP client: one `reqwest::Client`, a bearer JWT on every call, no PSU headers (every
//! call is a background call). Errors never carry URLs, bodies or the token.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use super::errors;
use super::tx::{WireBalances, WireTransactions, balance, transaction};
use super::types::{
    WireAccount, WireApplication, WireAspsps, WireAuthStart, WireSession, WireSessionCreated,
};
use crate::jwt::{JwtError, JwtSigner};
use crate::provider::{
    Application, AuthRequest, AuthStart, Balance, Institution, Provider, ProviderAccount,
    ProviderError, SessionInfo, SessionStatus, TxPage, TxQuery,
};

const TIMEOUT: Duration = Duration::from_secs(30);

/// The Enable Banking API.
pub struct EnableBankingClient {
    http: reqwest::Client,
    base: Url,
    signer: Arc<JwtSigner>,
}

impl std::fmt::Debug for EnableBankingClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnableBankingClient")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl EnableBankingClient {
    /// A client for the API at `base`. A rustls crypto provider must be installed.
    pub fn new(base: Url, signer: Arc<JwtSigner>) -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(errors::transport)?;
        Ok(Self { http, base, signer })
    }

    fn url(&self, segments: &[&str]) -> Result<Url, ProviderError> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|()| ProviderError::Invalid("the API base cannot hold a path".into()))?
            .pop_if_empty()
            .extend(segments);
        Ok(url)
    }

    /// Sends one request and returns the body of a success.
    async fn call(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Vec<u8>, ProviderError> {
        let token = self.signer.token().map_err(|e| match e {
            JwtError::InvalidKey => ProviderError::CredentialsInvalid,
            JwtError::Signing => ProviderError::Invalid("signing the API token failed".into()),
        })?;
        let mut url = self.url(segments)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self.http.request(method, url).bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(errors::transport)?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = response.bytes().await.map_err(errors::transport)?;
        if status.is_success() {
            Ok(bytes.to_vec())
        } else {
            Err(errors::from_response(
                status.as_u16(),
                retry_after.as_deref(),
                &bytes,
            ))
        }
    }

    async fn get<T: DeserializeOwned>(
        &self,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<T, ProviderError> {
        parse(&self.call(Method::GET, segments, query, None).await?)
    }
}

/// Decodes a success body. The error says nothing about the body: serde's text can echo values.
fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ProviderError> {
    serde_json::from_slice(bytes)
        .map_err(|_| ProviderError::Invalid("the answer did not have the expected shape".into()))
}

#[async_trait]
impl Provider for EnableBankingClient {
    async fn application(&self) -> Result<Application, ProviderError> {
        Ok(self
            .get::<WireApplication>(&["application"], &[])
            .await?
            .into())
    }

    async fn aspsps(&self, country: &str) -> Result<Vec<Institution>, ProviderError> {
        let wire: WireAspsps = self
            .get(&["aspsps"], &[("country", country.to_owned())])
            .await?;
        Ok(wire.into_institutions())
    }

    async fn start_auth(&self, request: AuthRequest) -> Result<AuthStart, ProviderError> {
        let body = json!({
            "access": {"valid_until": request.valid_until.to_string()},
            "aspsp": {"name": request.institution, "country": request.country},
            "state": request.state,
            "redirect_url": request.redirect_url,
            "psu_type": "personal",
        });
        let bytes = self.call(Method::POST, &["auth"], &[], Some(body)).await?;
        let wire: WireAuthStart = parse(&bytes)?;
        Ok(AuthStart { url: wire.url })
    }

    async fn create_session(&self, code: &str) -> Result<SessionInfo, ProviderError> {
        let bytes = self
            .call(
                Method::POST,
                &["sessions"],
                &[],
                Some(json!({"code": code})),
            )
            .await?;
        let wire: WireSessionCreated = parse(&bytes)?;
        let valid_until = wire.valid_until();
        let accounts = wire
            .accounts
            .into_iter()
            .map(WireAccount::into_account)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(SessionInfo {
            session_id: wire.session_id,
            valid_until,
            accounts,
        })
    }

    async fn session(&self, id: &str) -> Result<SessionStatus, ProviderError> {
        Ok(self
            .get::<WireSession>(&["sessions", id], &[])
            .await?
            .into())
    }

    async fn delete_session(&self, id: &str) -> Result<(), ProviderError> {
        self.call(Method::DELETE, &["sessions", id], &[], None)
            .await
            .map(|_| ())
    }

    async fn account_details(&self, uid: &str) -> Result<ProviderAccount, ProviderError> {
        self.get::<WireAccount>(&["accounts", uid, "details"], &[])
            .await?
            .into_account()
    }

    async fn balances(&self, uid: &str) -> Result<Vec<Balance>, ProviderError> {
        let wire: WireBalances = self.get(&["accounts", uid, "balances"], &[]).await?;
        wire.balances.into_iter().map(balance).collect()
    }

    async fn transactions(&self, uid: &str, query: TxQuery) -> Result<TxPage, ProviderError> {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(d) = query.date_from {
            params.push(("date_from", d.to_string()));
        }
        if let Some(d) = query.date_to {
            params.push(("date_to", d.to_string()));
        }
        if let Some(s) = query.strategy {
            params.push(("strategy", s));
        }
        if let Some(k) = query.continuation_key {
            params.push(("continuation_key", k));
        }
        let wire: WireTransactions = self
            .get(&["accounts", uid, "transactions"], &params)
            .await?;
        let continuation_key = wire.continuation_key.filter(|k| !k.is_empty());
        let transactions = wire
            .transactions
            .into_iter()
            .map(transaction)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TxPage {
            transactions,
            continuation_key,
        })
    }
}
