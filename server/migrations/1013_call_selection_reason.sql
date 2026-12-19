ALTER TABLE llm_calls ADD COLUMN selection_reason TEXT
    CHECK (selection_reason IS NULL OR selection_reason IN (
        'run_binding', 'invocation_model', 'client_alias', 'public_name',
        'test_target', 'commit_setting', 'prepared_run'
    ));
