//! The API token: header, claims, signature, caching and renewal.
#![allow(clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;

use jiff::Timestamp;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use letopis_finance::{FixedClock, JwtError, JwtSigner};
use serde_json::Value;

const APP_ID: &str = "0b9c3a0e-6a4f-4d0e-9d3e-1d2f6f7a8b9c";

fn t(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("timestamp")
}

fn signer(clock: &Arc<FixedClock>) -> JwtSigner {
    JwtSigner::new(APP_ID, common::TEST_PRIVATE_KEY, clock.clone()).expect("key")
}

fn claims_of(token: &str) -> Value {
    let mut v = Validation::new(Algorithm::RS256);
    v.set_audience(&["api.enablebanking.com"]);
    v.set_issuer(&["enablebanking.com"]);
    v.validate_exp = false;
    let key = DecodingKey::from_rsa_pem(common::TEST_PUBLIC_KEY.as_bytes()).expect("public key");
    decode::<Value>(token, &key, &v).expect("verifies").claims
}

#[test]
fn header_and_claims_are_as_documented_and_the_signature_verifies() {
    let clock = Arc::new(FixedClock::new(t(1_800_000_000)));
    let token = signer(&clock).token().expect("token");
    let header = decode_header(&token).expect("header");
    assert_eq!(header.alg, Algorithm::RS256);
    assert_eq!(header.kid.as_deref(), Some(APP_ID));
    assert_eq!(header.typ.as_deref(), Some("JWT"));
    let claims = claims_of(&token);
    assert_eq!(claims["iss"], "enablebanking.com");
    assert_eq!(claims["aud"], "api.enablebanking.com");
    assert_eq!(claims["iat"], 1_800_000_000);
    assert_eq!(claims["exp"].as_i64().expect("exp") - 1_800_000_000, 3600);
}

#[test]
fn a_second_call_within_the_hour_is_cached_until_five_minutes_before_expiry() {
    let clock = Arc::new(FixedClock::new(t(1_800_000_000)));
    let s = signer(&clock);
    let first = s.token().expect("token");
    clock.set(t(1_800_000_000 + 3600 - 301));
    assert_eq!(s.token().expect("token"), first, "still cached");
    clock.set(t(1_800_000_000 + 3600 - 300));
    let second = s.token().expect("token");
    assert_ne!(second, first, "renewed at exp - 5 min");
    let claims = claims_of(&second);
    assert_eq!(claims["iat"], 1_800_000_000 + 3600 - 300);
}

#[test]
fn a_bad_key_is_credentials_invalid_without_echoing_it() {
    let clock = Arc::new(FixedClock::new(t(1_800_000_000)));
    let e = JwtSigner::new(APP_ID, "TOPSECRETTEXT", clock).expect_err("bad key");
    assert!(matches!(e, JwtError::InvalidKey));
    assert!(!format!("{e} {e:?}").contains("TOPSECRETTEXT"));
}
