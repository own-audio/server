// SPDX-License-Identifier: AGPL-3.0-or-later
//! The listener's own state (DESIGN §7.6; docs/api-v2-plan.md, V4): favourites,
//! ratings, progress with the last position on each device, plays, bookmarks,
//! and `POST /sync/push` for what a device changed while offline.
//!
//! Merge rules: the later change wins. A client's timestamp is clamped to the
//! server's clock on receipt (a phone set to next year cannot win every
//! argument), and progress older than what is stored is kept only as that
//! device's last position. Plays are idempotent by the client's id.

use crate::app::AppState;
use crate::auth::middleware::AuthUser;
use crate::db;
use crate::db::user_state::{self, Kind};
use crate::families::FamilyContext;
use crate::v2::page::{Page, PageQuery};
use crate::v2::problem::Problem;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

fn kind(s: &str, allowed: fn(Kind) -> bool, what: &str) -> Result<Kind, Problem> {
    Kind::parse(s)
        .filter(|k| allowed(*k))
        .ok_or_else(|| Problem::bad_request("unsupported_kind", format!("`{s}` has no {what}")).field("kind", "invalid", s.to_string()))
}

async fn visible(state: &AppState, family: &FamilyContext, kind: Kind, id: Uuid) -> Result<(), Problem> {
    if user_state::is_visible(state.db(), family.viewer(), kind, id).await? { Ok(()) } else { Err(Problem::not_found()) }
}

/// A client's clock, never ahead of the server's.
fn clamp(at: Option<DateTime<Utc>>) -> DateTime<Utc> {
    let now = Utc::now();
    at.map_or(now, |at| at.min(now))
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct KindPage {
    /// `track`, `album`, `contributor`, `book` or `episode`, as the list allows.
    pub kind: String,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

impl KindPage {
    fn page(&self) -> PageQuery {
        PageQuery { limit: self.limit, cursor: self.cursor.clone() }
    }
}

// ── Favourites ───────────────────────────────────────────────────────────────

#[derive(Serialize, ToSchema)]
pub struct Favourite {
    pub kind: String,
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
}

/// The caller's favourites of one kind, newest first.
#[utoipa::path(get, path = "/me/favourites", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(KindPage),
    responses((status = 200, body = Page<Favourite>), (status = 400, description = "`unsupported_kind`", body = crate::v2::problem::ProblemBody)))]
pub async fn list_favourites(family: FamilyContext, State(state): State<AppState>, Query(q): Query<KindPage>) -> Result<Json<Page<Favourite>>, Problem> {
    let k = kind(&q.kind, Kind::can_favourite, "favourites")?;
    let page = q.page();
    let limit = page.limit()?;
    let rows = user_state::list_favourites(state.db(), family.viewer(), k, page.after()?, limit + 1).await?;
    let page = Page::from_rows(rows, limit, |(id, at)| (*at, *id));
    Ok(Json(Page {
        items: page.items.into_iter().map(|(id, created_at)| Favourite { kind: k.as_str().into(), id, created_at }).collect(),
        next: page.next,
        included: None,
    }))
}

async fn apply_favourite(state: &AppState, family: &FamilyContext, k: &str, id: Uuid, on: bool) -> Result<(), Problem> {
    let k = kind(k, Kind::can_favourite, "favourites")?;
    if on {
        visible(state, family, k, id).await?;
    }
    user_state::set_favourite(state.db(), family.user_id, k, id, on).await?;
    Ok(())
}

