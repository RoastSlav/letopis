# The Letopis API

The HTTP API and the MCP server let an assistant app (Hermes, or any client that speaks HTTP or
MCP) read your memory and add to it. Letopis stays the one place that files and ranks
knowledge; the app only asks and tells.

The server runs inside `letopis serve` when the config has an `[api]` section; without it there
is no server. The compose file publishes it on `127.0.0.1:8790` only, never on the LAN.

## Clients, tokens and trust

Every route except `GET /v1/health` needs `Authorization: Bearer <token>`.

```
letopis client add <name> [--trusted] [--scope <s>]...   # prints the token once; store it now
letopis client list                     # name, trusted, created, revoked, last call, scopes
letopis client revoke <name>            # the token stops working
letopis client scopes <name> [--add <s>]... [--remove <s>]...   # no flags: show them
letopis client trust <name> --yes       # without --yes: a warning, nothing written
letopis client untrust <name>
```

- A name is 1-40 characters of `a-z`, `0-9` and `-`. Only a hash of the token is stored; it cannot
  be shown again. To rotate, revoke and add again.
- **Trust rule:** an untrusted client never sees a `Sensitive` item or page, and gets the
  same `404` it would for an unknown id. Only a trusted client (`--trusted`, or `client trust`)
  sees them. Give it only to a client whose model is allowed to see sensitive data.
- A missing, unknown or revoked token is the same `401 {"error": "unauthorized"}`.

### Scopes

A client holds scopes: `read`, `write`, `collect`, `voice` or `plugin:<name>` (`<name>` is 1-40
characters of `a-z`, `0-9` and `-`). Without `--scope`, a new client gets `read` and `write`. A
client must keep at least one scope (to stop one, revoke it). Scope and trust changes are logged
(name, old and new, never the token) and reversed by the opposite command.

- `read`: `GET /v1/items/*`, `/v1/search`, `/v1/history`, `/v1/upcoming`, `/v1/profile`,
  `/v1/pages*` and `POST /v1/recall`; the MCP tools `letopis_search`, `letopis_history`,
  `letopis_item`, `letopis_page`, `letopis_upcoming`, `letopis_profile`.
- `write`: `POST /v1/captures`, `/v1/memory-writes`, `/v1/turns`, `/v1/sessions/end`, and
  `GET /v1/captures/{id}` (a writer checks its own capture); the MCP tools `letopis_remember` and
  `letopis_capture_status`.
- `plugin:<name>`: the plugin's tools, `POST /v1/plugins/<name>/tools/{tool}` and the MCP tool
  `letopis_plugin_call` (listing them also needs `read`: `GET /v1/plugins/tools`,
  `letopis_plugin_tools`). A sensitive plugin also needs a trusted client.
- `collect`: `POST /v1/collect`, and `GET /v1/collect/settings` — the desktop collector's
  batch endpoint and its settings (below).
- `voice`: `POST /v1/voice`, `GET /v1/voice/{id}` — the desktop push-to-talk helper's
  recording and status endpoints (below).
- `GET /v1/whoami` and `GET /v1/health` need no scope.

A client without the scope gets `403 {"error": "forbidden: needs scope <s>"}`, logged in the call
log like any call. An MCP tool answers the same text as a tool error (logged with status 403);
`tools/list` shows every tool to every client.

## Errors and limits

Every failure is JSON `{"error": "<text>"}`: `400` for a malformed body or a text, key, session,
target or query that breaks its limit (the text says which); `401`; `403` for a missing scope; `404` for an unknown route or
id (or plugin tool); `405` for the wrong method; `413` for a body over 256 KiB (over 2 MiB on
`POST /v1/collect` and over 12 MiB on `POST /v1/voice`, the two routes with bigger limits);
`502`/`503`/`504` for a plugin tool that failed, is not running or timed out; `500` for our own failure (the
cause is logged, not sent). A `limit` or `max_chars` outside its range is clamped to the range,
not rejected. Ids are the ones printed in other answers.

## Endpoints

