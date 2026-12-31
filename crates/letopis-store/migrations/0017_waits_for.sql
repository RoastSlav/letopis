-- An item can wait for another item.

ALTER TABLE links DROP CONSTRAINT links_relation_check;
ALTER TABLE links
    ADD CONSTRAINT links_relation_check CHECK (relation IN
                ('about', 'for', 'part_of', 'same_as', 'replaces', 'waits_for'));
