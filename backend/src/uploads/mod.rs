// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct-to-storage uploads.
//!
//! The multipart routes (`POST /audiobooks/upload` and friends) stream the
//! bytes through the API container. That works locally, but in production the
//! API is reached through Cloudflare, which caps a proxied request body at
//! 100 MB — an ordinary audiobook does not fit.
//!
//! These two endpoints move the bytes off that path entirely: the client asks
//! for a presigned `PUT`, uploads straight to object storage, then registers
//! what it uploaded. The API only ever sees the two small JSON requests.
//!
//! The object key is always derived server-side, under the caller's family
//! prefix, and `complete` re-checks that prefix — a client cannot presign or
//! register a key belonging to another family.

use crate::app::AppState;
use crate::auth::error::AuthError;
use crate::db;
use crate::families::FamilyContext;
use crate::storage::{quota, ObjectStore};
use axum::extract::{Json, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

/// How long a presigned PUT stays valid. Long enough for a slow phone on a
/// bad connection to finish a large file, short enough that a leaked URL
/// stops working the same day.
const UPLOAD_URL_EXPIRY_SECS: u64 = 6 * 3600;

/// R2 (like S3) rejects a single `PutObject` above 5 GiB. Multipart upload
/// would lift this; nothing in the product needs it yet.
pub const MAX_UPLOAD_BYTES: i64 = 5 * 1024 * 1024 * 1024;

/// Why a file over [`MAX_UPLOAD_BYTES`] is refused, for a person: "The file is 6.0 GB; one
/// upload can be at most 5 GB." Sizes are binary (GiB) with the units people know, the way
/// file managers that count in 1024s show them; the exact bytes travel as fields where the
/// answer has room for them (v2).
pub fn too_large_detail(size_bytes: i64) -> String {
    let limit = human_size(MAX_UPLOAD_BYTES, false);
    let size = human_size(size_bytes, true);
    // 5 GiB and one byte would round to "5.0 GB", which reads as allowed.
    if size.trim_end_matches(" GB").parse::<f64>().ok() == limit.trim_end_matches(" GB").parse::<f64>().ok() {
        return format!("The file is a little over {limit}; one upload can be at most {limit}.");
    }
    format!("The file is {size}; one upload can be at most {limit}.")
}

fn human_size(bytes: i64, tenths: bool) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    let (value, unit) = if b >= KIB * KIB * KIB {
        (b / (KIB * KIB * KIB), "GB")
    } else if b >= KIB * KIB {
        (b / (KIB * KIB), "MB")
    } else {
        (b / KIB, "KB")
    };
    if !tenths && value.fract() == 0.0 {
        format!("{value:.0} {unit}")
    } else {
        format!("{value:.1} {unit}")
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(presign))
        .routes(routes!(complete))
}

#[derive(Deserialize, ToSchema)]
pub struct PresignRequest {
    /// What the object will be used for — decides the key prefix. One of
    /// `audiobook_file`, `audiobook_cover`, `music_track`, `music_cover`,
    /// `companion_file`.
    pub kind: String,
    pub filename: String,
    pub content_type: String,
    /// Client-declared size, checked against the storage limit up front so a
    /// doomed 6 GB upload fails immediately instead of at the last byte. The
    /// real size is read back from storage in `complete`.
    pub size_bytes: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct PresignResponse {
    pub object_key: String,
    pub url: String,
    /// Always `PUT`.
    pub method: &'static str,
    /// Header the client MUST send with exactly this value: it is part of the
    /// signature, and anything else fails with a signature mismatch.
    pub content_type: String,
    pub expires_in_secs: u64,
}

#[derive(Deserialize, ToSchema)]
#[schema(as = UploadCompleteRequest)]
pub struct CompleteRequest {
    pub object_key: String,
}

#[derive(Serialize, ToSchema)]
#[schema(as = UploadCompleteResponse)]
pub struct CompleteResponse {
    pub media_object_id: String,
    pub object_key: String,
    pub content_type: String,
    pub size_bytes: i64,
}

/// POST /api/v1/uploads/presign
///
/// A presigned `PUT` URL for uploading one file straight to object storage.
#[utoipa::path(post, path = "/presign", tag = "uploads", security(("bearer" = [])),
    request_body = PresignRequest,
    responses((status = 200, body = PresignResponse),
        (status = 400, description = "Missing content type, bad size or unknown kind", body = crate::http::openapi::ErrorBody)))]
