-- API clients and their call log. Only the token's hash is kept.

CREATE TABLE IF NOT EXISTS api_clients (
    id          UUID PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    token_hash  TEXT NOT NULL UNIQUE,
    trusted     BOOLEAN NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL,
    revoked_at  TIMESTAMPTZ
);

CREATE TABLE IF NOT EXISTS api_calls (
    id        BIGSERIAL PRIMARY KEY,
    client_id UUID NOT NULL REFERENCES api_clients (id),
    at        TIMESTAMPTZ NOT NULL,
    endpoint  TEXT NOT NULL,
    status    INTEGER NOT NULL,
    results   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS api_calls_client_at ON api_calls (client_id, at DESC);
