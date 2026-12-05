// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only library folders: music and audiobook collections already on a
//! disk or NAS share, indexed where they are (Phase 4 A, issue #1).
//!
//! Folders come from configuration (`LIBRARY__*`) and are remembered in
//! `library_folders`, so their ids — and with them every file's key
//! `folder/<id>/<relative path>` — stay stable. The object store reads those
//! keys straight from the folder and serves them through the media route
//! (`storage::FOLDER_PREFIX`); nothing is ever copied or written there.
//!
//! The scanner walks one directory at a time and remembers every file's size
//! and modification time in `library_files`, so memory does not grow with the
//! catalog and a rescan only reads what changed. It runs at start, every
//! `LIBRARY__SCAN_INTERVAL_SECS` (hourly), and on request.

use crate::app::AppState;
use crate::families::FamilyContext;
use anyhow::Context;
use serde::Deserialize;
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use uuid::Uuid;

pub mod routes;

const AUDIO_EXTENSIONS: &[&str] = &["mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "wav", "aif", "aiff", "wma"];
const COVER_NAMES: &[&str] = &["cover.jpg", "cover.jpeg", "cover.png", "folder.jpg", "folder.jpeg", "folder.png", "front.jpg", "front.png"];
const DEFAULT_INTERVAL_SECS: u64 = 3600;

/// Wakes the scanner early (admin "scan now", Subsonic `startScan`).
static SCAN_NOW: LazyLock<tokio::sync::Notify> = LazyLock::new(tokio::sync::Notify::new);
static SCANNING: AtomicBool = AtomicBool::new(false);
/// Files looked at in the scan that is running, or the last one.
static SCANNED: AtomicU64 = AtomicU64::new(0);

/// Ask for a scan now; it starts as soon as any running scan has finished.
pub fn request_scan() {
    SCAN_NOW.notify_one();
}

/// `(scanning, files looked at)` — what Subsonic's `getScanStatus` reports.
pub fn scan_status() -> (bool, u64) {
    (SCANNING.load(Ordering::Relaxed), SCANNED.load(Ordering::Relaxed))
}

#[derive(Debug, Clone, Deserialize)]
struct FolderSpec {
    path: String,
    kind: String,
    #[serde(default)]
    visibility: Option<String>,
}

/// The folders configuration asks for, in order; empty when none.
pub fn configured(cfg: &crate::app::AppConfig) -> anyhow::Result<Vec<(String, String, String)>> {
    let Some(lib) = &cfg.library else { return Ok(Vec::new()) };
    let default_vis = lib.visibility.clone().unwrap_or_else(|| "family".to_string());
    let mut out = Vec::new();
    if let Some(p) = lib.music.as_deref().filter(|p| !p.trim().is_empty()) {
        out.push((p.trim().to_string(), "music".to_string(), default_vis.clone()));
    }
    if let Some(p) = lib.audiobooks.as_deref().filter(|p| !p.trim().is_empty()) {
        out.push((p.trim().to_string(), "audiobooks".to_string(), default_vis.clone()));
    }
    if let Some(json) = lib.folders.as_deref().filter(|j| !j.trim().is_empty()) {
        let specs: Vec<FolderSpec> = serde_json::from_str(json).context("LIBRARY__FOLDERS is not a JSON list of {path, kind}")?;
        for s in specs {
            anyhow::ensure!(s.kind == "music" || s.kind == "audiobooks", "library folder kind must be `music` or `audiobooks`, not `{}`", s.kind);
            out.push((s.path, s.kind, s.visibility.unwrap_or_else(|| default_vis.clone())));
        }
    }
    for (_, _, vis) in &out {
        anyhow::ensure!(vis == "family" || vis == "private", "library visibility must be `family` or `private`");
    }
    Ok(out)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FolderRow {
    pub id: Uuid,
    pub path: String,
    pub kind: String,
    pub family_id: Uuid,
    pub owner_id: Uuid,
    pub visibility: String,
}

/// Bring `library_folders` in line with configuration and register every
/// folder with the object store. Needs a first admin (it owns what the
/// folders hold); before setup it returns nothing and is called again later.
pub async fn sync_folders(state: &AppState) -> anyhow::Result<Vec<FolderRow>> {
    let wanted = configured(state.config())?;
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let owner: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT user_id, family_id FROM family_members
         WHERE role = 'family_admin' ORDER BY joined_at LIMIT 1",
    )
    .fetch_optional(state.db())
    .await
    .context("find the family's admin")?;
    let Some((owner_id, family_id)) = owner else {
        return Ok(Vec::new());
    };

    let mut rows = Vec::new();
    for (path, kind, visibility) in wanted {
        let row: FolderRow = sqlx::query_as(
            "INSERT INTO library_folders (path, kind, family_id, owner_id, visibility)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (path) DO UPDATE SET kind = EXCLUDED.kind, visibility = EXCLUDED.visibility
             RETURNING id, path, kind, family_id, owner_id, visibility",
        )
        .bind(&path)
        .bind(&kind)
        .bind(family_id)
        .bind(owner_id)
        .bind(&visibility)
        .fetch_one(state.db())
        .await
        .context("remember library folder")?;
        state.storage().register_folder(row.id, PathBuf::from(&row.path));
        rows.push(row);
    }
    Ok(rows)
}

/// The scanner loop. Started at boot when folders are configured.
pub fn spawn(state: AppState) {
    let interval = state
        .config()
        .library
        .as_ref()
        .and_then(|l| l.scan_interval_secs)
        .unwrap_or(DEFAULT_INTERVAL_SECS)
        .max(60);
    tokio::spawn(async move {
        loop {
            match sync_folders(&state).await {
                Ok(folders) if folders.is_empty() => {
                    // No admin yet (setup not done): look again soon.
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                        _ = SCAN_NOW.notified() => {}
                    }
                    continue;
                }
                Ok(folders) => {
                    SCANNING.store(true, Ordering::Relaxed);
                    SCANNED.store(0, Ordering::Relaxed);
                    for folder in &folders {
                        if let Err(e) = scan_folder(&state, folder).await {
                            tracing::warn!(folder = %folder.path, error = %format!("{e:#}"), "library scan failed");
                            let _ = sqlx::query("UPDATE library_folders SET scan_error = $2, scan_finished_at = now() WHERE id = $1")
                                .bind(folder.id)
                                .bind(format!("{e:#}"))
                                .execute(state.db())
                                .await;
                        }
                    }
                    SCANNING.store(false, Ordering::Relaxed);
                }
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "library folders: configuration"),
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
                _ = SCAN_NOW.notified() => {}
            }
        }
    });
}

