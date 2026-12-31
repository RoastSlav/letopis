# The finance plugin (Enable Banking)

The finance plugin reads your bank accounts through Enable Banking and brings the numbers into
Letopis. It is **read-only**: it never pays, never moves money and only ever asks for balances,
transactions and account details. There are no spending categories yet — money in and out arrives
as transactions.

What it gives you once it runs:

- **Tools for Bayun** — `finance_accounts`, `finance_balances`, `finance_transactions`,
  `finance_totals`: what came in and out, per account, per period, per counterparty. Money moving
  between your own accounts is marked as a transfer and kept out of the totals.
- **Money-in notices** — a booked credit of at least `money_in_min` (default 20, the same number
  for every currency) after a sync becomes a capture ("Money came in: …"), filed like any message,
  so a wait like "waiting for more money" can be met on its own. The first backfill after
  connecting never captures: history does not flood the memory. Turn the notices off with
  `plugins.finance.config.money_in_captures = false` (default on).

The data lives in the plugin's own store under `<data_dir>/plugins/finance` — never in your
messages. `delete` removes it (below).

## 1. Enable Banking

1. Create an application in the Enable Banking Control Panel, registered as **SANDBOX** or
   **PRODUCTION**. **Start in sandbox**: its banks are test banks with fake data, so you learn the
   commands without real money. Sandbox and production are one host — `https://api.enablebanking.com`
   — for both; `check` shows which environment your application is in (its `Environment:` line).
   (`plugins.finance.config.api_base` is an override for tests only; leave it at the default.)
2. Register an **https redirect URL** on the application. The page itself need not load — after
   the bank login the browser is sent back to that address, and you paste its URL into `complete`.
3. **Download the key once**: Enable Banking shows the private key only at creation. The plugin
   signs every request with it, so keep the file.
4. For real use, **activate the application by linking every account you want to use** in the
   Control Panel. Until then `check` says the application is not active.

## 2. Set it up in the container

Everything below runs inside the hub container. `docker exec -it letopis-rs-hub bash` gives you a
shell where these are plain `letopis …` commands.

Secrets are set once and never written to a file. If the master key is not set up yet, run
`letopis secret init-key <path>` first and add the printed `[secrets]` lines to the config file.

```
docker exec -i letopis-rs-hub letopis secret set enable_banking_key < key.pem
docker exec letopis-rs-hub letopis settings set plugins.finance.config.application_id <application id>
docker exec letopis-rs-hub letopis settings set plugins.finance.config.redirect_url https://your.example/redirect
docker exec letopis-rs-hub letopis settings set plugins.finance.config.country DE
docker exec letopis-rs-hub letopis plugin approve finance --yes
docker exec letopis-rs-hub letopis plugin enable finance
docker exec letopis-rs-hub letopis settings apply
docker exec letopis-rs-hub letopis plugin run finance check
```

`check` must say `Active: yes` and `Redirect URL registered: yes` before you connect a bank. The
sync job runs every six hours once the plugin is enabled; `sync` below fetches on demand.

## 3. Connect a bank

```
docker exec letopis-rs-hub letopis plugin run finance banks DE
docker exec letopis-rs-hub letopis plugin run finance connect <bank>
docker exec letopis-rs-hub letopis plugin run finance complete <address>
docker exec letopis-rs-hub letopis plugin run finance sync
```

`connect` prints the address to open in a browser; log in there. The browser ends on your redirect
URL — copy that address (the part after the redirect URL) and `complete` it. Then `sync` fetches
the accounts; the job keeps them fresh from then on.

## 4. The commands

Each one runs the same way inside the container, as
`docker exec letopis-rs-hub letopis plugin run finance <command>`:

- `letopis plugin run finance check` — the application: environment, active, redirect URL.
- `letopis plugin run finance banks DE` — lists the banks of a country.
- `letopis plugin run finance connect <bank> [country]` — starts the bank login, prints the
  address to open.
- `letopis plugin run finance complete <address>` — finishes the login from the address the
  browser ended on.
- `letopis plugin run finance sync [account n]` — fetches now within the day's budget; prints the
  counts per account or the reason it was skipped.
- `letopis plugin run finance accounts` — lists the accounts and connections, numbered.
- `letopis plugin run finance label <n> [text...]` — gives an account a label (no text clears it).
- `letopis plugin run finance include <n> spending|net-worth on|off` — chooses whether an account
  counts for spending or net worth.
- `letopis plugin run finance disconnect <connection n>` — ends a bank connection and archives its
  accounts; the history is kept.
- `letopis plugin run finance delete <n|all> [--yes]` — deletes an account (or all) and everything
  stored for it; without `--yes` only shows what would go.

## 5. Consents expire — reconnect

Bank consents last 90–180 days, depending on the bank. Before it ends, sync sends you a notice
(14, 7 and 1 day before, without amounts); when it ends, the connection is marked
`reauth_required` and sync skips it. To reconnect, run `connect` for that bank again and `complete`
the new address: the account stays the same, and the re-backfill captures nothing — money-in
notices resume with the next sync.

## 6. Deleting data

`delete <n> [--yes]` removes one account and everything stored for it; `delete all --yes` removes
every account. `disconnect` only ends the bank session — the stored rows stay. A deletion is not
undoable from Letopis: the rows live in the plugin's own store.

## 7. After an image update

Approval is by the hash of the plugin program, and a new image is a new program. After pulling a
new image: `docker exec letopis-rs-hub letopis plugin approve finance --yes`, then
`letopis settings apply`. Until you approve again, the hub will not run the plugin.
