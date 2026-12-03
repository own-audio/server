// SPDX-License-Identifier: AGPL-3.0-or-later
//! `/api/v2` (docs/api-v2-plan.md; own-audio/api design/DESIGN.md). Its own
//! router and OpenAPI document beside v1, on the entities of
//! docs/data-model-plan.md. Errors are problem details ([`problem`]), lists
//! are cursor pages ([`page`]), and every operation declares its permission as
//! `x-permission` (security hardening plan §5.3).

pub mod account;
pub mod admin;
pub mod identify;
pub mod auth;
pub mod books;
pub mod discover;
pub mod discovery;
pub mod edit;
pub mod edits;
pub mod events;
pub mod files;
pub mod folder;
pub mod household;
pub mod idempotency;
pub mod images;
pub mod library;
pub mod listening;
pub mod me;
pub mod organize;
pub mod media;
pub mod music;
pub mod page;
pub mod playlists;
pub mod podcasts;
pub mod problem;
pub mod reports;
pub mod shelves;
pub mod smart;
pub mod spoken;
pub mod state;
pub mod stats;
pub mod sync;
pub mod tracks;
pub mod trash;
pub mod uploads;

#[cfg(test)]
mod handler_tests;

use crate::app::AppState;
use crate::http::rate_limit::Limiters;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};
use std::sync::OnceLock;
use utoipa_axum::{router::OpenApiRouter, routes};

/// An edition's own documented `/api/v2` routes, as `http::router::finalize_v2` mounted them:
/// their `x-scope`s count for personal access tokens like the core's.
static EDITION: OnceLock<OpenApiRouter<AppState>> = OnceLock::new();

/// Remember the edition's documented routes (once; a second call is ignored).
pub fn set_edition(edition: OpenApiRouter<AppState>) {
    let _ = EDITION.set(edition);
}

/// What an operation may declare as `x-permission`. The extractors enforce it;
/// the conformance `access` suite checks the answers against it.
pub const PERMISSIONS: &[&str] =
    &["public", "user", "member", "family_admin", "instance_admin", "can_upload", "can_generate", "owner"];

