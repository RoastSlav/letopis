//! TOTP (RFC 6238) over HMAC-SHA1: six digits, 30-second step — the shape
//! every authenticator app expects. The RFC's other hash variants are not
//! offered. Plus the seed type. Secret bytes never reach `Debug`, logs or
//! error text.

use hmac::{Hmac, KeyInit, Mac};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::auth::base32;
use crate::auth::error::AuthError;

/// The TOTP time step in seconds (RFC 6238 §4.1: 30).
pub const STEP_SECS: i64 = 30;

/// Six digits: the modulus of the truncated HOTP value.
const MODULUS: u32 = 1_000_000;

/// HOTP (RFC 4226 §5.3): HMAC-SHA1 over the 8-byte big-endian counter,
/// dynamic truncation to 31 bits, mod 10^6. `None` only if the MAC refuses
/// the key — HMAC accepts any key length, so in practice never.
pub fn hotp(key: &[u8], counter: u64) -> Option<u32> {
    let mut mac = <Hmac<sha1::Sha1> as KeyInit>::new_from_slice(key).ok()?;
    mac.update(&counter.to_be_bytes());
    let hs = mac.finalize().into_bytes();
    let offset = usize::from(hs[19] & 0x0f);
    let truncated = (u32::from(hs[offset] & 0x7f) << 24)
        | (u32::from(hs[offset + 1]) << 16)
        | (u32::from(hs[offset + 2]) << 8)
        | u32::from(hs[offset + 3]);
    Some(truncated % MODULUS)
}

/// The code for one time step, six digits zero-padded. Negative steps and a
/// refused MAC return the empty string, which never matches a submitted code.
pub fn code_at(key: &[u8], step: i64) -> String {
    let Ok(counter) = u64::try_from(step) else {
        return String::new();
    };
    match hotp(key, counter) {
        Some(code) => format!("{code:06}"),
        None => String::new(),
    }
}

/// The time step containing `unix_secs` (floored, so times before the epoch
/// get negative steps, which never produce a code).
pub fn step_of(unix_secs: i64) -> i64 {
    unix_secs.div_euclid(STEP_SECS)
}

/// Check a submitted code against the key at `unix_secs`. The submission must
/// be exactly six ASCII digits after trimming spaces; the candidate steps are
/// step−1, step, step+1 and ALL THREE are always computed and compared in
/// constant time, so the work does not depend on which (or whether any)
/// matched. Returns the matching step — the latest when several match, which
/// cannot happen for distinct codes but must be defined.
pub fn verify(key: &[u8], submitted: &str, unix_secs: i64) -> Option<i64> {
    let trimmed = submitted.trim_matches(' ');
    if trimmed.len() != 6 || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let step = step_of(unix_secs);
    // All three candidates are computed and compared whether or not any match,
    // and the matched step is accumulated with a constant-time select
    // (`ConditionallySelectable`/`Choice`) instead of an `if`: the latest match
    // wins, a later candidate overwriting an earlier one.
    let mut matched = Choice::from(0u8);
    let mut latest: i64 = 0;
    for candidate in [step.saturating_sub(1), step, step.saturating_add(1)] {
        let code = code_at(key, candidate);
        let equal = trimmed.as_bytes().ct_eq(code.as_bytes());
        latest = i64::conditional_select(&latest, &candidate, equal);
        matched |= equal;
    }
    bool::from(matched).then_some(latest)
}

/// The otpauth URI's parts around the secret: the seed goes
/// between them, so the URI is built with the exact capacity.
const OTPAUTH_PREFIX: &str = "otpauth://totp/Letopis:owner?secret=";
const OTPAUTH_SUFFIX: &str = "&issuer=Letopis&algorithm=SHA1&digits=6&period=30";

/// The otpauth:// URI for an authenticator app, for the given base32 seed.
/// Built with the exact capacity — the two fixed parts plus the seed — so the
/// string never moves while growing.
pub fn otpauth_uri(seed_base32: &str) -> String {
    let mut uri =
        String::with_capacity(OTPAUTH_PREFIX.len() + seed_base32.len() + OTPAUTH_SUFFIX.len());
    uri.push_str(OTPAUTH_PREFIX);
    uri.push_str(seed_base32);
    uri.push_str(OTPAUTH_SUFFIX);
    uri
}

/// A TOTP seed: 20 random bytes (160 bits, RFC 6238). The bytes never
/// appear in `Debug` output, logs or error text, and they are wiped on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Seed(Vec<u8>);

impl std::fmt::Debug for Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Seed(..)")
    }
}

impl Seed {
    /// A fresh seed: 20 random bytes from the system source. The local array is
    /// wiped when this function returns.
    pub fn generate() -> Result<Self, AuthError> {
        let mut bytes = Zeroizing::new([0u8; 20]);
        getrandom::fill(&mut bytes[..]).map_err(|e| AuthError::Random(format!("{e}")))?;
        Ok(Self(bytes.to_vec()))
    }

    /// A seed from its base32 form. `BadSeed` when the text is not valid
    /// base32 or decodes to fewer than 10 bytes.
    pub fn from_base32(text: &str) -> Result<Self, AuthError> {
        let bytes = base32::decode(text).ok_or(AuthError::BadSeed)?;
        if bytes.len() < 10 {
            return Err(AuthError::BadSeed);
        }
        Ok(Self(bytes))
    }

