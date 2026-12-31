-- Repairs captures whose status a word fix had set back, and records every change.
-- Undo: UPDATE captures c SET status = r.old_status
--       FROM capture_status_repairs r WHERE r.capture_id = c.id AND c.status = r.new_status;

CREATE TABLE IF NOT EXISTS capture_status_repairs (
    capture_id  UUID PRIMARY KEY,
    old_status  TEXT NOT NULL,
    new_status  TEXT NOT NULL,
    repaired_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

WITH proven AS (
    SELECT c.id, CASE
        WHEN c.imported_from IS NOT NULL
          OR EXISTS (SELECT 1 FROM change_runs r WHERE r.capture_id = c.id AND r.kind = 'check')
          OR EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'check_capture' AND j.state = 'done'
                     AND j.payload->>'capture' = c.id::text)
            THEN 'checked'
        WHEN EXISTS (SELECT 1 FROM change_runs r WHERE r.capture_id = c.id AND r.kind = 'filing')
          OR EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'process_capture' AND j.state = 'done'
                     AND j.payload->>'capture' = c.id::text)
            THEN 'filed'
        WHEN EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'process_capture' AND j.state = 'failed'
                     AND j.payload->>'capture' = c.id::text)
            THEN 'failed'
    END AS status
    FROM captures c
    WHERE c.status = 'enriched'
      AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'process_capture' AND j.state = 'queued'
                      AND j.payload->>'capture' = c.id::text)
), fixed AS (
    UPDATE captures c SET status = p.status FROM proven p
    WHERE c.id = p.id AND p.status IS NOT NULL
    RETURNING c.id, p.status
)
INSERT INTO capture_status_repairs (capture_id, old_status, new_status)
SELECT id, 'enriched', status FROM fixed
ON CONFLICT (capture_id) DO NOTHING;
