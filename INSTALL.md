# Installing the own.audio server

> Release `1.0.12`. Betas are tagged `beta` too (`SERVER_IMAGE=ghcr.io/own-audio/server:beta` to test one; it may not work). The published image is
> `ghcr.io/own-audio/server` (also `kornelko2/own-audio-server` on Docker
> Hub), for amd64 and arm64.

## What you need

- A Linux host (amd64 or arm64) with Docker and Docker Compose v2. A Raspberry
  Pi 3 or newer with a 64-bit OS ([docs/RASPBERRY_PI.md](docs/RASPBERRY_PI.md)),
  a NAS that runs containers, or a small VPS all work.
- PostgreSQL 16 or newer. The compose file brings its own; point
  `DATABASE_URL` at an existing one if you prefer.
- Somewhere to keep the audio. By default it is a volume on the same host
  (`media_data`), served by the server itself — nothing else to run. An
  S3-compatible store (RustFS is bundled, or any other) is the alternative,
  see "Storage" below. Music and audiobooks you already have on a disk or
  NAS can stay where they are: see "Library folders".
- A hostname and HTTPS in front of it if anyone connects from outside your
  network. The server speaks plain HTTP on one port; put Caddy, nginx or a
  tunnel in front.

## Quick start

One command asks where the server should live, which port, where your music
and audiobooks already are, and the address people will use; it writes the
configuration, starts the server and prints what to open. Run it again later
to upgrade.

```bash
curl -fsSL https://raw.githubusercontent.com/own-audio/server/main/install.sh | bash
```

It needs Docker with Compose v2 and nothing else; everything lands in one
folder (`~/own-audio` unless you say otherwise), nothing needs root. The
answers can be given up front for a script or a second machine:
`OWN_AUDIO_DIR`, `OWN_AUDIO_PORT`, `OWN_AUDIO_MUSIC`, `OWN_AUDIO_AUDIOBOOKS`,
`OWN_AUDIO_URL`, then `install.sh --yes`.

By hand, the same thing:

```bash
git clone https://github.com/own-audio/server.git
cd server
cp .env.example .env
# set POSTGRES_PASSWORD and SESSION_SECRET (openssl rand -hex 32)
docker compose pull server
docker compose up -d
```

Open `http://localhost:8080`. The first screen creates the admin account;
that account owns the first family. Invite the others from the Family page by
link or QR code — there is no open sign-up unless you turn it on
(`AUTH__REGISTRATION_OPEN=true`).

## Settings that matter

