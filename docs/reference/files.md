# Ports, files and folders

## Ports

| Port | What | Published |
|---|---|---|
| 8790 | HTTP API (`/v1/…`) and MCP (`/mcp`) | `127.0.0.1` only |
| 8791 | Web UI | `127.0.0.1` only |
| 5432 | PostgreSQL | not published |

Do not publish them on your network. Use a reverse proxy with HTTPS; see [The web UI](../web.md).

## On the server

| Path (under `LETOPIS_HOME`) | Holds |
|---|---|
| `config/letopis.toml` | Configuration |
| `data/` | Audio, images, the Markdown vault and plugin data |
| `pg/` | The database files |
| `secrets/master.key` | The master key |
| `codex/` | The Codex sign-in |

Inside the container these are `/config`, `/data`, `/var/lib/postgresql/data` (in the database
container), `/run/secrets/letopis_master_key` and `/home/letopis/.codex`. Plugins shipped with the
image are in `/usr/lib/letopis/plugins`.

## On the desktop

| Path | Holds |
|---|---|
| `~/.config/letopis/desk.toml`, `desk.token` | Push-to-talk |
| `~/.config/letopis/collect.toml`, `collect.token` | Collector |
| `~/.local/state/letopis/collect.json` | What the collector has already sent |
| `~/.local/state/letopis-desk/unsent/` | Recordings not yet sent (or under `$XDG_STATE_HOME`) |
