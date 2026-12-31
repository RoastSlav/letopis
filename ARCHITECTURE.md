# Architecture

One process, the **hub** (`letopis serve`), and one PostgreSQL database with pgvector. The hub
runs the chat adapters, the job worker, the scheduler, the HTTP API and the web UI. Models,
speech-to-text and embeddings are external services reached over HTTP or a CLI.

```text
chat ──► chat adapter ──► engine.intake ──► store (the raw capture, first)
                                 │
                            job queue ──► enrich (speech, images, links)
                                             ──► quick pass ──► change set ──► store (+ change log)
                                             ──► check      ──► change set ──► store
                                             ──► answer (for a question)
```

## Crates

| Crate | Role | May depend on (internal) |
|---|---|---|
| `letopis-core` | Domain types, the change-set model, ports (traits), errors. **Pure: no I/O.** | none |
| `letopis-config` | Typed configuration: TOML + `LETOPIS_*` environment overrides, secret references, validation with paths. Plain data: the hub turns it into adapter settings | none |
| `letopis-store` | PostgreSQL adapters for the store ports: migrations, repositories, change-set application and undo, search, job queue | core |
| `letopis-llm` | Model providers (OpenAI-compatible HTTP, Codex CLI), the role router with fallbacks, embeddings, speech-to-text client | core |
| `letopis-fetch` | Page fetching and extraction: readable text, JSON-LD, Open Graph, prices; polite retries | core |
| `letopis-engine` | Application services: intake, enrichment, quick pass, check, answers, preferences and vocabulary, undo, ranking, review, tidy. Prompts live here. | core |
| `letopis-chat` | Discord gateway (twilight), the Telegram Bot API adapter, and the ntfy notifier | core |
| `letopis-vault` | One-way Obsidian Markdown export | core |
| `letopis-api` | HTTP API + MCP over the engine's services; the hub serves it | core, engine |
| `letopis-web` | Server-rendered web UI (layout, pages, health); the hub serves it on its own `[web]` listener | core, engine |
| `letopis-hub` | Runtime: wires adapters into engine services, the job worker, the scheduler | core, config, store, llm, fetch, engine, chat, vault, memory, plugin-sdk, api, web |
| `letopis` | The binary and CLI (`serve`, `migrate`, `capture`, `ask`, `eval`, `status`). Composition root. | core, config, hub, store |
| `letopis-memory` | The in-memory store: every store port behind one mutex — the golden-set runner's scratch store and the store contract's reference implementation | core |
| `letopis-plugin-sdk` | The plugin wire protocol (JSON-RPC lines) and manifest | none |
| `letopis-finance` | The finance plugin (Enable Banking, read-only): its own SQLite store, sync jobs and money tools. A plugin binary, run by the hub as a child process | plugin-sdk |
| `letopis-testkit` | Fakes for every port, a fake clock, fixtures. **Dev-dependency only.** | core, memory |
| `letopis-client` | Desktop client helpers shared by the collector and the desk: the token reference and its parsing, `~` expansion, token loading, the CA cert for a reqwest client | none |
| `letopis-collect` | Desktop collector: reads local sources (browser history, folders, chat exports) and sends them to `/v1/collect` | client |
| `letopis-desk` | Desktop push-to-talk helper: records the microphone with `pw-record` while a key is held, sends it to `/v1/voice`, shows the answer with `notify-send` | client |
| `xtask` | `arch-check` (these rules) and `ci`. **Dev-only.** | none |

**Rules**

- **R1 Dependency direction.** Internal dependencies must match the table. Adapters never depend
  on other adapters. Enforced by `cargo xtask arch-check`.
- **R2 Pure core.** `letopis-core` does no I/O and does not depend on `tokio`, `sqlx`, `reqwest`,
  `twilight-*` or `std::fs`/`std::net`/`std::process`. `letopis-engine` reaches the world only
  through ports; it may use `tokio` for tasks, channels and timeouts, nothing else.
- **R3 Process spawning.** Only `letopis-llm` (the Codex provider, through its `ProcessExecutor`),
  the hub's plugin host (`letopis-hub::plugins`) and the desktop helper `letopis-desk` (`pw-record`,
  `kill`, `notify-send`, fixed program names, argv only) may spawn processes. Argv only, no shell;
  plugins get a cleared environment.
- **R4 Testkit and xtask are dev-only.**
- **R5 Composition roots.** Only `letopis-hub` and `letopis` construct concrete adapters.
- **R6 Lints.** `[lints] workspace = true` everywhere. No `unsafe`. No `unwrap`, `panic!`,
  `todo!`, `unimplemented!`, `dbg!` outside tests. No `#[allow(...)]` without a comment saying why.
  Warnings fail CI.
- **R7 File size.** Non-test source files stay at or below 500 lines. Split modules instead.
- **R8 Errors.** Libraries define `thiserror` enums. `anyhow` only in `letopis` and `xtask`.
- **R9 Docs.** Every public item has a doc comment; every crate root has a `//!` saying its role.
- **R10 Dependencies.** Versions are declared once in `[workspace.dependencies]`. TLS is rustls only.
- **R11 Migrations** in `crates/letopis-store/migrations` are append-only once committed.
- **R12 The model never produces identifiers.** Prompts show items as a numbered list (`#1…#n`),
  and the engine maps numbers back to ids. The model never sees UUIDs, paths or URLs it may
  invent; URLs it returns must match ones it was shown.
- **R13 Model output is data.** Every model response is parsed into a typed struct and validated
  (known numbers, allowed kinds, length caps). An invalid response gets one repair attempt, then
  the step fails safely (the capture stays saved; the change log is untouched).
- **R14 Time comes from the `Clock` port**, never `SystemTime::now()` or `jiff::Timestamp::now()`
  outside adapters, so tests are deterministic.

## Main ideas

- **Capture first.** A message is saved as it arrived before any model sees it.
- **Change sets.** Knowledge changes only through a change set, applied atomically with a log of
  what was there before, so every change can be undone.
- **Ports.** The engine talks to the outside through traits in `letopis-core::ports`; the adapters
  implement them and `letopis-testkit` fakes them.
- **Jobs.** Slow work runs from a queue in PostgreSQL, with retries, so nothing is lost when a
  model is down.
- **Sensitivity.** Data and model calls carry a level; sensitive calls go to trusted providers only.
- **Prompts** are Markdown files in `crates/letopis-engine/prompts/`, covered by snapshot tests.

## Testing

`cargo xtask ci` runs formatting, clippy, the tests, the crate rules and, with
`LETOPIS_BROWSER_TESTS=1`, the browser tests. Store tests need `LETOPIS_TEST_DATABASE_URL`. No test
calls a real model or service.
