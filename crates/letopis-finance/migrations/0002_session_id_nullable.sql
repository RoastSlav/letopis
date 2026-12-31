-- The bank session id is cleared once the bank has been told the session is over, so it
-- must be nullable. Add-copy-drop-rename keeps every row and the foreign keys that point at
-- `connections` (dropping the table would cascade into `account_links`).
ALTER TABLE connections ADD COLUMN session_id_new TEXT;
UPDATE connections SET session_id_new = session_id;
ALTER TABLE connections DROP COLUMN session_id;
ALTER TABLE connections RENAME COLUMN session_id_new TO session_id;
