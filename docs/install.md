# Installing on a server

These steps run the hub and its database with Docker. You need a clone of the repository.

## 1. Create the Discord bot

1. In the Discord Developer Portal create an application and add a bot. Keep its token.
2. Under **Bot**, enable the **Message Content** intent. Without it Discord closes the connection.
3. Invite the bot to a server you are in.
4. Find your user id: in Discord turn on **Settings → Advanced → Developer Mode**, right-click your
   own name and choose **Copy User ID**.

## 2. Make the folders

Everything the stack stores lives in one folder outside the clone:

```sh
export LETOPIS_HOME=~/letopis-data
mkdir -p "$LETOPIS_HOME"/{data,config,pg,secrets,codex}
```

## 3. Build the image

```sh
docker build -t letopis:latest .
```

## 4. Write the configuration

```sh
cp deploy/letopis.toml.example "$LETOPIS_HOME/config/letopis.toml"
```

Edit at least:

- `[discord] owner_id`: the id you copied. The hub refuses to start while it is `0`.
- `[general] time_zone`.
- `[speech] url`: your speech-to-text endpoint. Keep the section even without one.
- `[web]`: uncomment its two lines to get the [web UI](web.md).

Choose a model provider as described in [Models and providers](setup/models.md). Every key is in
the [reference](reference/config.md).

## 5. Sign in to the model (Codex only)

Copy the `auth.json` of a machine that is already signed in:

```sh
cp ~/.codex/auth.json "$LETOPIS_HOME/codex/"
```

Or run the device flow once the hub is up (step 7):

```sh
docker compose -f deploy/compose.yml exec hub codex login --device-auth
```

## 6. Hand the folders over and create the master key

The container runs as user id 1000. If yours differs:

```sh
sudo chown -R 1000:1000 "$LETOPIS_HOME"
```

Create the key that seals stored secrets **before** starting the stack:

```sh
docker run --rm -v "$LETOPIS_HOME/secrets:/out" letopis:latest letopis secret init-key /out/master.key
```

Keep a copy of this key somewhere safe. Without it the stored secrets cannot be read.

## 7. Start

Compose reads its four variables from `deploy/.env`. Write them there once, so that every later
command finds them:

```sh
cat > deploy/.env <<EOF
LETOPIS_HOME=$LETOPIS_HOME
POSTGRES_PASSWORD=<db password>
LETOPIS_DATABASE_URL=postgres://letopis:<same password>@db:5432/letopis
DISCORD_BOT_TOKEN=<bot token>
EOF
chmod 600 deploy/.env
docker compose -f deploy/compose.yml up -d
```

The file holds secrets; it is ignored by git. The hub waits for the
database, applies its migrations and starts. Watch it:

```sh
docker compose -f deploy/compose.yml logs -f hub
```

Continue with the [first run](first-run.md).
