-- An ordinary edit keeps the selection. Disabling it invalidates every request
-- made under the previous grant, including after the same ID is re-enabled.
ALTER TABLE channel_models ADD COLUMN selection_generation INTEGER NOT NULL DEFAULT 0
    CHECK (typeof(selection_generation) = 'integer' AND selection_generation >= 0);
