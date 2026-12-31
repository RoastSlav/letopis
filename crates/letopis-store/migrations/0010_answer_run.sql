-- A run kind for price updates found while answering.

ALTER TABLE change_runs DROP CONSTRAINT change_runs_kind_check;
ALTER TABLE change_runs
    ADD CONSTRAINT change_runs_kind_check CHECK (kind IN
               ('filing', 'check', 'tidy', 'word_fix', 'user', 'answer', 'import', 'undo'));
