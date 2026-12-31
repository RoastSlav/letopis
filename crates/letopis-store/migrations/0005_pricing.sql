-- Where a model call's cost came from; NULL when it got no price.

ALTER TABLE model_calls
    ADD COLUMN cost_source TEXT
    CHECK (cost_source IS NULL OR cost_source IN
        ('provider_reported', 'provider_list', 'litellm', 'manual', 'local', 'unpriced'));
