CREATE TABLE model_channels (
    channel_id TEXT NOT NULL PRIMARY KEY,
    name TEXT NOT NULL CHECK(length(trim(name)) > 0),
    protocol TEXT NOT NULL CHECK(protocol IN ('openai-chat', 'openai-responses', 'anthropic')),
    base_url TEXT NOT NULL CHECK(length(base_url) > 0),
    use_full_url INTEGER NOT NULL DEFAULT 0 CHECK(use_full_url IN (0, 1)),
    api_key TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE channel_models (
    model_hash TEXT NOT NULL PRIMARY KEY,
    channel_id TEXT NOT NULL REFERENCES model_channels(channel_id) ON DELETE RESTRICT,
    model_id TEXT NOT NULL CHECK(length(trim(model_id)) > 0),
    selected INTEGER NOT NULL CHECK(selected IN (0, 1)),
    sort_order INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    UNIQUE(channel_id, model_id)
);

WITH legacy_models AS (
    SELECT *,
        CASE WHEN COUNT(*) OVER (
            PARTITION BY model_type, base_url, use_full_url, api_key, openai_endpoint, model_id
        ) > 1 THEN model_hash ELSE '' END AS duplicate_model_id
    FROM model_configs
), channel_groups AS (
    SELECT
        model_type,
        base_url,
        use_full_url,
        api_key,
        openai_endpoint,
        duplicate_model_id,
        MAX(NULLIF(trim(group_name), '')) AS name,
        ROW_NUMBER() OVER (
            ORDER BY model_type, base_url, use_full_url, openai_endpoint, api_key, duplicate_model_id
        ) AS group_number,
        MIN(created_at_ms) AS created_at_ms,
        MAX(updated_at_ms) AS updated_at_ms
    FROM legacy_models
    GROUP BY model_type, base_url, use_full_url, openai_endpoint, api_key, duplicate_model_id
)
INSERT INTO model_channels (
    channel_id, name, protocol, base_url, use_full_url, api_key, created_at_ms, updated_at_ms
)
SELECT
    'legacy-' || printf('%08d', group_number),
    COALESCE(name, 'Legacy ' || group_number),
    CASE model_type
        WHEN 'anthropic' THEN 'anthropic'
        WHEN 'openai' AND openai_endpoint = '/v1/responses' THEN 'openai-responses'
        ELSE 'openai-chat'
    END,
    base_url,
    use_full_url,
    api_key,
    created_at_ms,
    updated_at_ms
FROM channel_groups;

WITH legacy_models AS (
    SELECT *,
        CASE WHEN COUNT(*) OVER (
            PARTITION BY model_type, base_url, use_full_url, api_key, openai_endpoint, model_id
        ) > 1 THEN model_hash ELSE '' END AS duplicate_model_id
    FROM model_configs
), channel_groups AS (
    SELECT
        model_type,
        base_url,
        use_full_url,
        api_key,
        openai_endpoint,
        duplicate_model_id,
        ROW_NUMBER() OVER (
            ORDER BY model_type, base_url, use_full_url, openai_endpoint, api_key, duplicate_model_id
        ) AS group_number
    FROM legacy_models
    GROUP BY model_type, base_url, use_full_url, openai_endpoint, api_key, duplicate_model_id
)
INSERT INTO channel_models (
    model_hash, channel_id, model_id, selected, sort_order, created_at_ms
)
SELECT
    legacy_models.model_hash,
    'legacy-' || printf('%08d', channel_groups.group_number),
    legacy_models.model_id,
    1,
    legacy_models.sort_order,
    legacy_models.created_at_ms
FROM legacy_models
JOIN channel_groups USING (
    model_type, base_url, use_full_url, api_key, openai_endpoint, duplicate_model_id
);
