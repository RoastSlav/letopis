-- Who archived a page: the nightly run or the user.

ALTER TABLE pages ADD COLUMN archived_by TEXT CHECK (archived_by IN ('owner', 'dream'));
