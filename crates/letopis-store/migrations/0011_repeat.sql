-- Recurring dates: the rule is stored, the next occurrence is computed.

ALTER TABLE items ADD COLUMN repeat JSONB;
