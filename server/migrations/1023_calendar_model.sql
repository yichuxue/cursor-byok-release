CREATE INDEX llm_calls_calendar_model
ON llm_calls(model_hash, created_at_ms, accounted_tokens, has_measured_tokens, incomplete_total)
WHERE model_hash IS NOT NULL;
