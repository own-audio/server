// SPDX-License-Identifier: AGPL-3.0-or-later
use anyhow::Context;
use serde::Deserialize;

/// Top-level application configuration, loaded from env + optional config file.
#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    /// Bind address for the HTTP server.
    pub server: ServerConfig,

    /// PostgreSQL connection URL.
    pub database_url: String,

    /// `DATABASE_MAX_CONNECTIONS` — the server's connection pool size. Unset
    /// ⇒ [`crate::db::DEFAULT_MAX_CONNECTIONS`] (10), sized for one family; a
    /// busy multi-family deployment raises it.
    pub database_max_connections: Option<u32>,

    /// Storage configuration (S3-compatible object storage).
    pub storage: StorageConfig,

    /// Auth provider configuration.
    pub auth: AuthConfig,

    /// Google API keys the core itself uses — today only the Books API for
    /// audiobook identify. The hosted edition reads its Translation, Gemini
    /// and Text-to-Speech keys from the same `GOOGLE_CLOUD__*` section into
    /// its own `HostedConfig` (`billing::config`); they are not core config.
    pub google_cloud: Option<GoogleCloudConfig>,

    /// The self-hosted MusicBrainz mirror service (`music-metadata`) that music
    /// identification queries. Unset means the identify endpoints answer 503
    /// rather than silently falling back to the public MusicBrainz API — that
    /// fallback is rate-limited to ~1 req/s per outbound IP for the whole
    /// deployment, so reaching it by accident would look like an outage under
    /// any real load. See docs/music-metadata-plan.md.
    pub metadata: Option<MetadataConfig>,

    /// Outbound mail (SMTP) for family invite emails. Unset ⇒ invite
    /// creation still succeeds and returns the code/link for out-of-band
    /// delivery; only the email step no-ops. See `crate::mail`.
    pub mail: Option<MailConfig>,

    /// Identify through the public MusicBrainz API (`MUSICBRAINZ__*`) when
    /// no metadata service is set. On by default; see [`MusicBrainzConfig`].
    #[serde(default)]
    pub musicbrainz: MusicBrainzConfig,

    /// AcoustID lookups by fingerprint (`ACOUSTID__*`), for songs whose tags and
    /// names say nothing. Off unless the operator sets their own key.
    #[serde(default)]
    pub acoustid: AcoustidConfig,

    /// Identify runs' defaults (`IDENTIFY__*`); see [`IdentifyConfig`].
    #[serde(default)]
    pub identify: IdentifyConfig,

    /// Acoustic fingerprints of songs (`FINGERPRINT__MODE`), made with ffmpeg;
    /// see [`FingerprintConfig`].
    #[serde(default)]
    pub fingerprint: FingerprintConfig,

    /// Podcast search through Apple's iTunes Search API (`ITUNES__ENABLED`)
    /// when no metadata service is set. On by default; the term goes to Apple.
    #[serde(default)]
    pub itunes: ItunesConfig,

    /// Read-only library folders (`LIBRARY__*`), indexed in place. Unset ⇒
    /// none; see [`LibraryConfig`].
    pub library: Option<LibraryConfig>,

    /// Minimum log level for the application.
    #[serde(default = "default_log_level")]
    pub log_level: String,

    /// Comma-separated allowlist of job types this process's worker loop
    /// claims (e.g. `"feed_refresh,gen_pipeline"`). Unset means "claim
    /// everything" (default, single-container deployments). Used to split
    /// CPU-heavy `assemble_audiobook` jobs (ffmpeg) onto a dedicated,
    /// CPU-limited container — see docker-compose.yml's `assembler` service.
    pub worker_job_types: Option<String>,
    /// `WORKER_MAX_CONCURRENT_JOBS` — how many claimed jobs this process runs
    /// at once. Unset ⇒ 4. The production `jobs` container sets 1 so a job
    /// always waits for the previous one; on a 4 GB host that is the point.
    pub worker_max_concurrent_jobs: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,

    #[serde(default = "default_port")]
    pub port: u16,

    /// Optional base URL used in links / OIDC redirect URIs. This is the API's
    /// own origin — what a client talks to, not what a person browses.
    pub base_url: Option<String>,

    /// `SERVER__ADDRESSES` — every other address this server answers on, comma
    /// separated: the home network (`http://192.168.1.20:8080`), a VPN
    /// (`http://100.101.102.103:8080`, `https://nas.tailnet.ts.net`), a second
    /// public name. Published with `base_url` through `GET /api/v1/server`, so a
    /// client signed in through any one of them learns the rest and picks the
    /// best one on each network.
    pub addresses: Option<String>,

    /// Where the web console lives, for links a person is expected to click:
    /// family invites, device sign-in, Stripe returns, narration mail.
    ///
    /// Unset ⇒ [`Self::base_url`], which is correct whenever one origin serves
    /// both. The hosted deployment does not: the API is `api.own.audio` and the
    /// console is `app.own.audio`, so a join link built from `base_url` points
    /// at a host that serves no pages and 404s.
    pub app_base_url: Option<String>,

    /// Browser origins allowed to call `/api` from a page, comma-separated
    /// (`SERVER__CORS_ORIGINS`). Unset ⇒ the console's origin (`app_base_url`,
    /// else `base_url`), which is all a normal install needs; a console served
    /// by the server itself is same-origin and needs none. `/rest` stays open
    /// to any origin, as Subsonic web clients expect. Until 2026-10-11 the
    /// whole server allowed any origin (security hardening plan, C5).
    pub cors_origins: Option<String>,

    /// Per-IP limits on the routes an attacker would hammer. See
    /// [`RateLimitConfig`]; `SERVER__RATE_LIMIT__ENABLED=false` turns them off.
    #[serde(default)]
    pub rate_limit: RateLimitConfig,

    /// A public demo's shared sign-in, shown on the console's sign-in screen
    /// so a visitor can try the server without asking for an account. Both
    /// `SERVER__DEMO__EMAIL` and `SERVER__DEMO__PASSWORD` are published
    /// through `GET /api/v1/server` to anyone, so set them only on a server
    /// whose whole point is to be tried by strangers. The account is read-only
    /// (see `crate::demo`) unless `SERVER__DEMO__READ_ONLY=false`.
    pub demo: Option<DemoConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DemoConfig {
    pub email: String,
    pub password: String,
    #[serde(default = "read_only_by_default")]
    pub read_only: bool,
}