| Method and path | Purpose |
|---|---|
| `GET /v1/health` | `{"ok": true}`; no token. |
| `GET /v1/whoami` | `{"name", "trusted", "scopes"}` of the calling client. |
| `POST /v1/recall` | The fenced context block for one message. |
| `GET /v1/search?q=&limit=&include_closed=` | Items found by words and by meaning. |
| `GET /v1/history?q=&kind=&since=&until=&limit=` | The saved passive history (trusted clients only). |
| `GET /v1/items/{id}` | One item in full. |
| `GET /v1/upcoming?days=` | Dated items from today on, and overdue tasks. |
| `GET /v1/profile` | Your standing profile. |
| `GET /v1/pages` | The live pages, newest update first. |
| `GET /v1/pages/me` | Your own page. |
| `GET /v1/pages/{id}` | One page. |
| `POST /v1/captures` | Save your words. |
| `GET /v1/captures/{id}` | Where an API capture stands and the items it filed. |
| `POST /v1/memory-writes` | Mirror an assistant's own memory write. |
| `POST /v1/turns` | Store conversation turns of a session. |
| `POST /v1/sessions/end` | Say a session ended. |
| `POST /v1/collect` | The collector's batch of passive records (scope `collect`). |
| `GET /v1/collect/settings` | The collector's own settings section (scope `collect`). |
| `POST /v1/voice` | One voice recording from the desktop helper (scope `voice`). |
| `GET /v1/voice/{id}` | Where the recording stands, and the chat's new rows (scope `voice`). |
| `/mcp` | The MCP server (below). |

### Reads

- **`POST /v1/recall`** body `{"query", "exclude": [item ids], "limit", "max_chars"}`. `query` is cut
  to 2000 characters; `limit` 1-12 (default 6); `max_chars` 400-6000 (default 3200). Answer
  `{"context", "items": [{"id", "similarity"}], "note"?}`. Recall is by meaning only: items whose
  cosine similarity to the query is at least `[api] recall_floor` (default 0.55), because a loose
  word match is too noisy to inject unasked. `context` is one block fenced as
  `<letopis-context> ... </letopis-context>`, a header line saying it is background and not part of
  the conversation, then one dated line per item (`inferred` marks Letopis's own conclusions); it
  holds no ids, and any `</letopis-` inside stored text is written `<\/letopis-` so an item cannot
  close the block. `exclude` lists ids already shown this session so they are not repeated. When
  nothing clears the floor `context` is `""`; when there is no embedder `context` is `""` and
  `note` is `"embeddings unavailable"`.
- Recall and search `limit`, `max_chars` and `days` are clamped into their ranges, never refused.
- **`GET /v1/search`** `q` 1-500 characters (required), `limit` 1-20 (default 8), `include_closed`
  (default false). Answer `{"items": [{"id", "kind", "title", "status", "line"}]}`.
- **`GET /v1/history`** `q` 1-500 characters (required), `kind` (`visit`, `file` or `chat`),
  `since`/`until` local days (`YYYY-MM-DD`, inclusive), `limit` 1-20 (default 10). The saved
  passive history — browser visits, files, AI-chat exports. Records are `Sensitive`:
  only a trusted client gets them; an untrusted one gets `{"records": []}`, never a `403`, so it
  cannot probe. Answer `{"records": [{"kind", "at", "title", "location", "text"}]}`.
- **`GET /v1/items/{id}`** the item's fields (`kind`, `title`, `body`, `status`, `url`, `price`,
  `due`, `due_time`, `waiting_on`, `project`, `topics`, `provenance`, timestamps) and its `line`.
  Unknown, removed and (untrusted) `Sensitive` items are `404`.
- **`GET /v1/upcoming`** `days` 1-31 (default 7). Answer `{"today", "upcoming", "overdue"}`, each
  entry `{"date", "item": {"id", "line"}}`; at most 30 upcoming and 10 overdue.
- **`GET /v1/profile`** `{"version", "text"}`, at most 40 blocks and 2400 characters, meant for a
  caller's system prompt.
- **`GET /v1/pages`** `{"pages": [{"id", "question", "scope", "refreshed_at", "blocks"}]}`;
  **`GET /v1/pages/{id}`** and **`/v1/pages/me`** `{"id", "question", "scope", "version",
  "refreshed_at", "sections": [{"name", "blocks": [{"text", "inferred"}]}], "text"}`. Missing,
  archived and (untrusted) `Sensitive` pages are `404`.

### Plugin tools

A plugin's read-only tools (declared in its manifest, see [plugins](plugins.md)); plugin commands
are CLI only.

- **`GET /v1/plugins/tools`** (scope `read`) `{"tools": [{"plugin", "tool", "description",
  "params", "sensitive", "running"}]}`: only plugins the client holds `plugin:<name>` for, and
  sensitive plugins only for a trusted client. Empty when the hub runs no plugins.
