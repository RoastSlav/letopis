-- The finance plugin's store. Amounts are TEXT decimals, dates are TEXT ISO, ids are uuid text.

CREATE TABLE pending_auth (
    state       TEXT PRIMARY KEY NOT NULL,
    aspsp       TEXT NOT NULL,
    country     TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    valid_until TEXT NOT NULL
);

CREATE TABLE connections (
    id            TEXT PRIMARY KEY NOT NULL,
    provider      TEXT NOT NULL,
    aspsp         TEXT NOT NULL,
    country       TEXT NOT NULL,
    session_id    TEXT NOT NULL,
    status        TEXT NOT NULL,
    valid_until   TEXT,
    created_at    TEXT NOT NULL,
    authorised_at TEXT,
    notified_14   INTEGER NOT NULL DEFAULT 0,
    notified_7    INTEGER NOT NULL DEFAULT 0,
    notified_1    INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE accounts (
    id                  TEXT PRIMARY KEY NOT NULL,
    identity            TEXT NOT NULL UNIQUE,
    label               TEXT,
    name                TEXT NOT NULL,
    iban_masked         TEXT,
    iban_hash           TEXT,
    currency            TEXT NOT NULL,
    kind                TEXT,
    include_spending    INTEGER NOT NULL DEFAULT 1,
    include_net_worth   INTEGER NOT NULL DEFAULT 1,
    status              TEXT NOT NULL,
    created_at          TEXT NOT NULL
);

CREATE TABLE account_links (
    account_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    connection_id TEXT NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    uid           TEXT NOT NULL,
    linked_at     TEXT NOT NULL,
    unlinked_at   TEXT
);
CREATE INDEX account_links_account ON account_links(account_id);
CREATE INDEX account_links_connection ON account_links(connection_id);

CREATE TABLE raw_records (
    id          TEXT PRIMARY KEY NOT NULL,
    account_id  TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    provider_id TEXT,
    payload     TEXT NOT NULL,
    received_at TEXT NOT NULL,
    run_id      TEXT
);
CREATE INDEX raw_records_account ON raw_records(account_id);

CREATE TABLE balance_snapshots (
    id             TEXT PRIMARY KEY NOT NULL,
    account_id     TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    kind           TEXT NOT NULL,
    amount         TEXT NOT NULL,
    currency       TEXT NOT NULL,
    reference_date TEXT,
    fetched_at     TEXT NOT NULL,
    raw_id         TEXT
);
CREATE INDEX balance_snapshots_account ON balance_snapshots(account_id, fetched_at);

CREATE TABLE transactions (
    id                      TEXT PRIMARY KEY NOT NULL,
    account_id              TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    amount                  TEXT NOT NULL,
    currency                TEXT NOT NULL,
    status                  TEXT NOT NULL,
    booking_date            TEXT,
    value_date              TEXT,
    transaction_date        TEXT,
    counterparty            TEXT,
    counterparty_iban_hash  TEXT,
    description             TEXT,
    entry_reference         TEXT,
    fingerprint             TEXT,
    occurrence              INTEGER NOT NULL DEFAULT 0,
    first_seen              TEXT NOT NULL,
    last_seen               TEXT NOT NULL,
    superseded_by           TEXT,
    raw_id                  TEXT,
    UNIQUE (account_id, entry_reference),
    UNIQUE (account_id, fingerprint, occurrence)
);
CREATE INDEX transactions_account_booking ON transactions(account_id, booking_date);

CREATE TABLE sync_state (
    account_id     TEXT PRIMARY KEY NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    covered_until  TEXT,
    backfilled     INTEGER NOT NULL DEFAULT 0,
    continuation   TEXT,
    fetches_today  INTEGER NOT NULL DEFAULT 0,
    fetch_day      TEXT,
    paused_until   TEXT,
    last_success   TEXT,
    last_attempt   TEXT
);

CREATE TABLE sync_runs (
    id              TEXT PRIMARY KEY NOT NULL,
    started_at      TEXT NOT NULL,
    finished_at     TEXT,
    account_id      TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    outcome         TEXT NOT NULL,
    new_count       INTEGER NOT NULL DEFAULT 0,
    updated_count   INTEGER NOT NULL DEFAULT 0,
    unchanged_count INTEGER NOT NULL DEFAULT 0,
    error           TEXT
);

CREATE TABLE audit (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      TEXT NOT NULL,
    command TEXT NOT NULL,
    before  TEXT,
    after   TEXT
);
