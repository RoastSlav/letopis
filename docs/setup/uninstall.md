# Uninstalling

**This deletes your data.** Take a [backup](backup.md) first if you may want it.

```sh
docker compose -f deploy/compose.yml down          # stop and remove the containers
docker rmi letopis:latest
sudo rm -r "$LETOPIS_HOME"                          # database, files, config and keys
```

Also remove what you set up around it:

- the bot in the Discord Developer Portal (and the Telegram bot);
- desktop helpers: `~/.local/bin/letopis-desk`, `~/.local/bin/letopis-collect`,
  `~/.config/letopis/`, `~/.local/state/letopis-desk/` (unsent voice recordings),
  `~/.local/state/letopis/`, any key bindings and user units;
- the reverse proxy block and certificate;
- the Hermes plugin folder and its sync units.

Data already sent to a model, speech or embeddings service stays with that service.
