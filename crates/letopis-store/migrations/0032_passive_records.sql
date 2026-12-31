-- Passive records: browser history, folder index and chat exports. Searchable, never filed.

CREATE TABLE passive_records (
    id          UUID PRIMARY KEY,
    client      TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('visit', 'file', 'chat')),
    key         TEXT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    location    TEXT NOT NULL DEFAULT '',
    text        TEXT NOT NULL DEFAULT '',
    at          TIMESTAMPTZ NOT NULL,
    sensitivity TEXT NOT NULL DEFAULT 'sensitive' CHECK (sensitivity IN ('normal', 'sensitive')),
    meta        JSONB NOT NULL DEFAULT '{}',
    created_at  TIMESTAMPTZ NOT NULL,
    updated_at  TIMESTAMPTZ NOT NULL,
    search      TSVECTOR GENERATED ALWAYS AS
                (setweight(to_tsvector('simple',
                    regexp_replace(coalesce(title, ''), '[^[:alnum:]]+', ' ', 'g')), 'A') ||
                 setweight(to_tsvector('simple',
                    regexp_replace(coalesce(text, ''), '[^[:alnum:]]+', ' ', 'g')), 'C')) STORED,
    UNIQUE (client, kind, key)
);
CREATE INDEX passive_records_search ON passive_records USING GIN (search);
CREATE INDEX passive_records_kind_at ON passive_records (kind, at DESC);