| Variable | What it is | Default |
|---|---|---|
| `PUBLIC_URL` | The address people and apps reach the server at. Links in invites and e-mails are built from it. | `http://localhost:8080` |
| `OTHER_URLS` | Every other address the server answers on, comma-separated: the home network (`http://192.168.1.20:8080`), a Tailscale or other VPN address, a second public name. Apps learn them all and switch to the best one on each network — the home address at home, the public one away. Links the server hands out (uploads, covers, audio) follow the address a request came in on, so the console opened at home uploads at home. | unset |
| `SUBSONIC__MAX_TRANSCODES` | How many smaller streams (MP3/AAC made on the fly for mobile data) may be made at once; beyond that, players get the original file. | `4` |
| `STORAGE_KIND` | `local`: media in the `media_data` volume, streamed by the server. `s3`: an S3-compatible store, see "Storage". | `local` |
| `PUID`, `PGID` | The user and group the server runs as (not root). They need read access to your library folders; the server's own storage is handed to them at start. | `1000` |
| `SESSION_SECRET` | Signs sessions and media links, and encrypts Subsonic API keys in the database. Changing it signs everyone out, ends open media links, and every Subsonic key has to be regenerated in the console. | required |
| `SERVER__CORS_ORIGINS` | Browser origins that may call `/api` from a page, comma-separated. Unset: the console's own origin, which is all a normal install needs. Apps are not affected (CORS is a browser rule); `/rest` stays open for Subsonic web clients. | console origin |
| `SERVER__OUTBOUND__ALLOW_PRIVATE` | Let the server fetch podcast feeds and artwork from private or local addresses (your own network). Off, so a feed URL can never point the server at itself or at its neighbours. | false |
| `PODCASTS__MAX_EPISODE_BYTES` | The largest episode the server will store; larger ones still play from the publisher's URL. | 512 MiB |
| `STORAGE__FAMILY_QUOTA_BYTES` | The most one family may keep in the server's storage (uploads and stored episodes; indexed library folders are not counted). Over it, uploads and episode downloads are refused with `402` and the reason. | unlimited |
| `AUTH__ACCESS_TTL_SECS` | How long an access token lives. Apps refresh on their own; a shorter token limits what a stolen one is worth. | 3600 |
| `SERVER__RATE_LIMIT__*` | Request limits per minute: `LOGIN` (sign-in, register, provider sign-in, every `/api/v2/auth/token` grant but the two below; 30), `REFRESH` (token refresh: v1 `/auth/refresh` and v2's `refresh_token` and token-exchange grants; 120), `DEVICE` (60), `JOIN` (30), `SETUP` (10) per address; `API` (everything, 1200), `SEARCH` (60) and `OUTBOUND` (feeds, identify, metadata lookups; 30) per signed-in device or address. `…__ENABLED=false` turns them all off; `…__TRUST_PROXY_HEADERS=true` when you are behind a proxy on a public address. | on |
| `APPLE_SIGN_IN`, `APPLE_CLIENT_IDS`, `GOOGLE_SIGN_IN`, `GOOGLE_CLIENT_IDS` | Sign in with Apple or Google from the own.audio apps; see below. | off |
| `APPLE_WEB_CLIENT_ID`, `APPLE_APP_REDIRECT_URIS` | Sign in with Apple in a browser: the web console's button and the Android apps'. Your own Services ID; see below. | off |
| `SMTP_HOST`, `SMTP_USER`, `SMTP_PASSWORD`, `MAIL_FROM` | Mail for invites, over SMTP submission: implicit TLS on 465 by default, `SMTP_SECURITY=starttls` for 587, `none` for a relay on your own network (no password is ever sent without TLS). Most providers only accept `MAIL_FROM` = the mailbox you sign in as. Off until set; invites work by link and QR without it. | off |
| `MUSICBRAINZ__ENABLED`, `MUSICBRAINZ__CONTACT` | Identify music through the public MusicBrainz API (musicbrainz.org), when someone identifies a song or starts an identify run, at most once a second. `false` keeps the server from contacting it. The contact (an e-mail or URL) goes in the User-Agent, as MusicBrainz asks. | on |
| `ITUNES__ENABLED` | Podcast search through Apple's public directory, when no metadata service is set. The search term goes to Apple; `false` turns search off. | on |
| `FINGERPRINT_MODE` | Acoustic fingerprints of songs (Chromaprint, made with ffmpeg from the first two minutes): `import` makes one for every song soon after it is added or changed (~0.3 s each, in the background, never while a scan runs); `unidentified` only for songs identify has not matched; `off` none. A song under 10 seconds, or one that does not decode, is recorded as such — a damaged download shows up that way. The fingerprints stay on the server. | `import` |
| `ACOUSTID_API_KEY` | Identify songs whose tags and names say nothing ("Track 01") by their fingerprint through AcoustID (api.acoustid.org), with your own application key from acoustid.org/new-application — free for non-commercial use. The fingerprint and its length are sent; nothing else. At most three lookups a second; `ACOUSTID__MONTHLY_LIMIT` caps them per month. Needs fingerprints (`FINGERPRINT_MODE`). | off |
| `IDENTIFY_PREFER_COUNTRIES`, `IDENTIFY_PREFER_FORMATS` | Which edition identify picks when several of an album fit equally, after official and studio album and before the earliest date: countries as MusicBrainz codes them (`CZ,GB`; `XE` Europe, `XW` worldwide), formats as words (`cd,digital,vinyl`), first listed first. A run can set its own. Only with a metadata service; the public MusicBrainz API answers without them. | unset |
| `METADATA__BASE_URL` | A private music-metadata service (the hosted edition's) for identify and podcast discovery; replaces the public MusicBrainz API when set. | unset |

The full list is `backend/src/app/config.rs`; every field reads from the
environment with `__` between levels.

### Sign in with Apple or Google

The own.audio apps can sign in to your server with Apple or Google instead
of a password. The server checks the token the provider gives the app against
the provider's public keys, so no key or secret is needed, only the app's id.
In `.env`:

```bash
APPLE_SIGN_IN=true
APPLE_CLIENT_IDS=audio.own.musicplayer
GOOGLE_SIGN_IN=true
GOOGLE_CLIENT_IDS=456111077348-2sr1qbemell0eoju7o8n0nt10gb34a85.apps.googleusercontent.com
```

These are own.audio Music's ids (iPhone and iPad). The account is matched by
the email Apple or Google confirms; with no account for that email, the
server makes one only if registration is open or the person has an invite.
The web console's Apple and Google buttons need ids registered for your own
domain, so they stay off with these.

**Apple on Android and in the web console.** Apple's sign-in page answers only an
`https` address registered with Apple, so these need a Services ID of your own
(Apple Developer → Identifiers → Services IDs, with Sign in with Apple on):

- Domains: your server's host (from `PUBLIC_URL`), and the console's if it has its own.
- Return URLs: `<PUBLIC_URL>/api/v2/auth/apple/return` for the Android apps, and the
  console's `<address>/auth/login`.

```bash
APPLE_SIGN_IN=true
APPLE_WEB_CLIENT_ID=com.example.music.web          # the Services ID
APPLE_CLIENT_IDS=com.example.music.web,audio.own.musicplayer
```

The Android apps open `<PUBLIC_URL>/api/v2/auth/apple/start` in a browser tab; the
server sends the person to Apple, checks Apple's answer and hands the app a one-time
code for its sign-in. The app return addresses allowed are the own.audio apps'
(`audio.own.musicplayer:/apple`, `audio.own.bookplayer:/apple`,
`audio.own.podcastplayer:/apple`); `APPLE_APP_REDIRECT_URIS` replaces the list,
comma-separated, for apps of your own. Web addresses are never accepted there.

## Storage

**Local (default).** Every upload is a file under `/data/media` in the server
container, kept in the `media_data` volume. Players get links to the server's
own `/api/v2/media` route, signed by the server and valid for 4 hours, with
seeking supported. Mount a host folder there instead of the volume if you
want the files on a particular disk:

```yaml
services:
  server:
    volumes:
      - /mnt/music-disk/own-audio:/data/media
```

**S3-compatible.** Set `STORAGE_KIND=s3`. For the bundled RustFS also set
`COMPOSE_PROFILES=s3` and `S3_SECRET_KEY`; for another store set
`S3_ENDPOINT`, `S3_BUCKET`, `S3_ACCESS_KEY` and `S3_SECRET_KEY`. Players then
fetch media straight from the store through presigned links, so
`S3_PUBLIC_ENDPOINT` must be an address every device can reach. If some
networks block the store's host (company firewalls often block cloud-storage
domains), set `S3_PROXY=true` and the server streams the media itself, as
with local storage. Or, to keep the server out of it for everyone else, run a
media proxy on your own domain that reads the bucket and checks the server's
signature, and set `STORAGE__MEDIA_PROXY_URL` and
`STORAGE__MEDIA_PROXY_SECRET`: clients that cannot reach the store then ask
for the proxy instead (the message signed is in `backend/src/storage/media_proxy.rs`).

Switching an existing install from one kind to the other does not move the
files; start fresh or copy the objects across by their keys.

## One family

One install is one family, with as many members as you like. The first
admin founds it in the setup; everyone after joins it, by invite or created
by an admin. Nobody can be moved out into a second family: to stop someone,
block or delete their account.

## Library folders

Point the server at the collections you already have. They are mounted
read-only and indexed where they are: nothing is copied, moved or written.

```yaml
services:
  server:
    environment:
      LIBRARY__MUSIC: /music
      LIBRARY__AUDIOBOOKS: /audiobooks
    volumes:
      - /mnt/nas/music:/music:ro
      - /mnt/nas/audiobooks:/audiobooks:ro
```

- **Music** is organised by its tags (artist, album, track, cover art); a
  `cover.jpg` or `folder.jpg` next to the files is used when a file has no
  picture of its own.
- **Audiobooks** are a folder per book: `Author/Title/01.mp3, 02.mp3, …`,
  with `cover.jpg` beside them. The folder's name is the title, its parent's
  the author; chapters keep the files' order (`2` before `10`).
- Everything found belongs to the family's first admin and is shared with
  the family (`LIBRARY__VISIBILITY=private` keeps it to the admin). More
  folders: `LIBRARY__FOLDERS='[{"path":"/music2","kind":"music"}]'`.
- The first scan starts when the server starts (and the first admin exists);
  then every hour (`LIBRARY__SCAN_INTERVAL_SECS`), from the web console, or
  from any Subsonic app's "rescan". A rescan only reads files whose size or
  time changed. `GET /api/v1/library/folders` shows each folder's last scan.
- Removing an item that comes from a folder hides it; the file stays, and
  the scanner does not bring it back unless the file changes.
- A file that disappears (a disk not mounted, a folder renamed) hides its
  item at the next scan; when the file is back, the item returns with its
  stars, playlists and history. Nothing is deleted.
- Files are streamed by the server itself, with seeking, whatever the
  storage kind.
- The server runs as `PUID:PGID` (1000:1000 unless you set them), so the
  folders must be readable by that user. `ls -ln` on the host shows the
  numbers; music folders are usually readable by everyone already.

## Upgrading

```bash
docker compose pull
docker compose up -d
```

Migrations run on start and are forward-only. Before an upgrade, and for
moving PostgreSQL to a new major version, see [UPGRADING.md](UPGRADING.md).

## Backup

The `backup` service dumps the database every night into `./backups`; your
uploads and library folders are files you back up yourself. What to keep and
how to restore: [BACKUP.md](BACKUP.md).

## Where things are

- Server: port 8080, `/health` for liveness, `/api/v1/server` for what this
  server offers, the web console at `/`.
- Media: the `media_data` volume (local storage), or with the `s3` profile
  the RustFS console at `http://localhost:9001/rustfs/console/`.
- Logs: `docker compose logs -f server`.
