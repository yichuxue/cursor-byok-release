CREATE TABLE model_pricing (
    model_hash TEXT NOT NULL PRIMARY KEY REFERENCES channel_models(model_hash) ON DELETE CASCADE,
    input_per_million REAL,
    output_per_million REAL,
    cache_read_per_million REAL,
    cache_write_per_million REAL,
    CHECK (
        (input_per_million IS NULL AND output_per_million IS NULL
         AND cache_read_per_million IS NULL AND cache_write_per_million IS NULL)
        OR (
            MIN(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million) >= 0
            AND MAX(input_per_million, output_per_million, cache_read_per_million, cache_write_per_million)
                <= 1.7976931348623157e308 / 9223372036854775807 / 4
        ) IS TRUE
    )
);
