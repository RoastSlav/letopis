# Requirements

## The server

- Linux with Docker 23 or newer (the supported way to run it). The image is built for x86_64.
- PostgreSQL 17 with pgvector. The supplied compose file includes it. The database must use the
  UTF-8 encoding and a collation other than `C` or `POSIX`.
- Memory: the hub itself is small. Building the image needs several GB; on a small machine pass
  `--build-arg CARGO_BUILD_JOBS=2`.

## Accounts and services

| Needed | For |
|---|---|
| A Discord bot | The required chat channel |
| A model provider: the Codex CLI on a subscription, or any OpenAI-compatible HTTP endpoint | Filing and answering |

## Optional

| Optional | Adds |
|---|---|
| A speech-to-text endpoint (OpenAI-compatible `/audio/transcriptions`) | Voice notes |
| An embeddings endpoint (OpenAI-compatible `/embeddings`) | Search by meaning |
| A Telegram bot | A second channel |
| An ntfy topic | Phone pushes |
| A reverse proxy with HTTPS | The web UI from other devices |
| An Enable Banking application | [Finance](finance.md) |
| A Linux desktop with PipeWire | [Push-to-talk](using/desk.md) and the [collector](using/collector.md) |

Models do not run inside Letopis. Point it at services you run or subscribe to, and remember that
a cloud service sees what you send it.
