# Building from source

You need Rust (the version pinned in `rust-toolchain.toml`), a C compiler, and for running it
`ffmpeg` and, with the default provider, the Codex CLI.

```sh
cargo build --release
```

The binaries `letopis`, `letopis-desk`, `letopis-collect` and `letopis-finance` land in
`target/release/`.

To run the hub without Docker, start PostgreSQL 17 with pgvector, then:

```sh
cp letopis.example.toml letopis.toml    # edit it
export LETOPIS_DATABASE_URL=… DISCORD_BOT_TOKEN=…
./target/release/letopis migrate
./target/release/letopis serve
```

## Tests

```sh
docker compose -f deploy/dev-compose.yaml up -d
export LETOPIS_TEST_DATABASE_URL=postgres://letopis:letopis@127.0.0.1:55432/letopis
cargo xtask ci
```

Without the database variable the store tests are skipped. The tests never call a real model or
service. Browser tests need Node and Playwright; set `LETOPIS_BROWSER_TESTS=1` to include them.

## This book

```sh
cargo install mdbook
mdbook serve --open
```
