CREATE TABLE llm_call_attempts (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    call_id TEXT NOT NULL REFERENCES llm_calls(call_id) ON DELETE CASCADE,
    attempt_index INTEGER NOT NULL CHECK (attempt_index >= 1),
    status TEXT NOT NULL CHECK (status IN ('running', 'completed', 'error', 'cancelled', 'interrupted')),
    send_state TEXT NOT NULL CHECK (send_state IN ('unknown', 'failed_before_send', 'send_started', 'response_received')),
    destination TEXT CHECK (destination IS NULL OR (
        length(destination) BETWEEN 1 AND 512
        AND destination NOT GLOB '*[/@?# ]*'
        AND instr(destination, char(9)) = 0
        AND instr(destination, char(10)) = 0
        AND instr(destination, char(13)) = 0
    )),
    protocol TEXT NOT NULL,
    model_id TEXT NOT NULL,
    response_model_id TEXT CHECK (response_model_id IS NULL OR (
        length(response_model_id) BETWEEN 1 AND 256
        AND response_model_id NOT GLOB '*[^a-zA-Z0-9._/:@+-]*'
    )),
    created_at_ms INTEGER NOT NULL,
    request_started_at_ms INTEGER,
    response_headers_at_ms INTEGER,
    first_event_at_ms INTEGER,
    first_text_at_ms INTEGER,
    finished_at_ms INTEGER,
    duration_ms INTEGER CHECK (duration_ms IS NULL OR duration_ms >= 0),
    ttfb_ms INTEGER,
    ttft_ms INTEGER,
    http_status INTEGER CHECK (http_status IS NULL OR http_status BETWEEN 100 AND 599),
    finish_reason TEXT,
    error_kind TEXT,
    request_bytes INTEGER,
    response_bytes INTEGER NOT NULL DEFAULT 0,
    stream_event_count INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER,
    output_tokens INTEGER,
    total_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    reasoning_tokens INTEGER,
    input_per_million REAL,
    output_per_million REAL,
    cache_read_per_million REAL,
    cache_write_per_million REAL CHECK (
        (input_per_million IS NULL AND output_per_million IS NULL
         AND cache_read_per_million IS NULL AND cache_write_per_million IS NULL)
        OR (
            MIN(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million) >= 0
            AND MAX(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million)
                <= 1.7976931348623157e308 / 9223372036854775807 / 4
        ) IS TRUE
    ),
    fresh_input_tokens INTEGER GENERATED ALWAYS AS (
        CASE WHEN input_tokens >= 0 AND COALESCE(cache_read_tokens, 0) >= 0
                  AND COALESCE(cache_write_tokens, 0) >= 0 THEN
            CASE WHEN protocol = 'anthropic' THEN input_tokens
                 WHEN input_tokens - COALESCE(cache_read_tokens, 0) >= COALESCE(cache_write_tokens, 0)
                 THEN input_tokens - COALESCE(cache_read_tokens, 0) - COALESCE(cache_write_tokens, 0)
            END
        END
    ) VIRTUAL,
    estimated_cost_usd REAL GENERATED ALWAYS AS (
        CASE WHEN fresh_input_tokens IS NOT NULL AND output_tokens >= 0
            THEN (fresh_input_tokens * input_per_million + output_tokens * output_per_million) / 1000000.0
                 + (COALESCE(cache_read_tokens, 0) * cache_read_per_million
                    + COALESCE(cache_write_tokens, 0) * cache_write_per_million) / 1000000.0 END
    ) VIRTUAL,
    UNIQUE (call_id, attempt_index)
);
