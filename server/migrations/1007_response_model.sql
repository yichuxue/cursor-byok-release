ALTER TABLE llm_calls ADD COLUMN response_model_id TEXT
    CHECK (response_model_id IS NULL OR (
        length(response_model_id) BETWEEN 1 AND 256
        AND response_model_id NOT GLOB '*[^a-zA-Z0-9._/:@+-]*'
    ));