/// The routes under `/api/v2`, documented. Sign-in shares v1's stricter
/// buckets: a password guess costs the same on either version.
pub fn router(limits: &Limiters) -> OpenApiRouter<AppState> {
    use crate::http::openapi::map;
    OpenApiRouter::new()
        .routes(map(routes!(auth::token), |m| auth::limit_by_grant(limits, m)))
        .routes(routes!(auth::revoke))
        .routes(map(routes!(auth::device_authorization), |m| limits.device.apply(m)))
        // Starting and finishing a browser sign-in with Apple cost what a sign-in costs.
        .routes(map(routes!(auth::apple_start), |m| limits.login.apply(m)))
        .routes(map(routes!(auth::apple_return), |m| limits.login.apply(m)))
        .routes(routes!(auth::describe_device))
        .routes(routes!(auth::approve_device))
        .routes(routes!(auth::deny_device))
        .routes(routes!(me::me, account::patch_me))
        // Signing up, resetting and confirming answer as sign-in does, and so do the routes
        // that check a password or a code: a guess costs the same everywhere.
        .routes(map(routes!(account::delete_me), |m| limits.login.apply(m)))
        .routes(map(routes!(account::register), |m| limits.login.apply(m)))
        .routes(map(routes!(account::password_reset), |m| limits.login.apply(m)))
        .routes(map(routes!(account::password_reset_confirm), |m| limits.login.apply(m)))
        .routes(map(routes!(account::verify_email), |m| limits.login.apply(m)))
        .routes(map(routes!(account::resend_verification), |m| limits.login.apply(m)))
        .routes(map(routes!(account::change_password), |m| limits.login.apply(m)))
        .routes(routes!(account::security_events))
        .routes(routes!(account::start_two_factor))
        .routes(map(routes!(account::enable_two_factor, account::disable_two_factor), |m| limits.login.apply(m)))
        // A picture may come as the body itself; 5 MB and the multipart framing v1 allows.
        .routes(map(routes!(account::put_image, account::delete_image), |m| {
            m.layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024))
        }))
        .routes(routes!(account::subsonic_key, account::new_subsonic_key))
        .routes(routes!(me::sessions, me::delete_sessions))
        .routes(routes!(me::delete_session))
        .routes(routes!(me::tokens, me::create_token))
        .routes(routes!(me::delete_token))
        .routes(routes!(music::list_contributors, edit::create_contributor))
        .routes(routes!(music::get_contributor, edit::patch_contributor, edit::delete_contributor))
        .routes(routes!(edit::put_contributor_image, edit::delete_contributor_image))
        .routes(routes!(music::list_artists))
        .routes(routes!(music::list_authors))
        .routes(routes!(music::list_narrators))
        .routes(routes!(music::list_hosts))
        .routes(routes!(music::list_albums))
        .routes(routes!(music::get_album, edit::patch_album))
        .routes(routes!(music::get_release_group, edit::patch_release_group))
        .routes(routes!(music::get_recording))
        .routes(routes!(music::list_genres))
        .routes(routes!(music::list_tracks, uploads::create_track))
        .routes(routes!(music::get_track, trash::delete_track))
        .routes(routes!(tracks::duplicates))
        .routes(routes!(tracks::file_tags))
        .routes(routes!(tracks::rescan))
        .routes(routes!(tracks::put_image, tracks::delete_image))
        .routes(routes!(edit::set_track_chapters))
        .routes(routes!(discover::random_tracks))
        .routes(routes!(discover::lyrics, tracks::put_lyrics))
        .routes(routes!(discover::search))
        .routes(routes!(discover::played))
        .routes(routes!(playlists::list_playlists, playlists::create_playlist))
        .routes(routes!(playlists::get_playlist, playlists::patch_playlist, playlists::delete_playlist))
        .routes(routes!(playlists::list_entries, playlists::add_entries))
        .routes(routes!(playlists::remove_entry))
        .routes(routes!(playlists::order_entries))
        .routes(routes!(playlists::put_image, playlists::delete_image))
        .routes(routes!(smart::list_smart, smart::create_smart))
        .routes(routes!(smart::presets))
        .routes(routes!(smart::resolve_rule))
        .routes(routes!(smart::intent))
        .routes(routes!(smart::get_smart, smart::patch_smart, smart::delete_smart))
        .routes(routes!(smart::resolve_smart))
        .routes(routes!(smart::freeze_smart))
        .routes(routes!(spoken::list_books, uploads::create_book))
        .routes(routes!(spoken::get_book, trash::delete_book, books::patch_book))
        .routes(routes!(books::add_files))
        .routes(routes!(books::patch_file, books::delete_file))
        .routes(routes!(books::order_files))
        // The household's book source is a site on the internet: v1's outbound bucket.
        .routes(map(routes!(books::search_identity), |m| limits.outbound.apply(m)))
        .routes(map(routes!(books::put_identity), |m| limits.outbound.apply(m)))
        .routes(routes!(books::put_image, books::delete_image))
        .routes(routes!(books::put_tags))
        .routes(routes!(books::list_tags))
        .routes(routes!(shelves::list_series, shelves::create_series))
        .routes(routes!(shelves::get_series, shelves::patch_series, shelves::delete_series))
        .routes(routes!(shelves::put_series_books))
        .routes(routes!(shelves::list_collections, shelves::create_collection))
        .routes(routes!(shelves::get_collection, shelves::patch_collection, shelves::delete_collection))
        .routes(routes!(shelves::list_collection_books, shelves::add_collection_books))
        .routes(routes!(shelves::remove_collection_book))
        .routes(routes!(spoken::list_podcasts))
        // Following fetches a feed: v1's outbound bucket, as on its subscribe.
        .routes(map(routes!(uploads::create_podcast), |m| limits.outbound.apply(m)))
        .routes(routes!(spoken::get_podcast, podcasts::patch_podcast, podcasts::unfollow))
        .routes(map(routes!(podcasts::refresh), |m| limits.outbound.apply(m)))
        .routes(map(routes!(podcasts::refresh_all), |m| limits.outbound.apply(m)))
        .routes(routes!(podcasts::store))
        .routes(routes!(podcasts::unplayed))
        .routes(map(routes!(podcasts::directory_search), |m| limits.search.apply(m)))
        .routes(map(routes!(podcasts::directory_categories), |m| limits.search.apply(m)))
        .routes(map(routes!(podcasts::directory_browse), |m| limits.search.apply(m)))
        .routes(map(routes!(podcasts::directory_similar), |m| limits.search.apply(m)))
        .routes(map(routes!(podcasts::directory_preview), |m| limits.outbound.apply(m)))
        .routes(routes!(spoken::list_episodes, uploads::create_episode))
        .routes(routes!(spoken::get_episode))
        .routes(routes!(podcasts::put_stored, podcasts::delete_stored))
        .routes(routes!(podcasts::transcript))
        .routes(routes!(edit::set_track_credits))
        .routes(routes!(edit::set_book_credits))
        .routes(routes!(edit::set_podcast_credits))
        .routes(routes!(edit::set_album_credits))
        .routes(routes!(edit::merge_contributor))
        .routes(routes!(edit::split_contributor))
        .routes(routes!(edit::set_release_group))
        .routes(routes!(edit::merge_album))
        .routes(routes!(state::list_favourites))
        .routes(routes!(state::put_favourite, state::delete_favourite))
        .routes(routes!(state::list_ratings))
        .routes(routes!(state::put_rating))
        .routes(routes!(state::list_feedback))
        .routes(routes!(state::put_feedback, state::delete_feedback))
        .routes(routes!(state::list_progress))
        .routes(routes!(state::get_progress, state::put_progress, state::delete_progress))
        .routes(routes!(state::post_plays, stats::my_plays))
        .routes(routes!(state::list_bookmarks, state::create_bookmark))
        .routes(routes!(state::patch_bookmark, state::delete_bookmark))
        .routes(routes!(state::push))
        .routes(routes!(listening::get_queue, listening::put_queue))
        .routes(routes!(listening::get_settings, listening::patch_settings))
        .routes(routes!(listening::list_notifications))
        .routes(routes!(listening::ack_notifications))
        .routes(routes!(listening::list_push_tokens, listening::register_push_token))
        .routes(routes!(listening::delete_push_token))
        .routes(routes!(stats::my_stats))
        .routes(routes!(stats::family_stats))
        .routes(routes!(sync::changes))
        .routes(routes!(sync::snapshot))
        .routes(routes!(folder::list_shortcuts, folder::add_shortcut))
        .routes(routes!(folder::remove_shortcut))
        .routes(routes!(folder::get_holdings, folder::put_holdings))
        .routes(routes!(folder::holding_devices))
        .routes(routes!(folder::organise_paths))
        .routes(routes!(files::create))
        .routes(routes!(files::get, files::delete))
        .routes(routes!(files::set_visibility))
        .routes(routes!(media::playback_info))
        .routes(routes!(media::stream))
        // The signature is the authorisation; uploads stream, so no body limit (as on v1).
        .routes(map(routes!(media::media), |m| m.layer(axum::extract::DefaultBodyLimit::disable())))
        .routes(routes!(images::image))
        .routes(routes!(household::get_family, household::patch_family))
        // People's pictures may come as the body itself, as on `/me/image`.
        .routes(map(routes!(household::put_family_image, household::delete_family_image), |m| {
            m.layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024))
        }))
        .routes(routes!(household::list_members, household::create_member))
        .routes(routes!(household::patch_member, household::remove_member))
        .routes(map(routes!(household::put_member_image, household::delete_member_image), |m| {
            m.layer(axum::extract::DefaultBodyLimit::max(6 * 1024 * 1024))
        }))
        .routes(routes!(household::list_invites, household::create_invite))
        .routes(routes!(household::delete_invite))
        .routes(routes!(household::regenerate_invite))
        .routes(routes!(household::join))
        // A code is a credential: looking one up costs what a device code does, claiming an
        // account what a sign-in does.
        .routes(map(routes!(household::join_preview), |m| limits.device.apply(m)))
        .routes(map(routes!(household::claim), |m| limits.login.apply(m)))
        .routes(routes!(household::storage))
        .routes(routes!(household::get_settings, household::patch_settings))
        .routes(routes!(reports::list_reports, reports::create_report))
        .routes(routes!(reports::patch_report))
        .routes(routes!(household::set_track_visibility))
        .routes(routes!(household::set_book_visibility))
        .routes(routes!(household::set_podcast_visibility))
        .routes(routes!(events::events))
        .routes(routes!(uploads::create_upload))
        .routes(routes!(organize::list_tracks))
        .routes(routes!(organize::facets))
        .routes(routes!(organize::save_tracks))
        .routes(map(routes!(organize::search_releases), |m| limits.outbound.apply(m)))
        .routes(map(routes!(organize::apply_release), |m| limits.outbound.apply(m)))
        .routes(routes!(edits::list_edits))
        .routes(routes!(edits::list_batches))
        .routes(routes!(edits::undo_edit))
        .routes(routes!(edits::undo_batch))
        .routes(routes!(identify::list_runs, identify::create_run))
        .routes(routes!(identify::get_run, identify::delete_run))
        .routes(routes!(identify::revert_run))
        .routes(routes!(identify::quote))
        .routes(routes!(identify::revert_track, identify::identify_track))
        .routes(map(routes!(identify::search_track), |m| limits.outbound.apply(m)))
        .routes(map(routes!(identify::recording_releases), |m| limits.outbound.apply(m)))
        .routes(map(routes!(identify::release_tracks), |m| limits.outbound.apply(m)))
        .routes(map(routes!(identify::sound_track), |m| limits.outbound.apply(m)))
        .routes(routes!(identify::alternatives))
        .routes(map(routes!(identify::search_proposal), |m| limits.outbound.apply(m)))
        .routes(map(routes!(identify::choose_recording), |m| limits.outbound.apply(m)))
        .routes(routes!(identify::accept_all))
        .routes(routes!(identify::list_proposals))
        .routes(routes!(identify::patch_proposal))
        .routes(routes!(identify::accept))
        .routes(routes!(identify::reject))
        .routes(routes!(identify::get_group))
        .routes(routes!(identify::choose_edition))
        .routes(routes!(trash::list_trash, trash::trash_many, trash::empty_trash))
        .routes(routes!(trash::restore_batch))
        .routes(routes!(trash::restore_one))
        .routes(routes!(trash::purge_one))
        .routes(routes!(library::list_quarantine))
        .routes(routes!(library::release_quarantine))
        .routes(map(routes!(identify::search_group), |m| limits.outbound.apply(m)))
        .routes(routes!(library::list_folders))
        .routes(routes!(library::scan_folders))
        // The first admin is made once, with a password: v1's setup bucket.
        .routes(map(routes!(admin::setup), |m| limits.setup.apply(m)))
        .routes(routes!(admin::list_users, admin::create_user))
        .routes(routes!(admin::get_user, admin::patch_user, admin::delete_user))
        .routes(routes!(admin::delete_user_sessions))
        .routes(routes!(admin::list_families))
        .routes(routes!(admin::get_family, admin::patch_family, admin::delete_family))
        .routes(routes!(admin::stats))
        .routes(routes!(admin::list_jobs))
        .routes(routes!(admin::get_job))
}

