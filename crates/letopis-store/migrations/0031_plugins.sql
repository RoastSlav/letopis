-- Plugin approvals by program hash, and plugins as a capture source.

CREATE TABLE plugin_approvals (
    name        TEXT PRIMARY KEY,
    sha256      TEXT NOT NULL,
    approved_at TIMESTAMPTZ NOT NULL
);

ALTER TABLE captures DROP CONSTRAINT captures_source_check;
ALTER TABLE captures
    ADD CONSTRAINT captures_source_check CHECK (source IN
                ('discord', 'telegram', 'cli', 'import', 'api', 'api_note', 'plugin'));
