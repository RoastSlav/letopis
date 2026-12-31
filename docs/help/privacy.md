# Privacy and security

Letopis holds personal information. Know where it goes.

## What leaves your server

| To | What |
|---|---|
| Your model providers | The text (and images) they are asked about, with related items as context |
| Speech-to-text endpoint | Your voice recordings |
| Embeddings endpoint | Item and query text |
| Web search backend, if set | The search queries |
| Linked websites | A request for a page whose link you sent, when it is read |
| Discord / Telegram | Everything you and the bot write there |
| ntfy | The text of pushed messages |
| Enable Banking, if set up | Requests for your account data |
| The LiteLLM price list | A download only; `pricing.litellm = false` turns it off |

There is no telemetry.

## Sensitive data

Items about health, money and identity are marked sensitive. Only **trusted** providers and API
clients receive them. `local = true` providers are trusted by default; everything else needs an
explicit `letopis trust`. The mark is set by the filing model, so a model can miss one: treat it as
a safeguard, not a guarantee. Note that a message is read by the filing model **before** it can be
marked, so put a provider you would not tell a secret to nowhere in your roles.

## Secrets

Tokens and keys are read from the environment, from files, or from the database sealed with your
master key. They are not printed or logged.

## The web UI and the API

- One account. Password (argon2id) plus a time-based code, with recovery codes.
- Login lockout, short-lived step-up for sensitive actions, CSRF and `Origin` checks, strict
  session cookies.
- The API uses bearer tokens with scopes, one per client.
- Ports are published on `127.0.0.1` only. Put HTTPS in front before reaching it from elsewhere,
  and think twice before exposing it to the internet; a private network or VPN is safer.

## Passive capture

The collector and the finance plugin are off until you set them up. `letopis passive stats` shows
what is stored and `letopis passive forget` removes it.

## At rest

The database and files are not encrypted by Letopis (stored secrets are). Use disk encryption and
protect your backups.

## Reporting a vulnerability

See the security policy in the repository. Do not open a public issue for it.
