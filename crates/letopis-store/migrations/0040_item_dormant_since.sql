-- When a dormant item was put aside.

ALTER TABLE items ADD COLUMN dormant_since TIMESTAMPTZ;
UPDATE items SET dormant_since = updated_at WHERE dormant;
