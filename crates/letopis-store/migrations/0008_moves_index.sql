-- Index for finding items that moved out of a project.

CREATE INDEX change_log_before_project ON change_log ((before->>'project'), at)
    WHERE before IS NOT NULL;
