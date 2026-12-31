-- Collections: named sets of items. Membership changes go through the change log.

CREATE TABLE collections (
    id          UUID PRIMARY KEY,
    name        TEXT NOT NULL CHECK (length(btrim(name)) > 0 AND char_length(btrim(name)) <= 60),
    sensitivity TEXT NOT NULL DEFAULT 'normal' CHECK (sensitivity IN ('normal', 'local_only')),
    created_at  TIMESTAMPTZ NOT NULL
);
CREATE UNIQUE INDEX collections_name_ci ON collections (lower(btrim(name)));

CREATE TABLE collection_items (
    collection_id UUID NOT NULL REFERENCES collections (id) ON DELETE CASCADE,
    item_id       UUID NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    created_at    TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (collection_id, item_id)
);
CREATE INDEX collection_items_item ON collection_items (item_id);

ALTER TABLE change_log ADD COLUMN collection_id UUID;
CREATE INDEX change_log_collection ON change_log (collection_id);
