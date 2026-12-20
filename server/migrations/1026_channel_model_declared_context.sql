ALTER TABLE channel_models
ADD COLUMN declared_context_window_tokens INTEGER
    CHECK (declared_context_window_tokens IS NULL
           OR (typeof(declared_context_window_tokens) = 'integer'
               AND declared_context_window_tokens >= 1
               AND declared_context_window_tokens <= 2147483647));
