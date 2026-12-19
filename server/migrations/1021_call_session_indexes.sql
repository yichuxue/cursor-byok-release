CREATE INDEX llm_calls_session_created
ON llm_calls(conversation_id, created_at_ms DESC);

CREATE INDEX cursor_official_session_received
ON cursor_run_traces(conversation_id, received_at_ms DESC)
WHERE route = 'cursor_official';
