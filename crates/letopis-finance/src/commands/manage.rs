//! `accounts`, `label`, `include`, `disconnect` and `delete`: the user's own commands on the
//! plugin's own store. They are outside Letopis's change log, so each change writes an `audit`
//! row (before and after) in the transaction that makes it. Output never shows session ids
//! or full IBANs. Numbers refer to the order `accounts` prints (accounts and connections
//! each by when they were first made) and are resolved inside the write transaction.

use letopis_plugin_sdk::PluginError;
use serde_json::{Value, json};

use super::{Ctx, store_err};
use crate::provider::ProviderError;
use crate::store::{
    AccountDetail, ConnectionRow, IncludeFlag, account_details, connection_rows, set_include,
    update_label,
};
use crate::store::{
    clear_session, delete_accounts, holdings, last_on_open_connection, mark_disconnected,
};

fn fail(text: impl Into<String>) -> PluginError {
    PluginError::failure(text.into())
}

/// Resolves a 1-based number against a list of `len` items.
pub(super) fn index(arg: &str, len: usize, what: &str) -> Result<usize, PluginError> {
    let n: usize = arg
        .trim()
        .parse()
        .map_err(|_| fail(format!("`{arg}` is not a {what} number")))?;
    if n == 0 || n > len {
        return Err(fail(format!("no {what} {n} (there are {len})")));
    }
    Ok(n - 1)
}

fn onoff(arg: &str) -> Result<bool, PluginError> {
    match arg {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(fail("say `on` or `off`")),
    }
}

fn day(ts: &str) -> &str {
    ts.split('T').next().unwrap_or(ts)
}

fn account_json(a: &AccountDetail) -> Value {
    json!({
        "account": a.id, "label": a.label, "name": a.name, "iban": a.iban_masked,
        "include_spending": a.include_spending, "include_net_worth": a.include_net_worth,
        "status": a.status,
    })
}

fn flag_word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn connection_line(n: usize, c: &ConnectionRow) -> String {
    let until = c
        .valid_until
        .as_deref()
        .map_or(String::new(), |v| format!(", consent until {}", day(v)));
    format!("{n}. {} ({}), {}{until}\n", c.aspsp, c.country, c.status)
}

/// `accounts`.
pub(super) async fn accounts(ctx: &Ctx) -> Result<String, PluginError> {
    let mut conn = ctx
        .store
        .pool()
        .acquire()
        .await
        .map_err(|e| store_err(e.into()))?;
    let accounts = account_details(&mut conn).await.map_err(store_err)?;
    let connections = connection_rows(&mut conn).await.map_err(store_err)?;
    if accounts.is_empty() && connections.is_empty() {
        return Ok("No accounts yet: run `connect` first.\n".into());
    }
    let mut out = String::new();
    if accounts.is_empty() {
        out.push_str("No accounts.\n");
    } else {
        out.push_str("Accounts:\n");
    }
    for (i, a) in accounts.iter().enumerate() {
        let via = a
            .connection_id
            .as_ref()
            .and_then(|id| connections.iter().position(|c| &c.id == id))
            .map_or(String::new(), |p| {
                let c = &connections[p];
                let until = c
                    .valid_until
                    .as_deref()
                    .map_or(String::new(), |v| format!(", until {}", day(v)));
                format!(" | connection {} ({}, {}{until})", p + 1, c.aspsp, c.status)
            });
        let archived = if a.status == "archived" {
            " | archived"
        } else {
            ""
        };
        out.push_str(&format!(
            "{}. {} {} {} | spending {} | net worth {}{archived}{via}\n",
            i + 1,
            a.display_name(),
            a.iban_masked.as_deref().unwrap_or("-"),
            a.currency,
            flag_word(a.include_spending),
            flag_word(a.include_net_worth),
        ));
    }
    if !connections.is_empty() {
        out.push_str("Connections:\n");
        for (i, c) in connections.iter().enumerate() {
            out.push_str(&connection_line(i + 1, c));
        }
    }
    Ok(out)
}