pub(crate) async fn presign(
    family: FamilyContext,
    State(state): State<AppState>,
    Json(body): Json<PresignRequest>,
) -> Result<Json<PresignResponse>, AuthError> {
    family.require_can_upload()?;
    let content_type = body.content_type.trim();
    if content_type.is_empty() {
        return Err(AuthError::BadRequest("content_type is required".to_string()));
    }

    if let Some(size) = body.size_bytes {
        if size <= 0 {
            return Err(AuthError::BadRequest("size_bytes must be positive".to_string()));
        }
        if size > MAX_UPLOAD_BYTES {
            return Err(AuthError::BadRequest(too_large_detail(size)));
        }
    }
    // Room for it (quota, credit) is checked now, before a link is handed
    // out, and again at `complete` against the size that actually arrived.
    quota::Guard::for_state(&state)
        .check(state.db(), state.storage().bucket(), family.family_id, body.size_bytes.unwrap_or(0))
        .await
        .map_err(quota::to_auth_error)?;

    let folder = match body.kind.as_str() {
        "audiobook_file" => "audiobooks",
        "audiobook_cover" => "audiobook-covers",
        "music_track" => "music",
        "music_cover" => "music-covers",
        // Images, booklets, lyrics, cue sheets kept next to the audio.
        "companion_file" => "companions",
        // Uploaded podcasts (docs/uploaded-podcasts-plan.md).
        "podcast_episode" => "podcast-episodes",
        "podcast_transcript" => "podcast-transcripts",
        "podcast_cover" => "podcast-covers",
        "episode_image" => "podcast-images",
        other => {
            return Err(AuthError::BadRequest(format!(
                "unknown upload kind '{other}'"
            )));
        }
    };

    // Staged under `uploads/`, not under the eventual book/track id: the item
    // does not exist yet at upload time. Nothing recomputes these keys —
    // every read goes through `media_objects.object_key` — so the staging
    // layout is stable regardless of what the object is later attached to.
    let object_key = crate::storage::family_key(
        family.family_id,
        format!(
            "uploads/{folder}/{}/{}",
            Uuid::new_v4(),
            crate::audiobooks::sanitize_filename_component(&body.filename)
        ),
    );

    // Remembered so an upload that never completes is swept (migration 0094).
    crate::db::uploads::insert_intent(state.db(), &object_key, family.family_id, family.user_id, body.size_bytes)
        .await
        .map_err(AuthError::Internal)?;

    let url = state
        .storage()
        .presigned_put(&object_key, content_type, UPLOAD_URL_EXPIRY_SECS)
        .await
        .map_err(AuthError::Internal)?;

    Ok(Json(PresignResponse {
        object_key,
        url,
        method: "PUT",
        content_type: content_type.to_string(),
        expires_in_secs: UPLOAD_URL_EXPIRY_SECS,
    }))
}

/// POST /api/v1/uploads/complete
///
/// Register an object uploaded with a presigned URL; size and content type
/// are read back from storage.
#[utoipa::path(post, path = "/complete", tag = "uploads", security(("bearer" = [])),
    request_body = CompleteRequest,
    responses((status = 201, body = CompleteResponse),
        (status = 400, description = "Nothing was uploaded under that key", body = crate::http::openapi::ErrorBody),
        (status = 401, description = "The key is outside the caller's family", body = crate::http::openapi::ErrorBody)))]
async fn complete(
    family: FamilyContext,
    State(state): State<AppState>,
    Json(body): Json<CompleteRequest>,
) -> Result<(StatusCode, Json<CompleteResponse>), AuthError> {
    family.require_can_upload()?;
    let declared = require_own_upload(&state, &family, &body.object_key).await?;

    let (size_bytes, content_type) = state
        .storage()
        .head_object(&body.object_key)
        .await
        .map_err(AuthError::Internal)?
        .ok_or_else(|| {
            AuthError::BadRequest("no object was uploaded under that key".to_string())
        })?;
    // The presigned PUT cannot cap what was sent; the cap holds here, and an
    // object over it is removed rather than registered.
    let too_big = size_bytes > MAX_UPLOAD_BYTES || declared.is_some_and(|d| size_bytes > d.saturating_add(d / 100));
    if too_big {
        let _ = state.storage().delete(&body.object_key).await;
        return Err(AuthError::BadRequest(format!(
            "the uploaded object is larger than allowed ({size_bytes} bytes)"
        )));
    }
    if let Err(e) = quota::Guard::for_state(&state)
        .check(state.db(), state.storage().bucket(), family.family_id, size_bytes)
        .await
    {
        let _ = state.storage().delete(&body.object_key).await;
        return Err(quota::to_auth_error(e));
    }

    let media_object_id =
        register_object(state.db(), state.storage(), &body.object_key, &content_type, size_bytes)
            .await
            .map_err(AuthError::Internal)?;

    Ok((
        StatusCode::CREATED,
        Json(CompleteResponse {
            media_object_id: media_object_id.to_string(),
            object_key: body.object_key,
            content_type,
            size_bytes,
        }),
    ))
}

