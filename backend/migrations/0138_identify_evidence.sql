-- What the file said for itself when the run looked it up: real tags, only its
-- file and folder names, or nothing but its sound ("Track 01"). NULL for
-- proposals made before this column existed.
ALTER TABLE identify_proposals
    ADD COLUMN evidence TEXT CHECK (evidence IN ('tags', 'name', 'sound'));
