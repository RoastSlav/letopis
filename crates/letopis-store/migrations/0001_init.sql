-- The first schema. Enums are TEXT with CHECK constraints, so a value can be added later.

CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE SCHEMA IF NOT EXISTS letopis;
SET search_path TO letopis, public;

CREATE TABLE captures (
    id            UUID PRIMARY KEY,
    source        TEXT NOT NULL CHECK (source IN ('discord', 'cli', 'import')),
    kind          TEXT NOT NULL CHECK (kind IN ('text', 'voice', 'image')),
    raw_text      TEXT NOT NULL DEFAULT '',
    said_at       TIMESTAMPTZ NOT NULL,
    channel       TEXT,
    imported_from TEXT,
    sensitivity   TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    transcript    TEXT,
    pages         JSONB NOT NULL DEFAULT '[]',
    images        JSONB NOT NULL DEFAULT '[]',
    status        TEXT NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'enriched', 'filed', 'checked', 'failed')),
    error         TEXT,
    saved_at      TIMESTAMPTZ NOT NULL,
    processed_at  TIMESTAMPTZ
);
CREATE INDEX captures_said_at ON captures (said_at DESC);
CREATE INDEX captures_status ON captures (status) WHERE status IN ('pending', 'failed');

CREATE TABLE capture_files (
    capture_id UUID NOT NULL REFERENCES captures (id),
    position   INT  NOT NULL,
    sha256     TEXT NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    mime       TEXT NOT NULL,
    name       TEXT,
    bytes      BIGINT NOT NULL,
    PRIMARY KEY (capture_id, position)
);

CREATE TABLE items (
    id          UUID PRIMARY KEY,
    kind        TEXT NOT NULL CHECK (kind IN
                ('person', 'project', 'intention', 'task', 'event', 'decision', 'note')),
    title       TEXT NOT NULL CHECK (length(btrim(title)) > 0 AND char_length(title) <= 120),
    body        TEXT NOT NULL DEFAULT '',
    url         TEXT,
    price       TEXT,
    status      TEXT NOT NULL CHECK (status IN ('open', 'done', 'achieved', 'dropped',
                'considering', 'decided', 'superseded', 'scheduled', 'happened', 'cancelled',
                'removed')),
    strength    TEXT CHECK (strength IN ('promised', 'planned', 'someday')),
    due         DATE,
    waiting_on  TEXT,
    project_id  UUID REFERENCES items (id),
    person_id   UUID REFERENCES items (id),
    provenance  TEXT NOT NULL CHECK (provenance IN ('stated', 'extracted', 'inferred', 'confirmed')),
    origin      TEXT NOT NULL CHECK (origin IN ('said', 'imported')),
    dormant     BOOLEAN NOT NULL DEFAULT FALSE,
    sensitivity TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    created_at  TIMESTAMPTZ NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL,
    search      TSVECTOR GENERATED ALWAYS AS
                (setweight(to_tsvector('simple', title), 'A') ||
                 setweight(to_tsvector('simple', body), 'B')) STORED,
    CHECK (strength IS NULL OR kind = 'intention'),
    CHECK (project_id IS NULL OR project_id <> id),
    CHECK (person_id IS NULL OR person_id <> id)
);
CREATE INDEX items_kind_status ON items (kind, status);
CREATE INDEX items_project ON items (project_id);
CREATE INDEX items_person ON items (person_id);
CREATE INDEX items_updated ON items (updated_at DESC);
CREATE INDEX items_due ON items (due) WHERE due IS NOT NULL;
CREATE INDEX items_search ON items USING GIN (search);
CREATE INDEX items_title_trgm ON items USING GIN (title gin_trgm_ops);

CREATE TABLE item_captures (
    item_id    UUID NOT NULL REFERENCES items (id),
    capture_id UUID NOT NULL REFERENCES captures (id),
    PRIMARY KEY (item_id, capture_id)
);
CREATE INDEX item_captures_capture ON item_captures (capture_id);

CREATE TABLE item_topics (
    item_id  UUID NOT NULL REFERENCES items (id),
    topic    TEXT NOT NULL CHECK (topic ~ '^[[:alnum:]]+(-[[:alnum:]]+)*$' AND char_length(topic) <= 40),
    position SMALLINT NOT NULL CHECK (position BETWEEN 0 AND 2),
    PRIMARY KEY (item_id, topic)
);
CREATE INDEX item_topics_topic ON item_topics (topic);

