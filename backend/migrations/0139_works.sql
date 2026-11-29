-- A composition that recordings perform: "Symphony no. 5 in C minor, op. 67"
-- for each of its movements' recordings, a song for its covers. Only made from
-- a MusicBrainz work id, as recordings are.
CREATE TABLE works (
    id                  UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
    family_id           UUID        NOT NULL REFERENCES families (id) ON DELETE CASCADE,
    title               TEXT        NOT NULL,
    musicbrainz_work_id TEXT        NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (family_id, musicbrainz_work_id)
);

ALTER TABLE recordings ADD COLUMN work_id UUID REFERENCES works (id) ON DELETE SET NULL;
CREATE INDEX recordings_work_idx ON recordings (work_id) WHERE work_id IS NOT NULL;

-- The identify run that added a credit (a composer), so reverting the run
-- takes it back. NULL for credits from tags and from people.
ALTER TABLE credits ADD COLUMN identify_run_id UUID;
CREATE INDEX credits_identify_run_idx ON credits (item_id) WHERE identify_run_id IS NOT NULL;
