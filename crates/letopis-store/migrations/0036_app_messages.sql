-- The web chat's messages. Writers take an advisory lock so `seq` follows commit order.

CREATE SEQUENCE app_messages_seq;

CREATE TABLE app_messages (
    id         BIGSERIAL PRIMARY KEY,
    seq        BIGINT NOT NULL DEFAULT nextval('app_messages_seq'),
    channel    TEXT NOT NULL CHECK (channel LIKE 'app:%'),
    direction  TEXT NOT NULL CHECK (direction IN ('in', 'out')),
    text       TEXT NOT NULL DEFAULT '',
    buttons    JSONB NOT NULL DEFAULT '[]',
    lines      JSONB NOT NULL DEFAULT '[]',
    images     JSONB NOT NULL DEFAULT '[]',
    reactions  TEXT[] NOT NULL DEFAULT '{}',
    reply_to   BIGINT,
    at         TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX app_messages_channel_seq ON app_messages (channel, seq);
