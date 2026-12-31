-- The web chat as a capture source.

ALTER TABLE captures DROP CONSTRAINT captures_source_check;
ALTER TABLE captures
    ADD CONSTRAINT captures_source_check CHECK (source IN
                ('discord', 'telegram', 'cli', 'import', 'api', 'api_note', 'plugin', 'app'));
