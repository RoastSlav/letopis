-- Every undo and redo row names the change it undid.

ALTER TABLE change_log ADD COLUMN undoes_change UUID;

CREATE INDEX change_log_undoes_change ON change_log (undoes_change) WHERE undoes_change IS NOT NULL;

UPDATE change_log u SET undoes_change = t.id
FROM change_runs ur, change_log t
WHERE ur.id = u.run_id AND ur.kind = 'undo'
  AND (t.run_id = (ur.undoes->>'run')::uuid OR t.id = (ur.undoes->>'change')::uuid)
  AND t.op_index = u.op_index
  AND t.op->>'op' = u.op->>'op'
  AND t.item_id IS NOT DISTINCT FROM u.item_id
  AND t.collection_id IS NOT DISTINCT FROM u.collection_id
  AND t.page_id IS NOT DISTINCT FROM u.page_id;

UPDATE change_log r SET undone_at = NULL
FROM change_log u, change_log v
WHERE u.undoes_change = r.id AND v.undoes_change = u.id
  AND r.undoes_change IS NULL AND u.undone_at IS NOT NULL AND v.undone_at IS NULL
  AND r.op->>'op' IN ('update', 'remove', 'merge_topics', 'update_page', 'set_owner', 'create_page');
