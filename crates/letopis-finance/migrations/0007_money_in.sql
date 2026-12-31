-- The money-in step's bookkeeping on a row: `''` (never qualified), `pending` (qualifies,
-- the host has not taken the capture yet) or `sent` (the host took it).
ALTER TABLE transactions ADD COLUMN money_in_state TEXT NOT NULL DEFAULT '';
