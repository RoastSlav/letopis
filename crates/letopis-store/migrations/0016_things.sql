-- The thing kind: devices, tools and other possessions, with acquired and warranty dates.

ALTER TABLE items DROP CONSTRAINT items_kind_check;
ALTER TABLE items
    ADD CONSTRAINT items_kind_check CHECK (kind IN
                ('person', 'project', 'intention', 'task', 'event', 'decision',
                 'note', 'thing'));
ALTER TABLE items DROP CONSTRAINT items_status_check;
ALTER TABLE items
    ADD CONSTRAINT items_status_check CHECK (status IN ('open', 'done', 'achieved', 'dropped',
                'considering', 'decided', 'superseded', 'scheduled', 'happened', 'cancelled',
                'owned', 'lent', 'broken', 'sold', 'gone', 'removed'));
ALTER TABLE items ADD COLUMN acquired DATE;
ALTER TABLE items ADD COLUMN warranty_until DATE;
