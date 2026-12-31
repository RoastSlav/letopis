# Letopis collector

The desktop collector (`letopis-collect`): runs on your desktop, reads local
sources — Firefox history and the configured folders (the document archive) — and
uploads passive records to the hub's `/v1/collect` over `https://letopis.example.com`. It never
touches the hub's database directly; everything goes through the API with a
`collect`-only token.

## Build and install

```sh
cargo build --release -p letopis-collect
mkdir -p ~/.local/bin
cp target/release/letopis-collect ~/.local/bin/
```

## Config

`~/.config/letopis/collect.toml` (override with `--config`):

```toml
hub = "https://letopis.example.com"
token = "file:~/.config/letopis/collect.token"
# ca_cert = "~/.config/letopis/letopis-ca.crt"   # only with a private certificate

[firefox]
enabled = true
exclude_hosts = ["bank.example"]
keep_query = false
```

`~` expands to `$HOME`. A literal token is refused: `token` must be a `file:<path>` or
`env:<NAME>` reference. `exclude_hosts` excludes a host and its subdomains on a label
boundary (`bank.example` excludes `online.bank.example`, not `mybank.example`); `keep_query = false`
drops the query string and fragment from stored URLs. Userinfo (`user:pass@`) is always
stripped before a URL is stored.

## Folders (the document archive)

`[folders]` is off unless the section is present:

```toml
[folders]
enabled = true
paths = ["~/Documents", "~/notes"]
exclude = ["build"]
max_files = 50000
follow_symlinks = false
text_extensions = ["md", "txt"]
```

The collector walks the paths read-only — it never changes a file — and sends each file's
path, name, size, time and, for `text_extensions` files (matched case-insensitively), the
beginning of its text. Only new or changed files (size or mtime) are sent again; removed
files are never deleted on the hub, and `status` counts tracked files that are gone
locally. `exclude` lists directory names skipped anywhere and replaces the defaults
(`.git`, `node_modules`, `target`, `.cache`); names starting with `.` are skipped below a
configured root. Two notes: a renamed file keeps its old key on the hub (records are keyed
by path), and changing `text_extensions` does not resend unchanged files.

## Settings from the hub

At the start of every `run` the collector asks the hub for its stored
`[collector.<client>]` section (`GET /v1/collect/settings`) and lets what the hub
says override the file's `[firefox]` and `[folders]` keys — `enabled`,
`exclude_hosts`, `keep_query`, and the folders' `enabled`, `paths`, `exclude`,
`max_files`, `follow_symlinks`, `text_extensions`. Absent keys keep the file's
value. Your machine-local choices — `hub`, `token`, `ca_cert`, the Firefox
`root` and `profile` — always stay in the file; a hub that sends them is refused
and its whole answer is ignored. An older hub without the route answers its own
404 — the JSON `{"error": "not found"}` — and the file is used as written.

A run that cannot learn its settings sends nothing: an unreachable hub, a refused
token, an invalid answer, or a 404 that is not the hub's own — a proxy that does
not forward the route answers a plain-text 404 of its own, and the run says "the
address answered, but not as Letopis: does the proxy forward
/v1/collect/settings?" — stops the run before any source is read, leaves the
state file as it is, and the next run tries again. `--dry-run` never sends
anything: on a settings failure it goes on with the local file and prints that the
hub's exclusions are not applied. `--no-hub-settings` runs with the local file
only, for both `run` and `run --dry-run`:

```sh
letopis-collect run --no-hub-settings
```

You change the hub side through the settings API — the client name is the
API client the token belongs to:

```sh
letopis settings set collector.<client>.firefox.exclude_hosts '["bank.example"]'
```

## Chat exports

Your own AI-chat questions and Discord messages belong in the searchable history
(not filed). `import` reads an **unpacked** export and sends one `chat` record per one of your
message — assistant replies are never stored:

```sh
letopis-collect import chatgpt ~/exports/chatgpt --dry-run   # counts only, no token
letopis-collect import chatgpt ~/exports/chatgpt             # a conversations*.json file or its folder
letopis-collect import claude ~/exports/claude               # conversations.json
letopis-collect import discord ~/exports/discord             # the package folder or its messages/ folder
```

`<path>` must be unpacked: a zip is refused with "unzip it first". There is no import
state — records are keyed by (client, kind, key), so re-importing the same export changes
nothing. Old Discord CSV packages are read too (quoted fields included). A JSON syntax
error aborts the file; the records already sent stay sent. A file repaired after an abort
can be imported again: records sent anew come back unchanged, so no doubles are made.

## Token

Create `~/.config/letopis/collect.token` holding the `collect`-scope token and keep it
private:

```sh
chmod 600 ~/.config/letopis/collect.token
```

The token is read at upload time only, trimmed, and never printed or logged. A 401 or
403 stops the run with "token rejected — check the collect scope".

## CA cert

With a private certificate, set `ca_cert` to your CA file (see the [web UI guide](https://roastslav.github.io/letopis/web.html)); a
public certificate needs none.

## Commands

```sh
letopis-collect run --dry-run   # counts and first hosts; sends nothing, writes no state
letopis-collect run             # uploads past the watermark
letopis-collect run --only folders   # just the folders source
letopis-collect status          # config, sources, watermarks, tracked files gone, last run
letopis-collect import chatgpt ~/exports/chatgpt --dry-run   # see "Chat exports"
```

State lives in `~/.local/state/letopis/collect.json`: per-source watermarks written
only after a batch was accepted, so a failed batch leaves them where the last accepted
one left them. Re-running is safe: the hub keys records by (client, kind, key), so an
accepted batch re-sent comes back unchanged.

## systemd (user session)

Copy both unit files into `~/.config/systemd/user/`, then:

```sh
systemctl --user daemon-reload
systemctl --user enable --now letopis-collect.timer
```

The service is `Type=oneshot` and runs `%h/.local/bin/letopis-collect run`; the timer
fires hourly with `Persistent=true` (a missed run happens at the next start) and
`RandomizedDelaySec=5min`.