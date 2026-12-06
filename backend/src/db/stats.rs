// SPDX-License-Identifier: AGPL-3.0-or-later
/// Listening history and statistics (migration 0020).
///
/// Sessions arrive one of two ways:
///   * **reported** — a client posts explicit spans to `/playback/sessions`
///     or `/api/v2/me/plays`, batched and idempotent so Android WorkManager /
///     iOS background tasks can retry safely.
///   * **derived** — inferred from progress saves, so clients that only ever
///     save a position (the book and podcast apps, Subsonic apps) still produce
///     stats. Derivation is skipped for a device that reports the same kind
///     explicitly, and a reported session replaces the derived spans it
///     overlaps; together that keeps the two from double-counting without
///     one app's plays switching off another app's progress.
use anyhow::Context;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// Longest plausible single listening span. Anything beyond this is a client
/// bug or a device that slept mid-playback; clamped rather than trusted.
const MAX_SESSION_SECS: i64 = 6 * 3600;

/// A client-reported listening span.
#[derive(Debug, Clone)]
pub struct SessionInput {
    pub media_kind: String,
    pub item_id: Uuid,
    pub part_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub seconds_listened: i32,
    pub playback_speed: Option<f64>,
    pub device_kind: String,
    pub client_session_id: Option<String>,
    /// Why playback stopped, when the client said. None means "not reported",
    /// which is not the same as "stopped normally" — it contributes no signal.
    pub ended_reason: Option<String>,
    /// The device (refresh-token chain) that reported it, when known.
    pub device_id: Option<Uuid>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SessionRow {
    pub id: Uuid,
    pub media_kind: String,
    pub item_id: Uuid,
    pub part_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub seconds_listened: i32,
    pub device_kind: String,
    pub source: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct KindTotal {
    pub media_kind: String,
    pub seconds_listened: i64,
    pub session_count: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DayTotal {
    pub day: NaiveDate,
    pub seconds_listened: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DayKindTotal {
    pub day: NaiveDate,
    pub media_kind: String,
    pub seconds_listened: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ItemTotal {
    pub media_kind: String,
    pub item_id: Uuid,
    pub seconds_listened: i64,
    pub session_count: i64,
}

/// Insert a batch of reported sessions, ignoring any whose
/// `client_session_id` was already stored. Returns how many were new.
///
/// Callers should treat a duplicate as success: a retry after a lost response
/// must be a no-op, not an error.
///
/// A new session takes the place of the spans derived from the same device's
/// progress saves over the same time: a client that saves progress while it
/// plays and reports the play when it stops (the Mac, the TV, the console)
/// has its progress derived until its first report reaches the server.
pub async fn record_sessions(
    pool: &PgPool,
    user_id: Uuid,
    sessions: &[SessionInput],
) -> anyhow::Result<u64> {
    if sessions.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await.context("db: begin session batch")?;
    let mut inserted = 0_u64;

    for s in sessions {
        let seconds = s.seconds_listened.clamp(0, MAX_SESSION_SECS as i32);

        let result = sqlx::query(
            "INSERT INTO listening_sessions
                 (user_id, media_kind, item_id, part_id, started_at, ended_at,
                  seconds_listened, playback_speed, device_kind, source, client_session_id,
                  ended_reason, device_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'reported', $10, $11, $12)
             ON CONFLICT (user_id, client_session_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(&s.media_kind)
        .bind(s.item_id)
        .bind(s.part_id)
        .bind(s.started_at)
        .bind(s.ended_at)
        .bind(seconds)
        .bind(s.playback_speed)
        .bind(&s.device_kind)
        .bind(s.client_session_id.as_deref())
        .bind(s.ended_reason.as_deref())
        .bind(s.device_id)
        .execute(&mut *tx)
        .await
        .context("db: insert listening session")?;

        if result.rows_affected() == 0 {
            continue;
        }
        inserted += 1;

        // The slack covers derived spans being stamped by the server's clock or
        // at the save, not at the moment playback started or stopped.
        sqlx::query(
            "DELETE FROM listening_sessions
              WHERE user_id = $1 AND source = 'derived' AND media_kind = $2 AND item_id = $3
                AND (media_kind <> 'podcast' OR part_id IS NOT DISTINCT FROM $4)
                AND started_at < $6 + make_interval(secs => $8)
                AND ended_at > $5 - make_interval(secs => $8)
                AND ($7::uuid IS NULL OR device_id IS NULL OR device_id = $7)",
        )
        .bind(user_id)
        .bind(&s.media_kind)
        .bind(s.item_id)
        .bind(s.part_id)
        .bind(s.started_at)
        .bind(s.ended_at)
        .bind(s.device_id)
        .bind(OVERLAP_SLACK_SECS as f64)
        .execute(&mut *tx)
        .await
        .context("db: drop derived spans a reported session replaces")?;
    }

    tx.commit().await.context("db: commit session batch")?;
    Ok(inserted)
}

/// How far apart a reported session and a derived span may be and still be the
/// same listening.
const OVERLAP_SLACK_SECS: i64 = 60;

/// True when this device reports plays of this kind explicitly (a reported
/// row in the last 7 days). Its progress saves then derive nothing, so the two
/// never double-count. Decided per kind and per device on purpose: a person
/// who reports music plays from one app and only saves book progress in
/// another keeps both in their statistics.
///
/// Rows from before devices were recorded (and callers without a device)
/// match on the device kind instead.
pub async fn reports_explicitly(
    pool: &PgPool,
    user_id: Uuid,
    media_kind: &str,
    device_id: Option<Uuid>,
    device_kind: &str,
) -> anyhow::Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
             SELECT 1 FROM listening_sessions
             WHERE user_id = $1 AND source = 'reported' AND media_kind = $2
               AND started_at > now() - INTERVAL '7 days'
               AND (device_id = $3
                    OR ((device_id IS NULL OR $3::uuid IS NULL) AND device_kind = $4)))",
    )
    .bind(user_id)
    .bind(media_kind)
    .bind(device_id)
    .bind(device_kind)
    .fetch_one(pool)
    .await
    .context("db: check explicit session usage")
}

/// Listening inferred from progress saves.
#[derive(Debug, Clone)]
pub struct DerivedSpan<'a> {
    pub user_id: Uuid,
    pub media_kind: &'a str,
    pub item_id: Uuid,
    pub part_id: Option<Uuid>,
    /// How far the position advanced.
    pub listened_secs: f64,
    /// When the save that ends the span was made.
    pub ended_at: DateTime<Utc>,
    pub device_kind: &'a str,
    pub device_id: Option<Uuid>,
    /// The time of the save this one continues from. A derived session that
    /// ended there grows by this span instead of a new row being written, so
    /// an hour of a book saved every 30 seconds is one session, not 120 —
    /// and so one listen through a song is one play. `None` (a scrobble, a
    /// first save) always starts a new session.
    pub continues: Option<DateTime<Utc>>,
}

/// Record a listening span inferred from progress.
///
/// Non-positive spans (seeks backwards, no-op saves) and implausibly large
/// ones (a seek to the end) are ignored rather than clamped: a forward seek is
/// not listening. Rows are written without an `ended_reason`: derivation is
/// inference, not observation, and the preference model
/// (`music_track_affinity`) reads only sessions that carry one.
pub async fn record_derived(pool: &PgPool, span: &DerivedSpan<'_>) -> anyhow::Result<()> {
    // `!is_finite()` keeps the NaN rejection the negated comparison used to do.
    let secs = span.listened_secs;
    if !secs.is_finite() || secs < 1.0 || secs > MAX_SESSION_SECS as f64 {
        return Ok(());
    }
    if reports_explicitly(pool, span.user_id, span.media_kind, span.device_id, span.device_kind).await? {
        return Ok(());
    }
    let seconds = secs as i32;

    if let Some(continues) = span.continues {
        // Tolerance: the v1 paths stamp the span with the server's clock and the
        // previous save with the database's.
        let grown = sqlx::query(
            "UPDATE listening_sessions
                SET ended_at = $6, seconds_listened = seconds_listened + $7
              WHERE id = (
                    SELECT id FROM listening_sessions
                     WHERE user_id = $1 AND source = 'derived' AND media_kind = $2 AND item_id = $3
                       AND (media_kind <> 'podcast' OR part_id IS NOT DISTINCT FROM $4)
                       AND device_kind = $5 AND device_id IS NOT DISTINCT FROM $8
                       AND ended_at BETWEEN $9 - INTERVAL '5 seconds' AND $9 + INTERVAL '5 seconds'
                       AND ended_at <= $6
                       AND started_at > $6 - make_interval(secs => $10)
                       AND seconds_listened + $7 <= $11
                     ORDER BY ended_at DESC
                     LIMIT 1)",
        )
        .bind(span.user_id)
        .bind(span.media_kind)
        .bind(span.item_id)
        .bind(span.part_id)
        .bind(span.device_kind)
        .bind(span.ended_at)
        .bind(seconds)
        .bind(span.device_id)
        .bind(continues)
        .bind(MAX_SESSION_SECS as f64 * 2.0)
        .bind(MAX_SESSION_SECS as i32)
        .execute(pool)
        .await
        .context("db: grow derived listening session")?;
        if grown.rows_affected() > 0 {
            return Ok(());
        }
    }

    sqlx::query(
        "INSERT INTO listening_sessions
             (user_id, media_kind, item_id, part_id, started_at, ended_at,
              seconds_listened, device_kind, source, device_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'derived', $9)",
    )
    .bind(span.user_id)
    .bind(span.media_kind)
    .bind(span.item_id)
    .bind(span.part_id)
    .bind(span.ended_at - Duration::seconds(seconds as i64))
    .bind(span.ended_at)
    .bind(seconds)
    .bind(span.device_kind)
    .bind(span.device_id)
    .execute(pool)
    .await
    .context("db: insert derived listening session")?;

    Ok(())
}

/// Record a listening span inferred from a progress jump, ending now — the v1
/// progress endpoints and Subsonic. See [`record_derived`].
#[allow(clippy::too_many_arguments)]
pub async fn derive_from_progress(
    pool: &PgPool,
    user_id: Uuid,
    media_kind: &str,
    item_id: Uuid,
    part_id: Option<Uuid>,
    delta_secs: f64,
    device_kind: &str,
    device_id: Option<Uuid>,
    continues: Option<DateTime<Utc>>,
) -> anyhow::Result<()> {
    record_derived(
        pool,
        &DerivedSpan {
            user_id,
            media_kind,
            item_id,
            part_id,
            listened_secs: delta_secs,
            ended_at: Utc::now(),
            device_kind,
            device_id,
            continues,
        },
    )
    .await
}

// ── What counts as a play ─────────────────────────────────────────────────

/// Heard this long, a session is a play whatever the item's length (Last.fm's
/// rule: half the length or four minutes).
pub const PLAY_MIN_SECS: i32 = 240;

/// SQL: whether the session aliased `s` is a play rather than a skip, a
/// sample or a pause — it ran to the end, or was heard for half the item's
/// length or four minutes. Used by every play count and "most played" list;
/// time listened is counted from every session regardless. `duration` is an SQL
/// expression for the item's length in seconds (NULL when unknown: then only
/// the four minutes count).
pub fn counts_as_play(s: &str, duration: &str) -> String {
    format!(
        "({s}.ended_reason = 'completed' OR {s}.seconds_listened >= {PLAY_MIN_SECS} \
          OR (({duration}) > 0 AND {s}.seconds_listened * 2 >= ({duration})))"
    )
}

/// SQL: the length in seconds of what the session aliased `s` played — the
/// track, the episode; NULL for a book, which only the four minutes make a play of.
pub fn session_duration(s: &str) -> String {
    format!(
        "CASE {s}.media_kind \
           WHEN 'music' THEN (SELECT d.duration_secs FROM music_tracks d WHERE d.id = {s}.item_id) \
           WHEN 'podcast' THEN (SELECT d.duration_secs FROM podcast_episodes d WHERE d.id = COALESCE({s}.part_id, {s}.item_id)) \
         END"
    )
}

/// SQL: [`counts_as_play`] for any kind of session aliased `s`.
fn is_play(s: &str) -> String {
    counts_as_play(s, &session_duration(s))
}

// ── Aggregates ────────────────────────────────────────────────────────────
//
// `tz_offset_minutes` shifts UTC timestamps into the caller's local time
// before bucketing by day, so "yesterday" means the listener's yesterday
// rather than the server's.

pub async fn totals_by_kind(
    pool: &PgPool,
    user_id: Uuid,
    since: DateTime<Utc>,
) -> anyhow::Result<Vec<KindTotal>> {
    sqlx::query_as::<_, KindTotal>(
        "SELECT media_kind,
                COALESCE(SUM(seconds_listened), 0)::bigint AS seconds_listened,
                COUNT(*)::bigint AS session_count
         FROM listening_sessions
         WHERE user_id = $1 AND started_at >= $2
         GROUP BY media_kind
         ORDER BY media_kind",
    )
    .bind(user_id)
    .bind(since)
    .fetch_all(pool)
    .await
    .context("db: listening totals by kind")
}

pub async fn totals_by_day(
    pool: &PgPool,
    user_id: Uuid,
    since: DateTime<Utc>,
    tz_offset_minutes: i32,
) -> anyhow::Result<Vec<DayTotal>> {
    sqlx::query_as::<_, DayTotal>(
        "SELECT (started_at + make_interval(mins => $3))::date AS day,
                COALESCE(SUM(seconds_listened), 0)::bigint AS seconds_listened
         FROM listening_sessions
         WHERE user_id = $1 AND started_at >= $2
         GROUP BY 1
         ORDER BY 1",
    )
    .bind(user_id)
    .bind(since)
    .bind(tz_offset_minutes)
    .fetch_all(pool)
    .await
    .context("db: listening totals by day")
}

/// Like `totals_by_day`, split by media kind — the per-cloud activity grids.
pub async fn totals_by_day_and_kind(
    pool: &PgPool,
    user_id: Uuid,
    since: DateTime<Utc>,
    tz_offset_minutes: i32,
) -> anyhow::Result<Vec<DayKindTotal>> {
    sqlx::query_as::<_, DayKindTotal>(
        "SELECT (started_at + make_interval(mins => $3))::date AS day,
                media_kind,
                COALESCE(SUM(seconds_listened), 0)::bigint AS seconds_listened
         FROM listening_sessions
         WHERE user_id = $1 AND started_at >= $2
         GROUP BY 1, 2
         ORDER BY 1, 2",
    )
    .bind(user_id)
    .bind(since)
    .bind(tz_offset_minutes)
    .fetch_all(pool)
    .await
    .context("db: listening totals by day and kind")
}

pub async fn top_items(
    pool: &PgPool,
    user_id: Uuid,
    since: DateTime<Utc>,
    limit: i64,
) -> anyhow::Result<Vec<ItemTotal>> {
    sqlx::query_as::<_, ItemTotal>(
        "SELECT media_kind, item_id,
                COALESCE(SUM(seconds_listened), 0)::bigint AS seconds_listened,
                COUNT(*)::bigint AS session_count
         FROM listening_sessions
         WHERE user_id = $1 AND started_at >= $2
         GROUP BY media_kind, item_id
         ORDER BY seconds_listened DESC
         LIMIT $3",
    )
    .bind(user_id)
    .bind(since)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("db: top listened items")
}

pub async fn recent_sessions(
    pool: &PgPool,
    user_id: Uuid,
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<SessionRow>> {
    sqlx::query_as::<_, SessionRow>(
        "SELECT id, media_kind, item_id, part_id, started_at, ended_at,
                seconds_listened, device_kind, source
         FROM listening_sessions
         WHERE user_id = $1
         ORDER BY started_at DESC
         LIMIT $2 OFFSET $3",
    )
    .bind(user_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .context("db: recent listening sessions")
}

/// Consecutive days ending today (in the caller's timezone) with any
/// listening. Returns 0 when there was none today.
pub async fn current_streak_days(
    pool: &PgPool,
    user_id: Uuid,
    tz_offset_minutes: i32,
) -> anyhow::Result<i64> {
    let days: Vec<NaiveDate> = sqlx::query_scalar(
        "SELECT DISTINCT (started_at + make_interval(mins => $2))::date AS day
         FROM listening_sessions
         WHERE user_id = $1
           AND started_at > now() - INTERVAL '400 days'
         ORDER BY day DESC",
    )
    .bind(user_id)
    .bind(tz_offset_minutes)
    .fetch_all(pool)
    .await
    .context("db: listening streak")?;

    let today = (Utc::now() + Duration::minutes(tz_offset_minutes as i64)).date_naive();
    let mut streak = 0_i64;
    let mut expected = today;

    for day in days {
        if day == expected {
            streak += 1;
            expected -= Duration::days(1);
        } else if day < expected {
            break;
        }
    }

    Ok(streak)
}

/// Count of audiobooks this user has finished. `audiobook_progress` is one row per
/// (user, book) — the whole-book playback head, not per file — so `completed` here is
/// already a whole-book flag, set true when the last file of a book finishes playing
/// (see `PlaybackEngine.handleFileDidFinish` on the clients). No `since`/range filter:
/// this is a lifetime count, unlike the rest of this module.
pub async fn completed_items_count(pool: &PgPool, user_id: Uuid) -> anyhow::Result<i64> {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::bigint FROM audiobook_progress WHERE user_id = $1 AND completed = true",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .context("db: completed audiobook count")
}

// ── Daily rollup ──────────────────────────────────────────────────────────

/// Rebuild the rollup for the last `days` days. Idempotent, so the nightly
/// job can safely re-run and pick up late-arriving offline batches.
pub async fn rebuild_daily_rollup(pool: &PgPool, days: i32) -> anyhow::Result<u64> {
    let result = sqlx::query(
        "INSERT INTO listening_daily (user_id, day, media_kind, seconds_listened, session_count)
         SELECT user_id,
                started_at::date,
                media_kind,
                SUM(seconds_listened)::bigint,
                COUNT(*)::int
         FROM listening_sessions
         WHERE started_at >= (now() - make_interval(days => $1))
         GROUP BY user_id, started_at::date, media_kind
         ON CONFLICT (user_id, day, media_kind) DO UPDATE
             SET seconds_listened = EXCLUDED.seconds_listened,
                 session_count    = EXCLUDED.session_count,
                 updated_at       = now()",
    )
    .bind(days)
    .execute(pool)
    .await
    .context("db: rebuild listening rollup")?;

    Ok(result.rows_affected())
}

// ── Stats privacy (D2) ────────────────────────────────────────────────────

/// Whether a family admin may read this member's statistics.
pub async fn stats_visibility(
    pool: &PgPool,
    family_id: Uuid,
    user_id: Uuid,
) -> anyhow::Result<Option<String>> {
    sqlx::query_scalar::<_, String>(
        "SELECT stats_visibility FROM family_members
         WHERE family_id = $1 AND user_id = $2",
    )
    .bind(family_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .context("db: read stats visibility")
}

pub async fn set_stats_visibility(
    pool: &PgPool,
    family_id: Uuid,
    user_id: Uuid,
    visibility: &str,
) -> anyhow::Result<bool> {
    let result = sqlx::query(
        "UPDATE family_members SET stats_visibility = $3
         WHERE family_id = $1 AND user_id = $2",
    )
    .bind(family_id)
    .bind(user_id)
    .bind(visibility)
    .execute(pool)
    .await
    .context("db: set stats visibility")?;

    Ok(result.rows_affected() == 1)
}

/// True when the member carries any `deny_all` policy — a restricted
/// ("managed") account, typically a child's. Family admins may enable stats
/// visibility for these without the member's own consent; see D2.
pub async fn is_restricted_member(
    pool: &PgPool,
    family_id: Uuid,
    user_id: Uuid,
) -> anyhow::Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
             SELECT 1 FROM member_media_policy
             WHERE family_id = $1 AND user_id = $2 AND policy = 'deny_all')",
    )
    .bind(family_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .context("db: check restricted member")
}

/// Streaming activity by rolling window (last 1/7/30 days), instance-wide —
/// for the admin dashboard. Reads `listening_sessions` directly rather than
/// the `listening_daily` rollup: nothing currently enqueues the job that
/// would populate that table, and at this deployment's actual scale a plain
/// scan of the last 30 days is cheap. `(seconds, sessions, active_listeners)`
/// per window.
pub async fn streaming_totals(
    pool: &PgPool,
) -> anyhow::Result<((i64, i64, i64), (i64, i64, i64), (i64, i64, i64))> {
    sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64, i64, i64, i64)>(
        "SELECT
             COALESCE(SUM(seconds_listened) FILTER (WHERE started_at >= now() - interval '1 day'), 0)::BIGINT,
             COUNT(*) FILTER (WHERE started_at >= now() - interval '1 day')::BIGINT,
             COUNT(DISTINCT user_id) FILTER (WHERE started_at >= now() - interval '1 day')::BIGINT,
             COALESCE(SUM(seconds_listened) FILTER (WHERE started_at >= now() - interval '7 days'), 0)::BIGINT,
             COUNT(*) FILTER (WHERE started_at >= now() - interval '7 days')::BIGINT,
             COUNT(DISTINCT user_id) FILTER (WHERE started_at >= now() - interval '7 days')::BIGINT,
             COALESCE(SUM(seconds_listened) FILTER (WHERE started_at >= now() - interval '30 days'), 0)::BIGINT,
             COUNT(*) FILTER (WHERE started_at >= now() - interval '30 days')::BIGINT,
             COUNT(DISTINCT user_id) FILTER (WHERE started_at >= now() - interval '30 days')::BIGINT
         FROM listening_sessions
         WHERE started_at >= now() - interval '30 days'",
    )
    .fetch_one(pool)
    .await
    .map(|(s1, n1, l1, s7, n7, l7, s30, n30, l30)| ((s1, n1, l1), (s7, n7, l7), (s30, n30, l30)))
    .context("db: streaming totals")
}

// ── /api/v2: ranges, groups, the history page ─────────────────────────────

/// Totals per media kind for listening that started in `[from, to)`; `kinds` keeps only those.
/// `session_count` is the plays among it ([`counts_as_play`]); the seconds are all of it.
pub async fn totals_between(
    pool: &PgPool,
    user_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    kinds: Option<&[String]>,
) -> anyhow::Result<Vec<KindTotal>> {
    let sql = format!(
        "SELECT media_kind,
                COALESCE(SUM(seconds_listened), 0)::bigint AS seconds_listened,
                COUNT(*) FILTER (WHERE {})::bigint AS session_count
           FROM listening_sessions s
          WHERE user_id = $1 AND started_at >= $2 AND started_at < $3
            AND ($4::text[] IS NULL OR media_kind = ANY($4))
          GROUP BY media_kind
          ORDER BY media_kind",
        is_play("s")
    );
    sqlx::query_as::<_, KindTotal>(&sql)
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(kinds)
    .fetch_all(pool)
    .await
    .context("db: listening totals between")
}

/// (bucket's first day, media kind, seconds, plays) per `group` (`day`, `week`, `month`) in the
/// listener's local time, in bucket order.
#[allow(clippy::too_many_arguments)]
pub async fn totals_grouped(
    pool: &PgPool,
    user_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    kinds: Option<&[String]>,
    group: &str,
    tz_offset_minutes: i32,
) -> anyhow::Result<Vec<(NaiveDate, String, i64, i64)>> {
    let sql = format!(
        "SELECT date_trunc($5, (started_at AT TIME ZONE 'UTC') + make_interval(mins => $6))::date AS bucket,
                media_kind,
                COALESCE(SUM(seconds_listened), 0)::bigint,
                COUNT(*) FILTER (WHERE {})::bigint
           FROM listening_sessions s
          WHERE user_id = $1 AND started_at >= $2 AND started_at < $3
            AND ($4::text[] IS NULL OR media_kind = ANY($4))
          GROUP BY bucket, media_kind
          ORDER BY bucket, media_kind",
        is_play("s")
    );
    sqlx::query_as(&sql)
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(kinds)
    .bind(group)
    .bind(tz_offset_minutes)
    .fetch_all(pool)
    .await
    .context("db: listening totals grouped")
}

/// The items listened to longest in `[from, to)`; an episode by itself, not its show.
pub async fn top_between(
    pool: &PgPool,
    user_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    kinds: Option<&[String]>,
    limit: i64,
) -> anyhow::Result<Vec<ItemTotal>> {
    let sql = format!(
        "SELECT media_kind,
                CASE WHEN media_kind = 'podcast' THEN COALESCE(part_id, item_id) ELSE item_id END AS item_id,
                SUM(seconds_listened)::bigint AS seconds_listened,
                COUNT(*) FILTER (WHERE {})::bigint AS session_count
           FROM listening_sessions s
          WHERE user_id = $1 AND started_at >= $2 AND started_at < $3
            AND ($4::text[] IS NULL OR media_kind = ANY($4))
          GROUP BY 1, 2
          ORDER BY seconds_listened DESC, 2
          LIMIT $5",
        is_play("s")
    );
    sqlx::query_as::<_, ItemTotal>(&sql)
    .bind(user_id)
    .bind(from)
    .bind(to)
    .bind(kinds)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("db: top items between")
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PlayRow {
    pub id: Uuid,
    pub media_kind: String,
    pub item_id: Uuid,
    pub part_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    pub seconds_listened: i32,
    pub playback_speed: Option<f64>,
    pub device_kind: String,
    pub source: String,
    pub client_session_id: Option<String>,
    pub ended_reason: Option<String>,
}

/// One page of a listener's plays, newest first, after `(started_at, id)`. The bare
/// `started_at <=` makes the page a seek on `(user_id, started_at)` at any depth (CAPACITY.md);
/// the row comparison only breaks ties.
pub async fn plays_page(pool: &PgPool, user_id: Uuid, after: Option<(DateTime<Utc>, Uuid)>, limit: i64) -> anyhow::Result<Vec<PlayRow>> {
    const COLS: &str = "id, media_kind, item_id, part_id, started_at, ended_at, seconds_listened, playback_speed, \
                        device_kind, source, client_session_id, ended_reason";
    let first = format!("SELECT {COLS} FROM listening_sessions WHERE user_id = $1 ORDER BY started_at DESC, id DESC LIMIT $2");
    let next = format!(
        "SELECT {COLS} FROM listening_sessions
          WHERE user_id = $1 AND started_at <= $2 AND (started_at, id) < ($2, $3)
          ORDER BY started_at DESC, id DESC LIMIT $4"
    );
    let query = match after {
        None => sqlx::query_as::<_, PlayRow>(&first)
        .bind(user_id)
        .bind(limit),
        Some((at, id)) => sqlx::query_as::<_, PlayRow>(&next)
        .bind(user_id)
        .bind(at)
        .bind(id)
        .bind(limit),
    };
    query.fetch_all(pool).await.context("db: plays page")
}


/// The members whose figures a household admin may see: the admin, and everyone who shares
/// them with the admins (`stats_visibility = 'family_admin'`), in join order.
pub async fn sharing_members(pool: &PgPool, family_id: Uuid, admin_id: Uuid) -> anyhow::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT user_id FROM family_members
          WHERE family_id = $1 AND (user_id = $2 OR stats_visibility = 'family_admin')
          ORDER BY joined_at, user_id",
    )
    .bind(family_id)
    .bind(admin_id)
    .fetch_all(pool)
    .await
    .context("db: members sharing statistics")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db::access::Viewer;

    /// A throwaway database on the server `OWN_AUDIO_TEST_DATABASE_URL` points at, as the
    /// library scan tests make one; skipped without it.
    pub(crate) struct TestDb {
        admin: PgPool,
        name: String,
        url: String,
        pub(crate) pool: PgPool,
        pub(crate) user: Uuid,
        pub(crate) family: Uuid,
    }

    impl TestDb {
        pub(crate) async fn create() -> Option<Self> {
            let Ok(admin_url) = std::env::var("OWN_AUDIO_TEST_DATABASE_URL") else {
                eprintln!("skipped: OWN_AUDIO_TEST_DATABASE_URL is not set");
                return None;
            };
            let admin = crate::db::connect(&admin_url, 1).await.expect("connect to the test server");
            let name = format!("own_audio_stats_test_{}", Uuid::new_v4().simple());
            sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
            let mut url = url::Url::parse(&admin_url).unwrap();
            url.set_path(&name);
            let pool = crate::db::connect(url.as_str(), 4).await.unwrap();
            crate::db::migrate(&pool).await.unwrap();
            let user: Uuid = sqlx::query_scalar("INSERT INTO users (email, display_name) VALUES ('stats@example.com', 'Stats') RETURNING id")
                .fetch_one(&pool)
                .await
                .unwrap();
            let family: Uuid = sqlx::query_scalar("INSERT INTO families (name, created_by) VALUES ('Stats', $1) RETURNING id")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO family_members (family_id, user_id, role) VALUES ($1, $2, 'family_admin')")
                .bind(family)
                .bind(user)
                .execute(&pool)
                .await
                .unwrap();
            Some(Self { admin, name, url: url.to_string(), pool, user, family })
        }

        async fn track(&self, duration_secs: i32) -> Uuid {
            let object: Uuid = sqlx::query_scalar(
                "INSERT INTO media_objects (bucket, object_key, content_type) VALUES ('b', $1, 'audio/mpeg') RETURNING id",
            )
            .bind(Uuid::new_v4().to_string())
            .fetch_one(&self.pool)
            .await
            .unwrap();
            sqlx::query_scalar("INSERT INTO music_tracks (user_id, title, duration_secs, audio_object_id) VALUES ($1, 'T', $2, $3) RETURNING id")
                .bind(self.user)
                .bind(duration_secs)
                .bind(object)
                .fetch_one(&self.pool)
                .await
                .unwrap()
        }

        fn span<'a>(&self, kind: &'a str, item: Uuid, secs: f64, at: DateTime<Utc>, device: Uuid, continues: Option<DateTime<Utc>>) -> DerivedSpan<'a> {
            DerivedSpan {
                user_id: self.user,
                media_kind: kind,
                item_id: item,
                part_id: None,
                listened_secs: secs,
                ended_at: at,
                device_kind: "ios",
                device_id: Some(device),
                continues,
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn reported(
            &self,
            kind: &str,
            item: Uuid,
            started_at: DateTime<Utc>,
            secs: i32,
            device: Uuid,
            device_kind: &str,
            reason: Option<&str>,
        ) -> SessionInput {
            SessionInput {
                media_kind: kind.into(),
                item_id: item,
                part_id: None,
                started_at,
                ended_at: started_at + Duration::seconds(secs as i64),
                seconds_listened: secs,
                playback_speed: None,
                device_kind: device_kind.into(),
                client_session_id: Some(Uuid::new_v4().to_string()),
                ended_reason: reason.map(str::to_string),
                device_id: Some(device),
            }
        }

        /// (source, seconds) of every session of the item, oldest first.
        pub(crate) async fn sessions(&self, item: Uuid) -> Vec<(String, i32)> {
            sqlx::query_as("SELECT source, seconds_listened FROM listening_sessions WHERE item_id = $1 ORDER BY started_at, source")
                .bind(item)
                .fetch_all(&self.pool)
                .await
                .unwrap()
        }

        /// An app over this database, storing media in `media`.
        pub(crate) async fn state(&self, media: &std::path::Path) -> crate::app::AppState {
            let config: crate::app::AppConfig = serde_json::from_value(serde_json::json!({
                "server": {}, "database_url": self.url, "auth": {"session_secret": "s"},
                "storage": {"kind": "local", "path": media},
            }))
            .unwrap();
            let links = crate::storage::MediaLinks::new("s", None);
            let store = crate::storage::connect(&config.storage, links).await.unwrap();
            let hooks = crate::hooks::noop_factory()(&config);
            crate::app::AppState::new(config, self.pool.clone(), store, hooks)
        }

        pub(crate) async fn drop_db(self) {
            self.pool.close().await;
            sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name)).execute(&self.admin).await.unwrap();
        }
    }

