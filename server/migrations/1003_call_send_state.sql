ALTER TABLE llm_calls ADD COLUMN send_state TEXT NOT NULL DEFAULT 'unknown'
    CHECK (send_state IN ('unknown', 'failed_before_send', 'send_started', 'response_received'));

UPDATE llm_calls SET send_state = 'response_received'
WHERE response_headers_at_ms IS NOT NULL OR http_status IS NOT NULL OR response_bytes > 0
   OR EXISTS (SELECT 1 FROM llm_call_response_chunks AS chunk WHERE chunk.call_id = llm_calls.call_id);
