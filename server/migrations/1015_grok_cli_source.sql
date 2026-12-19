DROP INDEX llm_calls_source_created;
ALTER TABLE llm_calls DROP COLUMN history_source;

ALTER TABLE llm_calls ADD COLUMN history_source TEXT GENERATED ALWAYS AS (
    CASE
        WHEN instr(call_id, 'cursor-editor-') = 1 THEN 'cursor_editor'
        WHEN instr(call_id, 'cursor-agents-window-') = 1 THEN 'cursor_inference'
        WHEN instr(call_id, 'cursor-inference-') = 1 THEN 'cursor_inference'
        WHEN instr(call_id, 'model-test-') = 1 THEN 'model_test'
        WHEN instr(call_id, 'external-api:') = 1 THEN 'external_api'
        WHEN instr(call_id, 'agent-review-') = 1 AND selection_reason = 'invocation_model' THEN 'agent_review'
        WHEN instr(call_id, 'grok-cli-') = 1 AND selection_reason = 'invocation_model' THEN 'grok_cli'
        WHEN selection_reason = 'commit_setting' THEN 'git_commit'
        ELSE 'local_byok'
    END
) VIRTUAL;

CREATE INDEX llm_calls_source_created ON llm_calls (history_source, created_at_ms DESC, status);
