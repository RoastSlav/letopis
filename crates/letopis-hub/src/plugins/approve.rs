//! Approval by binary hash: the user approves what is on disk now; a plugin whose program
//! changed afterwards is no longer approved. The user's commands live here too:
//! `approve` (the command line), `preview` and `approve_web` (the review page),
//! and `approve_shown` — the one place a digest is stored. They are re-exported
//! from [`admin`](super::admin) so the command line and the web keep one path.

use std::fmt::Write as _;
use std::path::Path;

use jiff::Timestamp;
use letopis_core::admin::{PluginJobView, PluginPreview};
use letopis_core::error::StoreError;
use letopis_core::ports::{PluginApproval, PluginApprovalRepo};
use sha2::{Digest, Sha256};

use super::admin::{is_enabled, or_none, plugins_dir};
use super::discover::{Found, find_plugin};
use crate::error::HubError;
use crate::settings_ops::SettingsCtx;

/// Why an approval could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum ApproveError {
    /// The plugin is not a usable plugin under the directory.
    #[error("plugin `{name}`: {reason}")]
    NotUsable {
        /// The plugin's name.
        name: String,
        /// Why not.
        reason: String,
    },
    /// The program could not be read.
    #[error("cannot read the program of `{name}`: {kind}")]
    Unreadable {
        /// The plugin's name.
        name: String,
        /// The kind of I/O error.
        kind: std::io::ErrorKind,
    },
    /// The approval could not be stored.
    #[error("store: {0}")]
    Store(#[from] StoreError),
}

/// The digest an approval stores: SHA-256 of `"letopis-plugin-approval-v1\0"`, the length of
/// the manifest bytes as a big-endian `u64`, the raw `plugin.toml` bytes and the program's
/// bytes, as lowercase hex. A changed manifest (secrets, `sensitive`, arguments) therefore
/// needs a new approval. Files an interpreter loads are not covered.
///
/// # Errors
///
/// The I/O error from reading the program.
pub async fn approval_digest(found: &Found) -> std::io::Result<String> {
    let program = tokio::fs::read(&found.program).await?;
    let mut hasher = Sha256::new();
    hasher.update(b"letopis-plugin-approval-v1\0");
    hasher.update((found.manifest_bytes.len() as u64).to_be_bytes());
    hasher.update(&found.manifest_bytes);
    hasher.update(&program);
    Ok(hex::encode(hasher.finalize()))
}

/// Approves the plugin `name` under `root`: digests its manifest and program ([`approval_digest`]) and stores the digest with the
/// time `at`, replacing an earlier approval. Returns the digest.
///
/// # Errors
///
/// [`ApproveError`] when the plugin is not usable, its program cannot be read, or the store
/// fails.
pub async fn approve_plugin(
    store: &dyn PluginApprovalRepo,
    root: &Path,
    name: &str,
    at: Timestamp,
) -> Result<String, ApproveError> {
    let found = find_plugin(root, name).map_err(|reason| ApproveError::NotUsable {
        name: name.to_string(),
        reason,
    })?;
    let sha256 = approval_digest(&found)
        .await
        .map_err(|e| ApproveError::Unreadable {
            name: name.to_string(),
            kind: e.kind(),
        })?;
    store
        .put_plugin_approval(&PluginApproval {
            name: name.to_string(),
            sha256: sha256.clone(),
            approved_at: at,
        })
        .await?;
    Ok(sha256)
}

/// `letopis plugin approve <name> [--yes]`: shows what the plugin declares and the digest of
/// what is on disk. Without `yes` nothing is written and the text ends with `retry_hint`;
/// with it the digest is stored as the approval.
///
/// # Errors
///
/// [`HubError::Plugin`] when the plugin is not usable; [`HubError::Database`] on store failure.
pub async fn approve(
    ctx: &SettingsCtx<'_>,
    approvals: &dyn PluginApprovalRepo,
    name: &str,
    yes: bool,
    retry_hint: &str,
) -> Result<String, HubError> {
    let root = plugins_dir(ctx)?;
    let found = find_plugin(&root, name)
        .map_err(|reason| HubError::Plugin(format!("`{name}`: {reason}")))?;
    let hash = approval_digest(&found).await.map_err(|e| {
        HubError::Plugin(format!("cannot read the program of `{name}`: {}", e.kind()))
    })?;
    let m = &found.manifest;
    let names =
        |items: Vec<&str>| or_none(&items.into_iter().map(str::to_string).collect::<Vec<_>>());
    let mut out = format!("{} {} - {}\n", m.name, m.version, m.description);
    let _ = writeln!(out, "  program: {}", found.program.display());
    let _ = writeln!(
        out,
        "  sensitive data: {}",
        if m.sensitive { "yes" } else { "no" }
    );
    let _ = writeln!(out, "  secrets: {}", or_none(&m.secrets));
    let _ = writeln!(out, "  network: {}", or_none(&m.network));
    let _ = writeln!(
        out,
        "  jobs: {}",
        names(m.jobs.iter().map(|j| j.name.as_str()).collect())
    );
    let _ = writeln!(
        out,
        "  tools: {}",
        names(m.tools.iter().map(|t| t.name.as_str()).collect())
    );
    let _ = writeln!(
        out,
        "  commands: {}",
        names(m.commands.iter().map(|c| c.name.as_str()).collect())
    );
    let _ = writeln!(out, "  digest: {hash}");
    if !yes {
        let _ = writeln!(out, "Not approved yet. {retry_hint}");
        return Ok(out);
    }
    approve_shown(approvals, name, &hash, ctx.clock.now()).await?;
    let _ = writeln!(
        out,
        "approved {name} ({hash}); run 'letopis settings apply' (restarts the hub) to start it"
    );
    Ok(out)
}

