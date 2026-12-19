ALTER TABLE cursor_run_traces ADD COLUMN detail_status TEXT NOT NULL DEFAULT 'unknown'
    CHECK(detail_status IN ('unknown', 'recording', 'complete', 'incomplete'));

ALTER TABLE cursor_run_traces ADD COLUMN detail_error TEXT
    CHECK(detail_error IS NULL OR detail_error IN (
        'queue_capacity', 'payload_limit', 'trace_buffer_limit', 'global_buffer_limit',
        'sequence_conflict', 'sequence_gap', 'write_timeout', 'write_failed',
        'recorder_dropped', 'worker_shutdown'
    ));
