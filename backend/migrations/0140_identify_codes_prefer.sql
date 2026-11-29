-- The identifiers a song's file carries besides MusicBrainz ids: its ISRC (the
-- recording) and its barcode (UPC/EAN, the release). Read with the tags; an
-- identify run looks them up before any likeness. Only valid-looking values
-- are kept: taggers write anything there ("PMEDIA").
CREATE TABLE music_track_codes (
    track_id UUID PRIMARY KEY REFERENCES music_tracks_all (id) ON DELETE CASCADE,
    isrc     TEXT,
    barcode  TEXT
);

-- Which edition an identify run prefers when several fit equally:
-- {"countries": ["CZ", "XE"], "formats": ["cd"]}. NULL: the server's default.
ALTER TABLE identify_runs ADD COLUMN prefer JSONB;