/// Stores `digest` as the approval of `name`: exactly the digest the user was shown, never
/// one read again at write time, so files swapped in between are not approved unseen.
///
/// # Errors
///
/// [`HubError::Database`] on store failure.
pub async fn approve_shown(
    approvals: &dyn PluginApprovalRepo,
    name: &str,
    digest: &str,
    at: Timestamp,
) -> Result<(), HubError> {
    approvals
        .put_plugin_approval(&PluginApproval {
            name: name.to_string(),
            sha256: digest.to_string(),
            approved_at: at,
        })
        .await?;
    Ok(())
}

/// One plugin's declared contents and digest as the review page shows it: the same fields [`approve`] prints, as data — the manifest's
/// name, version, description, sensitive flag, secrets and network, the job,
/// tool and command names, the program path's display text and the digest of
/// the files on disk now. A plugin that is not usable carries the same
/// "`name`: reason" text [`approve`] answers.
///
/// # Errors
///
/// [`HubError::Plugin`] when the plugin is not usable or its program cannot
/// be read; [`HubError::Config`] when the config does not parse.
pub async fn preview(ctx: &SettingsCtx<'_>, name: &str) -> Result<PluginPreview, HubError> {
    let root = plugins_dir(ctx)?;
    let found = find_plugin(&root, name)
        .map_err(|reason| HubError::Plugin(format!("`{name}`: {reason}")))?;
    let hash = approval_digest(&found).await.map_err(|e| {
        HubError::Plugin(format!("cannot read the program of `{name}`: {}", e.kind()))
    })?;
    let m = &found.manifest;
    Ok(PluginPreview {
        name: m.name.clone(),
        version: m.version.clone(),
        description: m.description.clone(),
        program: found.program.display().to_string(),
        command: m.command.clone(),
        sensitive: m.sensitive,
        secrets: m.secrets.clone(),
        network: m.network.clone(),
        jobs: m
            .jobs
            .iter()
            .map(|j| PluginJobView {
                name: j.name.clone(),
                every_minutes: j.every_minutes,
                last: None,
            })
            .collect(),
        tools: m.tools.iter().map(|t| t.name.clone()).collect(),
        commands: m.commands.iter().map(|c| c.name.clone()).collect(),
        digest: hash,
    })
}

/// Stores `digest` as the approval of `name` only while the files on disk
/// still hash to it (the builder review's decision): the user
/// approves exactly the digest they reviewed. A plugin whose files changed in
/// between is refused and nothing is stored; an unusable plugin carries the
/// `find_plugin` reason. When they match, [`approve_shown`] stores the posted
/// digest — never a re-read one — at the clock's time, and the answer is the
/// web's approved line.
///
/// # Errors
///
/// [`HubError::Plugin`] when the plugin is not usable or its files changed
/// since the review; [`HubError::Database`] on store failure.
pub async fn approve_web(
    ctx: &SettingsCtx<'_>,
    approvals: &dyn PluginApprovalRepo,
    name: &str,
    digest: &str,
) -> Result<String, HubError> {
    let root = plugins_dir(ctx)?;
    let found = find_plugin(&root, name)
        .map_err(|reason| HubError::Plugin(format!("`{name}`: {reason}")))?;
    let hash = approval_digest(&found).await.map_err(|e| {
        HubError::Plugin(format!("cannot read the program of `{name}`: {}", e.kind()))
    })?;
    if hash != digest {
        return Err(HubError::Plugin(
            "the plugin's files changed since you reviewed them; review it again".to_string(),
        ));
    }
    // The web's words for what happens next: no digest,
    // no CLI command — the change starts after a restart, and a plugin that is
    // off is nudged to turn it on. The read comes BEFORE the approval is stored, so a failed read stores nothing: the user's approve never
    // half-happens.
    let text = if is_enabled(ctx, name).await? {
        format!("approved {name}; it starts after a restart")
    } else {
        format!("approved {name}; turn it on and restart to start it")
    };
    approve_shown(approvals, name, digest, ctx.clock.now()).await?;
    Ok(text)
}
