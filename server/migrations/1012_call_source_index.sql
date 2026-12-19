ALTER TABLE llm_calls ADD COLUMN history_source TEXT GENERATED ALWAYS AS (
    CASE
        WHEN instr(call_id, 'cursor-editor-') = 1 THEN 'cursor_editor'
        WHEN instr(call_id, 'cursor-agents-window-') = 1 THEN 'cursor_inference'
        WHEN instr(call_id, 'cursor-inference-') = 1 THEN 'cursor_inference'
        WHEN instr(call_id, 'model-test-') = 1 THEN 'model_test'
        WHEN instr(call_id, 'external-api:') = 1 THEN 'external_api'
        ELSE 'local_byok'
    END
) VIRTUAL;

CREATE INDEX llm_calls_source_created ON llm_calls (history_source, created_at_ms DESC, status);