/// One directory's contents: subdirectories, and files as (name, size, mtime).
type Listing = (Vec<String>, Vec<(String, u64, i64)>);

fn list_dir(dir: &Path) -> std::io::Result<Listing> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            if system_folder(&name) {
                continue;
            }
            dirs.push(name);
        } else if meta.is_file() {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            files.push((name, meta.len(), mtime));
        }
    }
    dirs.sort_by(|a, b| natural_cmp(b, a)); // popped from the end: ascending
    files.sort_by(|a, b| natural_cmp(&a.0, &b.0));
    Ok((dirs, files))
}

/// Folders a NAS keeps for itself inside shared folders: Synology's `@eaDir`
/// (thumbnails and index data, partly unreadable), `#recycle` and `#snapshot`,
/// QNAP's `@Recycle` and `.@__thumb`. Nothing in them is the owner's music.
fn system_folder(name: &str) -> bool {
    name.starts_with('@') || name.eq_ignore_ascii_case("#recycle") || name.eq_ignore_ascii_case("#snapshot")
}

/// Order names the way people number files: `2` before `10`.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.to_lowercase().chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, buf)) if *d == digit => buf.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    for (x, y) in chunks(a).iter().zip(chunks(b).iter()) {
        let ord = match (x.0, y.0) {
            (true, true) => {
                let (xa, ya) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
                xa.len().cmp(&ya.len()).then_with(|| xa.cmp(ya))
            }
            _ => x.1.cmp(&y.1),
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn extension(name: &str) -> String {
    name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

fn is_audio(name: &str) -> bool {
    name.contains('.') && AUDIO_EXTENSIONS.contains(&extension(name).as_str())
}

fn audio_content_type(name: &str) -> &'static str {
    match extension(name).as_str() {
        "mp3" => "audio/mpeg",
        "m4a" | "m4b" | "aac" => "audio/mp4",
        "flac" => "audio/flac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

fn image_content_type(name: &str) -> &'static str {
    if extension(name) == "png" { "image/png" } else { "image/jpeg" }
}

/// Length in whole seconds and the title tag, from one read of the headers — and, for an
/// MP3 or WAV whose headers may be lying (`checked_duration`), from the audio itself.
fn probe(path: &Path) -> (Option<i32>, Option<String>) {
    use lofty::file::{AudioFile, FileType, TaggedFileExt};
    use lofty::tag::Accessor;
    let Ok(file) = lofty::read_from_path(path) else { return ffprobe_probe(path) };
    let mut secs = file.properties().duration().as_secs();
    if matches!(file.file_type(), FileType::Mpeg | FileType::Wav) {
        secs = checked_duration(path, secs);
    }
    let title = file
        .primary_tag()
        .or_else(|| file.first_tag())
        .and_then(|t| t.title().map(|t| t.trim().to_string()))
        .filter(|t| !t.is_empty());
    ((secs > 0).then_some(secs.min(i32::MAX as u64) as i32), title)
}

/// `probe` for a file `lofty` cannot open (WMA): ffprobe's length and title.
fn ffprobe_probe(path: &Path) -> (Option<i32>, Option<String>) {
    let Some(format) = crate::music::ffprobe_format(path) else { return (None, None) };
    let secs = format
        .get("duration")
        .and_then(|d| d.as_str())
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 1.0)
        .map(|d| d.round().min(i32::MAX as f64) as i32);
    let title = format
        .get("tags")
        .and_then(|t| t.as_object())
        .and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case("title")))
        .and_then(|(_, v)| v.as_str())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    (secs, title)
}

pub(crate) fn duration_secs(path: &Path) -> Option<i32> {
    probe(path).0
}

/// The length of an MP3 or WAV, checked. From the headers it is an estimate for some files: an
/// MP3 whose bitrate varies and that has no Xing header is taken at its first frame's rate for
/// the whole file (a 1990s rip ran a fifth short that way), and a WAV holding MP3 is its data
/// size over a nominal rate. Where ffprobe's own estimate disagrees by more than a tenth, or the
/// WAV is not PCM, the file is decoded and its audio counted: the one answer that is right, at
/// a second or two for the few files it concerns. Everything else keeps the headers' number.
fn checked_duration(path: &Path, from_headers: u64) -> u64 {
    let second_opinion = crate::music::ffprobe_format(path)
        .and_then(|f| f.get("duration")?.as_str()?.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0);
    let disagree = second_opinion.is_some_and(|d| (d - from_headers as f64).abs() > (from_headers as f64 * 0.1).max(2.0));
    let compressed_wav = {
        let p = crate::audio_props::read(path);
        p.container.as_deref() == Some("wav") && p.codec.as_deref().is_some_and(|c| c != "wav")
    };
    if !disagree && !compressed_wav {
        return from_headers;
    }
    duration_by_decoding(path).unwrap_or(from_headers)
}

/// The length ffmpeg finds decoding the whole file: its last progress line's `time=`.
fn duration_by_decoding(path: &Path) -> Option<u64> {
    let out = std::process::Command::new("ffmpeg")
        .args(["-v", "info", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-vn", "-f", "null", "-"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    let stamp = text.rmatch_indices("time=").map(|(i, _)| &text[i + 5..]).find_map(|rest| rest.split_whitespace().next())?;
    let mut parts = stamp.split(':').rev();
    let secs: f64 = parts.next()?.parse().ok()?;
    let mins: f64 = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0.0);
    let hours: f64 = parts.next().and_then(|h| h.parse().ok()).unwrap_or(0.0);
    let total = hours * 3600.0 + mins * 60.0 + secs;
    (total.is_finite() && total > 0.0).then_some(total.round() as u64)
}

/// Title for an audiobook file without a title tag: `03_The_Ride.mp3` → `The Ride`.
fn file_title(name: &str) -> String {
    crate::audiobooks::infer_file_title(name)
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.to_string() } else { format!("{dir}/{name}") }
}

