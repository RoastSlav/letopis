# Troubleshooting

Start with the log and the status:

```sh
docker compose -f deploy/compose.yml logs --tail 100 hub
```

and `/status` in chat.

## The hub does not start

| Message | Fix |
|---|---|
| `set discord.owner_id (your Discord user id: …)` | Put your Discord user id in `[discord]` |
| `set telegram.owner_id …` | Set it, or remove `[telegram]` |
| `missing section [speech]` (or another name) | Add the section; start from the example file |
| `set LETOPIS_HOME` (from compose) | Export `LETOPIS_HOME` or put it in `.env` |
| `master.key` is a directory | Compose started before the key existed. Stop, remove the directory, create the key ([Installing](../install.md), step 6), start |
| Permission errors on `/data` | `sudo chown -R 1000:1000 "$LETOPIS_HOME"` |
| Database migration error after going back to an older image | Migrations only go forward; see [Backup and upgrade](../setup/backup.md) |

## The bot is silent

- Discord closes the connection: enable the **Message Content** intent.
- Check that `owner_id` is *your* id. Messages from anyone else are ignored.
- The bot must share a server with you.

## Messages get ⚠️

`I saved this but couldn't file it: …` means your words are stored and the model step failed. Read
the rest of the line: usually the provider is down, the sign-in expired (Codex: run
`codex login --device-auth` again, step 5 of [Installing](../install.md)) or the budget cap refused
the call. It is tried again.

`I couldn't answer that right now` is the same for a question.

## Voice notes fail

`the voice transcription failed`: check `speech.url` (the full `/audio/transcriptions` address) and
`speech.model`. `I couldn't hear anything in that voice message` means the recording had no speech.

## "N saved messages were never processed"

```sh
letopis captures unprocessed          # list them
letopis captures unprocessed --queue  # process them
```

## The web UI

- **"The login is not set up yet."** Run `letopis web init` on the server.
- **"Too many tries. Try again at …"** Five failed logins lock it for 15 minutes.
- **Login does not stick.** The cookie needs HTTPS. Use a reverse proxy ([The web UI](../web.md)).
- **Codes are refused.** Check the clock on the server and the phone.
- **Lost the password or authenticator.** `letopis web reset` on the server.

## Helpers and plugins

- `letopis-desk status` and `letopis-collect status` show what is queued and the last error.
- A plugin runs only when it is **enabled and approved**; after an update its program changed, so
  approve it again with `letopis plugin approve`.

## Still stuck?

Open an issue with the version, the command or message, and the relevant log lines. **Remove
tokens, ids and personal text first.**
