-- Store the USD rates in effect when a call was registered. Older rows have
-- no evidence of their original rates and remain unpriced.
ALTER TABLE llm_calls ADD COLUMN input_per_million REAL;
ALTER TABLE llm_calls ADD COLUMN output_per_million REAL;
ALTER TABLE llm_calls ADD COLUMN cache_read_per_million REAL;
ALTER TABLE llm_calls ADD COLUMN cache_write_per_million REAL CHECK (
    (input_per_million IS NULL AND output_per_million IS NULL
     AND cache_read_per_million IS NULL AND cache_write_per_million IS NULL)
    OR (
        MIN(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million) >= 0
        AND MAX(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million)
            <= 1.7976931348623157e308 / 9223372036854775807 / 4
    ) IS TRUE
);

ALTER TABLE llm_calls ADD COLUMN fresh_input_tokens INTEGER GENERATED ALWAYS AS (
    CASE WHEN input_tokens >= 0 AND COALESCE(cache_read_tokens, 0) >= 0
              AND COALESCE(cache_write_tokens, 0) >= 0 THEN
        CASE WHEN request_type = 'anthropic' THEN input_tokens
             WHEN input_tokens - COALESCE(cache_read_tokens, 0) >= COALESCE(cache_write_tokens, 0)
             THEN input_tokens - COALESCE(cache_read_tokens, 0) - COALESCE(cache_write_tokens, 0)
        END
    END
) VIRTUAL;
ALTER TABLE llm_calls ADD COLUMN estimated_cache_cost_usd REAL GENERATED ALWAYS AS (
    CASE WHEN fresh_input_tokens IS NOT NULL AND output_tokens >= 0
         THEN (COALESCE(cache_read_tokens, 0) * cache_read_per_million
             + COALESCE(cache_write_tokens, 0) * cache_write_per_million) / 1000000.0 END
) VIRTUAL;
ALTER TABLE llm_calls ADD COLUMN estimated_cost_usd REAL GENERATED ALWAYS AS (
    (fresh_input_tokens * input_per_million + output_tokens * output_per_million) / 1000000.0
      + estimated_cache_cost_usd
) VIRTUAL;
ALTER TABLE llm_calls ADD COLUMN estimated_saved_cost_usd REAL GENERATED ALWAYS AS (
    CASE WHEN estimated_cost_usd IS NOT NULL
         THEN COALESCE(cache_read_tokens, 0) * MAX(0, input_per_million - cache_read_per_million) / 1000000.0 END
) VIRTUAL;