CREATE TABLE links (
    from_id    UUID NOT NULL REFERENCES items (id),
    to_id      UUID NOT NULL REFERENCES items (id),
    relation   TEXT NOT NULL CHECK (relation IN ('about', 'for', 'part_of', 'same_as', 'replaces')),
    provenance TEXT NOT NULL CHECK (provenance IN ('stated', 'extracted', 'inferred', 'confirmed')),
    created_at TIMESTAMPTZ NOT NULL,
    removed_at TIMESTAMPTZ,
    PRIMARY KEY (from_id, to_id, relation),
    CHECK (from_id <> to_id)
);

CREATE TABLE change_runs (
    id         UUID PRIMARY KEY,
    kind       TEXT NOT NULL CHECK (kind IN
               ('filing', 'check', 'tidy', 'word_fix', 'user', 'import', 'undo')),
    capture_id UUID REFERENCES captures (id),
    undoes     JSONB,
    at         TIMESTAMPTZ NOT NULL
);
CREATE INDEX change_runs_at ON change_runs (at DESC);

CREATE TABLE change_log (
    id        UUID PRIMARY KEY,
    run_id    UUID NOT NULL REFERENCES change_runs (id),
    op_index  INT  NOT NULL,
    item_id   UUID REFERENCES items (id),
    op        JSONB NOT NULL,
    before    JSONB,
    at        TIMESTAMPTZ NOT NULL,
    undone_at TIMESTAMPTZ
);
CREATE INDEX change_log_run ON change_log (run_id, op_index);
CREATE INDEX change_log_item ON change_log (item_id, at);

CREATE TABLE preferences (
    id         UUID PRIMARY KEY,
    text       TEXT NOT NULL CHECK (length(btrim(text)) > 0),
    capture_id UUID REFERENCES captures (id),
    created_at TIMESTAMPTZ NOT NULL,
    active     BOOLEAN NOT NULL DEFAULT TRUE
);

CREATE TABLE vocabulary (
    heard      TEXT PRIMARY KEY,
    right_form TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE turns (
    id         UUID PRIMARY KEY,
    channel    TEXT NOT NULL,
    speaker    TEXT NOT NULL CHECK (speaker IN ('user', 'bayun')),
    text       TEXT NOT NULL,
    capture_id UUID REFERENCES captures (id),
    at         TIMESTAMPTZ NOT NULL
);
CREATE INDEX turns_channel_at ON turns (channel, at DESC);

CREATE TABLE mentions (
    item_id    UUID NOT NULL REFERENCES items (id),
    capture_id UUID REFERENCES captures (id),
    at         TIMESTAMPTZ NOT NULL
);
CREATE INDEX mentions_item_at ON mentions (item_id, at DESC);
CREATE INDEX mentions_at ON mentions (at DESC);

CREATE TABLE embeddings (
    item_id    UUID NOT NULL REFERENCES items (id),
    model      TEXT NOT NULL,
    vector     vector NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (item_id, model)
);

CREATE TABLE jobs (
    id           UUID PRIMARY KEY,
    kind         TEXT NOT NULL,
    payload      JSONB NOT NULL DEFAULT '{}',
    run_at       TIMESTAMPTZ NOT NULL,
    unique_key   TEXT,
    attempts     INT NOT NULL DEFAULT 0,
    max_attempts INT NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    locked_until TIMESTAMPTZ,
    state        TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'done', 'failed')),
    last_error   TEXT,
    created_at   TIMESTAMPTZ NOT NULL,
    finished_at  TIMESTAMPTZ
);
CREATE INDEX jobs_due ON jobs (run_at) WHERE state = 'queued';
CREATE UNIQUE INDEX jobs_unique_live ON jobs (unique_key) WHERE unique_key IS NOT NULL AND state = 'queued';

CREATE TABLE model_calls (
    id            UUID PRIMARY KEY,
    role          TEXT NOT NULL,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    ok            BOOLEAN NOT NULL,
    error         TEXT,
    input_tokens  INT,
    output_tokens INT,
    cost_kind     TEXT NOT NULL CHECK (cost_kind IN ('free', 'micro_usd', 'subscription', 'unknown')),
    cost_micro_usd BIGINT,
    duration_ms   INT NOT NULL,
    sensitivity   TEXT NOT NULL CHECK (sensitivity IN ('normal', 'local_only')),
    at            TIMESTAMPTZ NOT NULL
);
CREATE INDEX model_calls_at ON model_calls (at DESC);

CREATE TABLE kv (
    key   TEXT PRIMARY KEY,
    value JSONB NOT NULL
);