    /// The seed as unpadded base32 — the form that goes into an otpauth URI.
    pub fn to_base32(&self) -> String {
        base32::encode(&self.0)
    }

    /// The raw seed bytes. Never log or print them.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{
        OTPAUTH_PREFIX, OTPAUTH_SUFFIX, Seed, code_at, hotp, otpauth_uri, step_of, verify,
    };

    const KEY: &[u8] = b"12345678901234567890";
    const KEY_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn hotp_matches_rfc_4226_appendix_d() {
        let expected = [
            755224, 287082, 359152, 969429, 338314, 254676, 287922, 162583, 399871, 520489,
        ];
        for (counter, want) in expected.iter().enumerate() {
            assert_eq!(hotp(KEY, counter as u64), Some(*want), "counter {counter}");
        }
    }

    #[test]
    fn totp_matches_rfc_6238_appendix_b() {
        // (unix time, our six digits = the RFC's eight, last six).
        for (unix_secs, want) in [
            (59i64, "287082"),
            (1111111109, "081804"),
            (1111111111, "050471"),
            (1234567890, "005924"),
            (2000000000, "279037"),
            (20000000000, "353130"),
        ] {
            assert_eq!(code_at(KEY, step_of(unix_secs)), want, "T={unix_secs}");
        }
    }

    #[test]
    fn verify_accepts_the_current_previous_and_next_step() {
        // T=59 sits in step 1; steps 0, 1, 2 are all candidates.
        for step in 0..=2i64 {
            let code = code_at(KEY, step);
            assert_eq!(verify(KEY, &code, 59), Some(step), "step {step}");
        }
    }

    #[test]
    fn verify_refuses_two_steps_away() {
        assert_eq!(verify(KEY, &code_at(KEY, 4), 59), None);
    }

    #[test]
    fn verify_refuses_malformed_input() {
        assert_eq!(verify(KEY, "12345", 59), None);
        assert_eq!(verify(KEY, "1234567", 59), None);
        assert_eq!(verify(KEY, "abcdef", 59), None);
        assert_eq!(verify(KEY, "", 59), None);
        // Inner spaces are not allowed; leading and trailing spaces are trimmed.
        assert_eq!(verify(KEY, " 287 082 ", 59), None);
        assert_eq!(verify(KEY, " 287082 ", 59), Some(1));
    }

    #[test]
    fn verify_returns_the_matching_step() {
        assert_eq!(verify(KEY, &code_at(KEY, 0), 59), Some(0));
        assert_eq!(verify(KEY, &code_at(KEY, 2), 59), Some(2));
    }

    #[test]
    fn verify_returns_the_latest_matching_step_when_two_candidates_collide() {
        // For the RFC key, steps 910737 and 910738 produce the same code
        // (911617); at a time inside step 910738 both candidates match and the
        // latest one must win (step 910739 produces a different code).
        assert_eq!(code_at(KEY, 910737), code_at(KEY, 910738));
        assert_eq!(code_at(KEY, 910739), "538706");
        assert_eq!(verify(KEY, "911617", 27322141), Some(910738));
    }

    #[test]
    fn negative_time_never_matches() {
        // step_of(-100) is -4; candidates -5..-3 are all negative, so no code.
        assert_eq!(verify(KEY, &code_at(KEY, 0), -100), None);
        // The extreme time must not panic (div_euclid, saturating candidates).
        assert_eq!(verify(KEY, "000000", i64::MIN), None);
    }

    #[test]
    fn seed_round_trips_and_debug_hides_it() {
        let seed = Seed::from_base32(KEY_BASE32).unwrap();
        assert_eq!(seed.to_base32(), KEY_BASE32);
        assert_eq!(seed.bytes(), KEY);
        let debug = format!("{seed:?}");
        assert!(!debug.contains("GEZDGNBV"), "debug printed seed material");
        assert!(debug.contains("Seed(..)"));
        let generated = Seed::generate().unwrap();
        let reparsed = Seed::from_base32(&generated.to_base32()).unwrap();
        assert_eq!(reparsed.bytes(), generated.bytes());
    }

    #[test]
    fn generated_seeds_differ_and_are_20_bytes() {
        let a = Seed::generate().unwrap();
        let b = Seed::generate().unwrap();
        assert_eq!(a.bytes().len(), 20);
        assert_ne!(a.bytes(), b.bytes());
    }

    #[test]
    fn otpauth_uri_has_the_secret_issuer_and_period() {
        assert_eq!(
            otpauth_uri(KEY_BASE32),
            "otpauth://totp/Letopis:owner?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Letopis&algorithm=SHA1&digits=6&period=30"
        );
    }

    #[test]
    fn otpauth_uri_reserves_the_exact_capacity() {
        // The 20-byte seed is 32 base32 characters between the two fixed parts:
        // the reservation is the capacity, nothing is moved while growing.
        let uri = otpauth_uri(KEY_BASE32);
        assert_eq!(
            uri.capacity(),
            OTPAUTH_PREFIX.len() + KEY_BASE32.len() + OTPAUTH_SUFFIX.len()
        );
        assert_eq!(uri.capacity(), 117);
    }
}
