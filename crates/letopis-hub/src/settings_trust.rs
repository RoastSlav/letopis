//! `letopis trust` / `letopis untrust`: the one way a provider becomes allowed to
//! receive sensitive data. `settings set` refuses it (`settings_ops::guard_trust`); these write
//! through the unguarded path with `by = "cli"`. The chat's way logs its own name
//! ([`trust_by`] with the chat's `BY`), the web `"web"`.

use crate::error::HubError;
use crate::settings_ops::{SettingsCtx, Surface, apply_tail, effective_trust, set_keys, stored};

/// The name logged with a trust change made through the wrappers — the command
/// line's: the chat and the web name their own surface.
const BY: &str = "cli";

/// Checks that `provider` exists in the effective configuration and returns whether it is
/// trusted now.
async fn current(ctx: &SettingsCtx<'_>, provider: &str) -> Result<bool, HubError> {
    let map = effective_trust(ctx, &stored(ctx).await?).await?;
    map.get(provider)
        .copied()
        .ok_or_else(|| HubError::Settings(format!("no provider named {provider}")))
}

/// Marks `provider` trusted with sensitive data, logging the change `by` — the
/// surface's name (`"cli"` through the wrappers, `"web"` on the web, the chat's
/// own on its way). Without
/// `confirmed` it writes nothing and returns the warning, ending in `rerun`
/// (how to confirm on this surface). The message's surface picks its wording: the web `{provider} is now
/// trusted`, the command line keeps `: {done}`.
///
/// # Errors
///
/// [`HubError::Settings`] for an unknown provider or a refused configuration.
pub async fn trust_by(
    ctx: &SettingsCtx<'_>,
    provider: &str,
    confirmed: bool,
    rerun: &str,
    by: &str,
    surface: Surface,
) -> Result<String, HubError> {
    if current(ctx, provider).await? {
        return Ok(format!("{provider} is already trusted"));
    }
    if !confirmed {
        return Ok(format!(
            "{provider} may then receive sensitive personal data (health, money, identity …). {rerun}"
        ));
    }
    // The keys are passed already split: a provider name may hold a dot,
    // which the dotted path syntax would split apart.
    let done = set_keys(
        ctx,
        "providers",
        &[provider.to_string(), "trusted".to_string()],
        "true",
        by,
        false,
        surface,
    )
    .await?;
    // The web's words say what happened, never the change id;
    // the command line keeps `: {done}`, byte for byte.
    Ok(match surface {
        Surface::Web => format!(
            "{provider} is now trusted{}",
            apply_tail("providers", Surface::Web)
        ),
        Surface::Cli => format!("{provider} is now trusted: {done}"),
    })
}

/// [`trust_by`] with the name logged: `"cli"`.
///
/// # Errors
///
/// As [`trust_by`].
pub async fn trust(
    ctx: &SettingsCtx<'_>,
    provider: &str,
    confirmed: bool,
    rerun: &str,
) -> Result<String, HubError> {
    trust_by(ctx, provider, confirmed, rerun, BY, Surface::Cli).await
}

/// Marks `provider` not trusted, logging the change `by` — the surface's name.
/// Sensitive requests no longer reach it. No confirmation. An already-untrusted
/// provider is a no-op answering "already not trusted" and writes no further
/// `false` change — like the client trust. The
/// message's surface picks its wording,
/// as in [`trust_by`].
///
/// # Errors
///
/// [`HubError::Settings`] for an unknown provider or a refused configuration.
pub async fn untrust_by(
    ctx: &SettingsCtx<'_>,
    provider: &str,
    by: &str,
    surface: Surface,
) -> Result<String, HubError> {
    if !current(ctx, provider).await? {
        return Ok(format!("{provider} is already not trusted"));
    }
    // As [`trust_by`]: the keys go in already split, so a dotted provider name
    // writes its own table.
    let done = set_keys(
        ctx,
        "providers",
        &[provider.to_string(), "trusted".to_string()],
        "false",
        by,
        false,
        surface,
    )
    .await?;
    // As [`trust_by`]: the web's words carry no change id.
    Ok(match surface {
        Surface::Web => {
            format!(
                "{provider} is no longer trusted{}",
                apply_tail("providers", Surface::Web)
            )
        }
        Surface::Cli => format!("{provider} is no longer trusted: {done}"),
    })
}

/// [`untrust_by`] with the name logged: `"cli"`.
///
/// # Errors
///
/// As [`untrust_by`].
pub async fn untrust(ctx: &SettingsCtx<'_>, provider: &str) -> Result<String, HubError> {
    untrust_by(ctx, provider, BY, Surface::Cli).await
}
