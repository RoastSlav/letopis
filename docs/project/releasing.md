# Releasing

A release is a `v*` tag. The `Release` workflow builds the files and publishes them.

1. Set the version in `Cargo.toml` (`[workspace.package]`) and run `cargo check` so `Cargo.lock`
   follows.
2. Add a `## [x.y.z] - date` section to `CHANGELOG.md`; it becomes the release notes.
3. Merge to `master` with CI green.
4. Tag and push: `git tag vx.y.z && git push origin vx.y.z`.

## Building the files yourself

```sh
cargo xtask dist
```

It needs Podman or Docker (the binaries are built in a Debian bookworm container) and `mdbook`.
The result is in `target/dist/`:

| File | Contents |
|---|---|
| `letopis-<version>-x86_64-linux-server.tar.gz` | `letopis`, the finance plugin, example configuration, compose file |
| `letopis-<version>-x86_64-linux-desktop.tar.gz` | `letopis-desk`, `letopis-collect`, their guides and example configuration |
| `letopis-<version>-docs.tar.gz` | This book, to read offline |
| `SHA256SUMS` | Checksums of the archives |
