-- A key per web chat message, so a resend is not lost or stored twice.

ALTER TABLE app_messages ADD COLUMN client_key TEXT;
ALTER TABLE app_messages ADD COLUMN handled_at TIMESTAMPTZ;

CREATE UNIQUE INDEX app_messages_channel_client_key
    ON app_messages (channel, client_key)
    WHERE client_key IS NOT NULL;