    #[tokio::test]
    async fn saves_in_a_row_are_one_session() {
        let Some(db) = TestDb::create().await else { return };
        let (book, phone) = (Uuid::new_v4(), Uuid::new_v4());
        let t0 = Utc::now() - Duration::minutes(30);
        let t1 = t0 + Duration::seconds(30);
        let t2 = t1 + Duration::seconds(30);
        record_derived(&db.pool, &db.span("audiobook", book, 30.0, t0, phone, None)).await.unwrap();
        record_derived(&db.pool, &db.span("audiobook", book, 30.0, t1, phone, Some(t0))).await.unwrap();
        record_derived(&db.pool, &db.span("audiobook", book, 30.0, t2, phone, Some(t1))).await.unwrap();
        assert_eq!(db.sessions(book).await, vec![("derived".into(), 90)]);

        // Not continuing from where the session ended (a scrobble, a jump back): a new session.
        let t3 = t2 + Duration::seconds(30);
        record_derived(&db.pool, &db.span("audiobook", book, 30.0, t3, phone, None)).await.unwrap();
        // Another device's saves never grow this device's session.
        let t4 = t3 + Duration::seconds(30);
        record_derived(&db.pool, &db.span("audiobook", book, 30.0, t4, Uuid::new_v4(), Some(t3))).await.unwrap();
        assert_eq!(db.sessions(book).await.len(), 3);

        // Seeks and nothing are not listening.
        let other = Uuid::new_v4();
        for secs in [0.0, -10.0, 0.5, f64::NAN, (MAX_SESSION_SECS + 1) as f64] {
            record_derived(&db.pool, &db.span("audiobook", other, secs, t4, phone, None)).await.unwrap();
        }
        assert!(db.sessions(other).await.is_empty());
        db.drop_db().await;
    }

