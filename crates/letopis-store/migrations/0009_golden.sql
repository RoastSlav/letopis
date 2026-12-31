-- Run attribution (role and model) and golden test cases saved from corrections.

ALTER TABLE change_runs ADD COLUMN role TEXT;
ALTER TABLE change_runs ADD COLUMN model TEXT;

CREATE TABLE golden_cases (
    id           UUID PRIMARY KEY,
    kind         TEXT NOT NULL CHECK (kind IN ('filing', 'answer')),
    capture_text TEXT NOT NULL CHECK (length(btrim(capture_text)) > 0
                                      AND char_length(capture_text) <= 4000),
    conversation JSONB NOT NULL DEFAULT '[]',
    items        JSONB NOT NULL DEFAULT '[]',
    expected     JSONB NOT NULL,
    answer_note  TEXT CHECK (answer_note IS NULL OR char_length(answer_note) <= 300),
    sensitivity  TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    source_run   UUID UNIQUE,
    created_at   TIMESTAMPTZ NOT NULL
);
CREATE INDEX golden_cases_created ON golden_cases (created_at);