/// The context the scanner acts in: the family admin who owns the folder.
fn owner_context(folder: &FolderRow) -> FamilyContext {
    FamilyContext {
        user_id: folder.owner_id,
        family_id: folder.family_id,
        family_role: "family_admin".to_string(),
        is_global_admin: false,
        can_upload: true,
        can_generate: false,
    }
}

struct Known {
    size: i64,
    mtime: i64,
    item_id: Option<Uuid>,
}

async fn known_files(pool: &PgPool, folder: Uuid, rels: &[String]) -> anyhow::Result<std::collections::HashMap<String, Known>> {
    let rows: Vec<(String, i64, i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT rel_path, size_bytes, mtime_secs, item_id FROM library_files
         WHERE folder_id = $1 AND rel_path = ANY($2)",
    )
    .bind(folder)
    .bind(rels)
    .fetch_all(pool)
    .await
    .context("read known library files")?;
    Ok(rows
        .into_iter()
        .map(|(rel, size, mtime, item_id)| (rel, Known { size, mtime, item_id }))
        .collect())
}

async fn remember(pool: &PgPool, folder: Uuid, rel: &str, size: u64, mtime: i64, kind: &str, item: Option<Uuid>) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO library_files (folder_id, rel_path, size_bytes, mtime_secs, item_kind, item_id, missing, last_seen_at)
         VALUES ($1, $2, $3, $4, $5, $6, false, now())
         ON CONFLICT (folder_id, rel_path) DO UPDATE
           SET size_bytes = EXCLUDED.size_bytes, mtime_secs = EXCLUDED.mtime_secs,
               item_kind = COALESCE(EXCLUDED.item_kind, library_files.item_kind),
               item_id = COALESCE(EXCLUDED.item_id, library_files.item_id),
               missing = false, last_seen_at = now()",
    )
    .bind(folder)
    .bind(rel)
    .bind(size as i64)
    .bind(mtime)
    .bind(kind)
    .bind(item)
    .execute(pool)
    .await
    .context("remember library file")?;
    Ok(())
}

/// A file the scanner has not seen before may be a known file that was moved
/// or renamed: same size, same modification time (a move keeps both), and
/// nothing left at the old path. Then its item follows it — progress, stars
/// and playlists stay — instead of a duplicate appearing.
async fn adopt_moved(pool: &PgPool, folder: &FolderRow, root: &Path, rel: &str, size: u64, mtime: i64) -> anyhow::Result<Option<Uuid>> {
    let candidates: Vec<(String, String, Uuid)> = sqlx::query_as(
        "SELECT rel_path, item_kind, item_id FROM library_files
         WHERE folder_id = $1 AND size_bytes = $2 AND mtime_secs = $3 AND rel_path <> $4 AND item_id IS NOT NULL
         LIMIT 5",
    )
    .bind(folder.id)
    .bind(size as i64)
    .bind(mtime)
    .bind(rel)
    .fetch_all(pool)
    .await?;
    tracing::debug!(file = %rel, candidates = candidates.len(), "library scan: looking for a moved file");
    for (old_rel, kind, item) in candidates {
        let old = root.join(&old_rel);
        let exists = tokio::fs::try_exists(&old).await;
        tracing::debug!(candidate = %old_rel, ?exists, "library scan: move candidate");
        if exists.unwrap_or(true) {
            continue; // still there: a different file that happens to match
        }
        let object: Option<Uuid> = match kind.as_str() {
            "track" => sqlx::query_scalar("SELECT audio_object_id FROM music_tracks_all WHERE id = $1").bind(item).fetch_optional(pool).await?,
            _ => sqlx::query_scalar("SELECT audio_object_id FROM audiobook_files WHERE id = $1").bind(item).fetch_optional(pool).await?,
        };
        let mut tx = pool.begin().await?;
        if let Some(object) = object {
            sqlx::query("UPDATE media_objects SET object_key = $2 WHERE id = $1")
                .bind(object)
                .bind(crate::storage::folder_key(folder.id, rel))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM library_files WHERE folder_id = $1 AND rel_path = $2")
            .bind(folder.id)
            .bind(&old_rel)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO library_files (folder_id, rel_path, size_bytes, mtime_secs, item_kind, item_id, missing, last_seen_at)
             VALUES ($1, $2, $3, $4, $5, $6, false, now())
             ON CONFLICT (folder_id, rel_path) DO UPDATE
               SET size_bytes = EXCLUDED.size_bytes, mtime_secs = EXCLUDED.mtime_secs, item_kind = EXCLUDED.item_kind,
                   item_id = EXCLUDED.item_id, missing = false, last_seen_at = now()",
        )
        .bind(folder.id)
        .bind(rel)
        .bind(size as i64)
        .bind(mtime)
        .bind(&kind)
        .bind(item)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        tracing::info!(from = %old_rel, to = %rel, "library scan: file moved, item kept");
        return Ok(Some(item));
    }
    Ok(None)
}

/// The files one scan found, in a temporary table on a connection held for the
/// scan, filled a folder at a time. The end of the scan marks missing what is
/// not in it, so an unchanged file's row is never written: stamping every row
/// on every scan was millions of updates a day on a NAS whose library had not
/// changed. A temporary table writes no WAL and keeps memory flat however large
/// the library is.
struct SeenFiles(sqlx::pool::PoolConnection<sqlx::Postgres>);

impl SeenFiles {
    async fn start(pool: &PgPool) -> anyhow::Result<Self> {
        let mut conn = pool.acquire().await?;
        sqlx::query("CREATE TEMP TABLE IF NOT EXISTS library_scan_seen (rel_path TEXT PRIMARY KEY)")
            .execute(&mut *conn)
            .await?;
        // Left over on this connection by a scan that failed half-way.
        sqlx::query("TRUNCATE library_scan_seen").execute(&mut *conn).await?;
        Ok(Self(conn))
    }

    async fn add(&mut self, rels: &[String]) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO library_scan_seen SELECT unnest($1::text[]) ON CONFLICT DO NOTHING")
            .bind(rels)
            .execute(&mut *self.0)
            .await?;
        Ok(())
    }

    /// Marks missing the folder's files this scan did not find; returns how many.
    async fn mark_missing(mut self, folder_id: Uuid) -> anyhow::Result<i64> {
        let missing: i64 = sqlx::query_scalar(
            "WITH m AS (
                 UPDATE library_files lf SET missing = true
                 WHERE lf.folder_id = $1 AND NOT lf.missing
                   AND NOT EXISTS (SELECT 1 FROM library_scan_seen s WHERE s.rel_path = lf.rel_path)
                 RETURNING 1)
             SELECT count(*) FROM m",
        )
        .bind(folder_id)
        .fetch_one(&mut *self.0)
        .await?;
        sqlx::query("DROP TABLE library_scan_seen").execute(&mut *self.0).await?;
        Ok(missing)
    }
}

