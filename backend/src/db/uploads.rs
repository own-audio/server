// SPDX-License-Identifier: AGPL-3.0-or-later
//! Presigned uploads that may still be in flight (migration 0094).
use anyhow::Context;
use sqlx::PgPool;
use uuid::Uuid;

pub async fn insert_intent(
    pool: &PgPool,
    object_key: &str,
    family_id: Uuid,
    user_id: Uuid,
    declared_size: Option<i64>,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO upload_intents (object_key, family_id, user_id, declared_size)
         VALUES ($1, $2, $3, $4) ON CONFLICT (object_key) DO NOTHING",
    )
    .bind(object_key)
    .bind(family_id)
    .bind(user_id)
    .bind(declared_size)
    .execute(pool)
    .await
    .context("db: record upload intent")?;
    Ok(())
}

/// The declared size of `user_id`'s upload under `object_key`: `None` when that key was not
/// handed to this user by a presign, so it is someone else's (or nobody's) to attach. The
/// intent is kept once the upload completes: it is the record of whose upload the key is, and
/// the sweep only removes intents whose object never became a media object.
pub async fn own_intent(pool: &PgPool, object_key: &str, user_id: Uuid) -> anyhow::Result<Option<Option<i64>>> {
    sqlx::query_scalar("SELECT declared_size FROM upload_intents WHERE object_key = $1 AND user_id = $2")
        .bind(object_key)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .context("db: own upload intent")
}

/// Intents older than `older_than_hours` whose object was never completed.
pub async fn stale_intents(pool: &PgPool, older_than_hours: i64, limit: i64) -> anyhow::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT i.object_key FROM upload_intents i
         WHERE i.created_at < now() - make_interval(hours => $1::int)
           AND NOT EXISTS (SELECT 1 FROM media_objects m WHERE m.object_key = i.object_key)
         ORDER BY i.created_at LIMIT $2",
    )
    .bind(older_than_hours)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("db: stale upload intents")
}

pub async fn delete_intent(pool: &PgPool, object_key: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM upload_intents WHERE object_key = $1")
        .bind(object_key)
        .execute(pool)
        .await
        .context("db: delete upload intent")?;
    Ok(())
}