/// `label <n> [text…]`: sets the label; no text clears it.
pub(super) async fn label(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let Some((number, words)) = args.split_first() else {
        return Err(fail("usage: label <n> [text…]"));
    };
    let text = words.join(" ");
    let text = text.trim();
    let new = (!text.is_empty()).then_some(text);
    let mut tx = ctx.store.begin_write().await.map_err(store_err)?;
    let accounts = account_details(&mut tx).await.map_err(store_err)?;
    let i = index(number, accounts.len(), "account")?;
    let before = &accounts[i];
    update_label(&mut tx, &before.id, new)
        .await
        .map_err(store_err)?;
    ctx.store
        .audit(
            &mut tx,
            ctx.clock.now(),
            "label",
            &account_json(before),
            &json!({"account": before.id, "label": new}),
        )
        .await
        .map_err(store_err)?;
    tx.commit().await.map_err(|e| store_err(e.into()))?;
    Ok(match new {
        Some(t) => format!("Account {number} is now called \"{t}\".\n"),
        None => format!("Account {number} has no label now; it shows the bank's name.\n"),
    })
}

/// `include <n> spending|net-worth on|off`.
pub(super) async fn include(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let [number, which, state] = args else {
        return Err(fail("usage: include <n> spending|net-worth on|off"));
    };
    let flag = match which.as_str() {
        "spending" => IncludeFlag::Spending,
        "net-worth" => IncludeFlag::NetWorth,
        _ => return Err(fail("choose `spending` or `net-worth`")),
    };
    let on = onoff(state)?;
    let mut tx = ctx.store.begin_write().await.map_err(store_err)?;
    let accounts = account_details(&mut tx).await.map_err(store_err)?;
    let i = index(number, accounts.len(), "account")?;
    let before = &accounts[i];
    set_include(&mut tx, &before.id, flag, on)
        .await
        .map_err(store_err)?;
    let key = match flag {
        IncludeFlag::Spending => "include_spending",
        IncludeFlag::NetWorth => "include_net_worth",
    };
    ctx.store
        .audit(
            &mut tx,
            ctx.clock.now(),
            "include",
            &account_json(before),
            &json!({"account": before.id, key: on}),
        )
        .await
        .map_err(store_err)?;
    tx.commit().await.map_err(|e| store_err(e.into()))?;
    Ok(format!(
        "Account {number}: {which} is now {}.\n",
        flag_word(on)
    ))
}

/// `disconnect <connection n>`: ends the bank session, then marks the connection
/// `disconnected` and archives its accounts (their history stays). The session id is cleared
/// exactly when the bank has been told; if it could not be told the id stays, and running
/// `disconnect` again retries.
pub(super) async fn disconnect(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let [number] = args else {
        return Err(fail("usage: disconnect <connection n>"));
    };
    let row = {
        let mut conn = ctx
            .store
            .pool()
            .acquire()
            .await
            .map_err(|e| store_err(e.into()))?;
        let all = connection_rows(&mut conn).await.map_err(store_err)?;
        all[index(number, all.len(), "connection")?].clone()
    };
    let already = |c: &ConnectionRow| c.status == "disconnected" && c.session_id.is_none();
    if already(&row) {
        return Err(fail(format!("connection {number} is already disconnected")));
    }
    let told = match &row.session_id {
        // A session the bank no longer knows is as good as ended.
        Some(id) => match ctx.provider.delete_session(id).await {
            Err(ProviderError::ConsentRevoked) => Ok(()),
            other => other,
        },
        None => Ok(()),
    };
    let mut tx = ctx.store.begin_write().await.map_err(store_err)?;
    let still = connection_rows(&mut tx)
        .await
        .map_err(store_err)?
        .into_iter()
        .find(|c| c.id == row.id)
        .filter(|c| !already(c))
        .ok_or_else(|| {
            fail(format!(
                "connection {number} was changed meanwhile; run `accounts`"
            ))
        })?;
    let archived = mark_disconnected(&mut tx, &still.id, ctx.clock.now())
        .await
        .map_err(store_err)?;
    if told.is_ok() {
        clear_session(&mut tx, &still.id).await.map_err(store_err)?;
    }
    ctx.store
        .audit(
            &mut tx,
            ctx.clock.now(),
            "disconnect",
            &json!({"connection": still.id, "bank": still.aspsp, "status": still.status}),
            &json!({"status": "disconnected", "archived": archived, "bank_told": told.is_ok()}),
        )
        .await
        .map_err(store_err)?;
    tx.commit().await.map_err(|e| store_err(e.into()))?;
    let mut out = format!(
        "Disconnected {}; {} account(s) archived, their history is kept.\n",
        row.aspsp,
        archived.len()
    );
    if let Err(e) = told {
        out.push_str(&format!(
            "The bank was not told ({e}); run `disconnect {number}` again to retry.\n"
        ));
    }
    Ok(out)
}

