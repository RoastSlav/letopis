-- Proposals that two person items are the same person.

ALTER TABLE proposals DROP CONSTRAINT proposals_kind_check;
ALTER TABLE proposals
    ADD CONSTRAINT proposals_kind_check CHECK (kind IN
               ('link', 'contradiction', 'stale', 'project_summary', 'page', 'same_person'));
