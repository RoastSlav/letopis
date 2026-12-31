# Settings and secrets

Where Letopis settings live, how the layers merge, and every command that reads or changes
them. Channels (Discord, Telegram, home list) are in [channels.md](channels.md); the HTTP
API clients and their scopes are in [api.md](api.md).

## The layers

Settings come from three places, merged in this order of precedence: **env > database > file**.

- **File** — the config file (`LETOPIS_CONFIG`, `letopis.toml` by default). It holds the
  bootstrap keys (below) and, until you move them, everything else.
- **Database** — sections stored per section (`letopis settings set`, `letopis settings
  import`), deep-merged over the file. Secrets are sealed with the master key; the config
  refers to them as `secret:<name>`.
- **Environment** — `LETOPIS_<SECTION>_<KEY>` replaces a scalar (integer, float, bool,
  string) that is already set in the file or the stored settings — a key that is not
  there is ignored — for example `LETOPIS_SCHEDULE_MORNING=09:00`. The override cannot
  reach the nested sections (`reasoning`, `providers`, `roles`), `plugins` or
  `collector`.

Every section is shown in `deploy/letopis.toml.example`.

### Bootstrap keys

The hub needs some keys before it can reach the database, so they live in the file only and
the settings commands refuse to store them in the database:

`database.url`, `secrets.master_key`, `general.data_dir`, `vault.dir`, `api.listen`,
`web.listen`, `plugins.dir`.

Everything else may move to the database — see "Moving a file into the database" below.

## Secrets and the master key

Secrets (tokens, API keys) are never literal in the database: the file holds a reference —
`env:NAME`, `file:/path` or `secret:<name>`. `secret:<name>` reads the value stored in the
database, sealed with the master key. A secret's value is never printed or logged.

```
letopis secret init-key <path>      # create the master key (owner-readable only) and print the [secrets] lines to add; needs no database
letopis secret set <name>           # store a secret; the value comes from stdin (piped whole, or a hidden prompt on a terminal)
letopis secret list                 # the stored names and when they were last stored; never values
letopis secret rm <name> [--force]  # delete a secret; refused while the config still refers to it as secret:<name>
```

The master key is a bootstrap key: create it with `init-key`, point `[secrets] master_key`
at it with a `file:` (or `env:`) reference, never `secret:`. In the Docker setup the compose
file mounts it read-only at `/run/secrets/letopis_master_key` ([Installing](install.md)).

## The settings commands

Each command reaches the database through the bootstrap only, so it works while the stored
settings are broken. Every change is logged with who made it and its before-image.

```
letopis settings list               # one line per section with where it comes from: file, db or db+file
letopis settings get [path]         # the effective value as TOML (a path like schedule.morning); secrets show their reference, never their value
letopis settings set <path> <value> # e.g. letopis settings set schedule.morning 07:00
letopis settings unset <path>       # remove a stored key; the file's value (if any) shows again
letopis settings import [--dry-run] # store each non-bootstrap file section that has no database row yet
letopis settings history [--limit N] # the latest changes, newest first
letopis settings undo <id>          # undo one change, named by the end of its id (6+ characters, as history shows it)
letopis settings apply              # ask the running hub to restart and use the stored settings
```

A value is read as TOML when it is one (`3`, `true`, `'["a"]'`), otherwise taken as text
(`07:00`). `set` and `unset` name a key inside a section (`schedule.morning`), not a whole
section.

**Applying.** A stored change takes effect when the hub restarts. `letopis settings apply`
(or `/settings apply` in Discord) asks the running hub to restart: within ~10 s when it is
idle, otherwise once its running jobs finish (at most 10 minutes; a job still running then
is cancelled and retried after its lease). Captures that arrive during the wait stay queued
and are processed after the restart. Every change that writes ends with
"run 'letopis settings apply' to use it".

**Last good.** If the stored sections fail to load, the hub and the CLI fall back to the
last good stored settings and say so on stderr ("using the last good ones"). If neither the
stored settings nor the file load, commands stop with the error — only `letopis migrate`
still runs, because it reads the bootstrap only.

## Collector settings

The desktop collector asks the hub for its own settings every run
(`GET /v1/collect/settings`, [api.md](api.md)): one place to edit, history and undo for
free through the settings log, one source for every machine. The section is
`[collector.<client>]`, `<client>` an API client name; every key is optional — an absent
key leaves the decision to the collector's own file:

```toml
[collector.laptop.firefox]
enabled = true
exclude_hosts = ["bank.example"]
keep_query = false

[collector.laptop.folders]
enabled = true
paths = ["~/Documents", "~/notes"]
exclude = [".git", "build"]
max_files = 50000
follow_symlinks = false
text_extensions = ["md", "txt"]
```

Set a key like any setting — the whole layered config is validated when a write happens,
so a bad value is refused at its path:

```
letopis settings set collector.laptop.firefox.exclude_hosts '["bank.example"]'
```

