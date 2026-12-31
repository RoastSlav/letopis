//! Sealing and opening stored secrets with the master key: XChaCha20-Poly1305,
//! a random 24-byte nonce per seal, the secret's name as associated data so a ciphertext
//! cannot be moved to another name.

use std::fmt;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use letopis_config::Secret;
use letopis_core::settings::SealedSecret;
use letopis_web::auth::recovery::RecoveryKey;
use secrecy::SecretString;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::HubError;

const KEY_HEX_CHARS: usize = 64;
const NONCE_BYTES: usize = 24;
/// The label the recovery key is derived under: a fixed string, so
/// the key is bound to this purpose and nothing else.
const RECOVERY_KEY_LABEL: &[u8] = b"letopis web recovery codes v1";

/// The 32-byte key that seals the stored secrets. `Debug` prints `MasterKey(***)`,
/// and the bytes are wiped on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey([u8; 32]);

impl MasterKey {
    /// Reads the key from the configured secret: the text, trimmed, must be exactly 64 hex
    /// characters. An error never echoes the text. The decoded bytes live in a `Zeroizing`
    /// array, wiped when this function returns.
    ///
    /// # Errors
    ///
    /// [`HubError::Secret`] when the text is not 64 hex characters.
    pub fn from_secret(secret: &Secret) -> Result<Self, HubError> {
        let text = secret.expose().trim();
        let bad = || {
            HubError::Secret(format!(
                "[secrets] master_key must be exactly {KEY_HEX_CHARS} hex characters (32 bytes)"
            ))
        };
        if text.len() != KEY_HEX_CHARS {
            return Err(bad());
        }
        let mut key = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(text, &mut key[..]).map_err(|_| bad())?;
        Ok(Self(*key))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(Key::from_slice(&self.0))
    }

    /// The keyed recovery-code hash's key: HMAC-SHA256 over the master key
    /// under the fixed label. The web crate never sees the master key
    /// — only this derived key reaches it.
    ///
    /// HMAC accepts keys of any length, so the constructor cannot refuse the
    /// 32-byte key; a refusal (unreachable in practice) is `None`, never a
    /// zeroed key: `init` and `reset` would hash the codes under it too, and
    /// everyone could compute it. The tag copy and the MAC's output bytes are
    /// wiped before returning.
    pub fn recovery_key(&self) -> Option<RecoveryKey> {
        let mut mac = <Hmac<sha2::Sha256> as hmac::KeyInit>::new_from_slice(&self.0).ok()?;
        mac.update(RECOVERY_KEY_LABEL);
        let mut bytes = mac.finalize().into_bytes();
        let mut tag = Zeroizing::new([0u8; 32]);
        tag.copy_from_slice(&bytes);
        for byte in bytes.iter_mut() {
            byte.zeroize();
        }
        Some(RecoveryKey::new(*tag))
    }

