-- Channel references carry their platform. Safe to run twice.

UPDATE captures SET channel = 'discord:' || channel WHERE channel ~ '^[0-9]+$';
UPDATE turns SET channel = 'discord:' || channel WHERE channel ~ '^[0-9]+$';
UPDATE jobs
SET payload = jsonb_set(payload, '{source,channel}', to_jsonb('discord:' || (payload->'source'->>'channel')))
WHERE state = 'queued' AND payload->'source'->>'channel' ~ '^[0-9]+$';
UPDATE jobs
SET payload = jsonb_set(payload, '{receipt,message,channel}', to_jsonb('discord:' || (payload->'receipt'->'message'->>'channel')))
WHERE state = 'queued' AND payload->'receipt'->'message'->>'channel' ~ '^[0-9]+$';