/// The scope a personal access token needs for an operation, from the v2
/// document's `x-scope`; `None` for a path that is not a v2 operation.
pub fn required_scope(method: &str, path: &str) -> Option<&'static str> {
    use std::collections::HashMap;
    static TABLE: OnceLock<HashMap<(String, String), &'static str>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = HashMap::new();
        for (path, item) in document_with(EDITION.get().cloned().unwrap_or_default()).paths.paths {
            for (method, op) in [("GET", &item.get), ("PUT", &item.put), ("POST", &item.post), ("DELETE", &item.delete), ("PATCH", &item.patch)] {
                let scope = op.as_ref().and_then(|op| op.extensions.as_ref()?.get("x-scope")?.as_str().map(str::to_string));
                if let Some(scope) = scope.and_then(|s| auth::SCOPES.iter().find(|k| **k == s)) {
                    table.insert((method.to_string(), path.clone()), *scope);
                }
            }
        }
        table
    });
    let path = if path.starts_with("/api/v2") { path.to_string() } else { format!("/api/v2{path}") };
    table.get(&(method.to_ascii_uppercase(), path)).copied()
}

/// `/api/v2` as served: the per-caller budget on every route, `Idempotency-Key`
/// on writes, unknown paths a `404` problem, and every error answer in problem
/// shape.
pub fn mount(limits: &Limiters, state: &AppState, edition: axum::Router<AppState>) -> axum::Router<AppState> {
    let api: axum::Router<AppState> = axum::Router::from(router(limits)).merge(edition);
    limits
        .api
        .wrap(api)
        .route_layer(axum::middleware::from_fn_with_state(state.clone(), idempotency::middleware))
        .fallback(problem::fallback)
        .layer(axum::middleware::from_fn(problem::middleware))
}

