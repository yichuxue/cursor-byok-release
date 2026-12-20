CREATE TABLE IF NOT EXISTS credentials (
    credential_ref TEXT PRIMARY KEY CHECK (length(credential_ref) = 36),
    ciphertext BLOB NOT NULL CHECK (length(ciphertext) >= 30),
    created_at_ms INTEGER NOT NULL
);
