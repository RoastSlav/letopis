//! The setup material: the secrets the hub's `letopis web` CLI hands
//! to the user once, at initialisation. Pure: no store, no clock, no HTTP.
//! Every field of the material is a secret — none of it ever prints.

use std::fmt;

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::auth::error::AuthError;
use crate::auth::password::{PasswordParams, check_new_password, hash_password};
use crate::auth::recovery::{self, RecoveryKey};
use crate::auth::totp::{Seed, otpauth_uri};

/// How many recovery codes initialisation makes.
const RECOVERY_COUNT: usize = 8;

/// Everything initialisation produces: the password hash, the TOTP seed and its
/// otpauth URI, and the recovery codes with their hashes. Every field is a
/// secret: `Debug` prints `Material(..)` only, and the secret fields are wiped
/// on drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Material {
    /// The password hash as a PHC string. Never printed; wiped on drop.
    pub password_hash: String,
    /// The TOTP seed. Never printed. Skipped by the wipe: `Seed` wipes its own
    /// bytes on drop.
    #[zeroize(skip)]
    pub seed: Seed,
    /// The seed as unpadded base32 — the form the otpauth URI carries. Never
    /// printed; wiped on drop.
    pub seed_base32: String,
    /// The otpauth URI for the authenticator app. Never printed; wiped on drop.
    pub otpauth_uri: String,
    /// The recovery codes in the clear — the only time they exist. Never
    /// printed; wiped on drop.
    pub recovery_codes: Vec<String>,
    /// The hashes the store keeps for the codes. Never printed. Skipped by the
    /// wipe: the store keeps these, and the clear codes above carry the secret.
    #[zeroize(skip)]
    pub recovery_hashes: Vec<String>,
}

impl fmt::Debug for Material {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Every field is a secret (password hash, seed, codes, hashes): only a
        // placeholder prints.
        f.write_str("Material(..)")
    }
}

/// Build the initialisation material: check the password's length rules, hash
/// it with `params`, make a fresh TOTP seed and [`RECOVERY_COUNT`] recovery
/// codes with their hashes — the hashes keyed under `key`, so a
/// leaked database cannot guess the codes offline.
///
/// # Errors
///
/// [`AuthError::WeakPassword`] when the password breaks the length rules,
/// [`AuthError::Hash`] when hashing fails or the keyed MAC refuses the key,
/// [`AuthError::Random`] when the random source fails.
pub fn new_material(
    password: &str,
    params: &PasswordParams,
    key: &RecoveryKey,
) -> Result<Material, AuthError> {
    check_new_password(password)?;
    let password_hash = hash_password(password, params)?;
    let seed = Seed::generate()?;
    let seed_base32 = seed.to_base32();
    let otpauth_uri = otpauth_uri(&seed_base32);
    let recovery_codes = recovery::generate(RECOVERY_COUNT)?;
    // The keyed hash; a MAC refusal is an error, never an empty hash that
    // would match a stored code.
    let recovery_hashes = recovery_codes
        .iter()
        .map(|code| recovery::hash_keyed(key, code))
        .collect::<Option<Vec<String>>>()
        .ok_or_else(|| {
            AuthError::Hash("cannot hash the recovery codes under the key".to_string())
        })?;
    Ok(Material {
        password_hash,
        seed,
        seed_base32,
        otpauth_uri,
        recovery_codes,
        recovery_hashes,
    })
}
