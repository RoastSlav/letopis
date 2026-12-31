# Letopis hub: the Discord bot, job worker and scheduler in one process.
#
# Build (on the server):
#   docker build -t letopis:latest .
# Memory-tight machines: cap cargo's parallelism, for example
#   docker build --build-arg CARGO_BUILD_JOBS=2 -t letopis:latest .

# ---- build stage ---------------------------------------------------------------
FROM rust:1.100-slim-bookworm AS build

# Optional cap on cargo's parallel jobs, passed through to cargo as the
# CARGO_BUILD_JOBS environment variable. Empty (the default) means "cargo's own
# default"; cargo rejects an empty value, so the build steps below unset it when
# it is empty.
ARG CARGO_BUILD_JOBS=

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# Manifests first, so the dependency build below stays cached until a manifest
# changes; the real sources come after.
COPY Cargo.toml Cargo.lock ./
COPY xtask/Cargo.toml ./xtask/Cargo.toml
COPY crates ./crates

# Dummy sources so every workspace member resolves. The real sources copied
# below replace them; only the letopis crates are then recompiled, the
# dependencies stay cached. A crate with a src/main.rs gets a dummy main;
# the rest get an empty lib.
RUN set -eux; \
    if [ -z "${CARGO_BUILD_JOBS:-}" ]; then unset CARGO_BUILD_JOBS; fi; \
    for dir in crates/*/; do \
        mkdir -p "${dir}src"; \
        if [ -f "${dir}src/main.rs" ]; then \
            printf 'fn main() {}\n' > "${dir}src/main.rs"; \
        fi; \
        if [ -f "${dir}src/lib.rs" ]; then \
            : > "${dir}src/lib.rs"; \
        fi; \
    done; \
    mkdir -p xtask/src; \
    printf 'fn main() {}\n' > xtask/src/main.rs; \
    cargo build --release -p letopis -p letopis-finance --locked

# Real sources: rebuild only what changed. COPY keeps the context's (older)
# mtimes, and cargo only rebuilds when a source is newer than the dummy build
# above, so touch the files to make cargo see them as changed.
COPY crates ./crates
RUN set -eux; \
    find crates -type f -exec touch {} +; \
    if [ -z "${CARGO_BUILD_JOBS:-}" ]; then unset CARGO_BUILD_JOBS; fi; \
    cargo build --release -p letopis -p letopis-finance --locked

# ---- runtime stage ---------------------------------------------------------------
FROM debian:bookworm-slim

# ffmpeg for voice notes and attachments; the Codex CLI is bundled
# for the codex provider.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl \
    && curl -fsSL https://github.com/openai/codex/releases/latest/download/codex-x86_64-unknown-linux-musl.tar.gz \
       | tar -xz -C /usr/local/bin \
    && mv /usr/local/bin/codex-x86_64-unknown-linux-musl /usr/local/bin/codex \
    && chmod +x /usr/local/bin/codex \
    && apt-get purge -y --auto-remove curl \
    && rm -rf /var/lib/apt/lists/*

COPY --from=build /src/target/release/letopis /usr/local/bin/letopis

# The finance plugin ships in the image (setup guide: docs/finance.md): the hub finds it
# under plugins.dir; command[0] resolves inside the plugin's own folder. /src exists only
# in the build stage, so both files are copied out of it; COPY makes the directories.
COPY --from=build --chmod=0755 /src/target/release/letopis-finance /usr/lib/letopis/plugins/finance/letopis-finance
COPY --from=build --chmod=0644 /src/crates/letopis-finance/plugin.toml /usr/lib/letopis/plugins/finance/plugin.toml

# uid 1000 — the first user on most hosts — so the data and codex folders stay owned by it.
RUN useradd -u 1000 -m letopis \
    && mkdir -p /data /home/letopis/.codex \
    && chown letopis /data /home/letopis/.codex
USER letopis

# The HTTP API and the web UI (documentation only; the compose file maps them to 127.0.0.1).
EXPOSE 8790 8791

ENV LETOPIS_CONFIG=/config/letopis.toml
CMD ["letopis", "serve"]
