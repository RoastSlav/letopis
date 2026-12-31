# Environment variables

| Variable | Used by | Meaning |
|---|---|---|
| `LETOPIS_CONFIG` | `letopis` | Path of the configuration file (the image sets `/config/letopis.toml`) |
| `LETOPIS_<SECTION>_<KEY>` | hub | Replaces a scalar that is already set in the file or the stored settings, such as `LETOPIS_SCHEDULE_MORNING=09:00`. It cannot reach `providers`, `roles`, `reasoning`, `plugins` or `collector` |
| `LETOPIS_HOME` | compose | The folder holding data, configuration, database and secrets |
| `POSTGRES_PASSWORD` | compose | The database password |
| `LETOPIS_DATABASE_URL` | hub | Read by `url = "env:LETOPIS_DATABASE_URL"` |
| `DISCORD_BOT_TOKEN` | hub | Read by `token = "env:DISCORD_BOT_TOKEN"` |
| `LETOPIS_NTFY_TOPIC`, `LETOPIS_NTFY_TOKEN` | hub | Read by the `[ntfy]` example |
| `LETOPIS_URL`, `LETOPIS_API_TOKEN` | Hermes plugin | See [Hermes](../setup/hermes.md) |
| `LETOPIS_TEST_DATABASE_URL` | tests | See [Building from source](../project/building.md) |

Any `env:NAME` reference in the configuration reads the variable you name.
