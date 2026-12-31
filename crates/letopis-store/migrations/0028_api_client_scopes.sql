-- API client scopes.

ALTER TABLE api_clients ADD COLUMN scopes TEXT[] NOT NULL DEFAULT '{read,write}';
