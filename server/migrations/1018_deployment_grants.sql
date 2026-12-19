ALTER TABLE llm_call_attempts ADD COLUMN deployment_grant_id INTEGER
    CHECK (deployment_grant_id IS NULL OR (
        typeof(deployment_grant_id) = 'integer' AND deployment_grant_id > 0
        AND channel_grant_id IS NULL
    ));
