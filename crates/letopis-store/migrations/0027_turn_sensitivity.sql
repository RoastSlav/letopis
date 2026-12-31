-- Conversation turns carry a sensitivity.

ALTER TABLE turns ADD COLUMN sensitivity TEXT NOT NULL DEFAULT 'normal'
    CHECK (sensitivity IN ('normal', 'sensitive'));
