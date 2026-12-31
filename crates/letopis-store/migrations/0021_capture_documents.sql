-- Text read from attached documents.

ALTER TABLE captures
    ADD COLUMN IF NOT EXISTS documents JSONB NOT NULL DEFAULT '[]'::jsonb;
