# Upgrading

## The server

```bash
docker compose exec backup sh /db-backup.sh now   # a fresh dump first
docker compose pull
docker compose up -d
```

Migrations run on start and are forward-only: do not go back to an older
image once a newer one has started. Skipping versions is fine. What changed
is in `CHANGELOG.md`; anything you have to do yourself is called out there.

From a version before 1.0.0-alpha.8: the server now runs as `PUID:PGID`
(1000:1000 by default) instead of root. It takes over its own storage at the
first start by itself; check that it can still read your library folders
(`INSTALL.md`, "Library folders").

From a version before 1.0.0-beta.5 (the security release): nothing to do,
but three things to know. Subsonic API keys are now encrypted in the
database under a key derived from `SESSION_SECRET` — existing keys are
converted at the first start, and from now on changing the secret also means
everyone regenerates their Subsonic key in the console. New passwords must be
12 characters (existing ones keep working). Sign-in is rate-limited per
device and address and locks an email after five wrong passwords; if you
run the conformance suite or a scripted client against your server, raise
`SERVER__RATE_LIMIT__API_PER_MINUTE` and friends in `.env` as CI does.

From a version before 1.0.0-beta.7 (the entities release): nothing to do,
but three things to know. The first start links every track, book and
podcast to the new contributors, albums and release groups — about a minute
for 600,000 tracks, during which the server is not answering yet. Subsonic
artist and album ids change once: Subsonic clients re-sync their library, and
stars, ratings and artist photos are carried over by the server. Authors and
book tags are per household now (they were one list for the whole server).

From 1.0.11 to 1.0.12: nothing to do, no migrations.

From 1.0.10 to 1.0.11: nothing to do, no migrations. With your own `music-metadata`, update it to
a build from 2026-12-03 or later so that *Identify music* can pair songs with every track of a
release (an older one offers only the tracks the search matched).

From 1.0.9 to 1.0.10: nothing to do. The first start runs migrations 0136–0140 (fingerprint
lengths, AcoustID usage, what identify read from a file, works, ISRCs and barcodes). New and
optional, see INSTALL.md: `ACOUSTID_API_KEY` (off without one; with it, the
fingerprints of songs nothing else identifies are sent to AcoustID) and the edition preferences
`IDENTIFY_PREFER_COUNTRIES` and `IDENTIFY_PREFER_FORMATS`. Songs added before get their ISRC and
barcode when they are rescanned. With your own `music-metadata`, update it to a build from
2026-11-29 or later for edition preferences and finding compilations.

From 1.0.8 to 1.0.9: nothing to do. The first start runs migration 0135 (pending Sign in with Apple
answers for the Android apps) in seconds. To offer it, see INSTALL.md (Sign in with Apple).

From 1.0.7 to 1.0.8: nothing to do. The first start runs migration 0134 (a book's language and
origin) in seconds.

From 1.0.6 to 1.0.7: nothing to do, no migrations.

From 1.0.5 to 1.0.6: nothing to do, no migrations. A compose install now passes
`SERVER__RATE_LIMIT__REFRESH_PER_MINUTE` through from `.env` (default 120).

From 1.0.4 to 1.0.5: nothing to do, no migrations.

From 1.0.3 to 1.0.4: nothing to do. The first start runs migrations 0126–0133 (the change
feed's new triggers, the trash for uploaded shows, the admin lists' indexes) in seconds. The
apps on `/api/v1` keep working. A server run outside the image with an ffmpeg that has no
Chromaprint now fingerprints nothing instead of quarantining every upload.

## PostgreSQL

A server update never changes PostgreSQL: the compose file pins its major
version (16). Moving to a new major is a separate, deliberate step, because
PostgreSQL's files are not compatible between majors and need a dump and a
restore. Nothing forces you to do it soon; 16 is supported until late 2028.

```bash
scripts/pg-upgrade.sh 17
```

The script stops the server, dumps the database into `backups/`, starts
PostgreSQL 17 on a new data directory beside the old one, restores, compares
the number of rows in every table, and starts the server again. If anything
differs it stops and tells you how to go back. The old data directory stays
until you remove it (the script prints the command); going back is setting
`POSTGRES_MAJOR` and `PGDATA_DIR` in `.env` to their old values.

It works on the compose stack from this repository. With your own
PostgreSQL, use that server's own upgrade procedure (`pg_upgrade`, or a dump
and restore as in `BACKUP.md`).
