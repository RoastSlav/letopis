-- Rows with a bank entry reference have no fingerprint and no occurrence, so `occurrence`
-- must be nullable. SQLite cannot relax a column in place: rebuild the table (nothing
-- points at it) and keep every row.
CREATE TABLE transactions_new (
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
    occurrence              INTEGER,
    first_seen              TEXT NOT NULL,
    last_seen               TEXT NOT NULL,
    superseded_by           TEXT,
    raw_id                  TEXT,
    UNIQUE (account_id, entry_reference),
    UNIQUE (account_id, fingerprint, occurrence)
);
INSERT INTO transactions_new SELECT * FROM transactions;
DROP TABLE transactions;
ALTER TABLE transactions_new RENAME TO transactions;
CREATE INDEX transactions_account_booking ON transactions(account_id, booking_date);