    #[tokio::test]
    async fn explicit_plays_switch_off_only_their_own_kind_and_device() {
        let Some(db) = TestDb::create().await else { return };
        let (track, book, other_book) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (phone, mac) = (Uuid::new_v4(), Uuid::new_v4());
        let now = Utc::now();

        // own.audio Music on the phone reports its plays...
        record_sessions(&db.pool, db.user, &[db.reported("music", track, now - Duration::hours(1), 200, phone, "ios", Some("completed"))])
            .await
            .unwrap();
        // ...and own.audio Books on the same phone only saves progress: still counted.
        record_derived(&db.pool, &db.span("audiobook", book, 60.0, now, phone, None)).await.unwrap();
        assert_eq!(db.sessions(book).await, vec![("derived".into(), 60)]);

        // The Mac reports book plays and saves progress: its saves derive nothing...
        record_sessions(&db.pool, db.user, &[db.reported("audiobook", other_book, now - Duration::hours(2), 600, mac, "macos", None)])
            .await
            .unwrap();
        let mut mac_save = db.span("audiobook", other_book, 60.0, now, mac, None);
        mac_save.device_kind = "macos";
        record_derived(&db.pool, &mac_save).await.unwrap();
        assert_eq!(db.sessions(other_book).await, vec![("reported".into(), 600)]);
        // ...while the phone's progress on the same book still is listening.
        record_derived(&db.pool, &db.span("audiobook", other_book, 60.0, now, phone, None)).await.unwrap();
        assert_eq!(db.sessions(other_book).await.len(), 2);

        // A reported row from before devices were recorded speaks for its device kind.
        sqlx::query("UPDATE listening_sessions SET device_id = NULL WHERE source = 'reported' AND media_kind = 'audiobook'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(reports_explicitly(&db.pool, db.user, "audiobook", Some(Uuid::new_v4()), "macos").await.unwrap());
        assert!(!reports_explicitly(&db.pool, db.user, "audiobook", Some(phone), "ios").await.unwrap());
        assert!(!reports_explicitly(&db.pool, db.user, "podcast", None, "macos").await.unwrap());
        db.drop_db().await;
    }

    #[tokio::test]
    async fn a_reported_play_replaces_what_its_device_derived() {
        let Some(db) = TestDb::create().await else { return };
        let (book, mac, phone) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let start = Utc::now() - Duration::minutes(20);
        // The Mac's first session: progress saves arrive before the play.
        let mut s = db.span("audiobook", book, 300.0, start + Duration::seconds(300), mac, None);
        s.device_kind = "macos";
        record_derived(&db.pool, &s).await.unwrap();
        // Earlier, on the phone (progress only), and later the same day: kept.
        record_derived(&db.pool, &db.span("audiobook", book, 60.0, start - Duration::hours(3), phone, None)).await.unwrap();
        record_derived(&db.pool, &db.span("audiobook", book, 60.0, start + Duration::seconds(300), phone, None)).await.unwrap();

        let play = db.reported("audiobook", book, start, 300, mac, "macos", Some("stopped"));
        assert_eq!(record_sessions(&db.pool, db.user, std::slice::from_ref(&play)).await.unwrap(), 1);
        // A retry changes nothing.
        assert_eq!(record_sessions(&db.pool, db.user, &[play]).await.unwrap(), 0);
        assert_eq!(
            db.sessions(book).await,
            vec![("derived".into(), 60), ("reported".into(), 300), ("derived".into(), 60)],
            "the Mac's own derived span is replaced, the phone's are not"
        );
        db.drop_db().await;
    }

    #[tokio::test]
    async fn only_real_plays_count() {
        let Some(db) = TestDb::create().await else { return };
        let (song, long_song, skipped_only) = (db.track(200).await, db.track(900).await, db.track(180).await);
        let device = Uuid::new_v4();
        let start = Utc::now() - Duration::hours(5);
        let at = |m: i64| start + Duration::minutes(m);
        let sessions = [
            db.reported("music", song, at(0), 200, device, "ios", Some("completed")),
            db.reported("music", song, at(5), 10, device, "ios", Some("skipped")),
            db.reported("music", song, at(10), 30, device, "ios", Some("stopped")),
            db.reported("music", song, at(15), 120, device, "ios", None), // over half: a play
            db.reported("music", long_song, at(20), 300, device, "ios", Some("stopped")), // 4 min: a play
            db.reported("music", long_song, at(30), 200, device, "ios", None), // neither
            db.reported("music", skipped_only, at(40), 5, device, "ios", Some("skipped")),
            db.reported("music", skipped_only, at(41), 5, device, "ios", Some("skipped")),
            db.reported("music", skipped_only, at(42), 5, device, "ios", Some("skipped")),
        ];
        record_sessions(&db.pool, db.user, &sessions).await.unwrap();
        // A Subsonic scrobble (the whole length, no reason) is a play.
        derive_from_progress(&db.pool, db.user, "music", song, None, 200.0, "subsonic", None, None).await.unwrap();

        let viewer = Viewer { user_id: db.user, family_id: db.family, is_family_admin: true };
        let most = crate::db::catalog::played(&db.pool, viewer, false, true, 10).await.unwrap();
        let most: Vec<(Uuid, i64)> = most.into_iter().map(|(id, n, _)| (id, n)).collect();
        assert_eq!(most, vec![(song, 3), (long_song, 1)], "skips and pauses are not plays; only skipped, not listed");
        let recent = crate::db::catalog::played(&db.pool, viewer, false, false, 10).await.unwrap();
        assert_eq!(recent.len(), 3, "recent lists everything heard");
        assert_eq!(recent.iter().find(|r| r.0 == skipped_only).unwrap().1, 0);

        let from = start - Duration::hours(1);
        let to = Utc::now() + Duration::hours(1);
        let totals = totals_between(&db.pool, db.user, from, to, None).await.unwrap();
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].session_count, 4);
        assert_eq!(totals[0].seconds_listened, 200 + 10 + 30 + 120 + 300 + 200 + 15 + 200, "time listened counts everything");
        let top = top_between(&db.pool, db.user, from, to, None, 10).await.unwrap();
        assert_eq!(top.iter().find(|t| t.item_id == song).unwrap().session_count, 3);
        let grouped = totals_grouped(&db.pool, db.user, from, to, None, "month", 0).await.unwrap();
        assert_eq!(grouped.iter().map(|g| g.3).sum::<i64>(), 4);

