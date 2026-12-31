-- A third speaker for conversation turns: an assistant app.

ALTER TABLE turns DROP CONSTRAINT turns_speaker_check;
ALTER TABLE turns
    ADD CONSTRAINT turns_speaker_check CHECK (speaker IN ('user', 'bayun', 'assistant'));
