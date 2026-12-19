CREATE INDEX llm_calls_status_search ON llm_calls (
    status, created_at_ms,
    CAST(replace(replace(lower(
        model_id || char(0) || call_id || char(0) ||
        CASE WHEN instr(call_id, 'model-test-') = 1 THEN '' ELSE conversation_id END
    ), 'ſ', 's'), 'K', 'k') AS BLOB)
);

CREATE INDEX cursor_official_status_search ON cursor_run_traces (
    status, received_at_ms,
    CAST(replace(replace(lower(
        COALESCE(model_id, 'Cursor') || char(0) || 'cursor:' || request_id || char(0) ||
        COALESCE(conversation_id, request_id)
    ), 'ſ', 's'), 'K', 'k') AS BLOB)
) WHERE route = 'cursor_official';
