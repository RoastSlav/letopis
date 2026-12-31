# Letopis server

This archive holds the hub (`letopis`), the finance plugin (`plugins/finance/`) and example
configuration.

- `letopis.example.toml` is for running the binary directly against your own PostgreSQL 17 with
  pgvector: copy it to `letopis.toml`, edit it, then `./letopis migrate` and `./letopis serve`.
- `deploy/` holds the files for Docker. The image is built from the source repository, not from
  this archive.

Installation, configuration and help: <https://roastslav.github.io/letopis/>