struct Security;

impl Modify for Security {
    fn modify(&self, api: &mut utoipa::openapi::OpenApi) {
        let components = api.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT")
                    .description(Some("An access token from `POST /api/v2/auth/token`."))
                    .build(),
            ),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "own.audio API v2",
        description = "The own.audio API (own-audio/api design/DESIGN.md). Draft until the release that completes docs/api-v2-completion-plan.md, when it becomes stable; apps already ship on it, so changes are additive only and the revision goes up with each (docs/API_COMPATIBILITY.md).",
        license(name = "AGPL-3.0-or-later", identifier = "AGPL-3.0-or-later"),
    ),
    servers((url = "/", description = "This server")),
    components(schemas(problem::ProblemBody, problem::FieldError)),
    modifiers(&Security),
)]
struct V2Doc;

/// The v2 document, as `docs/api/openapi-v2.json` holds it. Every error answer
/// is problem details; every signed-in operation can answer `401`, and every
/// operation `429`, so those are stated once here rather than on each handler.
pub fn document() -> utoipa::openapi::OpenApi {
    document_with(OpenApiRouter::new())
}

/// The v2 document of an edition: the core's operations and the edition's own (`edition`, its
/// routes under `/api/v2`), stated the same way — problem answers, `401`, `429`, `x-scope`.
/// The hosted edition writes it to its `docs/api/openapi-v2-hosted.json`.
pub fn document_with(edition: OpenApiRouter<AppState>) -> utoipa::openapi::OpenApi {
    use utoipa::openapi::{ContentBuilder, RefOr, Ref, ResponseBuilder};
    let limits = Limiters::from_config(&crate::app::config::RateLimitConfig::default());
    let (_, mut api) = OpenApiRouter::<AppState>::with_openapi(V2Doc::openapi())
        .routes(routes!(discovery::well_known))
        .nest("/api/v2", router(&limits).merge(edition))
        .split_for_parts();
    api.info.version = match discovery::V2_STATUS {
        "stable" => format!("2.{}", discovery::V2_REVISION),
        status => format!("2.{}-{status}", discovery::V2_REVISION),
    };
    let problem = || {
        ContentBuilder::new().schema(Some(RefOr::Ref(Ref::from_schema_name("ProblemBody")))).build()
    };
    let error = |description: &str| {
        ResponseBuilder::new().description(description).content(problem::CONTENT_TYPE, problem()).build()
    };
    for item in api.paths.paths.values_mut() {
        for (read, op) in [(true, &mut item.get), (false, &mut item.put), (false, &mut item.post), (false, &mut item.delete), (false, &mut item.patch)]
            .into_iter()
            .filter_map(|(read, op)| op.as_mut().map(|op| (read, op)))
        {
            crate::http::openapi::tidy(op);
            let public = permission(op) == Some("public");
            // What a personal access token needs: stated, or by what the operation is.
            if !public && op.extensions.as_ref().and_then(|e| e.get("x-scope")).is_none() {
                let scope = match permission(op) {
                    Some("instance_admin") => "admin",
                    Some("family_admin") => "family:admin",
                    _ if read => "library:read",
                    _ => "library:write",
                };
                let mut extensions = op.extensions.take().unwrap_or_default();
                extensions.merge(utoipa::openapi::extensions::ExtensionsBuilder::new().add("x-scope", scope).build());
                op.extensions = Some(extensions);
            }
            if public {
                op.security = Some(vec![utoipa::openapi::security::SecurityRequirement::default()]);
            } else {
                op.responses
                    .responses
                    .entry("401".into())
                    .or_insert_with(|| RefOr::T(error("Missing, invalid or revoked access token")));
            }
            op.responses.responses.entry("429".into()).or_insert_with(|| RefOr::T(error("Rate limited; see `Retry-After`")));
            for (status, response) in op.responses.responses.iter_mut() {
                if status.starts_with('4') || status.starts_with('5') {
                    if let RefOr::T(r) = response {
                        r.content.clear();
                        r.content.insert(problem::CONTENT_TYPE.into(), problem());
                    }
                }
            }
        }
    }
    api
}