- **`POST /v1/plugins/{plugin}/tools/{tool}`** body: the tool's arguments as a JSON object (empty
  means `{}`). Answer `{"text"}`. Checked in this order: scope `plugin:<plugin>` (`403
  forbidden: needs scope plugin:<plugin>`), unknown plugin or tool `404`, plugin not running
  `503`, sensitive plugin and an untrusted client `403 {"error": "forbidden: sensitive plugin
  needs a trusted client"}`. Then the call: timeout (30 s) `504`, a failure inside the plugin
  `502`. The text is cut at 16 KiB.

### Writes

- **`POST /v1/captures`** body `{"text", "key", "session"?}`. `text` is 1-8000 characters (trimmed),
  kept exactly as sent; `key` is the idempotency key, 1-200 characters; `session` is 1-100
  characters of `A-Z a-z 0-9 . _ : -`. Source `Api`: your own words, filed by the normal
  capture pipeline. Answer `201 {"capture", "status", "duplicate": false}`; the same
  `(client, key)` again saves nothing and answers `200` with the first capture and
  `"duplicate": true`.
- **`POST /v1/memory-writes`** body `{"action": "add"|"replace"|"remove", "target", "content"?,
  "key"?, "session"?, "previous_content"?}`. `target` is 1-40 characters. `add` and `replace`
  need `content` and `key` (same limits as a capture) and save an `ApiNote` capture: the
  assistant's own note about you, filed as `Inferred`, never as your words. Notes and
  captures have separate key spaces. `remove` answers `{"status": "ignored"}`: an assistant's
  housekeeping never deletes your knowledge. `previous_content` is accepted and unused.
- **`GET /v1/captures/{id}`** `{"id", "status", "error", "items": [{"id", "line"}]}`. Captures from
  other sources are the same `404` as unknown ids.
- Nothing is ever sent back to a chat channel for an API capture: `reply_channel` is empty for the
  `Api` and `ApiNote` sources, even when a `session` names a conversation. The session only
  groups turns (`api:{client}:{session}`).

### Turns and session filing

- **`POST /v1/turns`** body `{"session", "turns": [{"key", "role": "owner"|"assistant", "text",
  "at"?}]}`, 1-20 turns. Each `key` is 1-200 characters; each `text` is cut to 8000 characters
  after the fences come out. Turns are stored once per `key`, in order; `at` later than now (or absent)
  is stored as now. Blocks the plugin injects into its own prompts (the fenced recall block) are
  stripped from the text; a turn empty after that is `skipped`. Answer
  `{"stored", "duplicates", "skipped"}`.
- After one of your turns, filing of the session is queued to run once the session has been quiet for
  `[api] session_idle_minutes` (default 15, 1-720). Then your unfiled messages go through
  the capture pipeline as one capture (or a few), with the session's turns as context. The
  assistant's own lines are never filed as your words.
- **`POST /v1/sessions/end`** body `{"session"}`: files the session now, whatever its quiet time.
  `202 {"queued": bool}`; `false` when a filing at the end was already queued.

### Collect

- **`POST /v1/collect`** (scope `collect`): the desktop collector's batch of passive records —
  browser history, a folder index, AI-chat exports. Body `{"records": [...]}`, 1–500 records;
  each record `{"kind": "visit"|"file"|"chat", "key" (1–500), "title"? (≤ 500), "location"?
  (≤ 2000), "text"? (≤ 8000), "at" (RFC 3339), "meta"? (object ≤ 4 KiB)}`. A bad kind or field,
  or a duplicate `(kind, key)` within one batch, is a `400` naming `records[i]` and the field.
  Records are stored sensitive by default, never filed, keyed by `(client, kind, key)`:
  sending a record again updates it only when its content changed. Answer `200
  {"inserted", "updated", "unchanged"}` — no intake, no job, no model call. This route alone
  carries a 2 MiB body limit (the rest of the API keeps 256 KiB); through a proxy, keep batches
  ≤ 900 KiB or set `client_max_body_size 2m` (nginx defaults to 1 MiB).
- **`GET /v1/collect/settings`** (scope `collect`): the collector's own settings, read live from
  the stored settings section (settings.md, "Collector settings"). Answer `200
  {"firefox"?: {...}, "folders"?: {...}}` — at least one member, copied as stored. `404
  {"error": "not found"}` when the client has no section or both members are missing: the
  collector reads that as "use my file". The call log carries the number of members returned.

