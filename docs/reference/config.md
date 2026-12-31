# Configuration keys

The configuration file is TOML: `letopis.toml` by default, `--config` or `LETOPIS_CONFIG` to name
another. `deploy/letopis.toml.example` is the starting point for Docker and `letopis.example.toml`
for a source build. Keys marked **file only** are needed before the database is reachable; all
others may instead be stored with [`letopis settings`](../settings.md).

A value marked *secret* is never written literally: use `env:NAME`, `file:/path` or `secret:NAME`.

## `[general]`

| Key | Meaning |
|---|---|
| `time_zone` | Your IANA zone, such as `Europe/Berlin` |
| `data_dir` (file only) | Where audio, images and plugin data live |

## `[database]`, `[secrets]`, `[vault]`

| Key | Meaning |
|---|---|
| `database.url` (file only) | PostgreSQL URL, *secret* |
| `secrets.master_key` (file only) | The key sealing stored secrets: a `file:` or `env:` reference |
| `vault.dir` (file only) | Where the Markdown (Obsidian) copy is written |

## `[discord]` (required)

| Key | Meaning |
|---|---|
| `token` | Bot token, *secret* |
| `owner_id` | Your Discord user id; must not be 0 |

## `[telegram]`, `[ntfy]`, `[channels]` (optional)

| Key | Meaning |
|---|---|
| `telegram.token` | Bot token, *secret* |
| `telegram.owner_id` | Your Telegram user id |
| `ntfy.url` | ntfy server |
| `ntfy.topic` | Topic, *secret*: anyone who knows it can read it |
| `ntfy.token` | Optional access token, *secret* |
| `channels.home` | Where unasked messages go, in order: `discord`, `telegram`, `app`. Default `["discord"]` |

## `[providers.<name>]`

| Key | Kind | Meaning | Default |
|---|---|---|---|
| `kind` | both | `codex` or `openai` | required |
| `model` | both | Model name | required for `openai` |
| `timeout_secs` | both | Per request | 180 |
| `trusted` | both | May receive sensitive data | `local` for `openai`, else false |
| `binary` | codex | The CLI to run | `codex` |
| `base_url` | openai | API base URL | required |
| `api_key` | openai | *secret* | none |
| `local` | openai | Free and private host | false |
| `reasoning` | openai | `qwen`, `openrouter` or `none` | `none` |
| `vision` | openai | Handles images | false |

## `[roles]`

Each is a list of provider names, tried in order: `quick_pass`, `check`, `chat`, `vision`, `tidy`.
Optional: `grader`, `rerank`, `mentions` (unset uses the `quick_pass` list).

## `[reasoning.<role>]`

| Key | Meaning |
|---|---|
| `max_output_tokens` | Cap for the reasoning attempt |
| `timeout_secs` | Time cap for it |

## `[schedule]` and `[dreaming]`

`[schedule]` and `[reasoning]` must be present (they may be empty); `[dreaming]` is optional.

| Key | Meaning | Default |
|---|---|---|
| `schedule.morning` | Morning message, local `HH:MM` | `08:30` |
| `schedule.morning_on_first_message` | Or with the reply to your first message | true |
| `schedule.evening_review` | Evening review | `19:00` |
| `dreaming.enabled` | Run the nightly job | true |
| `dreaming.quiet_start`, `quiet_end` | The window it runs in | `01:00`, `06:00` |
| `dreaming.max_model_calls` | Model calls per run | 20 |
| `dreaming.max_minutes` | Minutes per run | 60 |

## `[attention]`

How many cards with answer buttons you get per day.

| Key | Meaning | Default |
|---|---|---|
| `daily_total` | All asking cards | 8 |
| `proposal_max` | Of which proposals | 3 |
| `review_max` | Of which review cards | 5 |

## `[speech]` (required section) and `[embeddings]`

| Key | Meaning |
|---|---|
| `speech.url` | The full `/audio/transcriptions` URL |
| `speech.model` | Model name |
| `speech.api_key` | Optional, *secret* |
| `embeddings.base_url` | API base URL |
| `embeddings.model` | Model name |
| `embeddings.api_key` | Optional, *secret* |

## `[answer]` and `[search]`

| Key | Meaning | Default |
|---|---|---|
| `answer.context_tokens` | How much of your knowledge the answer prompt carries | 4096 |
| `search.backend` | `provider` (the Codex CLI's web search) or `api` | off |
| `search.binary`, `search.model` | For `provider` | `codex` |
| `search.api` | `brave` or `searxng` | |
| `search.base_url` | SearXNG address (required for it), or a Brave override | |
| `search.api_key` | Brave key, *secret* | |
| `search.timeout_secs` | | 60 (`provider`), 10 (`api`) |

## `[pricing]` and `[budget]`

| Key | Meaning | Default |
|---|---|---|
| `pricing.litellm` | Download the public LiteLLM price list daily | true |
| `pricing.litellm_url` | Where from | the LiteLLM repository |
| `pricing.manual` | Your prices: `"<provider>/<model>" = { input_per_mtok = …, output_per_mtok = … }` | none |
| `budget.monthly_usd` | Soft monthly budget; warns at 80% | 20 |
| `budget.hard_cap` | Refuse cloud calls past it | false |
| `budget.background_reserve` | Share kept for interactive work when capped | 0.2 |

## `[api]` and `[web]` (optional)

Without a section, that server does not start.

| Key | Meaning | Default |
|---|---|---|
| `api.listen` (file only) | Address of the HTTP API and MCP | required |
| `api.recall_floor` | Lowest similarity for unasked recall | 0.55 |
| `api.session_idle_minutes` | Quiet time before an assistant session is filed (1–720) | 15 |
| `api.allowed_hosts` | `Host` values `/mcp` accepts | loopback names |
| `web.listen` (file only) | Address of the web UI | required |

## `[plugins]`

| Key | Meaning |
|---|---|
| `plugins.dir` (file only) | Folder with one folder per plugin |
| `plugins.<name>.enabled` | Run it (it must also be approved) |
| `plugins.<name>.config` | The plugin's own settings |

## `[collector.<client>]`

Overrides the desktop collector of one API client; see [Settings](../settings.md).

| Key | Meaning |
|---|---|
| `firefox.enabled`, `firefox.exclude_hosts`, `firefox.keep_query` | Browser history |
| `folders.enabled`, `folders.paths`, `folders.exclude`, `folders.max_files`, `folders.follow_symlinks`, `folders.text_extensions` | Document folders |
