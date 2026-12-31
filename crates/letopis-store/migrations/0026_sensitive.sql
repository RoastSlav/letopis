-- The value 'local_only' is renamed to 'sensitive'.

ALTER TABLE captures DROP CONSTRAINT IF EXISTS captures_sensitivity_check;
UPDATE captures SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE captures ADD CONSTRAINT captures_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE items DROP CONSTRAINT IF EXISTS items_sensitivity_check;
UPDATE items SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE items ADD CONSTRAINT items_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE model_calls DROP CONSTRAINT IF EXISTS model_calls_sensitivity_check;
UPDATE model_calls SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE model_calls ADD CONSTRAINT model_calls_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE collections DROP CONSTRAINT IF EXISTS collections_sensitivity_check;
UPDATE collections SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE collections ADD CONSTRAINT collections_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE proposals DROP CONSTRAINT IF EXISTS proposals_sensitivity_check;
UPDATE proposals SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE proposals ADD CONSTRAINT proposals_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE golden_cases DROP CONSTRAINT IF EXISTS golden_cases_sensitivity_check;
UPDATE golden_cases SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE golden_cases ADD CONSTRAINT golden_cases_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));

ALTER TABLE pages DROP CONSTRAINT IF EXISTS pages_sensitivity_check;
UPDATE pages SET sensitivity = 'sensitive' WHERE sensitivity = 'local_only';
ALTER TABLE pages ADD CONSTRAINT pages_sensitivity_check CHECK (sensitivity IN ('normal', 'sensitive'));