/// Make it a favourite.
#[utoipa::path(put, path = "/me/favourites/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path, description = "`track`, `album`, `contributor` or `book`"), ("id" = Uuid, Path)),
    responses((status = 204, description = "A favourite"), (status = 404, description = "Unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn put_favourite(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>) -> Result<StatusCode, Problem> {
    apply_favourite(&state, &family, &k, id, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Not a favourite any more.
#[utoipa::path(delete, path = "/me/favourites/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path), ("id" = Uuid, Path)),
    responses((status = 204, description = "Not a favourite (also when it was not one)")))]
pub async fn delete_favourite(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>) -> Result<StatusCode, Problem> {
    apply_favourite(&state, &family, &k, id, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Feedback ─────────────────────────────────────────────────────────────────

/// A listener's "not for me" on a track. Neither touches the track: it stays in the library
/// and for everyone else; only this listener's automatic selection (smart playlists, mixes)
/// skips it.
#[derive(Serialize, ToSchema)]
pub struct Feedback {
    /// `track`.
    pub kind: String,
    pub id: Uuid,
    /// `dislike` (weighs it down, and wears off over months) or `ban` (never picked until
    /// taken back).
    pub value: String,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn feedback(id: Uuid, stored: &str, updated_at: DateTime<Utc>) -> Feedback {
    Feedback { kind: "track".into(), id, value: user_state::feedback_word(stored).into(), updated_at }
}

/// v2's word to the stored one.
fn feedback_value(value: &str) -> Result<&'static str, Problem> {
    match value {
        "dislike" => Ok("dislike"),
        "ban" => Ok("banned"),
        other => Err(Problem::bad_request("invalid_value", format!("`{other}` is neither `dislike` nor `ban`")).field("value", "invalid", "dislike or ban")),
    }
}

fn feedback_kind(k: &str) -> Result<Kind, Problem> {
    kind(k, |k| k == Kind::Track, "feedback")
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FeedbackQuery {
    /// `dislike` or `ban`; both when absent.
    pub value: Option<String>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// The tracks the caller disliked or banned, most recently changed first: the list to take
/// one back from (nothing about the track itself shows it).
#[utoipa::path(get, path = "/me/feedback", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(FeedbackQuery),
    responses((status = 200, body = Page<Feedback>), (status = 400, description = "`invalid_value`", body = crate::v2::problem::ProblemBody)))]
pub async fn list_feedback(family: FamilyContext, State(state): State<AppState>, Query(q): Query<FeedbackQuery>) -> Result<Json<Page<Feedback>>, Problem> {
    let value = q.value.as_deref().map(feedback_value).transpose()?;
    let page = PageQuery { limit: q.limit, cursor: q.cursor };
    let limit = page.limit()?;
    let rows = user_state::list_feedback(state.db(), family.viewer(), value, page.after()?, limit + 1).await?;
    let page = Page::from_rows(rows, limit, |(id, _, at)| (*at, *id));
    Ok(Json(Page {
        items: page.items.into_iter().map(|(id, stored, at)| feedback(id, &stored, at)).collect(),
        next: page.next,
        included: None,
    }))
}

#[derive(Deserialize, ToSchema)]
pub struct FeedbackRequest {
    /// `dislike` or `ban`; one replaces the other.
    pub value: String,
}

/// Dislike or ban a track, for the caller only.
#[utoipa::path(put, path = "/me/feedback/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path, description = "`track`"), ("id" = Uuid, Path)), request_body = FeedbackRequest,
    responses((status = 204, description = "Given"),
        (status = 400, description = "`unsupported_kind`, `invalid_value`", body = crate::v2::problem::ProblemBody),
        (status = 404, description = "Unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn put_feedback(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>, Json(body): Json<FeedbackRequest>) -> Result<StatusCode, Problem> {
    apply_feedback(&state, &family, &k, id, Some(&body.value)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Give (`Some(value)`) or take back (`None`) a dislike or a ban.
async fn apply_feedback(state: &AppState, family: &FamilyContext, k: &str, id: Uuid, value: Option<&str>) -> Result<(), Problem> {
    let k = feedback_kind(k)?;
    match value {
        Some(value) => {
            let value = feedback_value(value.trim())?;
            visible(state, family, k, id).await?;
            db::music::set_track_feedback(state.db(), family.user_id, id, value).await?;
        }
        None => db::music::clear_track_feedback(state.db(), family.user_id, id).await?,
    }
    Ok(())
}

/// Take a dislike or a ban back.
#[utoipa::path(delete, path = "/me/feedback/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path, description = "`track`"), ("id" = Uuid, Path)),
    responses((status = 204, description = "None now (also when there was none)"),
        (status = 400, description = "`unsupported_kind`", body = crate::v2::problem::ProblemBody)))]
pub async fn delete_feedback(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>) -> Result<StatusCode, Problem> {
    apply_feedback(&state, &family, &k, id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Ratings ──────────────────────────────────────────────────────────────────

#[derive(Serialize, ToSchema)]
pub struct Rating {
    pub kind: String,
    pub id: Uuid,
    /// 1 to 5.
    pub rating: i16,
    pub updated_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
pub struct RatingRequest {
    /// 1 to 5; 0 takes the rating away.
    pub rating: i16,
}

/// The caller's ratings of one kind, most recently changed first.
#[utoipa::path(get, path = "/me/ratings", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(KindPage),
    responses((status = 200, body = Page<Rating>), (status = 400, description = "`unsupported_kind`", body = crate::v2::problem::ProblemBody)))]
pub async fn list_ratings(family: FamilyContext, State(state): State<AppState>, Query(q): Query<KindPage>) -> Result<Json<Page<Rating>>, Problem> {
    let k = kind(&q.kind, Kind::can_rate, "ratings")?;
    let page = q.page();
    let limit = page.limit()?;
    let rows = user_state::list_ratings(state.db(), family.viewer(), k, page.after()?, limit + 1).await?;
    let page = Page::from_rows(rows, limit, |(id, _, at)| (*at, *id));
    Ok(Json(Page {
        items: page.items.into_iter().map(|(id, rating, updated_at)| Rating { kind: k.as_str().into(), id, rating, updated_at }).collect(),
        next: page.next,
        included: None,
    }))
}

async fn apply_rating(state: &AppState, family: &FamilyContext, k: &str, id: Uuid, rating: i16) -> Result<(), Problem> {
    let k = kind(k, Kind::can_rate, "ratings")?;
    if !(0..=5).contains(&rating) {
        return Err(Problem::bad_request("invalid_body", "a rating is 0 to 5").field("/rating", "out_of_range", "0 to 5"));
    }
    visible(state, family, k, id).await?;
    user_state::set_rating(state.db(), family.user_id, k, id, (rating > 0).then_some(rating)).await?;
    Ok(())
}

/// Rate it, or take the rating away with 0.
#[utoipa::path(put, path = "/me/ratings/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path, description = "`track`, `album` or `contributor`"), ("id" = Uuid, Path)),
    request_body = RatingRequest,
    responses((status = 204, description = "Rated"), (status = 404, description = "Unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn put_rating(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>, Json(body): Json<RatingRequest>) -> Result<StatusCode, Problem> {
    apply_rating(&state, &family, &k, id, body.rating).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Progress ─────────────────────────────────────────────────────────────────

#[derive(Serialize, ToSchema)]
pub struct Progress {
    pub kind: String,
    pub id: Uuid,
    /// From the start; for a book, across all its files.
    pub position_ms: i64,
    pub finished: bool,
    pub updated_at: DateTime<Utc>,
    /// A book's: the file the position is in, and where in that file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_position_ms: Option<i64>,
    /// Where each device last was; only on `GET /me/progress/{kind}/{id}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub devices: Option<Vec<DevicePosition>>,
}

#[derive(Serialize, ToSchema)]
pub struct DevicePosition {
    /// The device's session id, as in `GET /me/sessions`.
    pub device_id: Uuid,
    pub device_name: Option<String>,
    pub device_kind: String,
    pub position_ms: i64,
    pub finished: bool,
    pub at: DateTime<Utc>,
    /// The device asking.
    pub current: bool,
}

/// A position in an edition's kind (the hosted edition's `translation`), in the one shape.
pub(crate) fn edition_progress(kind: &str, p: crate::hooks::EditionProgress) -> Progress {
    Progress {
        kind: kind.to_string(),
        id: p.item_id,
        position_ms: p.position_ms,
        finished: p.finished,
        updated_at: p.updated_at,
        file_id: None,
        file_position_ms: None,
        devices: None,
    }
}

/// The edition's kind of this name, when the edition has one.
fn edition(state: &AppState, name: &str) -> Option<std::sync::Arc<dyn crate::hooks::EditionKind>> {
    crate::hooks::edition_kind(state.hooks().as_ref(), name)
}

pub(crate) fn progress(k: Kind, p: user_state::Progress) -> Progress {
    Progress {
        kind: k.as_str().into(),
        id: p.item_id,
        position_ms: p.position_ms,
        finished: p.finished,
        updated_at: p.updated_at,
        file_id: p.file_id,
        file_position_ms: p.file_position_ms,
        devices: None,
    }
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProgressQuery {
    /// `track`, `book` or `episode`, or several comma-separated (`book,episode`): one list,
    /// most recently changed first. On a server with translations (`modules.translation`),
    /// `translation` too.
    pub kind: String,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// `true`: only what is not finished, for "continue listening".
    pub unfinished: Option<bool>,
    /// Records to embed in `included`, each once: `items` (the tracks, books and episodes
    /// listed), `podcasts` (the episodes' shows), `albums` (the tracks'), `contributors`
    /// (credited on any of those).
    pub include: Option<String>,
}

/// The caller's progress, most recently changed first: on one kind or several, and with
/// `unfinished=true&include=items,podcasts` the "continue listening" row in one request.
#[utoipa::path(get, path = "/me/progress", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(ProgressQuery),
    responses((status = 200, body = Page<Progress>), (status = 400, description = "`unsupported_kind`, `invalid_include`", body = crate::v2::problem::ProblemBody)))]
pub async fn list_progress(family: FamilyContext, State(state): State<AppState>, Query(q): Query<ProgressQuery>) -> Result<Json<Page<Progress>>, Problem> {
    let names: Vec<&'static str> = state.hooks().edition_kinds().iter().map(|k| k.name()).collect();
    let (kinds, editions) = progress_kinds(&q.kind, &names)?;
    let include = ProgressInclude::parse(q.include.as_deref())?;
    let page = PageQuery { limit: q.limit, cursor: q.cursor.clone() };
    let limit = page.limit()?;
    let after: Option<(DateTime<Utc>, Uuid)> = page.after()?;
    let unfinished = q.unfinished.unwrap_or(false);
    // The core's kinds in one query, each edition kind on its own, merged in the one order.
    let mut rows: Vec<(Option<Kind>, Progress, Option<user_state::Progress>)> = Vec::new();
    if !kinds.is_empty() {
        for (k, p) in user_state::list_progress_of(state.db(), family.viewer(), &kinds, unfinished, after, limit + 1).await? {
            rows.push((Some(k), progress(k, p.clone()), Some(p)));
        }
    }
    for name in &editions {
        if let Some(k) = edition(&state, name) {
            for p in k.list_progress(state.db(), family.viewer(), unfinished, after, limit + 1).await? {
                rows.push((None, edition_progress(name, p), None));
            }
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse((r.1.updated_at, r.1.id)));
    let page = Page::from_rows(rows, limit, |(_, p, _)| (p.updated_at, p.id));
    let core: Vec<(Kind, user_state::Progress)> = page.items.iter().filter_map(|(k, _, p)| Some(((*k)?, p.clone()?))).collect();
    let included = included_for_progress(&state, &family, &include, &core).await?;
    Ok(Json(Page { items: page.items.into_iter().map(|(_, p, _)| p).collect(), next: page.next, included }))
}

/// The core's kinds and the edition's (`translation`) a `kind=` names, each once.
fn progress_kinds(raw: &str, editions: &[&'static str]) -> Result<(Vec<Kind>, Vec<&'static str>), Problem> {
    let mut out: Vec<Kind> = Vec::new();
    let mut theirs: Vec<&'static str> = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some(name) = editions.iter().find(|n| **n == part) {
            if !theirs.contains(name) {
                theirs.push(name);
            }
            continue;
        }
        let k = kind(part, Kind::has_progress, "progress")?;
        if !out.contains(&k) {
            out.push(k);
        }
    }
    if out.is_empty() && theirs.is_empty() {
        return Err(Problem::bad_request("unsupported_kind", "kind is `track`, `book` or `episode`, or several").field("kind", "invalid", raw.to_string()));
    }
    Ok((out, theirs))
}

#[derive(Default, Debug, PartialEq)]
pub(crate) struct ProgressInclude {
    items: bool,
    podcasts: bool,
    albums: bool,
    contributors: bool,
}

impl ProgressInclude {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, Problem> {
        let mut w = ProgressInclude::default();
        for part in raw.unwrap_or("").split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part {
                "items" => w.items = true,
                "podcasts" => w.podcasts = true,
                "albums" => w.albums = true,
                "contributors" => w.contributors = true,
                other => {
                    return Err(Problem::bad_request("invalid_include", format!("`{other}` cannot be included here; one of: items, podcasts, albums, contributors"))
                        .field("include", "invalid", other.to_string()));
                }
            }
        }
        Ok(w)
    }

    fn any(&self) -> bool {
        self.items || self.podcasts || self.albums || self.contributors
    }
}

/// The records a page of progress refers to, each once, and only what the caller can see.
async fn included_for_progress(
    state: &AppState,
    family: &FamilyContext,
    w: &ProgressInclude,
    items: &[(Kind, user_state::Progress)],
) -> Result<Option<crate::v2::music::Included>, Problem> {
    use crate::db::catalog;
    use crate::v2::{music, spoken};
    use std::collections::BTreeSet;
    if !w.any() {
        return Ok(None);
    }
    let pool = state.db();
    let viewer = family.viewer();
    let ids_of = |k: Kind| -> Vec<Uuid> { items.iter().filter(|(kind, _)| *kind == k).map(|(_, p)| p.item_id).collect::<BTreeSet<_>>().into_iter().collect() };
    let tracks = music::tracks(state, catalog::tracks_by_ids(pool, viewer, &ids_of(Kind::Track)).await?).await?;
    let book_rows = catalog::books_by_ids(pool, viewer, &ids_of(Kind::Book)).await?;
    let book_ids: Vec<Uuid> = book_rows.iter().map(|b| b.id).collect();
    let mut book_credits = spoken::credits_of(state, "book", &book_ids).await?;
    let books: Vec<spoken::Book> = book_rows
        .into_iter()
        .map(|b| {
            let c = book_credits.remove(&b.id).unwrap_or_default();
            spoken::book(state, b, c)
        })
        .collect();
    let episodes: Vec<spoken::Episode> = catalog::episodes_by_ids(pool, viewer, &ids_of(Kind::Episode)).await?.into_iter().map(|e| spoken::episode(state, e)).collect();
    let mut podcasts = Vec::new();
    if w.podcasts {
        let ids: Vec<Uuid> = episodes.iter().map(|e| e.podcast_id).collect::<BTreeSet<_>>().into_iter().collect();
        let rows = catalog::podcasts_by_ids(pool, viewer, &ids).await?;
        let row_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let mut credits = spoken::credits_of(state, "podcast", &row_ids).await?;
        for row in rows {
            let c = credits.remove(&row.id).unwrap_or_default();
            podcasts.push(spoken::podcast(state, row, c));
        }
    }
    let wanted = music::wanted(
        Some(match (w.albums, w.contributors) {
            (true, true) => "albums,contributors",
            (true, false) => "albums",
            (false, true) => "contributors",
            (false, false) => "",
        }),
        &["albums", "contributors"],
    )?;
    let credited: Vec<Uuid> = tracks
        .iter()
        .flat_map(|t| t.credits.iter())
        .chain(books.iter().flat_map(|b| b.credits.iter()))
        .chain(podcasts.iter().flat_map(|p| p.credits.iter()))
        .map(|c| c.contributor_id)
        .collect();
    let mut out = music::included(
        state,
        viewer,
        &wanted,
        credited.into_iter(),
        tracks.iter().filter_map(|t| t.album_id),
        std::iter::empty(),
        std::iter::empty(),
    )
    .await?
    .unwrap_or_default();
    out.podcasts = podcasts;
    if w.items {
        out.tracks = tracks;
        out.books = books;
        out.episodes = episodes;
    }
    Ok(Some(out))
}

/// Where the caller is in one item, and where each of their devices last was.
#[utoipa::path(get, path = "/me/progress/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(("kind" = String, Path, description = "`track`, `book` or `episode`; `translation` where `modules.translation` is on"), ("id" = Uuid, Path)),
    responses((status = 200, body = Progress), (status = 404, description = "Not started, unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn get_progress(auth: AuthUser, family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>) -> Result<Json<Progress>, Problem> {
    if let Some(ek) = edition(&state, &k) {
        let p = ek.progress(state.db(), family.viewer(), id).await?.ok_or_else(Problem::not_found)?;
        return Ok(Json(edition_progress(ek.name(), p)));
    }
    let k = kind(&k, Kind::has_progress, "progress")?;
    visible(&state, &family, k, id).await?;
    let p = user_state::get_progress(state.db(), family.user_id, k, id).await?.ok_or_else(Problem::not_found)?;
    let mut answer = progress(k, p);
    let this = device_id(&auth);
    answer.devices = Some(
        user_state::device_positions(state.db(), family.user_id, k, id)
            .await?
            .into_iter()
            .map(|d| DevicePosition {
                current: d.device_id == this,
                device_id: d.device_id,
                device_name: d.device_name,
                device_kind: d.device_kind,
                position_ms: d.position_ms,
                finished: d.finished,
                at: d.at,
            })
            .collect(),
    );
    Ok(Json(answer))
}

#[derive(Deserialize, ToSchema)]
pub struct ProgressRequest {
    /// From the start; for a book, across its files. Or, for a book, give
    /// `file_id` and `file_position_ms` instead.
    pub position_ms: Option<i64>,
    pub file_id: Option<Uuid>,
    pub file_position_ms: Option<i64>,
    #[serde(default)]
    pub finished: bool,
    /// When the listener was there, by the device's clock; now when absent.
    pub at: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct ProgressAnswer {
    /// What is stored now.
    pub progress: Progress,
    /// `false` when a newer position was already stored: this one is kept as
    /// the device's last position only.
    pub applied: bool,
}

/// This device's session (its refresh chain), or a personal token.
pub(crate) fn device_id(auth: &AuthUser) -> Uuid {
    auth.chain_id.unwrap_or(auth.session_id)
}

async fn apply_progress(
    state: &AppState,
    family: &FamilyContext,
    auth: &AuthUser,
    k: &str,
    id: Uuid,
    body: &ProgressRequest,
) -> Result<ProgressAnswer, Problem> {
    if let Some(ek) = edition(state, k) {
        // An edition's kind is one file: a position from its start, nothing per device.
        let pos = body.position_ms.ok_or_else(|| Problem::bad_request("invalid_body", "position_ms is required").field("/position_ms", "required", "milliseconds"))?;
        let (now, applied) = ek
            .put_progress(state.db(), family.viewer(), id, pos.max(0), body.finished, clamp(body.at))
            .await?
            .ok_or_else(Problem::not_found)?;
        return Ok(ProgressAnswer { progress: edition_progress(ek.name(), now), applied });
    }
    let k = kind(k, Kind::has_progress, "progress")?;
    visible(state, family, k, id).await?;
    let at = clamp(body.at);
    let (position_ms, file) = if k == Kind::Book {
        let timeline = user_state::book_timeline(state.db(), id).await?;
        match (body.file_id, body.file_position_ms, body.position_ms) {
            (Some(file), Some(in_file), _) => {
                let start = timeline.iter().find(|(f, _, _)| *f == file).map(|(_, s, _)| *s).ok_or_else(|| {
                    Problem::bad_request("invalid_body", "file_id is not a file of this book").field("/file_id", "invalid", file.to_string())
                })?;
                (start + in_file.max(0), Some((file, in_file.max(0))))
            }
            (_, _, Some(pos)) => {
                let located = user_state::locate(&timeline, pos.max(0))
                    .ok_or_else(|| Problem::new(StatusCode::CONFLICT, "conflict").detail("the book has no files"))?;
                (pos.max(0), Some(located))
            }
            _ => return Err(Problem::bad_request("invalid_body", "position_ms, or file_id with file_position_ms, is required")),
        }
    } else {
        let pos = body.position_ms.ok_or_else(|| Problem::bad_request("invalid_body", "position_ms is required").field("/position_ms", "required", "milliseconds"))?;
        (pos.max(0), None)
    };
    let (device_name, device_kind) = session_device(state, auth).await?;
    let device = device_id(auth);
    let baseline = listening_baseline(
        user_state::device_position(state.db(), family.user_id, k, id, device).await?,
        user_state::get_progress(state.db(), family.user_id, k, id).await?.map(|p| (p.position_ms, p.updated_at)),
        at,
    );
    user_state::put_device_position(
        state.db(),
        family.user_id,
        k,
        id,
        device,
        device_name.as_deref(),
        &device_kind,
        position_ms,
        body.finished,
        at,
    )
    .await?;
    let (now, applied) = user_state::put_progress(state.db(), family.user_id, k, id, position_ms, body.finished, at, file).await?;
    if let Some(base) = baseline {
        // Statistics never fail a save.
        if let Err(e) = derive_listening(state, family.user_id, k, id, file.map(|f| f.0), base, position_ms, at, &device_kind, device).await {
            tracing::warn!(user = %family.user_id, item = %id, "listening from progress not recorded: {e:#}");
        }
    }
    Ok(ProgressAnswer { progress: progress(k, now), applied })
}

/// A position is believed to have been listened to only if it moved no faster
/// than this between two saves; faster, it was a seek.
const MAX_LISTENING_SPEED: f64 = 4.0;
/// Clock differences between devices, and a save's own lag.
const LISTENING_SLACK_MS: f64 = 30_000.0;

/// Where the listening a save stands for began.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Baseline {
    position_ms: i64,
    /// When that position was saved; `None` for a first listen.
    at: Option<DateTime<Utc>>,
    /// The position is this device's own previous save, so a derived session
    /// ending there continues.
    own: bool,
}

/// What a save at `at` is measured from: this device's previous save — unless
/// another device moved the item between it and this one (the shared progress
/// is newer than it and older than this save), then the shared position. A
/// device new to the item starts from the shared position, or from the start
/// of an item nobody has begun. `None`: nothing reliable to measure from (an
/// offline save older than progress written elsewhere, by a device new to the item).
fn listening_baseline(
    own: Option<(i64, DateTime<Utc>)>,
    shared: Option<(i64, DateTime<Utc>)>,
    at: DateTime<Utc>,
) -> Option<Baseline> {
    match (own, shared) {
        (_, Some((pos, when))) if when < at && own.is_none_or(|(_, mine)| when > mine) => {
            Some(Baseline { position_ms: pos, at: Some(when), own: false })
        }
        (Some((pos, when)), _) => Some(Baseline { position_ms: pos, at: Some(when), own: true }),
        (None, Some(_)) => None,
        (None, None) => Some(Baseline { position_ms: 0, at: None, own: false }),
    }
}

/// How many seconds of listening a save stands for, or `None` for a save that
/// is no newer than its baseline, went backwards, or moved too fast to be heard.
fn listened_secs(base: Baseline, position_ms: i64, at: DateTime<Utc>) -> Option<f64> {
    let moved = position_ms - base.position_ms;
    if moved <= 0 {
        return None;
    }
    if let Some(from) = base.at {
        let elapsed = (at - from).num_milliseconds();
        if elapsed <= 0 || moved as f64 > elapsed as f64 * MAX_LISTENING_SPEED + LISTENING_SLACK_MS {
            return None;
        }
    }
    Some(moved as f64 / 1000.0)
}

/// The statistics' side of a progress save: the span between the baseline and
/// this save, as a derived listening session (`db::stats::record_derived`).
/// What an edition keeps progress for (a translation) never comes here.
#[allow(clippy::too_many_arguments)]
async fn derive_listening(
    state: &AppState,
    user_id: Uuid,
    k: Kind,
    id: Uuid,
    file_id: Option<Uuid>,
    base: Baseline,
    position_ms: i64,
    at: DateTime<Utc>,
    device_kind: &str,
    device: Uuid,
) -> anyhow::Result<()> {
    let Some(listened_secs) = listened_secs(base, position_ms, at) else { return Ok(()) };
    let (media_kind, item_id, part_id) = match k {
        Kind::Track => (db::access::MUSIC, id, None),
        Kind::Book => (db::access::AUDIOBOOK, id, file_id),
        _ => match db::playback::episode_feed_id(state.db(), id).await? {
            Some(feed) => (db::access::PODCAST, feed, Some(id)),
            None => return Ok(()),
        },
    };
    db::stats::record_derived(
        state.db(),
        &db::stats::DerivedSpan {
            user_id,
            media_kind,
            item_id,
            part_id,
            listened_secs,
            ended_at: at,
            device_kind,
            device_id: Some(device),
            continues: if base.own { base.at } else { None },
        },
    )
    .await
}

/// The calling device's name and kind, from the session it signed in with; `other` for a
/// personal token.
pub(crate) async fn session_device(state: &AppState, auth: &AuthUser) -> Result<(Option<String>, String), Problem> {
    Ok(match auth.chain_id {
        Some(chain) => sqlx::query_as(
            "SELECT device_name, device_kind FROM refresh_tokens WHERE chain_id = $1 AND user_id = $2 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(chain)
        .bind(auth.user_id)
        .fetch_optional(state.db())
        .await
        .map_err(anyhow::Error::from)?
        .unwrap_or((None, "other".into())),
        None => (None, "other".into()),
    })
}

/// Save where the caller is. The later position wins; an older one is kept as
/// this device's last position.
#[utoipa::path(put, path = "/me/progress/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    params(("kind" = String, Path, description = "`track`, `book` or `episode`; `translation` where `modules.translation` is on"), ("id" = Uuid, Path)),
    request_body = ProgressRequest,
    responses((status = 200, body = ProgressAnswer), (status = 404, description = "Unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn put_progress(
    auth: AuthUser,
    family: FamilyContext,
    State(state): State<AppState>,
    Path((k, id)): Path<(String, Uuid)>,
    Json(body): Json<ProgressRequest>,
) -> Result<Json<ProgressAnswer>, Problem> {
    Ok(Json(apply_progress(&state, &family, &auth, &k, id, &body).await?))
}

/// Start over: no position survives, on any device.
#[utoipa::path(delete, path = "/me/progress/{kind}/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    params(("kind" = String, Path), ("id" = Uuid, Path)),
    responses((status = 204, description = "Forgotten")))]
pub async fn delete_progress(family: FamilyContext, State(state): State<AppState>, Path((k, id)): Path<(String, Uuid)>) -> Result<StatusCode, Problem> {
    if let Some(ek) = edition(&state, &k) {
        ek.delete_progress(state.db(), family.viewer(), id).await?;
        return Ok(StatusCode::NO_CONTENT);
    }
    let k = kind(&k, Kind::has_progress, "progress")?;
    user_state::delete_progress(state.db(), family.user_id, k, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── Plays ────────────────────────────────────────────────────────────────────

#[derive(Deserialize, ToSchema)]
pub struct Play {
    /// The device's own id for this play: sending it again is harmless.
    pub client_id: String,
    /// `track`, `book` or `episode`.
    pub kind: String,
    pub id: Uuid,
    /// A book's file.
    pub file_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    /// Audio actually heard, which is not `ended_at - started_at` after a pause or at another speed.
    pub listened_ms: i64,
    pub speed: Option<f64>,
    /// `ios`, `android`, `web`, `macos`, `windows`, `tvos` or `other`.
    pub device_kind: Option<String>,
    /// Why it stopped, when known: `completed`, `skipped`, `stopped` or `replaced`; anything else is dropped.
    pub ended_reason: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct PlaysRequest {
    /// Up to 500.
    pub plays: Vec<Play>,
}

#[derive(Serialize, ToSchema)]
pub struct ItemResult {
    pub client_id: String,
    /// `ok`, `duplicate` (already had it), or an error code: `not_found`, `invalid_body`, `unsupported_kind`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn result(client_id: &str, outcome: Result<&str, Problem>) -> ItemResult {
    match outcome {
        Ok(status) => ItemResult { client_id: client_id.to_string(), status: status.to_string(), detail: None },
        Err(p) => ItemResult { client_id: client_id.to_string(), status: p.code().to_string(), detail: None },
    }
}

async fn apply_play(state: &AppState, family: &FamilyContext, auth: &AuthUser, play: &Play) -> Result<&'static str, Problem> {
    let k = kind(&play.kind, Kind::has_progress, "plays")?;
    if play.client_id.trim().is_empty() || play.client_id.len() > 200 {
        return Err(Problem::bad_request("invalid_body", "client_id is 1 to 200 characters"));
    }
    if play.ended_at < play.started_at || play.listened_ms < 0 {
        return Err(Problem::bad_request("invalid_body", "a play ends after it starts and lasts zero or more"));
    }
    visible(state, family, k, play.id).await?;
    let (media_kind, item_id, part_id) = match k {
        Kind::Track => (db::access::MUSIC, play.id, None),
        Kind::Book => (db::access::AUDIOBOOK, play.id, play.file_id),
        _ => {
            let feed = db::playback::episode_feed_id(state.db(), play.id).await?.ok_or_else(Problem::not_found)?;
            (db::access::PODCAST, feed, Some(play.id))
        }
    };
    let device_kind = match play.device_kind.as_deref().map(str::trim) {
        Some(k @ ("web" | "ios" | "android" | "macos" | "windows" | "tvos")) => k.to_string(),
        _ => "other".to_string(),
    };
    let session = db::stats::SessionInput {
        media_kind: media_kind.to_string(),
        item_id,
        part_id,
        started_at: play.started_at,
        ended_at: play.ended_at,
        seconds_listened: i32::try_from(play.listened_ms / 1000).unwrap_or(i32::MAX),
        playback_speed: play.speed,
        device_kind,
        client_session_id: Some(play.client_id.clone()),
        // The column takes only these (migration 0068); anything else is no reason.
        ended_reason: play.ended_reason.as_deref().map(str::trim).filter(|r| matches!(*r, "completed" | "skipped" | "stopped" | "replaced")).map(str::to_string),
        device_id: Some(device_id(auth)),
    };
    let new = db::stats::record_sessions(state.db(), family.user_id, std::slice::from_ref(&session)).await?;
    Ok(if new == 0 { "duplicate" } else { "ok" })
}

/// Report plays; each answers on its own, and a play sent twice counts once.
#[utoipa::path(post, path = "/me/plays", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    request_body = PlaysRequest,
    responses((status = 200, description = "One result per play, in order", body = Vec<ItemResult>),
        (status = 400, description = "More than 500 plays", body = crate::v2::problem::ProblemBody)))]
pub async fn post_plays(auth: AuthUser, family: FamilyContext, State(state): State<AppState>, Json(body): Json<PlaysRequest>) -> Result<Json<Vec<ItemResult>>, Problem> {
    if body.plays.len() > 500 {
        return Err(Problem::bad_request("too_many", "at most 500 plays at a time"));
    }
    let mut out = Vec::with_capacity(body.plays.len());
    for play in &body.plays {
        out.push(result(&play.client_id, apply_play(&state, &family, &auth, play).await));
    }
    Ok(Json(out))
}

// ── Bookmarks ────────────────────────────────────────────────────────────────

#[derive(Serialize, ToSchema)]
pub struct Bookmark {
    pub id: Uuid,
    pub kind: String,
    pub item_id: Uuid,
    /// From the start; for a book, across its files.
    pub position_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_position_ms: Option<i64>,
    pub label: Option<String>,
    pub has_audio_note: bool,
    pub created_at: DateTime<Utc>,
}

pub(crate) async fn bookmark(state: &AppState, row: user_state::BookmarkRow) -> Result<Bookmark, Problem> {
    let (k, item) = match (row.track_id, row.book_id, row.episode_id) {
        (Some(t), _, _) => (Kind::Track, t),
        (_, Some(b), _) => (Kind::Book, b),
        (_, _, Some(e)) => (Kind::Episode, e),
        _ => return Err(Problem::internal(anyhow::anyhow!("a bookmark without an item"))),
    };
    let in_file = (row.position_secs * 1000.0).round() as i64;
    let position_ms = match (k, row.file_id) {
        (Kind::Book, Some(file)) => {
            let timeline = user_state::book_timeline(state.db(), item).await?;
            timeline.iter().find(|(f, _, _)| *f == file).map_or(0, |(_, s, _)| *s) + in_file
        }
        _ => in_file,
    };
    Ok(Bookmark {
        id: row.id,
        kind: k.as_str().into(),
        item_id: item,
        position_ms,
        file_id: row.file_id,
        file_position_ms: row.file_id.map(|_| in_file),
        label: row.label,
        has_audio_note: row.has_audio_note,
        created_at: row.created_at,
    })
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct BookmarksQuery {
    /// `track`, `book` or `episode`.
    pub kind: String,
    /// One item's bookmarks only.
    pub item_id: Option<Uuid>,
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// The caller's bookmarks, newest first.
#[utoipa::path(get, path = "/me/bookmarks", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member"))),
    params(BookmarksQuery),
    responses((status = 200, body = Page<Bookmark>)))]
pub async fn list_bookmarks(family: FamilyContext, State(state): State<AppState>, Query(q): Query<BookmarksQuery>) -> Result<Json<Page<Bookmark>>, Problem> {
    let k = kind(&q.kind, Kind::has_progress, "bookmarks")?;
    let page = PageQuery { limit: q.limit, cursor: q.cursor };
    let limit = page.limit()?;
    let rows = user_state::list_bookmarks(state.db(), family.viewer(), k, q.item_id, page.after()?, limit + 1).await?;
    let page = Page::from_rows(rows, limit, |b| (b.created_at, b.id));
    let mut items = Vec::with_capacity(page.items.len());
    for row in page.items {
        items.push(bookmark(&state, row).await?);
    }
    Ok(Json(Page { items, next: page.next, included: None }))
}

#[derive(Deserialize, ToSchema)]
pub struct BookmarkRequest {
    pub kind: String,
    pub item_id: Uuid,
    /// From the start; for a book, across its files. Or a book's `file_id` with `file_position_ms`.
    pub position_ms: Option<i64>,
    pub file_id: Option<Uuid>,
    pub file_position_ms: Option<i64>,
    pub label: Option<String>,
}

/// Where in the item, as stored: (file, seconds within it).
async fn place(state: &AppState, k: Kind, item: Uuid, position_ms: Option<i64>, file: Option<Uuid>, in_file: Option<i64>) -> Result<(Option<Uuid>, f64), Problem> {
    if k == Kind::Book {
        let timeline = user_state::book_timeline(state.db(), item).await?;
        let (file, ms) = match (file, in_file, position_ms) {
            (Some(f), Some(ms), _) if timeline.iter().any(|(id, _, _)| *id == f) => (f, ms.max(0)),
            (None, None, Some(pos)) => user_state::locate(&timeline, pos.max(0))
                .ok_or_else(|| Problem::new(StatusCode::CONFLICT, "conflict").detail("the book has no files"))?,
            _ => return Err(Problem::bad_request("invalid_body", "position_ms, or a file_id of this book with file_position_ms, is required")),
        };
        Ok((Some(file), ms as f64 / 1000.0))
    } else {
        let pos = position_ms.ok_or_else(|| Problem::bad_request("invalid_body", "position_ms is required"))?;
        Ok((None, pos.max(0) as f64 / 1000.0))
    }
}

/// Mark a place.
#[utoipa::path(post, path = "/me/bookmarks", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    request_body = BookmarkRequest,
    responses((status = 201, body = Bookmark), (status = 404, description = "Unknown or not visible", body = crate::v2::problem::ProblemBody)))]
pub async fn create_bookmark(family: FamilyContext, State(state): State<AppState>, Json(body): Json<BookmarkRequest>) -> Result<(StatusCode, Json<Bookmark>), Problem> {
    let k = kind(&body.kind, Kind::has_progress, "bookmarks")?;
    visible(&state, &family, k, body.item_id).await?;
    let (file, secs) = place(&state, k, body.item_id, body.position_ms, body.file_id, body.file_position_ms).await?;
    let label = body.label.as_deref().map(str::trim).filter(|l| !l.is_empty());
    let row = user_state::create_bookmark(state.db(), family.user_id, k, body.item_id, file, secs, label).await?;
    Ok((StatusCode::CREATED, Json(bookmark(&state, row).await?)))
}

fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize, ToSchema)]
pub struct BookmarkPatch {
    /// `null` clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub label: Option<Option<String>>,
    pub position_ms: Option<i64>,
    pub file_id: Option<Uuid>,
    pub file_position_ms: Option<i64>,
}

/// Rename or move a bookmark.
#[utoipa::path(patch, path = "/me/bookmarks/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    params(("id" = Uuid, Path)), request_body = BookmarkPatch,
    responses((status = 200, body = Bookmark), (status = 404, description = "Not the caller's", body = crate::v2::problem::ProblemBody)))]