/// The document as committed: utoipa keeps extensions in a hash map, so their
/// order changes from run to run; here each operation's `x-` members come last,
/// sorted.
pub fn document_json() -> String {
    to_json(document())
}

/// A v2 document as committed (see [`document_json`]); an edition writes its own with it.
pub fn to_json(api: utoipa::openapi::OpenApi) -> String {
    let mut value = serde_json::to_value(api).expect("the v2 document serialises");
    if let Some(paths) = value.get_mut("paths").and_then(|p| p.as_object_mut()) {
        for item in paths.values_mut().filter_map(|i| i.as_object_mut()) {
            for op in item.values_mut().filter_map(|o| o.as_object_mut()) {
                let mut ext: Vec<(String, serde_json::Value)> = Vec::new();
                for key in op.keys().filter(|k| k.starts_with("x-")).cloned().collect::<Vec<_>>() {
                    if let Some(v) = op.remove(&key) {
                        ext.push((key, v));
                    }
                }
                ext.sort_by(|a, b| a.0.cmp(&b.0));
                op.extend(ext);
            }
        }
    }
    serde_json::to_string_pretty(&value).expect("the v2 document serialises") + "\n"
}

/// The operations of a v2 document without a valid `x-permission`; empty is right. An edition
/// runs it over its own document in its tests.
pub fn undeclared_permissions(api: &utoipa::openapi::OpenApi) -> Vec<String> {
    let mut missing = Vec::new();
    for (path, item) in &api.paths.paths {
        for (method, op) in [("get", &item.get), ("put", &item.put), ("post", &item.post), ("delete", &item.delete), ("patch", &item.patch)] {
            let Some(op) = op else { continue };
            match permission(op) {
                Some(p) if PERMISSIONS.contains(&p) => {}
                other => missing.push(format!("{method} {path}: {other:?}")),
            }
        }
    }
    missing
}

