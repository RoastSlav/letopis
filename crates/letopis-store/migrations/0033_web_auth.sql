-- Web login: credentials, recovery codes and sessions.

CREATE TABLE web_auth (
    id              SMALLINT PRIMARY KEY CHECK (id = 1),
    password_hash   TEXT NOT NULL,
    last_totp_step  BIGINT,
    failed          INTEGER NOT NULL DEFAULT 0 CHECK (failed >= 0),
    locked_until    TIMESTAMPTZ,
    updated_at      TIMESTAMPTZ NOT NULL
);

CREATE TABLE web_recovery_codes (
    code_hash TEXT PRIMARY KEY
);

CREATE TABLE web_sessions (
    token_hash     TEXT PRIMARY KEY,
    created_at     TIMESTAMPTZ NOT NULL,
    last_seen_at   TIMESTAMPTZ NOT NULL,
    expires_at     TIMESTAMPTZ NOT NULL,
    stepup_until   TIMESTAMPTZ,
    show_sensitive BOOLEAN NOT NULL DEFAULT FALSE,
    csrf_token     TEXT NOT NULL
);
