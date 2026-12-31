//! The Enable Banking API token: an RS256 JWT signed with the application's private key,
//! valid for an hour, cached and renewed five minutes before it expires.

use std::sync::{Arc, Mutex};

use jiff::{Span, Timestamp};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;

use crate::clock::Clock;

/// How long a token lives, in seconds.
pub const TOKEN_LIFETIME_SECS: i64 = 3600;
/// A cached token is replaced this long before it expires, in seconds.
const RENEW_BEFORE_SECS: i64 = 300;

/// Why a token could not be made. Never carries key text.
#[derive(Debug, thiserror::Error)]
pub enum JwtError {
    /// The private key is not a usable RSA PEM key.
    #[error("the private key is not a valid RSA key in PEM form")]
    InvalidKey,
    /// Signing failed.
    #[error("signing the API token failed")]
    Signing,
}

#[derive(Serialize)]
struct Claims {
    iss: &'static str,
    aud: &'static str,
    iat: i64,
    exp: i64,
}

/// Makes and caches API tokens.
pub struct JwtSigner {
    application_id: String,
    key: EncodingKey,
    clock: Arc<dyn Clock>,
    cached: Mutex<Option<(String, Timestamp)>>,
}

impl std::fmt::Debug for JwtSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtSigner")
            .field("application_id", &self.application_id)
            .finish_non_exhaustive()
    }
}

impl JwtSigner {
    /// Parses `private_key_pem`; the application id becomes the token's `kid`.
    pub fn new(
        application_id: &str,
        private_key_pem: &str,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, JwtError> {
        let key = EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
            .map_err(|_| JwtError::InvalidKey)?;
        Ok(Self {
            application_id: application_id.to_owned(),
            key,
            clock,
            cached: Mutex::new(None),
        })
    }

    /// A token valid now: the cached one, or a new one when none is cached or it expires
    /// within five minutes.
    pub fn token(&self) -> Result<String, JwtError> {
        let now = self.clock.now();
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((token, exp)) = cached.as_ref() {
            let renew_at = exp.checked_sub(Span::new().seconds(RENEW_BEFORE_SECS));
            if renew_at.is_ok_and(|at| now < at) {
                return Ok(token.clone());
            }
        }
        let iat = now.as_second();
        let claims = Claims {
            iss: "enablebanking.com",
            aud: "api.enablebanking.com",
            iat,
            exp: iat + TOKEN_LIFETIME_SECS,
        };
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(self.application_id.clone());
        let token =
            jsonwebtoken::encode(&header, &claims, &self.key).map_err(|_| JwtError::Signing)?;
        let exp = Timestamp::from_second(claims.exp).map_err(|_| JwtError::Signing)?;
        *cached = Some((token.clone(), exp));
        Ok(token)
    }
}