fn permission(op: &utoipa::openapi::path::Operation) -> Option<&str> {
    op.extensions.as_ref()?.get("x-permission")?.as_str()
}

#[cfg(test)]
mod tests {
    const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/api/openapi-v2.json");

    #[test]
    fn openapi_v2_json_is_current() {
        let generated = super::document_json();
        if std::env::var_os("OPENAPI_WRITE").is_some() {
            std::fs::write(FILE, &generated).unwrap();
            return;
        }
        let committed = std::fs::read_to_string(FILE).unwrap_or_default();
        assert!(
            committed == generated,
            "docs/api/openapi-v2.json is out of date: run `OPENAPI_WRITE=1 cargo test openapi` and commit it"
        );
    }

    /// An edition's operation, as an edition would declare it.
    #[utoipa::path(get, path = "/edition-thing", tag = "edition", security(("bearer" = [])),
        extensions(("x-permission" = json!("member"))),
        responses((status = 200, description = "Fine"), (status = 404, description = "Gone")))]
    async fn edition_thing() {}

    #[test]
    fn an_editions_operations_are_stated_like_the_cores() {
        use utoipa_axum::{router::OpenApiRouter, routes};
        let edition = OpenApiRouter::<crate::app::AppState>::new().routes(routes!(edition_thing));
        let api = super::document_with(edition);
        let op = api.paths.paths.get("/api/v2/edition-thing").and_then(|i| i.get.as_ref()).expect("the edition's operation is in");
        for status in ["401", "404", "429"] {
            assert!(op.responses.responses.contains_key(status), "{status}");
        }
        let scope = op.extensions.as_ref().and_then(|e| e.get("x-scope")).and_then(|v| v.as_str());
        assert_eq!(scope, Some("library:read"));
        assert!(super::undeclared_permissions(&api).is_empty());
        // The core's own operations are all still there.
        assert_eq!(api.paths.paths.len(), super::document().paths.paths.len() + 1);
    }

    /// Deny by default: an operation that does not say who may call it does not ship.
    #[test]
    fn openapi_v2_every_operation_declares_its_permission() {
        let missing = super::undeclared_permissions(&super::document());
        assert!(missing.is_empty(), "operations without a valid x-permission: {missing:#?}");
    }
}