/// Reject a key the caller was not handed by `presign`, and answer the size they declared.
///
/// Only a presigned upload of the caller's own may become an item, be completed, or be
/// removed for being too large: a key that is merely inside the household's storage could be
/// another member's private file (an older upload's key is guessable — `music/<user>/<file
/// name>`), and attaching it would hand them its audio. Keys are minted server-side, so a
/// mismatch means the client made one up — answer with the generic not-found error rather
/// than explaining the scheme back to whoever is probing. Note `AuthError::NotFound` renders
/// as 401 across this API, not 404.
pub async fn require_own_upload(state: &AppState, family: &FamilyContext, object_key: &str) -> Result<Option<i64>, AuthError> {
    let prefix = crate::storage::family_key(family.family_id, "uploads/");
    if !object_key.starts_with(&prefix) {
        return Err(AuthError::NotFound);
    }
    crate::db::uploads::own_intent(state.db(), object_key, family.user_id)
        .await
        .map_err(AuthError::Internal)?
        .ok_or(AuthError::NotFound)
}

/// A file put under a presigned upload, checked the way `complete` checks it and registered
/// as a media object: the key is the caller's family's, something arrived under it, it is
/// no larger than declared, and the family has room for it. An oversized or unaffordable
/// object is deleted. For creates that take an upload id directly (uploaded podcasts).
pub struct Adopted {
    pub media_object_id: Uuid,
    pub content_type: String,
    pub size_bytes: i64,
}

pub async fn adopt(state: &AppState, family: &FamilyContext, object_key: &str) -> Result<Adopted, AuthError> {
    let declared = require_own_upload(state, family, object_key).await?;
    let (size_bytes, content_type) = state
        .storage()
        .head_object(object_key)
        .await
        .map_err(AuthError::Internal)?
        .ok_or_else(|| AuthError::BadRequest("no object was uploaded under that key".to_string()))?;
    if size_bytes > MAX_UPLOAD_BYTES || declared.is_some_and(|d| size_bytes > d.saturating_add(d / 100)) {
        let _ = state.storage().delete(object_key).await;
        return Err(AuthError::BadRequest(format!("the uploaded object is larger than allowed ({size_bytes} bytes)")));
    }
    if let Err(e) = quota::Guard::for_state(state).check(state.db(), state.storage().bucket(), family.family_id, size_bytes).await {
        let _ = state.storage().delete(object_key).await;
        return Err(quota::to_auth_error(e));
    }
    let media_object_id = register_object(state.db(), state.storage(), object_key, &content_type, size_bytes)
        .await
        .map_err(AuthError::Internal)?;
    Ok(Adopted { media_object_id, content_type, size_bytes })
}

/// Upsert the `media_objects` row for an already-uploaded object.
///
/// Same upsert the multipart path uses (`audiobooks::store_temp_upload`), so
/// re-registering a key is idempotent rather than a unique-violation.
pub async fn register_object(
    pool: &sqlx::PgPool,
    storage: &ObjectStore,
    object_key: &str,
    content_type: &str,
    size_bytes: i64,
) -> anyhow::Result<Uuid> {
    db::media::upsert_object(pool, storage.bucket(), object_key, content_type, Some(size_bytes)).await
}

#[cfg(test)]
mod tests {
    use super::{MAX_UPLOAD_BYTES, too_large_detail};

    #[test]
    fn an_oversize_upload_is_refused_in_words() {
        const GIB: i64 = 1024 * 1024 * 1024;
        let cases = [
            (6 * GIB, "The file is 6.0 GB; one upload can be at most 5 GB."),
            (6 * GIB + GIB / 2, "The file is 6.5 GB; one upload can be at most 5 GB."),
            (120 * GIB, "The file is 120.0 GB; one upload can be at most 5 GB."),
            (MAX_UPLOAD_BYTES + 1, "The file is a little over 5 GB; one upload can be at most 5 GB."),
        ];
        for (size, want) in cases {
            assert_eq!(too_large_detail(size), want, "{size}");
        }
    }
}
