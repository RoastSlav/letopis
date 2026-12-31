-- Money moving between the owner's own accounts is neither income nor spending: `transfer`
-- marks such rows once an own `iban_hash` is known; the totals leave them out.
ALTER TABLE transactions ADD COLUMN transfer INTEGER NOT NULL DEFAULT 0;
