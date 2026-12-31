# Instructions for coding agents

Letopis is a Rust workspace. Read `ARCHITECTURE.md` first: it has the crate layout and the rules
(R1–R14) every change follows. `CONTRIBUTING.md` says what a good change looks like.

## How to work a change

1. Read the code you are changing and its tests. The trait doc comments in `letopis-core` and the
   contract tests in `letopis-testkit` are the specification.
2. Work in small steps and run `cargo test -p <crate>` after each.
3. Before committing:
   ```bash
   cargo fmt --all
   cargo clippy -p <crate> --all-targets -- -D warnings
   cargo test -p <crate>
   ```
4. Work on a branch, never directly on `master`.
5. Report what you changed, which tests pass and anything you are unsure about.

## Hard rules

- **Touch only what the change needs.** Don't reformat or clean up code around it.
- **Never weaken a test to make it pass**, above all the contract tests in
  `letopis-testkit/src/contract/`. If a test looks wrong, say why.
- **Never change `crates/letopis-store/migrations/` files that are committed.** Add a new
  numbered file.
- **No `unwrap()`, `expect()`, `panic!`, `todo!`, `unimplemented!` or `dbg!` outside tests.**
  Return errors (`thiserror` enums in libraries). No `#[allow(...)]` without a comment why.
- **No `unsafe`.** No shell commands from code (`sh -c`); only argv vectors (R3).
- **Time comes from the `Clock` port** (R14), never `Timestamp::now()` or `SystemTime::now()`.
- **Files stay under 500 lines.** Split into modules before that.
- **Every public item gets a `///` doc comment.** Plain words, say what it does.
- **Comments, test names and commit messages describe the code.** No ticket or plan numbers,
  review notes or personal details.
- **No new dependencies** without agreeing on them first. Versions live only in the root `Cargo.toml`.

## When you are stuck

- Same error three times in a row: stop, re-read the trait's doc comment, and
  try a different approach. Don't loop on the same fix.
- A compile error in a crate unrelated to your change: report it.
- Unsure what a function should do: the doc comment on the trait in `letopis-core` and the
  contract tests are the specification. If they disagree or are silent, say so in the report.

## Useful commands

```bash
cargo check -p <crate>                 # fast feedback
cargo test -p <crate> <test_name>      # one test
cargo test -p <crate> -- --nocapture   # see output
cargo xtask arch-check                 # crate rules, file sizes, documentation links
cargo xtask ci                         # every gate, as CI runs it
```

**Database tests** need Postgres: `docker compose -f deploy/dev-compose.yaml up -d` and
`export LETOPIS_TEST_DATABASE_URL=postgres://letopis:letopis@127.0.0.1:55432/letopis`.
Without it, store tests print "skipped" and pass, which does **not** count as done for store
work.
