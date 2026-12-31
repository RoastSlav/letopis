-- Review state for the evening review. Bookkeeping, not part of the change log.

CREATE TABLE item_review (
    item_id       UUID PRIMARY KEY REFERENCES items (id) ON DELETE CASCADE,
    shown         INT NOT NULL DEFAULT 0 CHECK (shown >= 0),
    skips         INT NOT NULL DEFAULT 0 CHECK (skips >= 0),
    last_shown    TIMESTAMPTZ,
    snoozed_until TIMESTAMPTZ,
    background    BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at    TIMESTAMPTZ NOT NULL
);
