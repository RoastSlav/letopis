-- Settings with their history, and sealed secrets.

CREATE TABLE IF NOT EXISTS settings (
    section    TEXT PRIMARY KEY,
    value      JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    updated_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS settings_history (
    id      UUID PRIMARY KEY,
    section TEXT NOT NULL,
    before  JSONB,
    after   JSONB,
    at      TIMESTAMPTZ NOT NULL,
    by      TEXT NOT NULL,
    undoes  UUID REFERENCES settings_history (id)
);

CREATE INDEX IF NOT EXISTS settings_history_at ON settings_history (at DESC);

CREATE TABLE IF NOT EXISTS secrets (
    name       TEXT PRIMARY KEY CHECK (name ~ '^[a-z0-9_]{1,64}$'),
    nonce      BYTEA NOT NULL,
    ciphertext BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);
