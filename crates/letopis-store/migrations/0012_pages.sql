-- Standing pages: a question, its scope and blocks that cite items.

CREATE TABLE pages (
    id           UUID PRIMARY KEY,
    question     TEXT NOT NULL CHECK (length(btrim(question)) > 0 AND char_length(btrim(question)) <= 300),
    scope        JSONB NOT NULL,
    scope_key    TEXT NOT NULL,
    built_in     TEXT CHECK (built_in IN ('person', 'me')),
    sections     JSONB NOT NULL DEFAULT '[]',
    sensitivity  TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    archived     BOOLEAN NOT NULL DEFAULT FALSE,
    refreshed_at TIMESTAMPTZ,
    version      INTEGER NOT NULL DEFAULT 1,
    created_at   TIMESTAMPTZ NOT NULL,
    updated_at   TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX pages_scope ON pages (scope_key);
CREATE INDEX pages_archived ON pages (archived, updated_at DESC);

ALTER TABLE change_log ADD COLUMN page_id UUID;
CREATE INDEX change_log_page ON change_log (page_id);

ALTER TABLE change_runs DROP CONSTRAINT change_runs_kind_check;
ALTER TABLE change_runs
    ADD CONSTRAINT change_runs_kind_check CHECK (kind IN
               ('filing', 'check', 'tidy', 'word_fix', 'user', 'answer', 'import', 'undo', 'page'));

ALTER TABLE proposals DROP CONSTRAINT proposals_kind_check;
ALTER TABLE proposals
    ADD CONSTRAINT proposals_kind_check CHECK (kind IN
               ('link', 'contradiction', 'stale', 'project_summary', 'page'));
