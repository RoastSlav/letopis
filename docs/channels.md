# Channels

Where Letopis talks to you: messages, slash commands and buttons work the same way on every
platform.

## The platforms

- **Discord** — the required platform. `[discord]` with `token` (a secret reference) and
  `owner_id` (your Discord user id: Developer Mode on, then right-click your name → Copy
  User ID). Everything works here:
  messages, voice notes, images, buttons, reactions, one-time (ephemeral) replies.
- **Telegram** — optional: the `[telegram]` section (setup below). No ephemeral replies;
  reactions are mapped; everything else is the same typed events. While a command or a
  button press is still being handled, the bot shows Telegram's "typing…" state — it
  starts half a second in and refreshes every four seconds.
- **ntfy** — one-way push not a conversation: time-critical messages
  also go there. `[ntfy]` with `url` (the ntfy server), `topic` — a secret: anyone with
  the topic can read it — and an optional `token` (an ntfy access token, also a secret).
- **The Letopis app (web chat)** — your own chat page in the web UI. One
  conversation, `app:owner`, served on the `[web]` listener: it needs that section, so with
  it the home can be `[channels] home = ["discord", "app"]`. Commands, buttons and Undo work
  exactly as on Discord — the same typed events, no second logic — and the whole history is
  kept in the database, never pruned by time. Voice notes, images, text and JSON/XML/YAML
  files upload from the chat page itself (guide: [web.md](web.md)).

## Home: where proactive messages go

Messages nobody asked for — the morning message, evening review cards, warnings — go to the
**home** list, `[channels] home`: platforms in the order they are tried; the first that takes
the message wins. Default: `["discord"]`. An entry must be a configured platform —
`"telegram"` only when `[telegram]` exists — and none twice. With Telegram set up:

```toml
[channels]
home = ["discord", "telegram"]
```

The setting is a normal settings section: keep it in the file or store it with
`letopis settings set`, then `letopis settings apply` (see [settings.md](settings.md)).

## Telegram setup

1. Create the bot with **BotFather** (`/newbot`) and keep its token.
2. Store the token as a secret — never as a literal in the file or in chat:

       letopis secret set telegram_token

   The value is read from stdin (piped whole, or a hidden prompt); it is never printed or
   logged.
3. Configure the section (in the file, or with `letopis settings set`):

   ```toml
   [telegram]
   token = "secret:telegram_token"
   owner_id = 0
   ```

4. Find your `owner_id`: send the bot a message, then read `from.id` of that message from
   the Bot API with the token:

       curl -s "https://api.telegram.org/bot<TOKEN>/getUpdates"

   Use that number for `owner_id` — a private chat with the bot has the same id.
5. Add `"telegram"` to `[channels] home` and restart the hub (`letopis settings apply`).

## What differs from Discord

- **No ephemeral replies.** A button press's answer shows to everyone when it is short: up
  to 200 characters with no buttons or pictures becomes the press's notice; anything longer
  is a normal message in the channel.
- **Reactions are mapped.** The engine's ✅ becomes 👌 and ⚠️ becomes 😢; an emoji Telegram
  does not allow is skipped. A reaction replaces the whole list on the message (the bot sets
  one at a time).
- **Messages are HTML.** Markdown is converted; a message longer than one is split into
  parts. An edit keeps its text and replaces the buttons.

## Messages that were never processed

A message that was saved but never queued (after a restore, for example) shows as unprocessed.
Messages whose processing failed are not listed; they show their own error.

`/status` (chat and the web status page) shows the count when there is any: "N saved
messages were never processed; see 'letopis captures unprocessed'". Nothing is processed
silently. `letopis captures unprocessed` lists them — id, when said, source, the first 60
characters; a sensitive capture's text stays out — and changes nothing; with `--queue` it
queues their normal job (same key, so twice is once). An old message is then filed with the
time it was said, like any late message, and that filing is logged and undoable as always.

## `/sensitivity`: lower one item's mark

The filing model marks items sensitive and only ever raises them. `/sensitivity` lists the
sensitive items numbered — titles only, never bodies, newest first — and `/sensitivity <n>
normal` asks to confirm for item `n` of that list. The confirm button lowers that item: one
logged, undoable change (the reason "lowered from chat"), the item's provenance untouched,
and an Undo button under the answer. The number is read again when it arrives, so the
question names the item that is at `n` now and the button holds the item, never the number.
Raising is not offered from chat; the web editor and a plan file move the level either way.
The answer is an interaction answer — ephemeral on Discord, a normal message on Telegram —
never sent to a channel with `tell`.
