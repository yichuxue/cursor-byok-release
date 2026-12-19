CREATE TEMP TABLE IF NOT EXISTS credential_stage (
    source TEXT NOT NULL,
    identity TEXT NOT NULL,
    replacement TEXT NOT NULL,
    PRIMARY KEY (source, identity)
);

ALTER TABLE model_configs ADD COLUMN credential_ref TEXT NOT NULL DEFAULT ''
    CHECK (credential_ref = '' OR (length(credential_ref) = 36
        AND credential_ref GLOB '????????-????-????-????-????????????'
        AND length(replace(credential_ref, '-', '')) = 32
        AND credential_ref NOT GLOB '*[^0-9a-f-]*'));
UPDATE model_configs SET credential_ref = (
    SELECT replacement FROM temp.credential_stage
    WHERE source = 'model' AND identity = model_configs.model_hash
) WHERE api_key <> '';
ALTER TABLE model_configs DROP COLUMN api_key;

ALTER TABLE model_channels ADD COLUMN credential_ref TEXT NOT NULL DEFAULT ''
    CHECK (credential_ref = '' OR (length(credential_ref) = 36
        AND credential_ref GLOB '????????-????-????-????-????????????'
        AND length(replace(credential_ref, '-', '')) = 32
        AND credential_ref NOT GLOB '*[^0-9a-f-]*'));
UPDATE model_channels SET credential_ref = (
    SELECT replacement FROM temp.credential_stage
    WHERE source = 'channel' AND identity = model_channels.channel_id
) WHERE api_key <> '';
ALTER TABLE model_channels DROP COLUMN api_key;

UPDATE service_settings SET value_json = (
    SELECT replacement FROM temp.credential_stage
    WHERE source = 'setting' AND identity = service_settings.setting_key
) WHERE setting_key IN ('external_api', 'outbound_proxy');

DROP TABLE temp.credential_stage;