Your own view of the stored records is `letopis passive`: `stats` counts them per
client and kind; `forget --client <name> [--kind visit|file|chat] [--location <x>]` prints
how many records match and writes nothing without `--yes`; with `--yes` it first writes the
rows to `<data_dir>/passive-forgotten/<UTC timestamp>.jsonl`, then deletes them; `restore
<file>` puts a forgotten file's rows back.

### Voice

The desktop push-to-talk helper records the microphone while a key is
held and sends the audio to the hub. The recording becomes an
ordinary `App` capture in your one chat conversation (`app:owner`), so the
transcript, the receipt and the answer also appear on the chat page.

- **`POST /v1/voice`** (scope `voice`): body: the raw audio bytes, `Content-Type`
  `audio/*` (parameters cut; anything else is `400 {"error": "the body must be audio"}`);
  an empty body is `400 {"error": "the recording is empty"}`; `?duration=<secs>` is
  optional, a finite float 0–600 (else `400 {"error": "duration must be 0 to 600
  seconds"}`); at most 12 MiB (`413` over). Answer `201 {"capture", "after"}`: `after`
  is the conversation's highest `seq` read **before** the capture was taken, so the
  caller polls from it and sees everything that follows. Optional header
  `Idempotency-Key` (1–200 characters): the same key with the same audio saves one recording;
  the same key with other audio is a new recording. This route alone carries a 12 MiB body limit (the rest of the API keeps
  256 KiB).
- **`GET /v1/voice/{capture}?after=<seq>`** (scope `voice`, `after` defaults to 0):
  where the recording stands. The capture must exist **and** be an `App` capture — a
  `voice` client cannot probe other captures, so they are the same `404` as an unknown
  id. Answer `200 {"status": "pending|enriched|filed|checked|failed", "transcript",
  "messages": [{"seq", "text"}], "seq"}`: `transcript` is the capture's
  `enrichment.transcript` (`null` until the job has transcribed it); `messages` are the
  your chat's `Out` rows with `seq > after` and from the capture's own time on, at
  most 20, oldest first, text only. `seq` is the highest returned (or `after`).
  **Sensitivity:** `transcript` and `messages` are filled only when the client
  is trusted; an untrusted `voice` client gets the status, `null` and `[]` — the helper
  then notifies only "sent".

## The call log

Every authenticated call (including an unknown path, as `unmatched`) is recorded per client:
time, matched route, status and result count. MCP tool calls are logged as `mcp:{tool}`.
`letopis client list` shows each client's last call.

## MCP

`/mcp` is a Streamable HTTP MCP server behind the same bearer token and trust rule. Tools:

| Tool | Does |
|---|---|
| `letopis_search` | `query`, `limit` (1-20, default 8): numbered lines, each with its id. |
| `letopis_history` | `query`, `kind?`, `since?`, `until?`, `limit` (1-20, default 10): the saved history — browser visits, files and AI-chat exports; trusted clients only, dated lines. |
| `letopis_item` | `id`: one item in full. |
| `letopis_page` | `id` (`me` is your own page): the page text. |
| `letopis_upcoming` | `days` (1-31, default 7): what is coming up, overdue under its own heading. |
| `letopis_profile` | Your standing profile (`no profile yet` when empty). |
| `letopis_remember` | `text` (1-8000): save your words as a capture. Each call is a new write; the MCP session id (cleaned to the session charset) is the capture's session. |
| `letopis_plugin_tools` | The plugin tools this client may call (scope `read`), one line each; `[not running]` marks a stopped plugin. |
| `letopis_plugin_call` | `plugin`, `tool`, `args` (object): the same call and checks as the API route; errors are tool errors. |
| `letopis_capture_status` | `id`: where a remembered text stands and the items it filed. |

`Host` is checked against `[api] allowed_hosts` (names, or `host:port`; a name without a port
matches any port). The default is the loopback names (`localhost`, `127.0.0.1`, `::1`), which
protects a local server from DNS rebinding; add the name a client uses to reach it (for example
`letopis.example.com`).

## Configuration

```toml
[api]
listen = "0.0.0.0:8790"        # inside the container; compose maps it to 127.0.0.1 only
recall_floor = 0.55            # 0.0-1.0, lowest cosine similarity recalled unasked
session_idle_minutes = 15      # 1-720
allowed_hosts = ["letopis.example.com"] # default: localhost, 127.0.0.1, ::1
```

See `deploy/letopis.toml.example`. The Hermes side is in
`integrations/hermes/letopis/README.md`.
