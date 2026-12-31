# First run

## Check the bot

Send your bot a direct message:

1. `/status` shows what is stored and whether anything waits for the model.
2. Then say something: `buy milk and bread`. The message gets 👀 while it is processed and ✅ when
   it is filed, with a short receipt and an **Undo** button.

The bot answers only you. Messages from other people are ignored.

## Set up the web login

With `[web]` configured, create the login once:

```sh
docker compose -f deploy/compose.yml exec hub letopis web init
```

It asks for a password, then prints an authenticator key (add it to an authenticator app) and
eight recovery codes, **once**. Store them now.

The web UI needs HTTPS for its login, so put it behind a reverse proxy as shown in
[The web UI](web.md). The port is published on `127.0.0.1` only.

## Optional next steps

- [Models and providers](setup/models.md): a local fallback, or a second provider.
- [Settings and secrets](settings.md): move tokens out of files into the sealed store.
- [Channels](channels.md): add Telegram or ntfy.
- [Backup](setup/backup.md): set it up before you depend on your data.