/// Walk one folder. Returns `(files looked at, items added)`.
pub async fn scan_folder(state: &AppState, folder: &FolderRow) -> anyhow::Result<(u64, u64)> {
    let pool = state.db();
    let root = PathBuf::from(&folder.path);
    anyhow::ensure!(root.is_dir(), "{} is not a folder the server can read", folder.path);
    sqlx::query("UPDATE library_folders SET scan_started_at = now(), scan_error = NULL WHERE id = $1")
        .bind(folder.id)
        .execute(pool)
        .await?;
    let mut found = SeenFiles::start(pool).await?;

    let ctx = owner_context(folder);
    let family_id = (folder.visibility == "family").then_some(folder.family_id);
    let (mut seen, mut added) = (0u64, 0u64);
    let mut stack = vec![String::new()];

    while let Some(rel_dir) = stack.pop() {
        let dir = root.join(&rel_dir);
        let (subdirs, files) = match tokio::task::spawn_blocking(move || list_dir(&dir)).await? {
            Ok(listing) => listing,
            Err(e) => {
                tracing::warn!(dir = %rel_dir, error = %e, "library scan: cannot read folder");
                continue;
            }
        };
        for sub in subdirs {
            stack.push(join_rel(&rel_dir, &sub));
        }
        let cover = files
            .iter()
            .find(|(n, _, _)| COVER_NAMES.contains(&n.to_lowercase().as_str()))
            .map(|(n, size, _)| (join_rel(&rel_dir, n), image_content_type(n), *size));
        let audio: Vec<(String, String, u64, i64)> = files
            .into_iter()
            .filter(|(n, _, _)| is_audio(n))
            .map(|(n, size, mtime)| (join_rel(&rel_dir, &n), n, size, mtime))
            .collect();
        if audio.is_empty() {
            continue;
        }
        seen += audio.len() as u64;
        SCANNED.fetch_add(audio.len() as u64, Ordering::Relaxed);

        let rels: Vec<String> = audio.iter().map(|a| a.0.clone()).collect();
        found.add(&rels).await?;
        let known = known_files(pool, folder.id, &rels).await?;
        let (unchanged, fresh): (Vec<_>, Vec<_>) = audio.into_iter().partition(|(rel, _, size, mtime)| {
            known.get(rel).is_some_and(|k| k.size == *size as i64 && k.mtime == *mtime)
        });

        if !unchanged.is_empty() {
            let rels: Vec<String> = unchanged.iter().map(|a| a.0.clone()).collect();
            // Only the files that are back after being missing.
            sqlx::query(
                "UPDATE library_files SET missing = false
                 WHERE folder_id = $1 AND rel_path = ANY($2) AND missing",
            )
            .bind(folder.id)
            .bind(&rels)
            .execute(pool)
            .await?;
        }
        if fresh.is_empty() {
            continue;
        }

        match folder.kind.as_str() {
            "music" => {
                let cover_key = cover.as_ref().map(|(rel, ct, size)| (crate::storage::folder_key(folder.id, rel), *ct, *size as i64));
                for (rel, name, size, mtime) in fresh {
                    // A changed file keeps its track, with its tags read again.
                    if let Some(item) = known.get(&rel).and_then(|k| k.item_id) {
                        // Back after being missing, and changed meanwhile: visible again first,
                        // or the refresh below would not find it.
                        sqlx::query("UPDATE music_tracks_all SET missing_at = NULL WHERE id = $1 AND missing_at IS NOT NULL")
                            .bind(item)
                            .execute(pool)
                            .await?;
                        let path = root.join(&rel);
                        let p2 = path.clone();
                        let duration = tokio::task::spawn_blocking(move || duration_secs(&p2)).await.ok().flatten();
                        if let Err(e) = crate::music::refresh_folder_track(state, folder.owner_id, item, &path, size as i64, duration).await {
                            tracing::warn!(file = %rel, error = %format!("{e:#}"), "library scan: tags not refreshed");
                        }
                        // A changed file may carry other chapter marks: read them again.
                        sqlx::query("UPDATE music_tracks_all SET chapters_read_at = NULL WHERE id = $1")
                            .bind(item)
                            .execute(pool)
                            .await?;
                        remember(pool, folder.id, &rel, size, mtime, "track", Some(item)).await?;
                        continue;
                    }
                    if !known.contains_key(&rel) && adopt_moved(pool, folder, &root, &rel, size, mtime).await?.is_some() {
                        continue;
                    }
                    let path = root.join(&rel);
                    let key = crate::storage::folder_key(folder.id, &rel);
                    let p2 = path.clone();
                    let duration = tokio::task::spawn_blocking(move || duration_secs(&p2)).await.ok().flatten();
                    let created = crate::music::create_folder_track(
                        state,
                        &ctx,
                        family_id,
                        &path,
                        &key,
                        audio_content_type(&name),
                        size as i64,
                        duration,
                        cover_key.as_ref().map(|(k, ct, s)| (k.as_str(), *ct, *s)),
                    )
                    .await;
                    match created {
                        Ok(id) => {
                            remember(pool, folder.id, &rel, size, mtime, "track", Some(id)).await?;
                            added += 1;
                        }
                        Err(e) => tracing::warn!(file = %rel, error = %format!("{e:#}"), "library scan: track not added"),
                    }
                }
            }
            _ => {
                let book_added = scan_book_dir(state, folder, &ctx, family_id, &rel_dir, &known, fresh, cover).await?;
                added += book_added;
            }
        }
    }

    if folder.kind == "audiobooks" {
        read_pending_chapters(pool, folder, &root).await?;
    }
    if folder.kind == "music" {
        read_pending_track_chapters(pool, folder, &root).await?;
    }
    read_pending_audio_props(pool, folder, &root).await?;

    let missing = found.mark_missing(folder.id).await?;
    sync_missing_items(pool, folder.id).await?;
    sqlx::query(
        "UPDATE library_folders
         SET scan_finished_at = now(), files_seen = $2, files_added = $3, scan_error = NULL
         WHERE id = $1",
    )
    .bind(folder.id)
    .bind(seen as i32)
    .bind(added as i32)
    .execute(pool)
    .await?;
    tracing::info!(folder = %folder.path, seen, added, missing, "library scan finished");
    Ok((seen, added))
}

