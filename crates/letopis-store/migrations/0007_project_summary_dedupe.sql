-- A rejected project summary no longer blocks a later one for the same items.

DROP INDEX proposals_dedupe;
CREATE UNIQUE INDEX proposals_dedupe ON proposals (kind, evidence_key)
    WHERE state IN ('open', 'deferred')
       OR (state = 'rejected' AND kind <> 'project_summary');
