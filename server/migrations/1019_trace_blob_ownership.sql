ALTER TABLE blobs ADD COLUMN trace_only INTEGER NOT NULL DEFAULT 0
    CHECK (trace_only IN (0, 1));

CREATE INDEX cursor_trace_artifacts_blob ON cursor_run_trace_artifacts(blob_id, request_id);
