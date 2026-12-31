# Backup, upgrade and moving

## What to back up

| What | Where |
|---|---|
| The database (everything you told it) | the `db` container |
| Files: audio and images | `$LETOPIS_HOME/data` |
| The configuration | `$LETOPIS_HOME/config` |
| The **master key** | `$LETOPIS_HOME/secrets/master.key` |

A database dump without the master key cannot unlock the stored secrets. Keep the key separately
from the dumps.

```sh
docker exec letopis-rs-db pg_dump -U letopis -d letopis | gzip > letopis-$(date +%F).sql.gz
gzip -t letopis-$(date +%F).sql.gz
```

The dump holds your private data in plain text: protect it.

## Upgrade

1. Back up, and tag the running image: `docker tag letopis:latest letopis:previous`.
2. Get the new source and build: `docker build -t letopis:latest .`
3. `docker compose -f deploy/compose.yml up -d`. The hub applies its migrations on start.
4. Watch the log and send `/status`.

Read the [changelog](../project/changelog.md) first.

## Roll back

Migrations only go forward: an older image refuses a newer database. To go back, stop the hub,
restore the dump you took into an empty database, tag the old image as `latest` and start again.
Anything captured after the dump is lost.

## Restore

```sh
docker compose -f deploy/compose.yml stop hub
docker exec letopis-rs-db dropdb --username=letopis letopis
docker exec letopis-rs-db createdb --username=letopis letopis
gunzip -c letopis-YYYY-MM-DD.sql.gz | docker exec -i letopis-rs-db psql -U letopis -d letopis
docker compose -f deploy/compose.yml start hub
```

`dropdb` deletes the current database. Check the dump first.

## Moving to another machine

1. On the old machine stop the hub (`docker compose -f deploy/compose.yml stop hub`), take a dump
   and copy the dump, `$LETOPIS_HOME` without `pg/`, and `deploy/.env` to the new machine.
2. There, build the image ([Installing](../install.md), step 3), adjust `LETOPIS_HOME` in
   `deploy/.env` and create an empty `$LETOPIS_HOME/pg`. Do not create a new master key.
3. Start the database only: `docker compose -f deploy/compose.yml up -d db`.
4. Load the dump: `gunzip -c letopis-YYYY-MM-DD.sql.gz | docker exec -i letopis-rs-db psql -U letopis -d letopis`
5. Start the rest: `docker compose -f deploy/compose.yml up -d`.
