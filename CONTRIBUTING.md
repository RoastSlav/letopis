# Contributing

Thank you for your interest.

## Before you start

- For a bug, open an issue with steps to reproduce.
- For a feature or a larger change, open an issue first so we agree on the direction.
- Never include real personal data, tokens or keys in an issue, a test or a commit.

## Set up

See [Building from source](https://roastslav.github.io/letopis/project/building.html), and read
[ARCHITECTURE.md](https://github.com/RoastSlav/letopis/blob/master/ARCHITECTURE.md): the crate layout and the rules (R1–R14) every change follows.

## A good pull request

- One change, with a test that fails without it (documentation changes need none).
- `cargo xtask ci` passes with `LETOPIS_TEST_DATABASE_URL` set; without it the store tests are
  skipped.
- No `unwrap()`, `expect()` or `panic!` outside tests; no shell commands from code.
- Public items have `///` comments; files stay under 500 lines outside tests.
- No word lists or fixed categories for natural language: the model returns structured fields and
  the code validates them.
- Every change to the user's data is logged and undoable.
- Database migrations are never edited after they are merged; add a new one.
- Commit messages say what changed and why.

The tests never call a real model or service. Keep it that way.

## License

Contributions are accepted under the [MIT License](https://github.com/RoastSlav/letopis/blob/master/LICENSE).
