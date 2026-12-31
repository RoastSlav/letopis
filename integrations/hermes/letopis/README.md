# Letopis memory provider for Hermes

Makes Letopis Hermes's long-term memory: a standing profile in the system prompt, recalled
context before each reply, every turn stored, Hermes's own memory notes mirrored, and the tools
`letopis_search`, `letopis_item`, `letopis_page`, `letopis_upcoming` and `letopis_remember`.
Python standard library only (3.11+).

## Install

1. On the Letopis server: `letopis client add hermes` and keep the token it prints.
2. Copy this folder to `$HERMES_HOME/plugins/letopis` (one copy per Hermes profile).
3. In the profile's `.env` set
   - `LETOPIS_URL` (default `http://127.0.0.1:8790`)
   - `LETOPIS_API_TOKEN`
4. In the profile's `config.yaml` set `memory.provider: letopis`.
5. Restart the gateway.

Do not also give Hermes the Letopis MCP server; the plugin already provides the tools.

## Every agent

`integrations/hermes/sync-profiles.sh` gives Letopis to every Hermes profile (the default one and
each `profiles/<name>/` with a `config.yaml`), including profiles made later. Install the
three units in `deploy/hermes/` as user units (adjust the paths in the service to your clone) and enable the path unit and the timer
(`systemctl --user enable --now letopis-hermes-sync.path letopis-hermes-sync.timer`); the path
unit reacts to a new profile (the service waits 10 s for its `config.yaml`) and the timer (every
15 minutes) catches any profile it missed. Run the service once (`systemctl --user start
letopis-hermes-sync.service`). For each profile it:

- copies the plugin to `<home>/plugins/letopis/` when missing or different (never `tests/`);
- sets `memory.provider letopis` only when it is empty and the profile has never been set up
  (the marker file `<home>/.letopis-sync`); a profile that uses another provider, or was turned
  off with `hermes memory off` after its first setup, is left alone;
- gives the profile a Letopis client of its own (`hermes`, `hermes-<name>`) and writes
  `LETOPIS_URL` and `LETOPIS_API_TOKEN` to its `.env` (the old file is kept once as
  `.env.bak-letopis`). A cloned profile that copied another's token gets a new one, and its copied spool is moved
  to `letopis-spool.replaced-<date-time>/` (never deleted). Clone detection keeps the token with
  the profile met first (default, then names in order); once you know which profile was the
  clone, delete that moved-aside folder. Tokens are never printed.

It is safe to run again; a run with nothing to do says `no changes`. After a change it prints
`changes need: hermes gateway restart`, or restarts the gateway itself with `--restart` (the unit
does not). Settings by environment: `HERMES_ROOT`, `HERMES_BIN`, `LETOPIS_HUB`, `LETOPIS_URL`,
`PLUGIN_SRC` (required). To opt a profile out: `hermes -p <name> memory off` or choose another
provider; the sync then leaves it alone.

## Behaviour

- Writes (turns, memory notes, session end, `letopis_remember`) happen only in the primary
  agent context. Turns from other bots are not sent.
- Writes go through a spool at `$HERMES_HOME/letopis-spool/spool.jsonl`, retried with back-off while
  Letopis is down and resent on the next start. The spool and the turn counters live in
  `letopis-spool/`, outside the plugin's own `letopis/` folder, so `hermes profile create
  --clone` does not copy one profile's pending writes into another. Files an older version left
  in `$HERMES_HOME/letopis/` are moved over on the first start. Requests carry keys, so a resend is safe.
- A recall that takes longer than 0.8 s is skipped for that reply.

## Tests

`python3 -m unittest discover -s integrations/hermes/tests -t integrations/hermes` from the
repo root (also the `hermes-plugin` gate of `cargo xtask ci`). Hermes is not needed; the tests
use a stub of its `agent.memory_provider` module and a local fake server.
