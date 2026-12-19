PRAGMA defer_foreign_keys = ON;
PRAGMA legacy_alter_table = ON;

CREATE TABLE model_configs_new (
    model_hash TEXT PRIMARY KEY,
    sort_order INTEGER NOT NULL DEFAULT 0,
    display_name TEXT NOT NULL,
    model_type TEXT NOT NULL CHECK(model_type IN ('openai', 'anthropic', 'gemini')),
    base_url TEXT NOT NULL,
    use_full_url INTEGER NOT NULL DEFAULT 0 CHECK(use_full_url IN (0, 1)),
    api_key TEXT NOT NULL,
    tooltip_data TEXT NOT NULL,
    model_id TEXT NOT NULL,
    reasoning_effort TEXT,
    openai_endpoint TEXT NOT NULL DEFAULT '',
    openai_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(openai_extra_params_enabled IN (0, 1)),
    openai_extra_params_json TEXT NOT NULL DEFAULT '{}',
    custom_headers_enabled INTEGER NOT NULL DEFAULT 0 CHECK(custom_headers_enabled IN (0, 1)),
    custom_headers_json TEXT NOT NULL DEFAULT '{}',
    anthropic_extra_params_enabled INTEGER NOT NULL DEFAULT 0 CHECK(anthropic_extra_params_enabled IN (0, 1)),
    anthropic_extra_params_json TEXT NOT NULL DEFAULT '{}',
    context_window_tokens INTEGER,
    max_completion_tokens INTEGER,
    anthropic_max_tokens INTEGER,
    anthropic_thinking_effort TEXT,
    thinking_budget_tokens INTEGER,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    group_name TEXT,
    config_hash TEXT
);

INSERT INTO model_configs_new (
    model_hash, sort_order, display_name, model_type, base_url, use_full_url, api_key,
    tooltip_data, model_id, reasoning_effort, openai_endpoint, openai_extra_params_enabled,
    openai_extra_params_json, custom_headers_enabled, custom_headers_json,
    anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
    max_completion_tokens, anthropic_max_tokens, anthropic_thinking_effort,
    thinking_budget_tokens, created_at_ms, updated_at_ms, group_name, config_hash
)
SELECT model_hash, sort_order, display_name, model_type, base_url, use_full_url, api_key,
    tooltip_data, model_id, reasoning_effort, openai_endpoint, openai_extra_params_enabled,
    openai_extra_params_json, custom_headers_enabled, custom_headers_json,
    anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
    max_completion_tokens, anthropic_max_tokens, anthropic_thinking_effort,
    thinking_budget_tokens, created_at_ms, updated_at_ms, group_name, config_hash
FROM model_configs;

DROP TABLE model_configs;
ALTER TABLE model_configs_new RENAME TO model_configs;
CREATE INDEX model_configs_sort ON model_configs(sort_order, display_name);
CREATE UNIQUE INDEX model_configs_config_hash ON model_configs(config_hash);

CREATE TABLE model_channels_new (
    channel_id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL CHECK(length(trim(name)) > 0),
    protocol TEXT NOT NULL CHECK(protocol IN ('openai-chat', 'openai-responses', 'anthropic', 'gemini')),
    base_url TEXT NOT NULL CHECK(length(base_url) > 0),
    use_full_url INTEGER NOT NULL DEFAULT 0 CHECK(use_full_url IN (0, 1)),
    api_key TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

INSERT INTO model_channels_new (
    channel_id, name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms
)
SELECT channel_id, name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms
FROM model_channels;

CREATE TABLE channel_models_new (
    model_hash TEXT NOT NULL PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES model_channels_new(channel_id) ON DELETE RESTRICT,
    model_id TEXT NOT NULL CHECK(length(trim(model_id)) > 0),
    selected INTEGER NOT NULL CHECK(selected IN (0, 1)),
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    selection_generation INTEGER NOT NULL DEFAULT 0
        CHECK(typeof(selection_generation) = 'integer' AND selection_generation >= 0),
    UNIQUE(channel_id, model_id)
);

INSERT INTO channel_models_new (
    model_hash, channel_id, model_id, selected, sort_order, created_at_ms, selection_generation
)
SELECT model_hash, channel_id, model_id, selected, sort_order, created_at_ms, selection_generation
FROM channel_models;

DROP TABLE channel_models;
DROP TABLE model_channels;
ALTER TABLE model_channels_new RENAME TO model_channels;
ALTER TABLE channel_models_new RENAME TO channel_models;

PRAGMA legacy_alter_table = OFF;