pub async fn patch_bookmark(family: FamilyContext, State(state): State<AppState>, Path(id): Path<Uuid>, Json(body): Json<BookmarkPatch>) -> Result<Json<Bookmark>, Problem> {
    let current = user_state::find_bookmark(state.db(), family.user_id, id).await?.ok_or_else(Problem::not_found)?;
    let (k, item) = match (current.track_id, current.book_id, current.episode_id) {
        (Some(t), _, _) => (Kind::Track, t),
        (_, Some(b), _) => (Kind::Book, b),
        (_, _, Some(e)) => (Kind::Episode, e),
        _ => return Err(Problem::not_found()),
    };
    let position = if body.position_ms.is_some() || body.file_id.is_some() {
        Some(place(&state, k, item, body.position_ms, body.file_id, body.file_position_ms).await?)
    } else {
        None
    };
    let label = body.label.as_ref().map(|l| l.as_deref().map(str::trim).filter(|l| !l.is_empty()));
    let row = user_state::update_bookmark(state.db(), family.user_id, id, label, position).await?.ok_or_else(Problem::not_found)?;
    Ok(Json(bookmark(&state, row).await?))
}

/// Remove a bookmark.
#[utoipa::path(delete, path = "/me/bookmarks/{id}", tag = "state", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    params(("id" = Uuid, Path)),
    responses((status = 204, description = "Removed"), (status = 404, description = "Not the caller's", body = crate::v2::problem::ProblemBody)))]
