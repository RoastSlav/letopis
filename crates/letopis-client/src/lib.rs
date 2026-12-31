//! The client helpers the two desktop programs (`letopis-collect`, `letopis-desk`)
//! share: the token reference (`file:`/`env:`) and its parsing, `~` expansion, reading
//! the token at upload time, and adding the CA cert to a `reqwest::ClientBuilder`. The
//! request timeout, the redirect policy and the proxy setting stay in each program:
//! they differ. No function here prints a token value: `Debug` on [`TokenRef`] shows
//! the kind only, and the fault enums ([`TokenFault`], [`CaCertFault`]) carry paths and
//! causes only — each program maps them to its own error type and error text.

use std::fmt;
use std::path::{Path, PathBuf};

/// Where the upload token comes from, as written in the config.
#[derive(Clone, PartialEq, Eq)]
pub enum TokenRef {
    /// The token is the trimmed contents of this file.
    File(PathBuf),
    /// The token is this environment variable's value.
    Env(String),
}

impl fmt::Debug for TokenRef {
    /// Prints the reference kind only — never the file path or the variable name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(_) => f.write_str("file"),
            Self::Env(_) => f.write_str("env"),
        }
    }
}

/// Parses a `file:`/`env:` token reference; anything else — including a literal token —
/// is `None`, without echoing the value. A `file:` path expands `~` against `home`;
/// callers turn the `None` into their own "bad token" error.
pub fn parse_token_ref(raw: &str, home: &Path) -> Option<TokenRef> {
    if let Some(rest) = raw.strip_prefix("file:") {
        if rest.trim().is_empty() {
            return None;
        }
        Some(TokenRef::File(expand_tilde(rest, home)))
    } else if let Some(rest) = raw.strip_prefix("env:") {
        let valid = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if valid {
            Some(TokenRef::Env(rest.to_string()))
        } else {
            None
        }
    } else {
        None
    }
}

/// Expands a leading `~` to `home`; any other path passes through unchanged.
pub fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
    if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(raw)
    }
}

/// Why the token could not be read at upload time. The token value never appears: a
/// variant carries a path, a variable name or which reference was empty, never the
/// value. Each program maps a fault to its own upload error.
#[derive(Debug)]
pub enum TokenFault {
    /// The token file could not be read.
    File {
        /// The token file's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The token's environment variable is not set.
    Env(String),
    /// The token reference resolved to an empty value: `file` or `env`.
    Empty(&'static str),
}

/// Reads the token reference at upload time: the trimmed file contents or environment
/// value. The value never reaches an error text.
pub fn load_token(token: &TokenRef) -> Result<String, TokenFault> {
    match token {
        TokenRef::File(path) => {
            let text = std::fs::read_to_string(path).map_err(|source| TokenFault::File {
                path: path.clone(),
                source,
            })?;
            let token = text.trim();
            if token.is_empty() {
                return Err(TokenFault::Empty("file"));
            }
            Ok(token.to_string())
        }
        TokenRef::Env(name) => {
            let text = std::env::var(name).map_err(|_| TokenFault::Env(name.clone()))?;
            let token = text.trim();
            if token.is_empty() {
                return Err(TokenFault::Empty("env"));
            }
            Ok(token.to_string())
        }
    }
}

/// Why a CA cert could not be added to the client. Each program maps a fault to its
/// own upload error; the cert content never appears.
#[derive(Debug)]
pub enum CaCertFault {
    /// The cert file could not be read.
    Read {
        /// The cert's path.
        path: PathBuf,
        /// The underlying I/O error.
        source: std::io::Error,
    },
    /// The cert is not a PEM certificate.
    Parse {
        /// The cert's path.
        path: PathBuf,
        /// The parse error.
        source: reqwest::Error,
    },
}

/// Adds the CA cert at `ca_cert` to the builder's roots when one is given: any PEM,
/// including the proxy's self-signed leaf. The timeout, the redirect policy and the
/// proxy setting are the caller's — they differ between the programs.
pub fn add_ca_cert(
    builder: reqwest::ClientBuilder,
    ca_cert: Option<&Path>,
) -> Result<reqwest::ClientBuilder, CaCertFault> {
    let Some(path) = ca_cert else {
        return Ok(builder);
    };
    let pem = std::fs::read(path).map_err(|source| CaCertFault::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let cert = reqwest::Certificate::from_pem(&pem).map_err(|source| CaCertFault::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(builder.add_root_certificate(cert))
}
