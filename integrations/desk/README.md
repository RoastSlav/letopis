# Letopis desk helper

The desktop push-to-talk helper (`letopis-desk`): records the microphone with
`pw-record` while a key is held, sends the recording to the hub's `/v1/voice` with a
`voice`-only token, and shows what the hub heard and answered in desktop notifications.
A Hyprland key that records while held works from every window and without a browser
tab. It never touches the hub's database directly; everything goes through the API.

## Build and install

```sh
cargo build --release -p letopis-desk
mkdir -p ~/.local/bin
cp target/release/letopis-desk ~/.local/bin/
```

`pw-record` and PipeWire need no setup: when PipeWire is running, `pw-record` records
the default input — the microphone. Nothing else has to be configured — the helper
never runs `wpctl` and never touches audio settings.

## Config

`~/.config/letopis/desk.toml` (override with `--config`):

```toml
hub = "https://letopis.example.com"
token = "file:~/.config/letopis/desk.token"
# ca_cert = "~/.config/letopis/letopis-ca.crt"   # only with a private certificate

[ptt]
min_seconds = 0.5
max_seconds = 300
notify = true
```

`~` expands to `$HOME`. A literal token is refused: `token` must be a `file:<path>` or
`env:<NAME>` reference, and the token value is read at upload time only — never
printed, never logged. `ca_cert` is optional: with a private certificate, point it at
your CA file (see the [web UI guide](https://roastslav.github.io/letopis/web.html)).

`[ptt]` is optional too: `min_seconds` (default 0.5) drops shorter recordings,
`max_seconds` (default 300, allowed 5–300) caps the recorder so a stuck key cannot
fill the runtime directory, and `notify` (default `true`) turns the desktop
notifications off.

## The client

Create the helper's API client on the hub, with only the `voice` scope:

```sh
letopis client add desk --trusted --scope voice
```

It prints the token once. Write it to the file the config names with `umask 077` and
`cat` — paste the token, then Ctrl+D. The token never enters the shell history, and
the file is private from the first byte. The helper does not manage tokens:

```sh
umask 077
cat > ~/.config/letopis/desk.token
chmod 600 ~/.config/letopis/desk.token
```

An existing file keeps its old mode: the `chmod 600` after writing is what makes it
private, not `umask` alone.

## Hyprland binds

Examples, not installed by the helper — add them to `hyprland.conf`; `hyprctl binds`
shows what is taken, so check first (the examples use SUPER ALT to stay clear of common bindings):

```text
bind  = SUPER ALT, V, exec, letopis-desk ptt start
bindr = SUPER ALT, V, exec, letopis-desk ptt stop
# or one key that toggles:
bind  = SUPER ALT, T, exec, letopis-desk ptt toggle
# the app window:
bind  = SUPER ALT, C, exec, chromium --app=https://letopis.example.com
```

Hold the key to record; release to stop, send and follow the hub's answer. The
transcript and the chat messages show up as notifications titled `Letopis`; an
untrusted client sees only "Sent".

## When sending failed

A recording is deleted only after the hub took it (a 201 whose body was read). When
sending fails — the hub unreachable, the token refused, the recording too large — the
recording stays in the outbox (`$XDG_STATE_HOME/letopis-desk/unsent`, else
`~/.local/state/letopis-desk/unsent`) and the notice says why. Send everything that
waited there, oldest first:

```sh
letopis-desk ptt resend
```

A recording that will not change by trying again (400, 413) is kept and named, and
`resend` goes on with the next; 401/403 and network failures stop the run. A
recording the hub took but the helper could not remove is named with the same text
`stop` uses — "It was sent, but \<path> could not be removed. Delete it yourself." —
and is never sent again: delete that file yourself. `ptt stop`
also resends what was left silently after its own upload, so a recording made while
the hub was away goes out by itself with the next one. `letopis-desk status` prints
whether a recording is running and how many recordings are unsent.

## Commands

```sh
letopis-desk ptt start    # start recording
letopis-desk ptt stop     # stop, send, follow the answer
letopis-desk ptt toggle   # stop when recording, start otherwise
letopis-desk ptt resend   # send every unsent recording, oldest first
letopis-desk status       # whether a recording is running, how many are unsent
```