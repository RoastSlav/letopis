-- Every card with answer buttons, recorded when sent and answered when pressed.

CREATE TABLE asks (
    id                UUID PRIMARY KEY,
    surface           TEXT NOT NULL CHECK (surface IN ('review', 'proposal', 'event', 'fade', 'wait')),
    subject_item      UUID REFERENCES items (id) ON DELETE CASCADE,
    subject_proposal  UUID REFERENCES proposals (id) ON DELETE CASCADE,
    chat_message      TEXT,
    asked_at          TIMESTAMPTZ NOT NULL,
    answered_at       TIMESTAMPTZ,
    answer            TEXT,
    expires_at        TIMESTAMPTZ
);
CREATE INDEX asks_asked_at ON asks (asked_at);
CREATE INDEX asks_subject_item ON asks (subject_item) WHERE subject_item IS NOT NULL;
CREATE INDEX asks_subject_proposal ON asks (subject_proposal) WHERE subject_proposal IS NOT NULL;
