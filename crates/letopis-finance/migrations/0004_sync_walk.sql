-- When the walk now in progress (or interrupted) began: rows last seen before it were not
-- returned by it.
ALTER TABLE sync_state ADD COLUMN walk_started TEXT;