/// `delete <n|all> [--yes]`: removes the account(s) and everything stored for them. Without
/// `--yes` it only says what would go. This is the user's explicit deletion, not automatic
/// retirement.
pub(super) async fn delete(ctx: &Ctx, args: &[String]) -> Result<String, PluginError> {
    let yes = args.iter().any(|a| a == "--yes");
    let targets: Vec<&String> = args.iter().filter(|a| *a != "--yes").collect();
    let [target] = targets.as_slice() else {
        return Err(fail("usage: delete <n|all> [--yes]"));
    };
    let mut tx = ctx.store.begin_write().await.map_err(store_err)?;
    let accounts = account_details(&mut tx).await.map_err(store_err)?;
    let picked: Vec<usize> = if target.as_str() == "all" {
        (0..accounts.len()).collect()
    } else {
        vec![index(target, accounts.len(), "account")?]
    };
    if picked.is_empty() {
        return Ok("There are no accounts to delete.\n".into());
    }
    let ids: Vec<String> = picked.iter().map(|&i| accounts[i].id.clone()).collect();
    if let Some((account, connection)) = last_on_open_connection(&mut tx, &ids)
        .await
        .map_err(store_err)?
        .into_iter()
        .next()
    {
        let connections = connection_rows(&mut tx).await.map_err(store_err)?;
        let n = accounts
            .iter()
            .position(|a| a.id == account)
            .map_or(0, |p| p + 1);
        let (m, bank) = connections
            .iter()
            .position(|c| c.id == connection)
            .map_or((0, String::new()), |p| {
                (p + 1, connections[p].aspsp.clone())
            });
        return Err(fail(format!(
            "account {n} is the last one on connection {m} ({bank}), whose bank login is still \
             open: run `disconnect {m}` first"
        )));
    }
    let mut lines = String::new();
    let mut before = Vec::new();
    for &i in &picked {
        let a = &accounts[i];
        let h = holdings(&mut tx, &a.id).await.map_err(store_err)?;
        lines.push_str(&format!(
            "{}. {} {}: {} transaction(s), {} balance(s), {} raw record(s)\n",
            i + 1,
            a.display_name(),
            a.iban_masked.as_deref().unwrap_or("-"),
            h.transactions,
            h.balances,
            h.raw_records
        ));
        let mut j = account_json(a);
        j["transactions"] = json!(h.transactions);
        j["balances"] = json!(h.balances);
        j["raw_records"] = json!(h.raw_records);
        before.push(j);
    }
    if !yes {
        return Ok(format!(
            "This would delete (nothing was changed):\n{lines}Run again with --yes to delete.\n"
        ));
    }
    let removed = delete_accounts(&mut tx, &ids).await.map_err(store_err)?;
    let gone: Vec<Value> = removed
        .iter()
        .map(|c| json!({"connection": c.id, "bank": c.aspsp, "status": c.status}))
        .collect();
    ctx.store
        .audit(
            &mut tx,
            ctx.clock.now(),
            "delete",
            &json!({"accounts": before}),
            &json!({"deleted": ids.len(), "connections_removed": gone}),
        )
        .await
        .map_err(store_err)?;
    tx.commit().await.map_err(|e| store_err(e.into()))?;
    let out = format!("Deleted:\n{lines}");
    Ok(out)
}
