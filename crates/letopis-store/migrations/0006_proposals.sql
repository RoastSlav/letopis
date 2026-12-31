-- Proposals the user decides on. An open, deferred or rejected one is never offered twice.

CREATE TABLE proposals (
    id           UUID PRIMARY KEY,
    kind         TEXT NOT NULL CHECK (kind IN ('link', 'contradiction', 'stale', 'project_summary')),
    summary      TEXT NOT NULL CHECK (length(btrim(summary)) > 0 AND char_length(summary) <= 300),
    evidence     JSONB NOT NULL DEFAULT '[]',
    evidence_key TEXT NOT NULL,
    change       JSONB NOT NULL,
    basis        JSONB NOT NULL DEFAULT '{}',
    sensitivity  TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    state        TEXT NOT NULL DEFAULT 'open'
                 CHECK (state IN ('open', 'accepted', 'rejected', 'deferred', 'stale')),
    created_at   TIMESTAMPTZ NOT NULL,
    decided_at   TIMESTAMPTZ,
    source_run   UUID
);
CREATE INDEX proposals_state_created ON proposals (state, created_at);
CREATE UNIQUE INDEX proposals_dedupe ON proposals (kind, evidence_key)
    WHERE state IN ('open', 'deferred', 'rejected');
