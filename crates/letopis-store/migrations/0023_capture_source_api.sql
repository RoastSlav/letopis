-- Capture sources for assistant apps using the API.

ALTER TABLE captures DROP CONSTRAINT captures_source_check;
ALTER TABLE captures
    ADD CONSTRAINT captures_source_check CHECK (source IN
                ('discord', 'cli', 'import', 'api', 'api_note'));
