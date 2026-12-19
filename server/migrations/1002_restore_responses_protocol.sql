WITH unchanged_responses_channels AS (
    SELECT channel.channel_id
    FROM model_channels AS channel
    JOIN channel_models AS member USING (channel_id)
    LEFT JOIN model_configs AS original
        ON original.model_hash = member.model_hash
        AND original.model_type = 'openai'
        AND original.openai_endpoint = '/v1/responses'
        AND original.base_url = channel.base_url
        AND original.use_full_url = channel.use_full_url
        AND original.api_key = channel.api_key
        AND original.model_id = member.model_id
        AND original.sort_order = member.sort_order
        AND original.created_at_ms = member.created_at_ms
        AND member.selected = 1
    WHERE channel.channel_id GLOB 'legacy-[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]'
        AND channel.protocol = 'openai-chat'
    GROUP BY channel.channel_id
    HAVING COUNT(original.model_hash) = COUNT(*)
        AND channel.created_at_ms = MIN(original.created_at_ms)
        AND channel.updated_at_ms = MAX(original.updated_at_ms)
        AND channel.name = COALESCE(
            MAX(NULLIF(trim(original.group_name), '')),
            'Legacy ' || CAST(substr(channel.channel_id, 8) AS INTEGER)
        )
)
UPDATE model_channels
SET protocol = 'openai-responses'
WHERE channel_id IN (SELECT channel_id FROM unchanged_responses_channels);