    /// Encrypts `plaintext` as the secret `name`, stamped `at` for both dates.
    ///
    /// # Errors
    ///
    /// [`HubError::Secret`] when no random bytes are available or the name is invalid.
    pub fn seal(
        &self,
        name: &str,
        plaintext: &str,
        at: Timestamp,
    ) -> Result<SealedSecret, HubError> {
        SealedSecret::valid_name(name).map_err(|err| HubError::Secret(err.to_string()))?;
        let mut nonce = [0u8; NONCE_BYTES];
        getrandom::fill(&mut nonce)
            .map_err(|err| HubError::Secret(format!("no random bytes for a nonce: {err}")))?;
        let ciphertext = self
            .cipher()
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: name.as_bytes(),
                },
            )
            .map_err(|_| HubError::Secret(format!("cannot seal secret {name}")))?;
        Ok(SealedSecret {
            name: name.to_string(),
            nonce: nonce.to_vec(),
            ciphertext,
            created_at: at,
            updated_at: at,
        })
    }

    /// Decrypts a stored secret. The plaintext lives in a `Zeroizing` buffer and is
    /// wiped when this function returns; the returned `SecretString` is built from an
    /// exact-size copy, so no reallocation ever leaves a second plaintext behind.
    ///
    /// # Errors
    ///
    /// [`HubError::Secret`] naming the secret when the key is wrong, the bytes were changed or
    /// the name does not match; never the bytes.
    pub fn open(&self, sealed: &SealedSecret) -> Result<SecretString, HubError> {
        let name = &sealed.name;
        let fail = || {
            HubError::Secret(format!(
                "cannot open secret {name}: wrong master key or damaged value"
            ))
        };
        if sealed.nonce.len() != NONCE_BYTES {
            return Err(fail());
        }
        let plain = Zeroizing::new(
            self.cipher()
                .decrypt(
                    XNonce::from_slice(&sealed.nonce),
                    Payload {
                        msg: &sealed.ciphertext,
                        aad: name.as_bytes(),
                    },
                )
                .map_err(|_| fail())?,
        );
        let text = std::str::from_utf8(&plain).map_err(|_| fail())?;
        Ok(SecretString::new(Box::from(text)))
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(***)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letopis_web::auth::recovery::hash_keyed;
    use secrecy::ExposeSecret;
    use zeroize::ZeroizeOnDrop;

    /// The wipe assertion: the type derives `ZeroizeOnDrop`, so its bytes are
    /// wiped when it drops (the derive is the wipe, not a hand-written marker beside it).
    fn zeroizes<T: ZeroizeOnDrop>() {}

    fn key(byte: char) -> MasterKey {
        MasterKey::from_secret(&Secret::new(byte.to_string().repeat(64))).unwrap()
    }

    #[test]
    fn master_key_is_wiped_on_drop() {
        zeroizes::<MasterKey>();
    }

    /// The derivation is pinned to a literal computed outside the code: `key('a')` is 64 hex `a` characters — 32 bytes of
    /// `0xaa` — and the literal is `hmac.new(hmac.new(bytes([0xaa])*32,
    /// b"letopis web recovery codes v1", sha256).digest(), b"ab12cd34ef560789",
    /// sha256).hexdigest()` (python3): a constant, the raw master key or
    /// another label would not match it.
    #[test]
    fn recovery_key_is_the_labelled_master_key_hmac() {
        const LITERAL: &str = "87cf810efe34a45808506f77993c3dbd0426b5e6b004351934b9448adb34dfe4";
        let code = "ab12-cd34-ef56-0789";
        let derived = key('a').recovery_key().expect("a real key derives");
        assert_eq!(hash_keyed(&derived, code).as_deref(), Some(LITERAL));
        // Another master key gives another value.
        let other = key('b').recovery_key().expect("a real key derives");
        assert_ne!(hash_keyed(&other, code).as_deref(), Some(LITERAL));
    }

    fn at() -> Timestamp {
        "2026-12-19T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn seal_then_open_returns_the_plaintext() {
        let sealed = key('a').seal("discord_token", "hunter2", at()).unwrap();
        assert_ne!(sealed.ciphertext, b"hunter2");
        let opened = key('a').open(&sealed).unwrap();
        assert_eq!(opened.expose_secret(), "hunter2");
    }

    #[test]
    fn another_key_cannot_open() {
        let sealed = key('a').seal("discord_token", "hunter2", at()).unwrap();
        let err = key('b').open(&sealed).unwrap_err().to_string();
        assert!(err.contains("discord_token"), "{err}");
        assert!(!err.contains("hunter2"));
    }

    #[test]
    fn a_renamed_secret_cannot_open() {
        let mut sealed = key('a').seal("discord_token", "hunter2", at()).unwrap();
        sealed.name = "other_token".to_string();
        assert!(key('a').open(&sealed).is_err());
    }

    #[test]
    fn a_flipped_ciphertext_byte_fails_to_open() {
        let mut sealed = key('a').seal("discord_token", "hunter2", at()).unwrap();
        sealed.ciphertext[0] ^= 1;
        assert!(key('a').open(&sealed).is_err());
    }

    #[test]
    fn a_wrong_length_nonce_fails_to_open() {
        let mut sealed = key('a').seal("discord_token", "hunter2", at()).unwrap();
        sealed.nonce.pop();
        assert!(key('a').open(&sealed).is_err());
        sealed.nonce.extend([0, 0]);
        assert!(key('a').open(&sealed).is_err());
    }

    #[test]
    fn two_seals_use_different_nonces() {
        let first = key('a').seal("x", "same", at()).unwrap();
        let second = key('a').seal("x", "same", at()).unwrap();
        assert_ne!(first.nonce, second.nonce);
        assert_ne!(first.ciphertext, second.ciphertext);
    }

    #[test]
    fn a_bad_key_is_refused_without_echoing_it() {
        let short = "ab".repeat(31) + "a";
        let not_hex = "zz".repeat(32);
        for text in [short, not_hex] {
            let err = MasterKey::from_secret(&Secret::new(text.clone()))
                .unwrap_err()
                .to_string();
            assert!(!err.contains(&text), "{err}");
        }
    }

    #[test]
    fn a_key_with_surrounding_whitespace_is_trimmed() {
        let text = format!("{}\n", "ab".repeat(32));
        assert!(MasterKey::from_secret(&Secret::new(text)).is_ok());
    }

    #[test]
    fn debug_hides_the_key() {
        assert_eq!(format!("{:?}", key('a')), "MasterKey(***)");
    }
}
