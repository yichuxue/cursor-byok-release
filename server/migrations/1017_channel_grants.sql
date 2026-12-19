CREATE TABLE channel_grants (
    grant_id INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id TEXT NOT NULL REFERENCES model_channels(channel_id) ON DELETE CASCADE,
    credential_ref TEXT NOT NULL CHECK (typeof(credential_ref) = 'text'
        AND length(credential_ref) = 36 AND instr(credential_ref, char(0)) = 0
        AND credential_ref GLOB '????????-????-????-????-????????????'
        AND length(replace(credential_ref, '-', '')) = 32
        AND credential_ref NOT GLOB '*[^0-9a-f-]*'),
    label TEXT NOT NULL DEFAULT '' CHECK (typeof(label) = 'text' AND length(label) <= 64 AND instr(label, char(0)) = 0),
    status TEXT NOT NULL DEFAULT 'enabled' CHECK (status IN ('enabled', 'disabled', 'retired', 'revoked')),
    generation INTEGER NOT NULL DEFAULT 0 CHECK (typeof(generation) = 'integer' AND generation >= 0),
    UNIQUE (channel_id, credential_ref)
);

CREATE INDEX channel_grants_by_status ON channel_grants(channel_id, status, grant_id);
CREATE UNIQUE INDEX channel_grants_active_label ON channel_grants(channel_id, label)
    WHERE label <> '' AND status IN ('enabled', 'disabled');

INSERT INTO channel_grants (channel_id, credential_ref)
SELECT channel_id, credential_ref FROM model_channels WHERE credential_ref <> '' ORDER BY channel_id;

ALTER TABLE model_channels DROP COLUMN credential_ref;

ALTER TABLE llm_call_attempts ADD COLUMN channel_grant_id INTEGER
    CHECK (channel_grant_id IS NULL OR (typeof(channel_grant_id) = 'integer' AND channel_grant_id > 0));
