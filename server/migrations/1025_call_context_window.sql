ALTER TABLE llm_calls ADD COLUMN context_window_tokens INTEGER
    CHECK (context_window_tokens IS NULL OR (
        typeof(context_window_tokens) = 'integer' AND context_window_tokens BETWEEN 1 AND 2147483647
    ));
