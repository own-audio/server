-- Which device a listening session came from: the refresh-token chain the
-- client signed in with (a personal token's session for a token). NULL for rows
-- older than this and for Subsonic, which has no chain.
--
-- Spans derived from progress saves are skipped only where the same device
-- also reports plays explicitly (db::stats::reports_explicitly). Keyed by the
-- user alone, as before, one app that reports plays (own.audio Music) switched
-- off the statistics of another that only saves progress (own.audio Books).
-- Nullable and without a default, so adding it rewrites nothing.
ALTER TABLE listening_sessions ADD COLUMN device_id UUID;
