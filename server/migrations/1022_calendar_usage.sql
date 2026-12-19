ALTER TABLE llm_calls ADD COLUMN accounted_tokens INTEGER GENERATED ALWAYS AS (
    CASE WHEN total_tokens >= 0 THEN total_tokens ELSE CAST(
        COALESCE(fresh_input_tokens, 0)
        + CASE WHEN output_tokens >= 0 THEN output_tokens ELSE 0 END
        + CASE WHEN (fresh_input_tokens IS NOT NULL OR input_tokens IS NULL)
                    AND cache_read_tokens >= 0 THEN cache_read_tokens ELSE 0 END
        + CASE WHEN (fresh_input_tokens IS NOT NULL OR input_tokens IS NULL)
                    AND cache_write_tokens >= 0 THEN cache_write_tokens ELSE 0 END
    AS INTEGER) END
) VIRTUAL;

ALTER TABLE llm_calls ADD COLUMN incomplete_total INTEGER GENERATED ALWAYS AS (
    CASE WHEN total_tokens >= 0 OR (fresh_input_tokens IS NOT NULL AND output_tokens >= 0)
         THEN 0 ELSE 1 END
) VIRTUAL;

CREATE INDEX llm_calls_calendar_created
ON llm_calls(created_at_ms, accounted_tokens, has_measured_tokens, incomplete_total);

CREATE INDEX cursor_official_calendar_received
ON cursor_run_traces(received_at_ms) WHERE route = 'cursor_official';
