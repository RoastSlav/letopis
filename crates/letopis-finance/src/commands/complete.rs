//! `complete <address>`: finishes a bank login from the address the browser ended on.
//! Errors and output never echo the pasted address, the code or the session id.

use jiff::SignedDuration;
use letopis_plugin_sdk::PluginError;
use serde_json::json;
use url::Url;

use super::{Ctx, provider_err, store_err};
use crate::provider::ProviderAccount;
use crate::store::{ConnectionStatus, NewAccount, NewConnection, mark_transfers};

/// How long a started login may wait for its address.
const PENDING_MAX_AGE_SECS: i64 = 3600;

/// What the redirect address carries.
struct Redirect {
    code: Option<String>,
    state: Option<String>,
    denied: bool,
}

fn parse_redirect(address: &str) -> Result<Redirect, PluginError> {
    let url = Url::parse(address.trim()).map_err(|_| {
        PluginError::failure("that is not a full address: paste the whole address from the browser")
    })?;
    let mut r = Redirect {
        code: None,
        state: None,
        denied: false,
    };
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => r.code = Some(v.into_owned()),
            "state" => r.state = Some(v.into_owned()),
            "error" if v == "access_denied" => r.denied = true,
            _ => {}
        }
    }
    Ok(r)
}

/// What identifies an account across sessions: the provider's stable hash, else the IBAN
/// hash, else (weakest) the session's account id.
fn identity(a: &ProviderAccount) -> String {
    match (&a.identification_hash, &a.iban_hash) {
        (Some(h), _) => format!("id:{h}"),
        (None, Some(h)) => format!("iban:{h}"),
        (None, None) => format!("uid:{}", a.uid),
    }
}

/// `complete <address>`.
pub(super) async fn complete(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let [address] = args else {
        return Err(PluginError::failure("usage: complete '<address>'"));
    };
    let redirect = parse_redirect(address)?;
    if redirect.denied {
        return Ok("The bank login was cancelled; nothing was stored.\n".into());
    }
    let (Some(state), Some(code)) = (redirect.state, redirect.code) else {
        return Err(PluginError::failure(
            "the address has no login result: paste the address the browser ended on after logging in",
        ));
    };
    let now = ctx.clock.now();
    let pending = ctx
        .store
        .pending(&state)
        .await
        .map_err(store_err)?
        .filter(|p| {
            now.duration_since(p.created_at) <= SignedDuration::from_secs(PENDING_MAX_AGE_SECS)
        })
        .ok_or_else(|| {
            PluginError::failure(
                "no matching login is waiting (or it is older than an hour): run `connect` again",
            )
        })?;
    let session = ctx
        .provider
        .create_session(&code)
        .await
        .map_err(provider_err)?;

    let status = if session.accounts.is_empty() {
        ConnectionStatus::Empty
    } else {
        ConnectionStatus::Active
    };
    let mut tx = ctx
        .store
        .pool()
        .begin()
        .await
        .map_err(|e| store_err(e.into()))?;
    let connection_id = ctx
        .store
        .insert_connection(
            &mut tx,
            &NewConnection {
                aspsp: pending.aspsp.clone(),
                country: pending.country.clone(),
                session_id: session.session_id.clone(),
                valid_until: session.valid_until.or(Some(pending.valid_until)),
                status,
            },
            now,
        )
        .await
        .map_err(store_err)?;
    let mut ids = Vec::new();
    for a in &session.accounts {
        let new = NewAccount {
            identity: identity(a),
            name: a.name.clone().unwrap_or_else(|| pending.aspsp.clone()),
            iban_masked: a.iban_masked.clone(),
            iban_hash: a.iban_hash.clone(),
            currency: a.currency.clone().unwrap_or_default(),
            kind: a.kind_raw.clone(),
            uid: a.uid.clone(),
        };
        let id = ctx
            .store
            .upsert_account(&mut tx, &new, now)
            .await
            .map_err(store_err)?;
        ctx.store
            .link_account(&mut tx, &id, &connection_id, &a.uid, now)
            .await
            .map_err(store_err)?;
        ids.push(id);
    }
    let replaced = ctx
        .store
        .replace_older(&mut tx, &pending.aspsp, &pending.country, &connection_id)
        .await
        .map_err(store_err)?;
    // The accounts' IBAN hashes are known now: rows whose counterparty hashes to one of
    // them are own transfers, including rows stored before this connection.
    let marked = mark_transfers(&mut tx).await.map_err(store_err)?;
    // A new connection means a new first backfill: no money-in captures come from it.
    for id in &ids {
        sqlx::query("UPDATE sync_state SET backfilled = 0 WHERE account_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(|e| store_err(e.into()))?;
    }
    ctx.store
        .drop_pending(&mut tx, &state)
        .await
        .map_err(store_err)?;
    ctx.store
        .audit(
            &mut tx,
            now,
            "complete",
            &json!({}),
            &json!({
                "bank": pending.aspsp,
                "accounts": ids.len(),
                "older_replaced": replaced,
                "transfers_marked": marked,
            }),
        )
        .await
        .map_err(store_err)?;
    tx.commit().await.map_err(|e| store_err(e.into()))?;

    if ids.is_empty() {
        return Ok("No accounts came back: link them in the Enable Banking Control Panel first, then run `connect` again.\n".into());
    }
    let all = ctx.store.accounts().await.map_err(store_err)?;
    let mut out = format!("Connected {}. Accounts:\n", pending.aspsp);
    for (i, acc) in all.iter().enumerate() {
        if ids.contains(&acc.id) {
            out.push_str(&format!(
                "{}. {} {} {}\n",
                i + 1,
                acc.display_name(),
                acc.iban_masked.as_deref().unwrap_or("-"),
                acc.currency
            ));
        }
    }
    // The first backfill should run right after authorising: some banks show less history
    // for about an hour after it.
    out.push_str(
        "Run `letopis plugin run finance sync` now: some banks show less history for about an hour after authorising.\n",
    );
    Ok(out)
}
