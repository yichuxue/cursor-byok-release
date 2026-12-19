ALTER TABLE llm_calls ADD COLUMN has_measured_tokens INTEGER GENERATED ALWAYS AS (
    CASE WHEN total_tokens >= 0 OR output_tokens >= 0 OR fresh_input_tokens IS NOT NULL
              OR (input_tokens IS NULL AND (cache_read_tokens >= 0 OR cache_write_tokens >= 0))
         THEN 1 ELSE 0 END
) VIRTUAL;
ALTER TABLE llm_calls ADD COLUMN has_cache_hit_data INTEGER GENERATED ALWAYS AS (
    fresh_input_tokens IS NOT NULL AND cache_read_tokens IS NOT NULL
) VIRTUAL;
ALTER TABLE llm_calls ADD COLUMN has_estimated_cost INTEGER GENERATED ALWAYS AS (
    estimated_cost_usd IS NOT NULL
) VIRTUAL;

CREATE INDEX llm_calls_metric_created ON llm_calls (
    created_at_ms DESC, has_measured_tokens, has_cache_hit_data, has_estimated_cost
);