        // Subsonic's "frequent" album list counts the same way.
        // Albums are linked from the tags of a family's tracks.
        sqlx::query("UPDATE music_tracks SET album = 'A', artist = 'B' WHERE id = ANY($1)")
            .bind(vec![song, skipped_only])
            .execute(&db.pool)
            .await
            .unwrap();
        let album: Uuid = sqlx::query_scalar("SELECT album_id FROM music_tracks WHERE id = $1").bind(song).fetch_one(&db.pool).await.unwrap();
        let stats = crate::db::subsonic::album_play_stats(&db.pool, viewer).await.unwrap();
        assert_eq!(stats.iter().find(|s| s.album_id == album).unwrap().play_count, 3);
        let albums = crate::db::catalog::played(&db.pool, viewer, true, true, 10).await.unwrap();
        assert_eq!(albums.first().map(|a| (a.0, a.1)), Some((album, 3)));
        db.drop_db().await;
    }

    #[tokio::test]
    async fn derived_listening_leaves_track_affinity_alone() {
        let Some(db) = TestDb::create().await else { return };
        let song = db.track(200).await;
        let device = Uuid::new_v4();
        let start = Utc::now() - Duration::hours(2);
        record_sessions(&db.pool, db.user, &[db.reported("music", song, start, 200, device, "ios", Some("completed"))]).await.unwrap();
        // The web console and Subsonic only save positions and scrobble.
        derive_from_progress(&db.pool, db.user, "music", song, None, 200.0, "subsonic", None, None).await.unwrap();
        derive_from_progress(&db.pool, db.user, "music", song, None, 15.0, "other", Some(Uuid::new_v4()), None).await.unwrap();
        assert_eq!(db.sessions(song).await.len(), 3);

        crate::db::music::rebuild_affinity(&db.pool, 30).await.unwrap();
        let (plays, early, late): (i32, i32, i32) =
            sqlx::query_as("SELECT play_count, early_skips, late_skips FROM music_track_affinity WHERE user_id = $1 AND track_id = $2")
                .bind(db.user)
                .bind(song)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!((plays, early, late), (1, 0, 0), "only sessions with a reason feed the preference model");
        db.drop_db().await;
    }
}
