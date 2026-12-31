-- When an item was last mentioned because a new message touched it.

ALTER TABLE item_review ADD COLUMN nudged_at TIMESTAMPTZ;