`folders.enabled = true` needs a non-empty `paths` in the same section. The Firefox `root`
and `profile` are machine-local: they stay in the collector's own file and are refused
here. Every change is logged and undoable like any setting, and the page for it is in the
web UI. The route reads the settings live from the database, so `settings apply` is not
needed for them — and only stored settings are served, never ones in the hub's own file: a
`collector.*` that lives only in the config file is validated like any section but is not
served until `letopis settings import` moves it into the database. The collector picks a change up on its next run.

## The search backend

`[search]` is optional: without it the answer has no `web_search` tool. `backend` picks the
kind — `"provider"`, the Codex CLI's built-in web search:

```toml
[search]
backend = "provider"
# binary = "codex"          # default: codex
# model = "..."             # optional: a specific model for the CLI
# timeout_secs = 60         # default: 60
```

or `"api"`, a search API — `"brave"` needs `api_key` (a secret reference), `"searxng"` needs
`base_url`:

```toml
[search]
backend = "api"
api = "brave"               # or "searxng"
api_key = "secret:brave_key"
# base_url = "..."          # required for searxng; an optional Brave override
# timeout_secs = 10         # default: 10
```

## Money and card limits

What model spending may cost and how many asking cards you get:

```toml
[budget]
monthly_usd = 20.0          # the soft monthly number; a warning fires at 80% of it
hard_cap = false            # opt-in: cloud calls refused once the month is over
background_reserve = 0.2    # the share kept for interactive work: background roles
                            # stop at monthly_usd × (1 − background_reserve)

[attention]                 # asking cards per local day, across all surfaces
daily_total = 8
proposal_max = 3            # of them, proposals
review_max = 5              # and review cards

[pricing]
litellm = true              # download the public LiteLLM price list daily
# litellm_url = "..."       # default: the public list's raw URL

[pricing.manual."<provider>/<model>"]
input_per_mtok = 0.5        # a manual price, USD per million tokens
output_per_mtok = 2.0
```

## /settings in Discord

The same commands from the bot: `/settings show [section]`, `/settings set key value`,
`/settings history`, `/settings undo id`, `/settings apply`. Secrets are set on the server,
never in chat. `/status` shows what is stored and waiting; `/undo` takes back the newest
knowledge change (not a settings change — those are `/settings undo`).

## Other commands from the command line

- `letopis capture "<text>"` saves one capture; `--follow` runs the check step inline and
  prints what it changed and its question.
- `letopis ask "<question>"` answers a question; `--show-context` prints the answer's trace
  — the prompt as sent, the tool calls — before the answer.
- `letopis vocab list` and `letopis vocab remove <heard>` show the word fixes the quick pass
  learned and forget one.
- `letopis preview <review|morning|cards|pages|all> --at <local time> --confirm-db <db>`
  prints what you would see — the evening cards, the morning, the proposal cards,
  tonight's page candidates — with no model calls and nothing written.
- `letopis eval` runs the golden set through the quick pass and prints the score table; it
  calls real models and costs money.

## Trust: who may see sensitive data

Sensitive personal data (health, money, identity) may only go to a **trusted** model
provider or API client. Both trust decisions ask for confirmation and are logged.

- `letopis trust <name> --yes` — a model provider (as in `[providers.<name>]`) may receive
  sensitive personal data; without `--yes` it only prints the warning. `letopis untrust
  <name>` reverses it. In Discord: `/trust` (provider, confirm) and `/untrust`.
- A provider becomes trusted **only** this way: `letopis settings set` refuses a change
  that would newly trust a provider. A provider with `local = true` is trusted by default
  (its host must really be your own machine); `trusted = false` overrides.
- `letopis client trust <name> --yes` — an API client may be shown `Sensitive` items and
  pages; `letopis client untrust <name>` reverses it. An untrusted client gets the same 404
  it would for an unknown id. Clients and their scopes (`read`, `write`, `collect`, `voice`,
  `plugin:<name>`) are in [api.md](api.md).

## Sensitive items and embeddings

Raising an item to `Sensitive` drops its vectors — every model's, in the same transaction
as the raise. A vector is derived data, not your data: the drop is not a logged change
and `/undo` does not bring it back. An item lowered again is listed by the next embed job and
gets its vector from its current text. A copy already sent to the embeddings endpoint cannot
be recalled: raising an item does not take back what was already sent.

## Moving a file into the database

Once the hub runs, the config file can hold only the bootstrap keys:

1. Back the database up first (a dump). Every settings change is logged and undoable, but
   take the dump before moving anything.
2. Create the master key (`letopis secret init-key <path>`) and add the printed `[secrets]`
   lines to the file.
3. Move every literal secret in the file: `letopis secret set <name>` (the value from
   stdin), then change the file's value to `secret:<name>`.
4. `letopis settings import --dry-run`, then `letopis settings import` — each non-bootstrap
   section that has no database row is stored; a section holding a literal secret is
   skipped with a hint (do step 3 for it first).
5. Trim the file down to the bootstrap keys.
6. `letopis settings apply` — the hub restarts on the stored settings.
7. Check `/status` in Discord (or `letopis status`): the hub is up and the counts are there.
