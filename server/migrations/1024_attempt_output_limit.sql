ALTER TABLE llm_call_attempts ADD COLUMN max_output_tokens INTEGER
    CHECK (max_output_tokens IS NULL OR (
        typeof(max_output_tokens) = 'integer' AND max_output_tokens BETWEEN 1 AND 2147483647
        AND send_state IN ('send_started', 'response_received')
    ));