fn read_only_by_default() -> bool {
    true
}

/// Per-client-IP request limits for the unauthenticated, guessable routes:
/// login, token refresh, TV device codes, join codes, first-run setup. The
/// hosted service sits behind Cloudflare; a self-hosted install on a bare VPS
/// does not, and without this a password can be tried as fast as the network
/// allows. Limits are per minute, with the same number as the burst.
///
/// The client IP is the peer address, unless the peer is a private or
/// loopback address (a reverse proxy, cloudflared, Docker's bridge) *or*
/// `trust_proxy_headers` is set — then `CF-Connecting-IP`, the first
/// `X-Forwarded-For` entry or `X-Real-IP` is used. Trusting those headers
/// from a public peer would let a client pick its own key, so it is never
/// the default.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RateLimitConfig {
    pub enabled: bool,
    /// Sign-in, registration, and every v2 token grant that is not refresh-like.
    pub login_per_minute: u32,
    /// v1 `/auth/refresh` and v2's `refresh_token` and token-exchange grants.
    pub refresh_per_minute: u32,
    pub device_per_minute: u32,
    pub join_per_minute: u32,
    pub setup_per_minute: u32,
    /// Every `/api/v1` and `/rest` request, per signed-in device (by token)
    /// or per address. Generous: a library sync or a screen of covers is a
    /// burst, a scraper is not.
    pub api_per_minute: u32,
    /// Searches (library, catalogue).
    pub search_per_minute: u32,
    /// Routes that make the server fetch from elsewhere (subscribe, refresh,
    /// identify, metadata lookups) — each one costs a third party something.
    pub outbound_per_minute: u32,
    pub trust_proxy_headers: bool,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            login_per_minute: 30,
            refresh_per_minute: 120,
            device_per_minute: 60,
            join_per_minute: 30,
            setup_per_minute: 10,
            api_per_minute: 1200,
            search_per_minute: 60,
            outbound_per_minute: 30,
            trust_proxy_headers: false,
        }
    }
}

impl ServerConfig {
    /// The origin to build person-facing links from. Never the API origin unless
    /// that is genuinely also the console.
    pub fn web_base(&self) -> Option<&str> {
        self.app_base_url.as_deref().or(self.base_url.as_deref())
    }

