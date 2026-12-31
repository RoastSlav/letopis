# Letopis

[![CI](https://github.com/RoastSlav/letopis/actions/workflows/ci.yml/badge.svg)](https://github.com/RoastSlav/letopis/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/RoastSlav/letopis)](https://github.com/RoastSlav/letopis/releases)
[![Documentation](https://img.shields.io/badge/docs-book-blue)](https://roastslav.github.io/letopis/)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

A self-hosted personal assistant and second brain. Send it messages, voice notes and images; it
files them into tasks, events, notes, people and projects in your own PostgreSQL database, and
answers questions about them.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/home-dark.png">
  <img alt="The web UI's home page" src="docs/images/home.png">
</picture>

## Features

- Chat through Discord, Telegram or the built-in web chat, with voice notes and images
- A web UI to browse, edit and search everything, with a full change log and undo
- Daily summaries, reminders and nightly tidying
- Your choice of model: any OpenAI-compatible endpoint, or the Codex CLI
- Sensitive items only reach models and clients you trust
- HTTP API and MCP server, plugins, and a Markdown (Obsidian) export
- Desktop helpers for push-to-talk and for collecting browser history and documents

## Quick start

You need Docker, a Discord bot and a model endpoint.

```sh
git clone https://github.com/RoastSlav/letopis && cd letopis
export LETOPIS_HOME=~/letopis-data
mkdir -p "$LETOPIS_HOME"/{data,config,pg,secrets,codex}
docker build -t letopis:latest .
cp deploy/letopis.toml.example "$LETOPIS_HOME/config/letopis.toml"
```

Then set your Discord user id and model in the configuration and start the stack, as described in
the [installation guide](https://roastslav.github.io/letopis/install.html).

## Documentation

The [documentation](https://roastslav.github.io/letopis/) covers installation, daily use,
configuration and troubleshooting.

Prebuilt Linux x86_64 binaries are on the
[releases page](https://github.com/RoastSlav/letopis/releases).

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and
[ARCHITECTURE.md](ARCHITECTURE.md).

## License

[MIT](LICENSE)
