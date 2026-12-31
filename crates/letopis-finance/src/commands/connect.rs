//! `check`, `banks` and `connect`: validate the application, list banks, start a bank login.

use jiff::SignedDuration;
use letopis_plugin_sdk::PluginError;

use super::{Ctx, provider_err, store_err};
use crate::provider::{AuthRequest, Institution};
use crate::store::{PendingAuth, random_hex};

/// The longest consent asked for, whatever the bank allows.
const MAX_CONSENT_DAYS: i64 = 180;
const SECS_PER_DAY: i64 = 86_400;

fn usage(text: &str) -> PluginError {
    PluginError::failure(format!("usage: {text}"))
}

fn country_arg(ctx: &Ctx, arg: Option<&String>) -> Result<String, PluginError> {
    let country = arg
        .map(|c| c.trim().to_ascii_uppercase())
        .unwrap_or_else(|| ctx.config.country.clone());
    if country.len() == 2 && country.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(country)
    } else {
        Err(PluginError::failure(
            "the country must be a two-letter code",
        ))
    }
}

/// `check`: whether the application is ready for connecting a bank.
pub(super) async fn check(ctx: &Ctx) -> Result<String, PluginError> {
    let app = ctx.provider.application().await.map_err(provider_err)?;
    let wanted = ctx.config.redirect_url.as_str();
    let registered = app
        .redirect_urls
        .iter()
        .any(|u| u == wanted || u.parse::<url::Url>().is_ok_and(|u| u.as_str() == wanted));
    let mut out = format!(
        "Application: {}\nEnvironment: {}\nActive: {}\nRedirect URL registered: {}\nCountries: {}\n",
        app.name,
        app.environment,
        if app.active { "yes" } else { "no" },
        if registered { "yes" } else { "no" },
        app.countries.join(", "),
    );
    if !app.active {
        out.push_str(
            "The application is not active yet: activate it by linking accounts in the \
             Enable Banking Control Panel.\n",
        );
    }
    if !registered {
        out.push_str(
            "The configured redirect_url is not registered on the application; add it in the \
             Enable Banking Control Panel.\n",
        );
    }
    Ok(out)
}

fn days(bank: &Institution) -> Option<i64> {
    bank.max_consent_secs.map(|s| s / SECS_PER_DAY)
}

/// `banks [country]`: the banks of a country, sorted.
pub(super) async fn banks(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    if args.len() > 1 {
        return Err(usage("banks [country]"));
    }
    let country = country_arg(ctx, args.first())?;
    let mut banks = ctx.provider.aspsps(&country).await.map_err(provider_err)?;
    banks.sort_by_key(|b| b.name.to_lowercase());
    if banks.is_empty() {
        return Ok(format!("No banks are listed for {country}.\n"));
    }
    let mut out = String::new();
    for bank in &banks {
        match days(bank) {
            Some(d) => out.push_str(&format!("{} (consent up to {d} days)\n", bank.name)),
            None => out.push_str(&format!("{}\n", bank.name)),
        }
    }
    Ok(out)
}

/// `connect <bank> [country]`: starts the bank login and prints where to go.
pub(super) async fn connect(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    if args.is_empty() || args.len() > 2 {
        return Err(usage("connect <bank> [country]"));
    }
    let country = country_arg(ctx, args.get(1))?;
    let wanted = args[0].trim();
    let banks = ctx.provider.aspsps(&country).await.map_err(provider_err)?;
    let Some(bank) = banks
        .iter()
        .find(|b| b.name.to_lowercase() == wanted.to_lowercase())
    else {
        return Err(unknown_bank(wanted, &country, &banks));
    };
    let now = ctx.clock.now();
    let secs = bank
        .max_consent_secs
        .filter(|s| *s > 0)
        .map_or(MAX_CONSENT_DAYS * SECS_PER_DAY, |s| {
            s.min(MAX_CONSENT_DAYS * SECS_PER_DAY)
        });
    let valid_until = now
        .checked_add(SignedDuration::from_secs(secs))
        .map_err(|_| PluginError::failure("the consent end date is out of range"))?;
    let state = random_hex(16).map_err(store_err)?;
    let start = ctx
        .provider
        .start_auth(AuthRequest {
            institution: bank.name.clone(),
            country: country.clone(),
            redirect_url: ctx.config.redirect_url.to_string(),
            state: state.clone(),
            valid_until,
        })
        .await
        .map_err(provider_err)?;
    ctx.store
        .put_pending(
            &state,
            &PendingAuth {
                aspsp: bank.name.clone(),
                country,
                created_at: now,
                valid_until,
            },
        )
        .await
        .map_err(store_err)?;
    Ok(format!(
        "Open this address and log in at the bank:\n{}\n\n\
         Then copy the full address the browser ends on (the page itself may not load) and run:\n\
         letopis plugin run finance complete '<address>'\n",
        start.url
    ))
}

fn unknown_bank(wanted: &str, country: &str, banks: &[Institution]) -> PluginError {
    let lower = wanted.to_lowercase();
    let mut near: Vec<&str> = banks
        .iter()
        .map(|b| b.name.as_str())
        .filter(|n| !lower.is_empty() && n.to_lowercase().starts_with(&lower))
        .collect();
    near.sort_unstable();
    if near.is_empty() {
        PluginError::failure(format!(
            "no bank named `{wanted}` in {country}; run `banks {country}` for the list"
        ))
    } else {
        PluginError::failure(format!(
            "no bank named `{wanted}` in {country}; did you mean: {}",
            near.join(", ")
        ))
    }
}