/// Hides the items whose files are gone and shows the ones whose files are back
/// (`missing_at`, migration 0093). Only rows whose state changed are written.
async fn sync_missing_items(pool: &sqlx::PgPool, folder_id: Uuid) -> anyhow::Result<()> {
    sqlx::query(
        "UPDATE music_tracks_all t
         SET missing_at = CASE WHEN lf.missing THEN now() END
         FROM library_files lf
         WHERE lf.folder_id = $1 AND lf.item_kind = 'track' AND lf.item_id = t.id
           AND lf.missing IS DISTINCT FROM (t.missing_at IS NOT NULL)",
    )
    .bind(folder_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "WITH books AS (
             SELECT f.book_id, bool_and(lf.missing) AS gone
             FROM library_files lf JOIN audiobook_files f ON f.id = lf.item_id
             WHERE lf.folder_id = $1 AND lf.item_kind = 'book_file'
             GROUP BY f.book_id)
         UPDATE audiobook_books_all b
         SET missing_at = CASE WHEN books.gone THEN now() END
         FROM books
         WHERE books.book_id = b.id AND books.gone IS DISTINCT FROM (b.missing_at IS NOT NULL)",
    )
    .bind(folder_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// A folder of audio files is one book: its name the title, its parent's
/// name the author (`Author/Title/*.mp3`). New files join the book that the
/// folder's other files already belong to.
/// A folder book's chapters, from the marks inside its files, each measured from
/// the start of the whole book. Kept only when the files hold two or more
/// between them; otherwise the files are the chapters, as clients already show.
/// A folder book has no other source of chapters, so what was there is replaced.
async fn read_book_chapters(pool: &PgPool, folder: &FolderRow, root: &Path, book_id: Uuid) -> anyhow::Result<usize> {
    let files: Vec<(Uuid, Option<i32>, String)> = sqlx::query_as(
        "SELECT af.id, af.duration_secs, lf.rel_path
         FROM audiobook_files af
         JOIN library_files lf ON lf.item_id = af.id AND lf.folder_id = $2
         WHERE af.book_id = $1
         ORDER BY af.position",
    )
    .bind(book_id)
    .bind(folder.id)
    .fetch_all(pool)
    .await?;

    let mut chapters: Vec<(Uuid, f64, Option<String>)> = Vec::new();
    let mut offset = 0.0;
    for (file_id, duration, rel) in files {
        let path = root.join(&rel);
        let marks = tokio::task::spawn_blocking(move || crate::chapters::embedded(&path)).await.unwrap_or_default();
        chapters.extend(marks.into_iter().map(|(start, title)| (file_id, offset + start, title)));
        offset += f64::from(duration.unwrap_or(0));
    }

    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM audiobook_chapters WHERE book_id = $1").bind(book_id).execute(&mut *tx).await?;
    let kept = if chapters.len() >= 2 { chapters.len() } else { 0 };
    for (i, (file_id, start, title)) in chapters.iter().take(kept).enumerate() {
        sqlx::query(
            "INSERT INTO audiobook_chapters (book_id, file_id, position, title, start_time_secs)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(book_id)
        .bind(file_id)
        .bind(i as i32 + 1)
        .bind(title.clone().unwrap_or_else(|| format!("Chapter {}", i + 1)))
        .bind(start)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("UPDATE audiobook_books_all SET chapters_read_at = now() WHERE id = $1").bind(book_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(kept)
}

/// The folder's books whose chapters were never read, or whose files changed
/// since: books indexed before chapters were read, and books just added.
async fn read_pending_chapters(pool: &PgPool, folder: &FolderRow, root: &Path) -> anyhow::Result<()> {
    let books: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT af.book_id
         FROM audiobook_files af
         JOIN library_files lf ON lf.item_id = af.id AND lf.folder_id = $1
         JOIN audiobook_books_all b ON b.id = af.book_id
         WHERE b.chapters_read_at IS NULL",
    )
    .bind(folder.id)
    .fetch_all(pool)
    .await?;
    for book in books {
        match read_book_chapters(pool, folder, root, book).await {
            Ok(n) if n > 0 => tracing::debug!(%book, chapters = n, "library scan: chapters from the files"),
            Ok(_) => {}
            Err(e) => tracing::warn!(%book, error = %format!("{e:#}"), "library scan: chapters not read"),
        }
    }
    Ok(())
}

/// Chapter marks of the folder's long tracks never read, or whose file changed
/// since; never those someone edited by hand. Only tracks of 20 minutes or more are probed: a concert or a DJ set
/// carries marks, a song does not, and probing every song of a large library
/// once would cost minutes for nothing.
async fn read_pending_track_chapters(pool: &PgPool, folder: &FolderRow, root: &Path) -> anyhow::Result<()> {
    let tracks: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT t.id, lf.rel_path
         FROM library_files lf
         JOIN music_tracks_all t ON t.id = lf.item_id
         WHERE lf.folder_id = $1 AND lf.item_kind = 'track' AND NOT lf.missing
           AND t.chapters_read_at IS NULL AND t.chapters_edited_at IS NULL AND t.duration_secs >= 1200",
    )
    .bind(folder.id)
    .fetch_all(pool)
    .await?;
    for (track, rel) in tracks {
        let path = root.join(&rel);
        let chapters = tokio::task::spawn_blocking(move || crate::chapters::for_track(crate::chapters::embedded(&path)))
            .await
            .unwrap_or_default();
        let mut tx = pool.begin().await?;
        let replaced = match crate::db::music::replace_track_chapters(&mut tx, track, &chapters).await {
            Ok(()) => tx.commit().await.map_err(anyhow::Error::from),
            Err(e) => Err(e),
        };
        match replaced {
            Ok(()) if !chapters.is_empty() => tracing::debug!(%track, chapters = chapters.len(), "library scan: track chapters from the file"),
            Ok(()) => {}
            Err(e) => tracing::warn!(%track, error = %format!("{e:#}"), "library scan: track chapters not read"),
        }
    }
    Ok(())
}

/// Reads what each file's audio is (`crate::audio_props`) for the files that
/// have not been read yet: those scanned before migration 0122, once, and none
/// after that. Only headers are read, so a large library takes a minute or two.
///
/// This is also where a file's name is checked against its contents. Old rips
/// hold surprises — a WMA named `.mp3`, an MP3 named `.wav` — and a player told
/// the name's type gets bytes it cannot decode. The content type is corrected
/// to what the headers say, and each such file is logged. A file no reader can
/// open at all (a stub, a damaged download) goes to quarantine (migration 0124).
async fn read_pending_audio_props(pool: &PgPool, folder: &FolderRow, root: &Path) -> anyhow::Result<()> {
    let files: Vec<(Uuid, String, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT mo.id, lf.rel_path, mo.content_type, t.id
         FROM library_files lf
         JOIN music_tracks_all t ON lf.item_kind = 'track' AND t.id = lf.item_id
         JOIN media_objects mo ON mo.id = t.audio_object_id
         WHERE lf.folder_id = $1 AND NOT lf.missing AND mo.audio_probed_at IS NULL
         UNION ALL
         SELECT mo.id, lf.rel_path, mo.content_type, NULL::uuid
         FROM library_files lf
         JOIN audiobook_files f ON lf.item_kind = 'book_file' AND f.id = lf.item_id
         JOIN media_objects mo ON mo.id = f.audio_object_id
         WHERE lf.folder_id = $1 AND NOT lf.missing AND mo.audio_probed_at IS NULL",
    )
    .bind(folder.id)
    .fetch_all(pool)
    .await?;
    if files.is_empty() {
        return Ok(());
    }
    let total = files.len();
    let (mut unreadable, mut corrected) = (0usize, 0usize);
    for (object, rel, recorded, track) in files {
        let path = root.join(&rel);
        let props = tokio::task::spawn_blocking(move || crate::audio_props::read(&path)).await.unwrap_or_default();
        if let Err(e) = crate::db::media::set_audio_props(pool, object, &props).await {
            tracing::warn!(%object, error = %format!("{e:#}"), "library scan: audio properties not saved");
        }
        if props.is_empty() {
            unreadable += 1;
            tracing::warn!(folder = %folder.path, file = %rel, "library scan: no reader can open this file; quarantined");
            if let Some(track) = track {
                if let Err(e) = crate::db::quarantine::quarantine(pool, track, "no reader can open this file: not audio, or damaged").await {
                    tracing::warn!(%track, error = %format!("{e:#}"), "library scan: not quarantined");
                }
            }
        } else if let Some(real) = props.corrected_content_type(&recorded) {
            match crate::db::media::set_content_type(pool, object, real).await {
                Ok(()) => {
                    corrected += 1;
                    tracing::warn!(folder = %folder.path, file = %rel, named = %recorded, is = %real, "library scan: the file is not what its name says; recorded as what it is");
                }
                Err(e) => tracing::warn!(%object, error = %format!("{e:#}"), "library scan: content type not corrected"),
            }
        }
    }
    tracing::info!(folder = %folder.path, files = total, unreadable, corrected, "library scan: audio properties read");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn scan_book_dir(
    state: &AppState,
    folder: &FolderRow,
    ctx: &FamilyContext,
    family_id: Option<Uuid>,
    rel_dir: &str,
    known: &std::collections::HashMap<String, Known>,
    fresh: Vec<(String, String, u64, i64)>,
    cover: Option<(String, &'static str, u64)>,
) -> anyhow::Result<u64> {
    let pool = state.db();
    let root = PathBuf::from(&folder.path);

    // Files already known keep their place; only bookkeeping moves.
    let mut new_files = Vec::new();
    let mut changed = Vec::new();
    for f in fresh {
        match known.get(&f.0).and_then(|k| k.item_id) {
            Some(item) => {
                changed.push(item);
                remember(pool, folder.id, &f.0, f.2, f.3, "book_file", Some(item)).await?
            }
            None if known.contains_key(&f.0) => {
                // Known, its item removed by someone: stays hidden.
                remember(pool, folder.id, &f.0, f.2, f.3, "book_file", None).await?
            }
            None => {
                if adopt_moved(pool, folder, &root, &f.0, f.2, f.3).await?.is_none() {
                    new_files.push(f);
                }
            }
        }
    }
    if !changed.is_empty() {
        // A file that changed may carry other chapter marks: read them again.
        sqlx::query(
            "UPDATE audiobook_books_all SET chapters_read_at = NULL
             WHERE id IN (SELECT book_id FROM audiobook_files WHERE id = ANY($1))",
        )
        .bind(&changed)
        .execute(pool)
        .await?;
    }
    if new_files.is_empty() {
        return Ok(0);
    }

    let existing_ids: Vec<Uuid> = known.values().filter_map(|k| k.item_id).collect();
    let existing_book: Option<Uuid> = if existing_ids.is_empty() {
        None
    } else {
        sqlx::query_scalar("SELECT book_id FROM audiobook_files WHERE id = ANY($1) LIMIT 1")
            .bind(&existing_ids)
            .fetch_optional(pool)
            .await?
    };

    let mut durations = Vec::with_capacity(new_files.len());
    let mut titles = Vec::with_capacity(new_files.len());
    for (rel, _, _, _) in &new_files {
        let path = root.join(rel);
        let (duration, title) = tokio::task::spawn_blocking(move || probe(&path)).await.unwrap_or((None, None));
        durations.push(duration);
        titles.push(title);
    }

    let mut tx = pool.begin().await?;
    let (book_id, mut position) = match existing_book {
        Some(id) => {
            let last: Option<i32> = sqlx::query_scalar("SELECT max(position) FROM audiobook_files WHERE book_id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
            (id, last.unwrap_or(0))
        }
        None => {
            let dir = Path::new(rel_dir);
            let title = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| file_title(&new_files[0].1));
            let author = dir
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|a| !a.is_empty());
            let total: Option<i32> = durations.iter().copied().flatten().reduce(|a, b| a + b);
            let book = crate::db::audiobooks::insert_book_full(
                &mut *tx,
                ctx.user_id,
                family_id,
                &title,
                author.as_deref(),
                None,
                None,
                total,
            )
            .await?;
            if let Some((cover_rel, ct, size)) = &cover {
                let key = crate::storage::folder_key(folder.id, cover_rel);
                let media = crate::db::media::upsert_object(&mut *tx, state.storage().bucket(), &key, ct, Some(*size as i64)).await?;
                sqlx::query("UPDATE audiobook_books SET cover_object_id = $2 WHERE id = $1")
                    .bind(book.id)
                    .bind(media)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("UPDATE audiobook_books_all SET source = 'folder' WHERE id = $1")
                .bind(book.id)
                .execute(&mut *tx)
                .await?;
            (book.id, 0)
        }
    };

    let mut file_ids = Vec::with_capacity(new_files.len());
    for (((rel, name, size, _), duration), title) in new_files.iter().zip(&durations).zip(&titles) {
        position += 1;
        let key = crate::storage::folder_key(folder.id, rel);
        let media = crate::db::media::upsert_object(&mut *tx, state.storage().bucket(), &key, audio_content_type(name), Some(*size as i64)).await?;
        let file_id: Uuid = sqlx::query_scalar(
            "INSERT INTO audiobook_files (book_id, position, title, duration_secs, audio_object_id, relative_path)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(book_id)
        .bind(position)
        .bind(title.clone().unwrap_or_else(|| file_title(name)))
        .bind(*duration)
        .bind(media)
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        file_ids.push(file_id);
    }
    if existing_book.is_some() {
        sqlx::query(
            "UPDATE audiobook_books SET total_duration_secs =
                 (SELECT sum(duration_secs) FROM audiobook_files WHERE book_id = $1), updated_at = now()
             WHERE id = $1",
        )
        .bind(book_id)
        .execute(&mut *tx)
        .await?;
    }
    // More files, more chapter marks: the book's chapters are read again after the scan.
    sqlx::query("UPDATE audiobook_books_all SET chapters_read_at = NULL WHERE id = $1")
        .bind(book_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    for ((rel, _, size, mtime), id) in new_files.iter().zip(&file_ids) {
        remember(pool, folder.id, rel, *size, *mtime, "book_file", Some(*id)).await?;
    }
    if let Err(e) = crate::filesync::paths::ensure_book(pool, book_id).await {
        tracing::warn!(book = %book_id, error = %format!("{e:#}"), "library scan: no folder path for book");
    }
    Ok(if existing_book.is_some() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ffmpeg_available() -> bool {
        std::process::Command::new("ffmpeg").arg("-version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// A 30 s tone as an MP3 with a varying bitrate and no Xing header: its first frame says
    /// nothing about its length.
    fn vbr_mp3_without_xing() -> PathBuf {
        let path = std::env::temp_dir().join(format!("own-audio-probe-{}.mp3", uuid::Uuid::new_v4()));
        let status = std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=30", "-af", "volume=enable='lt(t,12)':volume=0", "-c:a", "libmp3lame", "-q:a", "9", "-write_xing", "0"])
            .arg(&path)
            .status()
            .expect("ffmpeg runs");
        assert!(status.success());
        path
    }

    #[test]
    fn a_doubtful_length_is_measured_from_the_audio() {
        if !ffmpeg_available() {
            eprintln!("skipped: no ffmpeg");
            return;
        }
        let path = vbr_mp3_without_xing();
        assert_eq!(duration_by_decoding(&path), Some(30));
        // Headers a third out are checked and replaced; ones within a tenth are kept as they are.
        assert_eq!(checked_duration(&path, 20), 30);
        assert_eq!(checked_duration(&path, 29), 29);
        let probed = probe(&path).0.unwrap();
        assert!((29..=30).contains(&probed), "probe said {probed}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn nas_system_folders_are_skipped() {
        assert!(system_folder("@eaDir"));
        assert!(system_folder("@Recycle"));
        assert!(system_folder("#recycle"));
        assert!(!system_folder("Bob Dylan"));
        assert!(!system_folder("#1 Hits"));
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["10.mp3", "2.mp3", "1.mp3", "Chapter 11", "Chapter 9"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["1.mp3", "2.mp3", "10.mp3", "Chapter 9", "Chapter 11"]);
    }

    #[test]
    fn audio_and_titles() {
        assert!(is_audio("Track.MP3"));
        assert!(is_audio("book.m4b"));
        assert!(!is_audio("cover.jpg"));
        assert!(!is_audio("README"));
        assert_eq!(file_title("03_The_Ride.mp3"), "The Ride");
        assert_eq!(audio_content_type("a.m4b"), "audio/mp4");
    }

    #[test]
    fn configuration() {
        let mut cfg: crate::app::AppConfig = serde_json::from_value(serde_json::json!({
            "server": {}, "database_url": "x", "storage": {}, "auth": {"session_secret": "s"},
        }))
        .unwrap();
        assert!(configured(&cfg).unwrap().is_empty());
        cfg.library = Some(crate::app::LibraryConfig {
            music: Some("/music".into()),
            audiobooks: Some("/audiobooks".into()),
            folders: Some(r#"[{"path": "/more", "kind": "music", "visibility": "private"}]"#.into()),
            ..Default::default()
        });
        let got = configured(&cfg).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[2], ("/more".to_string(), "music".to_string(), "private".to_string()));
        cfg.library.as_mut().unwrap().folders = Some(r#"[{"path": "/x", "kind": "video"}]"#.into());
        assert!(configured(&cfg).is_err());
    }

    /// Scans against a throwaway database made on the PostgreSQL server that
    /// `OWN_AUDIO_TEST_DATABASE_URL` points at (a role allowed `CREATE DATABASE`).
    /// Without it the tests are skipped, as the ffmpeg ones are without ffmpeg.
    struct ScanDb {
        admin: PgPool,
        name: String,
        url: String,
        folder: FolderRow,
        root: tempfile::TempDir,
        media: tempfile::TempDir,
    }

    impl ScanDb {
        async fn create() -> Option<Self> {
            let Ok(admin_url) = std::env::var("OWN_AUDIO_TEST_DATABASE_URL") else {
                eprintln!("skipped: OWN_AUDIO_TEST_DATABASE_URL is not set");
                return None;
            };
            let admin = crate::db::connect(&admin_url, 1).await.expect("connect to the test server");
            let name = format!("own_audio_scan_test_{}", Uuid::new_v4().simple());
            sqlx::query(&format!("CREATE DATABASE {name}")).execute(&admin).await.unwrap();
            let mut url = url::Url::parse(&admin_url).unwrap();
            url.set_path(&name);
            let url = url.to_string();

            let pool = crate::db::connect(&url, 2).await.unwrap();
            crate::db::migrate(&pool).await.unwrap();
            let user: Uuid = sqlx::query_scalar("INSERT INTO users (email, display_name) VALUES ('scan@example.com', 'Scan') RETURNING id")
                .fetch_one(&pool)
                .await
                .unwrap();
            let family: Uuid = sqlx::query_scalar("INSERT INTO families (name, created_by) VALUES ('Scan', $1) RETURNING id")
                .bind(user)
                .fetch_one(&pool)
                .await
                .unwrap();
            let root = tempfile::tempdir().unwrap();
            let folder: FolderRow = sqlx::query_as(
                "INSERT INTO library_folders (path, kind, family_id, owner_id)
                 VALUES ($1, 'music', $2, $3)
                 RETURNING id, path, kind, family_id, owner_id, visibility",
            )
            .bind(root.path().to_str().unwrap())
            .bind(family)
            .bind(user)
            .fetch_one(&pool)
            .await
            .unwrap();
            pool.close().await;
            Some(Self { admin, name, url, folder, root, media: tempfile::tempdir().unwrap() })
        }

        /// A file the folder holds and the scanner already knows, unchanged: no
        /// tags to read, so the scan needs neither ffmpeg nor storage.
        async fn known_file(&self, rel: &str) {
            let path = self.root.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, rel.as_bytes()).unwrap();
            let (_, size, mtime) = self.listed(rel);
            let pool = crate::db::connect(&self.url, 1).await.unwrap();
            sqlx::query("INSERT INTO library_files (folder_id, rel_path, size_bytes, mtime_secs) VALUES ($1, $2, $3, $4)")
                .bind(self.folder.id)
                .bind(rel)
                .bind(size as i64)
                .bind(mtime)
                .execute(&pool)
                .await
                .unwrap();
            pool.close().await;
        }

        fn listed(&self, rel: &str) -> (String, u64, i64) {
            let path = self.root.path().join(rel);
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            list_dir(path.parent().unwrap()).unwrap().1.into_iter().find(|f| f.0 == name).unwrap()
        }

        /// One scan, on a pool of its own that is closed afterwards: a session
        /// reports its statistics when it ends, so the counts can be read next.
        async fn scan(&self) {
            let config: crate::app::AppConfig = serde_json::from_value(serde_json::json!({
                "server": {}, "database_url": self.url, "auth": {"session_secret": "s"},
                "storage": {"kind": "local", "path": self.media.path()},
            }))
            .unwrap();
            let pool = crate::db::connect(&self.url, 4).await.unwrap();
            let links = crate::storage::MediaLinks::new("s", None);
            let store = crate::storage::connect(&config.storage, links).await.unwrap();
            let hooks = crate::hooks::noop_factory()(&config);
            let state = AppState::new(config, pool.clone(), store, hooks);
            scan_folder(&state, &self.folder).await.unwrap();
            drop(state);
            pool.close().await;
        }

        /// `(rel_path, xmin, missing)` of every row, and `library_files`'
        /// `n_tup_upd`, read once the scan's sessions have gone.
        async fn rows(&self) -> (Vec<(String, String, bool)>, i64) {
            for _ in 0..200 {
                let others: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname = $1")
                    .bind(&self.name)
                    .fetch_one(&self.admin)
                    .await
                    .unwrap();
                if others == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            let pool = crate::db::connect(&self.url, 1).await.unwrap();
            let rows = sqlx::query_as("SELECT rel_path, xmin::text, missing FROM library_files ORDER BY rel_path")
                .fetch_all(&pool)
                .await
                .unwrap();
            let updates: i64 = sqlx::query_scalar("SELECT n_tup_upd FROM pg_stat_user_tables WHERE relname = 'library_files'")
                .fetch_one(&pool)
                .await
                .unwrap();
            pool.close().await;
            (rows, updates)
        }

        async fn drop_db(self) {
            sqlx::query(&format!("DROP DATABASE {} WITH (FORCE)", self.name)).execute(&self.admin).await.unwrap();
        }
    }

    #[tokio::test]
    async fn an_unchanged_rescan_writes_nothing() {
        let Some(db) = ScanDb::create().await else { return };
        for rel in ["a.mp3", "b.flac", "Artist/Album/01 One.mp3", "Artist/Album/02 Two.mp3"] {
            db.known_file(rel).await;
        }
        db.scan().await;
        let (before, updates_before) = db.rows().await;
        assert_eq!(before.len(), 4);
        assert!(before.iter().all(|r| !r.2), "nothing is missing: {before:?}");

        db.scan().await;
        let (after, updates_after) = db.rows().await;
        assert_eq!(after, before, "an unchanged scan rewrote rows");
        assert_eq!(updates_after, updates_before, "an unchanged scan updated library_files");
        db.drop_db().await;
    }

    #[tokio::test]
    async fn a_deleted_file_goes_missing_and_comes_back() {
        let Some(db) = ScanDb::create().await else { return };
        for rel in ["a.mp3", "Album/01.mp3", "Album/02.mp3"] {
            db.known_file(rel).await;
        }
        db.scan().await;
        let (_, updates) = db.rows().await;

        let gone = db.root.path().join("Album/02.mp3");
        let (_, _, mtime) = db.listed("Album/02.mp3");
        let bytes = std::fs::read(&gone).unwrap();
        std::fs::remove_file(&gone).unwrap();
        db.scan().await;
        let (rows, updates_gone) = db.rows().await;
        let missing: Vec<&str> = rows.iter().filter(|r| r.2).map(|r| r.0.as_str()).collect();
        assert_eq!(missing, ["Album/02.mp3"]);
        // One row written, and the count shows it: the statistics are read after they are flushed.
        assert_eq!(updates_gone, updates + 1);

        // Back as it was: same size, same modification time, so unchanged and not read again.
        std::fs::write(&gone, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&gone).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(mtime as u64)).unwrap();
        drop(file);
        db.scan().await;
        let (rows, updates_back) = db.rows().await;
        assert!(rows.iter().all(|r| !r.2), "still missing: {rows:?}");
        assert_eq!(updates_back, updates_gone + 1);
        db.drop_db().await;
    }
}
