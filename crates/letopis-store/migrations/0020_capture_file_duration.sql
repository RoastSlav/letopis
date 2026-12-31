-- Voice attachment duration in seconds.

ALTER TABLE capture_files
    ADD COLUMN IF NOT EXISTS duration_secs double precision;
