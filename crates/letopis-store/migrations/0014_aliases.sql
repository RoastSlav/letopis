-- Other names an item goes by.

ALTER TABLE items ADD COLUMN aliases TEXT[] NOT NULL DEFAULT '{}';