pub async fn delete_bookmark(family: FamilyContext, State(state): State<AppState>, Path(id): Path<Uuid>) -> Result<StatusCode, Problem> {
    if !user_state::delete_bookmark(state.db(), family.user_id, id).await? {
        return Err(Problem::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

// ── Offline changes ──────────────────────────────────────────────────────────

#[derive(Deserialize, ToSchema)]
pub struct Change {
    /// The device's id for this change, echoed in its result.
    pub client_id: String,
    /// `favourite`, `unfavourite`, `rate`, `progress`, `play`, `feedback` or `unfeedback`.
    pub op: String,
    pub kind: String,
    pub id: Uuid,
    /// When it happened, by the device's clock.
    pub at: Option<DateTime<Utc>>,
    /// `rate`: 0 to 5.
    pub rating: Option<i16>,
    /// `feedback`: `dislike` or `ban`, as `PUT /me/feedback/{kind}/{id}`.
    pub value: Option<String>,
    /// `progress`: as `PUT /me/progress`.
    pub position_ms: Option<i64>,
    pub file_id: Option<Uuid>,
    pub file_position_ms: Option<i64>,
    #[serde(default)]
    pub finished: bool,
    /// `play`: as `POST /me/plays`.
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub listened_ms: Option<i64>,
    pub speed: Option<f64>,
    pub device_kind: Option<String>,
    pub ended_reason: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct PushRequest {
    /// In the order they happened; up to 500.
    pub changes: Vec<Change>,
}

/// What a device changed while offline (DESIGN §8): favourites, ratings,
/// progress, plays and track feedback, each applied in order and answered on its own.
#[utoipa::path(post, path = "/sync/push", tag = "sync", security(("bearer" = [])),
    extensions(("x-permission" = json!("member")), ("x-scope" = json!("playback"))),
    request_body = PushRequest,
    responses((status = 200, description = "One result per change, in order: `ok`, `stale` (a newer one was already stored), `duplicate`, or an error code", body = Vec<ItemResult>),
        (status = 400, description = "More than 500 changes", body = crate::v2::problem::ProblemBody)))]
pub async fn push(auth: AuthUser, family: FamilyContext, State(state): State<AppState>, Json(body): Json<PushRequest>) -> Result<Json<Vec<ItemResult>>, Problem> {
    if body.changes.len() > 500 {
        return Err(Problem::bad_request("too_many", "at most 500 changes at a time"));
    }
    // The public demo account may listen but not edit (crate::demo).
    let read_only = crate::demo::is_read_only_user(&state, family.user_id).await;
    let mut out = Vec::with_capacity(body.changes.len());
    for c in &body.changes {
        let outcome: Result<&str, Problem> = match c.op.as_str() {
            "favourite" | "unfavourite" | "rate" | "feedback" | "unfeedback" if read_only => Err(Problem::forbidden().detail("the demo account is read-only")),
            "feedback" => match c.value.as_deref() {
                Some(v) => apply_feedback(&state, &family, &c.kind, c.id, Some(v)).await.map(|_| "ok"),
                None => Err(Problem::bad_request("invalid_body", "feedback needs a value")),
            },
            "unfeedback" => apply_feedback(&state, &family, &c.kind, c.id, None).await.map(|_| "ok"),
            "favourite" | "unfavourite" => apply_favourite(&state, &family, &c.kind, c.id, c.op == "favourite").await.map(|_| "ok"),
            "rate" => match c.rating {
                Some(r) => apply_rating(&state, &family, &c.kind, c.id, r).await.map(|_| "ok"),
                None => Err(Problem::bad_request("invalid_body", "rate needs a rating")),
            },
            "progress" => {
                let req = ProgressRequest { position_ms: c.position_ms, file_id: c.file_id, file_position_ms: c.file_position_ms, finished: c.finished, at: c.at };
                apply_progress(&state, &family, &auth, &c.kind, c.id, &req).await.map(|a| if a.applied { "ok" } else { "stale" })
            }
            "play" => match (c.started_at, c.ended_at, c.listened_ms) {
                (Some(started_at), Some(ended_at), Some(listened_ms)) => {
                    let play = Play {
                        client_id: c.client_id.clone(),
                        kind: c.kind.clone(),
                        id: c.id,
                        file_id: c.file_id,
                        started_at,
                        ended_at,
                        listened_ms,
                        speed: c.speed,
                        device_kind: c.device_kind.clone(),
                        ended_reason: c.ended_reason.clone(),
                    };
                    apply_play(&state, &family, &auth, &play).await
                }
                _ => Err(Problem::bad_request("invalid_body", "play needs started_at, ended_at and listened_ms")),
            },
            other => Err(Problem::bad_request("unsupported_op", format!("`{other}` is not an operation"))),
        };
        out.push(result(&c.client_id, outcome));
    }
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_takes_one_kind_or_several() {
        assert_eq!(progress_kinds("book", &[]).unwrap(), (vec![Kind::Book], vec![]));
        assert_eq!(progress_kinds("book, episode,book", &[]).unwrap(), (vec![Kind::Book, Kind::Episode], vec![]));
        assert_eq!(progress_kinds("album", &[]).unwrap_err().code(), "unsupported_kind");
        assert_eq!(progress_kinds("book,album", &[]).unwrap_err().code(), "unsupported_kind");
        assert_eq!(progress_kinds(" , ", &[]).unwrap_err().code(), "unsupported_kind");
        // An edition's kind only where the edition has it.
        assert_eq!(progress_kinds("translation", &[]).unwrap_err().code(), "unsupported_kind");
        assert_eq!(progress_kinds("translation", &["translation"]).unwrap(), (vec![], vec!["translation"]));
        assert_eq!(
            progress_kinds("episode,translation,translation", &["translation"]).unwrap(),
            (vec![Kind::Episode], vec!["translation"])
        );
    }

    fn t(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn a_save_is_measured_from_the_right_place() {
        let own = Some((10_000, t(0)));
        // This device's previous save, when nobody moved the item since.
        assert_eq!(listening_baseline(own, Some((10_000, t(0))), t(30)), Some(Baseline { position_ms: 10_000, at: Some(t(0)), own: true }));
        // Another device moved it in between: from there, and no session to continue.
        assert_eq!(listening_baseline(own, Some((50_000, t(20))), t(30)), Some(Baseline { position_ms: 50_000, at: Some(t(20)), own: false }));
        // An offline save older than the other device's: from this device's own previous one.
        assert_eq!(listening_baseline(own, Some((50_000, t(90))), t(30)), Some(Baseline { position_ms: 10_000, at: Some(t(0)), own: true }));
        // A device new to the item starts where the item is; at an item nobody began, from zero.
        assert_eq!(listening_baseline(None, Some((50_000, t(20))), t(30)), Some(Baseline { position_ms: 50_000, at: Some(t(20)), own: false }));
        assert_eq!(listening_baseline(None, None, t(30)), Some(Baseline { position_ms: 0, at: None, own: false }));
        // ...unless its save is older than what is stored: nothing reliable to measure from.
        assert_eq!(listening_baseline(None, Some((50_000, t(90))), t(30)), None);
    }

    #[test]
    fn only_believable_movement_is_listening() {
        let base = Baseline { position_ms: 10_000, at: Some(t(0)), own: true };
        assert_eq!(listened_secs(base, 40_000, t(30)), Some(30.0));
        // Up to four times the clock (fast playback), with some slack.
        assert_eq!(listened_secs(base, 130_000, t(30)), Some(120.0));
        assert_eq!(listened_secs(base, 10_000 + 4 * 30_000 + 30_001, t(30)), None, "a seek forward");
        assert_eq!(listened_secs(base, 5_000, t(30)), None, "back");
        assert_eq!(listened_secs(base, 10_000, t(30)), None, "no move");
        assert_eq!(listened_secs(base, 40_000, t(0)), None, "not later");
        // From the start of an item nobody began, there is no clock to check against.
        assert_eq!(listened_secs(Baseline { position_ms: 0, at: None, own: false }, 600_000, t(30)), Some(600.0));
    }

    /// The book apps only save progress: their listening reaches the statistics, beside the music
    /// app's reported plays on the same phone, and a seek is not listening.
    #[tokio::test]
    async fn book_progress_through_v2_is_listening() {
        let Some(db) = crate::db::stats::tests::TestDb::create().await else { return };
        let media = tempfile::tempdir().unwrap();
        let state = db.state(media.path()).await;
        let object: Uuid = sqlx::query_scalar("INSERT INTO media_objects (bucket, object_key, content_type) VALUES ('b', 'k', 'audio/mpeg') RETURNING id")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let book: Uuid = sqlx::query_scalar("INSERT INTO audiobook_books (user_id, title) VALUES ($1, 'B') RETURNING id")
            .bind(db.user)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        for position in [1, 2] {
            sqlx::query("INSERT INTO audiobook_files (book_id, position, duration_secs, audio_object_id) VALUES ($1, $2, 60, $3)")
                .bind(book)
                .bind(position)
                .bind(object)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let family = FamilyContext {
            user_id: db.user,
            family_id: db.family,
            family_role: "family_admin".into(),
            is_global_admin: false,
            can_upload: true,
            can_generate: false,
        };
        let device = |id: Uuid| AuthUser { user_id: db.user, session_id: id, role: "user".into(), chain_id: None, scopes: None };
        let (phone, tablet) = (device(Uuid::new_v4()), device(Uuid::new_v4()));
        // The music app on the phone reports plays.
        db::stats::record_sessions(
            &db.pool,
            db.user,
            &[db::stats::SessionInput {
                media_kind: "music".into(),
                item_id: Uuid::new_v4(),
                part_id: None,
                started_at: Utc::now() - chrono::Duration::hours(3),
                ended_at: Utc::now() - chrono::Duration::hours(3),
                seconds_listened: 200,
                playback_speed: None,
                device_kind: "other".into(),
                client_session_id: Some("m1".into()),
                ended_reason: Some("completed".into()),
                device_id: Some(device_id(&phone)),
            }],
        )
        .await
        .unwrap();

        let start = Utc::now() - chrono::Duration::hours(1);
        let save = |position_s: i64, at_s: i64| ProgressRequest {
            position_ms: Some(position_s * 1000),
            file_id: None,
            file_position_ms: None,
            finished: false,
            at: Some(start + chrono::Duration::seconds(at_s)),
        };
        // 30 s at a time across the first file's end, then a seek, then on.
        for (pos, at) in [(30, 0), (60, 30), (90, 60), (120, 90), (5000, 100), (5030, 130)] {
            apply_progress(&state, &family, &phone, "book", book, &save(pos, at)).await.unwrap();
        }
        // The tablet picks the book up where the phone left it.
        apply_progress(&state, &family, &tablet, "book", book, &save(5060, 400)).await.unwrap();
        // Long ago, offline, before any of that: older than what is stored, nothing to measure from.
        apply_progress(&state, &family, &device(Uuid::new_v4()), "book", book, &save(100, -600)).await.unwrap();

        let sessions = db.sessions(book).await;
        // One session of two minutes, the 30 s after the seek, and the tablet's 30 s.
        assert_eq!(sessions, vec![("derived".into(), 120), ("derived".into(), 30), ("derived".into(), 30)]);
        db.drop_db().await;
    }

    #[test]
    fn progress_includes_what_it_lists() {
        assert_eq!(ProgressInclude::parse(None).unwrap(), ProgressInclude::default());
        let w = ProgressInclude::parse(Some("items, podcasts")).unwrap();
        assert!(w.items && w.podcasts && !w.albums && !w.contributors);
        assert!(ProgressInclude::parse(Some("albums,contributors")).unwrap().any());
        assert_eq!(ProgressInclude::parse(Some("items,genres")).unwrap_err().code(), "invalid_include");
    }
}