    /// Origins allowed on `/api` from a browser, each as `scheme://host[:port]`.
    pub fn cors_origins(&self) -> Vec<String> {
        cors_origins(self.cors_origins.as_deref(), self.app_base_url.as_deref(), self.base_url.as_deref())
    }
}

/// The listed origins when there are any, else the console's and the API's own;
/// trailing slashes dropped, duplicates dropped, order kept.
fn cors_origins(listed: Option<&str>, app_base: Option<&str>, base: Option<&str>) -> Vec<String> {
    let listed: Vec<&str> = listed
        .map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let candidates: Vec<&str> = if listed.is_empty() {
        app_base.into_iter().chain(base).collect()
    } else {
        listed
    };
    let mut out: Vec<String> = Vec::new();
    for o in candidates {
        let origin = o.trim().trim_end_matches('/').to_string();
        if !origin.is_empty() && !out.contains(&origin) {
            out.push(origin);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cors_defaults_to_the_console_and_api_origins() {
        assert_eq!(
            cors_origins(None, Some("https://app.example"), Some("https://api.example/")),
            ["https://app.example", "https://api.example"]
        );
        // One origin serving both: listed once.
        assert_eq!(cors_origins(None, None, Some("http://localhost:8080")), ["http://localhost:8080"]);
        assert!(cors_origins(None, None, None).is_empty());
    }

    #[test]
    fn blank_numbers_read_as_unset() {
        #[derive(Deserialize)]
        struct T {
            #[serde(default, deserialize_with = "blank_as_none")]
            n: Option<u64>,
        }
        let n = |j: &str| serde_json::from_str::<T>(j).unwrap().n;
        assert_eq!(n(r#"{"n": ""}"#), None);
        assert_eq!(n(r#"{"n": " 42 "}"#), Some(42));
        assert_eq!(n(r#"{"n": 7}"#), Some(7));
        assert_eq!(n("{}"), None);
        assert!(serde_json::from_str::<T>(r#"{"n": "x"}"#).is_err());
    }

    #[test]
    fn listed_cors_origins_replace_the_defaults() {
        assert_eq!(
            cors_origins(Some(" https://a.example , https://b.example/ ,"), Some("https://app.example"), None),
            ["https://a.example", "https://b.example"]
        );
        // A blank list means "not set".
        assert_eq!(cors_origins(Some(" , "), Some("https://app.example"), None), ["https://app.example"]);
    }

    #[test]
    fn access_tokens_live_an_hour_unless_configured() {
        let mut cfg = AuthConfig {
            session_secret: "s".into(),
            session_ttl_secs: None,
            access_ttl_secs: None,
            refresh_ttl_secs: default_refresh_ttl(),
            local_enabled: true,
            registration_open: false,
            dev_seed_admin: false,
            google: None,
            apple: None,
            microsoft: None,
        };
        assert_eq!(cfg.access_ttl(), 3600);
        cfg.session_ttl_secs = Some(600);
        assert_eq!(cfg.access_ttl(), 600, "the deprecated alias still counts");
        cfg.access_ttl_secs = Some(900);
        assert_eq!(cfg.access_ttl(), 900, "the real setting wins");
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StorageConfig {
    /// `STORAGE__KIND`: `s3` (default) or `local`. Local keeps every object
    /// as a file under [`Self::path`] and serves it through the server's own
    /// media route — no object store at all, the Raspberry Pi setup.
    #[serde(default = "default_storage_kind")]
    pub kind: String,

    /// `STORAGE__PATH`: the folder local storage writes to. Unset ⇒
    /// `/data/media`. Ignored for `s3`.
    pub path: Option<String>,

    /// `STORAGE__PROXY`: with `s3`, stream through the server's media route
    /// instead of handing out presigned links to the store's own host. For
    /// networks that block cloud-storage hosts (company firewalls), at the
    /// cost of the server carrying the audio. Always on for `local`.
    #[serde(default)]
    pub proxy: bool,

    /// `STORAGE__MEDIA_PROXY_URL`: with `s3`, a second way to the same
    /// objects for the networks that block the store's host — a service on
    /// your own domain that checks [`Self::media_proxy_secret`]'s signature
    /// and reads the bucket (the hosted edition's media Worker). Only for a
    /// client that asks (`route=proxy` on `GET /api/v2/stream`,
    /// `fallback_url` beside a v1 stream link); everyone else still gets the
    /// store's own presigned link. Unset ⇒ no second way.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub media_proxy_url: Option<String>,

    /// `STORAGE__MEDIA_PROXY_SECRET`: the key the media proxy checks links
    /// with. Its own key, not the session secret: the proxy holds it.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub media_proxy_secret: Option<String>,

    /// `STORAGE__FAMILY_QUOTA_BYTES`: the most one family may keep in
    /// storage (uploads and stored episodes; indexed library folders are not
    /// counted — nothing is copied). Unset ⇒ no limit. Over it, uploads and
    /// episode downloads answer `402`.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub family_quota_bytes: Option<i64>,

    /// S3 endpoint the backend talks to, e.g. `http://garage:3900`.
    #[serde(default)]
    pub endpoint: String,

    /// Endpoint reachable from browsers, used only for presigning URLs.
    /// Defaults to `endpoint` when unset. In Docker the backend reaches
    /// Garage via the service name while browsers need the host address,
    /// and SigV4 signatures cover the Host header, so both must be known.
    pub public_endpoint: Option<String>,

    #[serde(default = "default_s3_region")]
    pub region: String,

    #[serde(default)]
    pub bucket: String,
    #[serde(default)]
    pub access_key: String,
    #[serde(default)]
    pub secret_key: String,

    /// Force path-style addressing (required by Garage and MinIO).
    #[serde(default = "default_true")]
    pub path_style: bool,

    /// Apply a permissive GET/HEAD CORS policy to the bucket at startup.
    #[serde(default = "default_true")]
    pub set_cors: bool,
}

/// Read-only library folders: music and audiobook collections already on a
/// disk or NAS share, mounted into the container (`:ro`) and indexed where
/// they are. Nothing is copied and nothing is written there.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct LibraryConfig {
    /// `LIBRARY__MUSIC`: one music folder, organised by tags.
    pub music: Option<String>,
    /// `LIBRARY__AUDIOBOOKS`: one audiobook folder, a folder per book
    /// (`Author/Title/*.mp3`, `cover.jpg` beside them).
    pub audiobooks: Option<String>,
    /// `LIBRARY__FOLDERS`: more than one, as JSON —
    /// `[{"path": "/music2", "kind": "music"}, …]`; `kind` is `music` or
    /// `audiobooks`, an optional `visibility` is `family` (default) or
    /// `private`.
    pub folders: Option<String>,
    /// `LIBRARY__VISIBILITY`: who sees what the folders hold, `family`
    /// (default) or `private` to the family's admin.
    pub visibility: Option<String>,
    /// `LIBRARY__SCAN_INTERVAL_SECS`: how often folders are rescanned. Unset
    /// ⇒ hourly. A scan skips files whose size and time have not changed.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub scan_interval_secs: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AuthConfig {
    /// Secret key used to sign session JWTs.
    pub session_secret: String,

    /// Deprecated alias for `access_ttl_secs`, honoured only when that is unset.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub session_ttl_secs: Option<u64>,

    /// Access-token lifetime in seconds; **one hour** unless set. A stolen token
    /// is worth an hour, not the seven days the default used to be: every client
    /// refreshes (API_COMPATIBILITY.md §7), so nothing needs the long life.
    /// Security hardening plan, C5.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub access_ttl_secs: Option<u64>,

    /// Refresh-token lifetime in seconds (default 90 days).
    #[serde(default = "default_refresh_ttl")]
    pub refresh_ttl_secs: u64,

    /// Enable local username/password authentication.
    #[serde(default = "default_true")]
    pub local_enabled: bool,

    /// Allow public self-registration. When false, only admins can create accounts.
    #[serde(default)]
    pub registration_open: bool,

    /// Seed `admin@audio2.local` / `admin` when the users table is empty.
    /// **Off by default**: it is a fixed, documented credential with the admin
    /// role, so anywhere reachable must create its first admin through
    /// `POST /setup/complete` instead. The local compose stack turns it on.
    #[serde(default)]
    pub dev_seed_admin: bool,

    /// Microsoft Sign-In (Entra, `common` authority). Unset ⇒ `/auth/microsoft`
    /// answers 501 and `/auth/providers` reports it disabled.
    pub microsoft: Option<MicrosoftAuthConfig>,

    /// Google Sign-In. Unset ⇒ `/auth/google` answers 501 and
    /// `GET /auth/providers` reports it disabled. See docs/sso-payments-plan.md.
    pub google: Option<GoogleAuthConfig>,

    /// Sign in with Apple. Unset ⇒ `/auth/apple` answers 501 and
    /// `GET /auth/providers` reports it disabled. See docs/sso-payments-plan.md.
    pub apple: Option<AppleAuthConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GoogleCloudConfig {
    /// API key for the Books API, used by the audiobook identify flow
    /// (`metadata::google_books`).
    ///
    /// **Optional, but not really.** The Books API answers unauthenticated
    /// requests against a per-IP anonymous quota shared with every other
    /// keyless caller on that address — which is observably exhausted a lot of
    /// the time (a plain `curl` from a home connection came back
    /// `429 RESOURCE_EXHAUSTED` during development). A key moves the quota to
    /// our own project. Unset still works; it just fails whenever the shared
    /// pool is dry, and there is no way to tell that apart from an outage.
    pub books_api_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MetadataConfig {
    /// Base URL of the `music-metadata` service, e.g. `http://music-metadata:8090`.
    /// A private-network address: the service holds no per-user data but has no
    /// business being reachable from the internet.
    pub base_url: String,

    /// The pre-shared key the service checks (`Authorization: Bearer …`). A
    /// second line of defence behind network isolation, not the primary one.
    pub api_key: String,
}

/// The public MusicBrainz web service (musicbrainz.org `/ws/2`), used for
/// "identify" when the private metadata service (`METADATA__*`) is not set.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MusicBrainzConfig {
    /// `MUSICBRAINZ__ENABLED=false` keeps the server from contacting it at all.
    pub enabled: bool,
    /// Who to contact about this server's requests, sent in the User-Agent as
    /// MusicBrainz asks: an e-mail address or a URL. Unset ⇒ the project's.
    pub contact: Option<String>,
}

/// Which edition an identify run prefers when several fit equally, unless the
/// run says otherwise: `IDENTIFY__PREFER_COUNTRIES=CZ,XE` (MusicBrainz's codes,
/// XE Europe, XW worldwide) and `IDENTIFY__PREFER_FORMATS=cd,digital`. Unset ⇒
/// official studio album, then the earliest date.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct IdentifyConfig {
    pub prefer_countries: Option<String>,
    pub prefer_formats: Option<String>,
}

impl IdentifyConfig {
    pub fn prefer(&self) -> crate::metadata::Prefer {
        let list = |v: &Option<String>| {
            v.as_deref().map(|s| s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()).unwrap_or_default()
        };
        crate::metadata::Prefer { countries: list(&self.prefer_countries), formats: list(&self.prefer_formats) }
    }
}

/// AcoustID (`ACOUSTID__API_KEY`, an application key from
/// acoustid.org/new-application). Its free use is non-commercial; a hosted
/// service needs a paid plan.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct AcoustidConfig {
    pub api_key: Option<String>,
    /// Another AcoustID-compatible server; unset ⇒ api.acoustid.org.
    pub base_url: Option<String>,
    /// Lookups a month at most (`ACOUSTID__MONTHLY_LIMIT`); unset ⇒ no limit.
    pub monthly_limit: Option<i64>,
}

/// Never prints the key.
impl std::fmt::Debug for AcoustidConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcoustidConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "[set]"))
            .field("base_url", &self.base_url)
            .field("monthly_limit", &self.monthly_limit)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ItunesConfig {
    /// `ITUNES__ENABLED=false`: no podcast search without the metadata service.
    pub enabled: bool,
}

impl Default for ItunesConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Which songs get an acoustic fingerprint (Chromaprint, through ffmpeg), the
/// evidence that identifies a recording whatever its tags say.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FingerprintConfig {
    pub mode: FingerprintMode,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FingerprintMode {
    /// Every song, soon after it is added or changed: reading local files
    /// costs nothing, and the fingerprints find duplicates too. The default.
    #[default]
    Import,
    /// Only songs that no identify has matched: for object storage, where
    /// every read is a request, and a paid AcoustID beyond its free lookups.
    Unidentified,
    /// None.
    Off,
}

impl Default for MusicBrainzConfig {
    fn default() -> Self {
        Self { enabled: true, contact: None }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MailConfig {
    /// SMTP submission server, e.g. `smtp.example.com`. Unset ⇒ no mail.
    #[serde(default)]
    pub smtp_host: Option<String>,
    /// Unset or blank ⇒ 465 for `tls`, 587 for `starttls`, 25 for `none`.
    /// Read as text: compose passes an unset variable as `""`.
    #[serde(default, deserialize_with = "blank_as_none")]
    pub smtp_port: Option<u16>,
    #[serde(default)]
    pub smtp_user: Option<String>,
    #[serde(default)]
    pub smtp_password: Option<String>,
    /// `tls` (implicit TLS, the default), `starttls`, or `none` for a relay on
    /// a private network. Credentials are never sent without TLS.
    #[serde(default)]
    pub smtp_security: Option<String>,
    /// Envelope + header From address. Most providers only accept the
    /// address of the mailbox you authenticate as.
    pub from_address: String,
    /// Display name on the From header, e.g. `own.audio`.
    #[serde(default = "default_mail_from_name")]
    pub from_name: String,
}

/// An optional number that a compose file may pass as `""` (an unset `.env`
/// variable): blank reads as unset instead of failing the whole config.
fn blank_as_none<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + std::str::FromStr,
    T::Err: std::fmt::Display,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw<T> {
        Number(T),
        Text(String),
    }
    match Option::<Raw<T>>::deserialize(d)? {
        None => Ok(None),
        Some(Raw::Number(n)) => Ok(Some(n)),
        Some(Raw::Text(t)) if t.trim().is_empty() => Ok(None),
        Some(Raw::Text(t)) => t.trim().parse().map(Some).map_err(serde::de::Error::custom),
    }
}

impl MailConfig {
    /// `Some` and not blank: compose files pass unset variables as `""`.
    pub fn smtp_host(&self) -> Option<&str> {
        self.smtp_host.as_deref().map(str::trim).filter(|h| !h.is_empty())
    }
}

fn default_mail_from_name() -> String {
    "own.audio".to_string()
}

/// Microsoft sign-in through the `common` authority, so both work/school and
/// personal Microsoft accounts can sign in. Shaped like `GoogleAuthConfig`
/// deliberately — the flow is the same loopback + PKCE exchange and the only
/// real difference is in token verification (see `oidc::verify_microsoft_id_token`).
#[derive(Debug, Clone, Deserialize)]
pub struct MicrosoftAuthConfig {
    /// Master switch, independent of whether credentials are set, so they can be
    /// configured and exercised before the feature goes live for real users.
    #[serde(default)]
    pub enabled: bool,

    /// Comma-separated application (client) IDs accepted as the ID token `aud`.
    pub client_ids: String,

    /// The Entra app registration used server-side for the loopback
    /// authorization-code exchange. The secret stays here rather than in any
    /// client: the app only ever posts a `code`.
    pub desktop_client_id: Option<String>,
    pub desktop_client_secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GoogleAuthConfig {
    /// Master switch, independent of whether credentials below are set.
    /// **Off by default** so credentials can be configured and tested ahead
    /// of the public rollout without going live for real users — flip
    /// `AUTH__GOOGLE__ENABLED=true` when it's time, and back to `false` to
    /// pull it again without touching or removing the credentials.
    #[serde(default)]
    pub enabled: bool,

    /// Comma-separated OAuth client IDs accepted as the ID token `aud`
    /// (desktop, iOS, and web clients all listed here as they come online).
    pub client_ids: String,

    /// The "Desktop app" OAuth client used server-side for the loopback
    /// authorization-code exchange (`POST /auth/google` with a `code`).
    /// Not confidential in Google's own threat model for installed apps,
    /// but still kept server-side rather than embedded in the Mac app.
    pub desktop_client_id: Option<String>,
    pub desktop_client_secret: Option<String>,

    /// The "Web application" client, handed to the web console so it can run
    /// Google Identity Services. Served through `/auth/providers` rather than
    /// baked into the bundle at build time — the UI ships inside the backend,
    /// so a build-time value would force self-hosters to rebuild it.
    ///
    /// Public by design: it appears in the page source either way. It must
    /// also be listed in `client_ids`, which is what actually admits a token.
    pub web_client_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppleAuthConfig {
    /// Master switch, independent of whether `client_ids` is set — see
    /// `GoogleAuthConfig::enabled`, same reasoning. **Off by default.**
    #[serde(default)]
    pub enabled: bool,

    /// Comma-separated `aud` values accepted in Apple identity tokens: app
    /// bundle IDs and/or the Services ID, as clients come online.
    pub client_ids: String,

    /// The Services ID the web app hands to Apple's JS SDK as `clientId`.
    /// Public by design, like `GoogleAuthConfig::web_client_id`, and must
    /// also appear in `client_ids`. Unset ⇒ no Apple button on the web.
    ///
    /// The same Services ID runs the browser sign-in for apps without Apple's SDK (Android:
    /// `GET /api/v2/auth/apple/start`), whose Return URL is `<SERVER__BASE_URL>/api/v2/auth/apple/return`.
    pub web_client_id: Option<String>,

    /// `AUTH__APPLE__APP_REDIRECT_URIS`: where that browser sign-in may send an app back to,
    /// comma-separated, each an app's own scheme (`audio.own.musicplayer:/apple`), never an
    /// `http(s)` address. Unset or blank ⇒ [`DEFAULT_APPLE_APP_REDIRECT_URIS`], the own.audio
    /// apps'.
    #[serde(default)]
    pub app_redirect_uris: Option<String>,
}

/// The own.audio Android apps' return addresses for Sign in with Apple in a browser.
pub const DEFAULT_APPLE_APP_REDIRECT_URIS: &str =
    "audio.own.musicplayer:/apple,audio.own.bookplayer:/apple,audio.own.podcastplayer:/apple";

impl AppleAuthConfig {
    /// The app return addresses the browser sign-in accepts (see `app_redirect_uris`).
    pub fn app_redirect_uris(&self) -> Vec<String> {
        let listed = self.app_redirect_uris.as_deref().map(str::trim).filter(|s| !s.is_empty());
        listed
            .unwrap_or(DEFAULT_APPLE_APP_REDIRECT_URIS)
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }
}

impl AppConfig {
    /// Load configuration from environment variables (and optional `.env`).
    ///
    /// Naming convention: nested fields are mapped with `__` as separator,
    /// e.g. `SERVER__PORT=8080` sets `server.port`.
    pub fn load() -> anyhow::Result<Self> {
        let cfg = config::Config::builder()
            .add_source(
                config::Environment::default()
                    .separator("__")
                    .try_parsing(true),
            )
            .build()
            .context("failed to build configuration")?;

        cfg.try_deserialize().context("failed to deserialize configuration")
    }
}

fn default_host() -> String {
    "0.0.0.0".to_string()
}

fn default_port() -> u16 {
    8080
}

fn default_log_level() -> String {
    "info".to_string()
}

/// One hour (RFC 9700 asks for short-lived access tokens; Google, Spotify and
/// Audiobookshelf use the same).
pub const DEFAULT_ACCESS_TTL_SECS: u64 = 3600;

fn default_refresh_ttl() -> u64 {
    86400 * 90 // 90 days
}

impl AppConfig {
    /// Parsed job-type allowlist for this process's worker loop, or `None`
    /// to claim every job type (the default).
    pub fn worker_job_types(&self) -> Option<Vec<String>> {
        self.worker_job_types
            .as_ref()
            .map(|raw| raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
    }

    /// Jobs run concurrently by this process's worker loop; never zero, since
    /// zero would claim jobs it can never run.
    pub fn worker_max_concurrent_jobs(&self) -> usize {
        self.worker_max_concurrent_jobs.unwrap_or(4).max(1)
    }
}

impl AuthConfig {
    /// Effective access-JWT TTL: `access_ttl_secs` when set, else the
    /// deprecated `session_ttl_secs`.
    pub fn access_ttl(&self) -> u64 {
        self.access_ttl_secs.or(self.session_ttl_secs).unwrap_or(DEFAULT_ACCESS_TTL_SECS)
    }
}

fn default_true() -> bool {
    true
}

fn default_storage_kind() -> String {
    "s3".to_string()
}

fn default_s3_region() -> String {
    "garage".to_string()
}
