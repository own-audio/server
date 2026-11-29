// SPDX-License-Identifier: AGPL-3.0-or-later
//! Identify runs: many tracks matched against MusicBrainz in the background,
//! the results kept as proposals for the owner to accept, reject or change.
//! Accepting writes the database through the same apply as a single identify,
//! so it is revertible the same way; no file is ever written.
//!
//! A run is worked off by the `music_identify_batch` job a few groups at a
//! time. Each step queues the next behind every other job already waiting, so
//! households take turns instead of one big library holding the source for
//! hours, and a refusal from the source (musicbrainz.org's "busy") pauses the
//! run with a growing delay instead of failing it.

pub mod matching;
pub mod names;

use crate::app::AppConfig;
use crate::db;
use crate::hooks::Hooks;
use crate::metadata::{Identify, Prefer, mirror::AlbumTrackQuery};
use anyhow::Context;
use matching::{Class, FileTrack, Proposal};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

pub const JOB_TYPE: &str = "music_identify_batch";

/// Groups looked up per job step: small enough that other households get a
/// turn soon, large enough that a fast private mirror is not slowed by queueing.
const STEP: i64 = 5;
/// Backoff levels before a run gives up: 5 s doubling to the 5-minute cap is
/// about half an hour of an unreachable source.
const MAX_BACKOFF_LEVEL: i16 = 10;
/// The AcoustID score above which the sound wins over a weak text match.
const SOUND_OVER_TEXT: f32 = 0.8;
/// Candidates per single-track search.
const TRACK_CANDIDATES: usize = 5;

/// Queue the run's first step.
pub async fn start(pool: &PgPool, run_id: Uuid) -> anyhow::Result<()> {
    enqueue_step(pool, run_id, None).await
}

async fn enqueue_step(pool: &PgPool, run_id: Uuid, delay: Option<Duration>) -> anyhow::Result<()> {
    let at = delay.map(|d| chrono::Utc::now() + chrono::Duration::from_std(d).unwrap_or_default());
    db::jobs::enqueue(pool, JOB_TYPE, Some(&json!({ "run_id": run_id })), at).await?;
    Ok(())
}

/// One step of a run.
pub async fn execute(pool: &PgPool, config: &AppConfig, hooks: &dyn Hooks, job: &crate::jobs::models::Job) -> anyhow::Result<()> {
    let run_id: Uuid = job
        .payload
        .as_ref()
        .and_then(|p| p.get("run_id"))
        .and_then(|v| v.as_str())
        .context("missing run_id in payload")?
        .parse()?;
    let Some(run) = db::identify::find_run(pool, run_id).await? else { return Ok(()) };
    if matches!(run.status.as_str(), "ready" | "failed" | "cancelled") {
        return Ok(());
    }

    let Some(source) = Identify::from_config(config) else {
        hooks.identify_run_end(pool, run_id).await?;
        db::identify::set_status(pool, run_id, "failed", Some("no MusicBrainz source is configured")).await?;
        return Ok(());
    };
    let source = source?;
    let acoustid = crate::metadata::acoustid::AcoustId::from_config(&config.acoustid);

    if run.status == "queued" {
        plan_groups(pool, &run).await?;
    }
    db::identify::set_status(pool, run_id, "running", None).await?;
    let prefer = run_prefer(&run, config);

    for group in db::identify::pending_groups(pool, run_id, STEP).await? {
        if let Err(e) = look_up(pool, &source, acoustid.as_ref(), &run, &group, &prefer).await {
            // The source refused or is unreachable: pause, then try the same group again.
            let level = run.backoff_level + 1;
            if level > MAX_BACKOFF_LEVEL {
                hooks.identify_run_end(pool, run_id).await?;
                db::identify::set_status(pool, run_id, "failed", Some(&format!("{e:#}"))).await?;
                return Ok(());
            }
            tracing::warn!(%run_id, level, "identify source refused, waiting: {e:#}");
            db::identify::set_status(pool, run_id, "waiting", Some(&format!("{e:#}"))).await?;
            enqueue_step(pool, run_id, Some(backoff(level))).await?;
            return Ok(());
        }
    }

    if db::identify::pending_groups(pool, run_id, 1).await?.is_empty() {
        hooks.identify_run_end(pool, run_id).await?;
        db::identify::set_status(pool, run_id, "ready", None).await?;
    } else {
        enqueue_step(pool, run_id, None).await?;
    }
    Ok(())
}

/// The edition preferences a run uses: those it was started with, else the server's.
pub fn run_prefer(run: &db::identify::Run, config: &AppConfig) -> Prefer {
    run.prefer.clone().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_else(|| config.identify.prefer())
}

fn backoff(level: i16) -> Duration {
    Duration::from_secs((5u64 << (level.clamp(1, 7) - 1) as u32).min(300))
}

/// Split the scope into groups and store them (see [`cluster`]).
async fn plan_groups(pool: &PgPool, run: &db::identify::Run) -> anyhow::Result<()> {
    let tracks: Vec<_> = db::identify::scope_tracks(pool, run).await?.into_iter().map(with_names).collect();
    let groups = cluster(&tracks);
    let groups: Vec<(&str, String, Vec<Uuid>)> = groups.iter().map(|(k, l, ids)| (*k, l.clone(), ids.clone())).collect();
    db::identify::insert_groups(pool, run.id, &groups, tracks.len() as i32).await
}

/// The songs of `ids` as a run reads them, names filled in (see [`with_names`]).
async fn load(pool: &PgPool, user_id: Uuid, ids: &[Uuid]) -> anyhow::Result<Vec<db::identify::ScopeTrack>> {
    Ok(db::identify::tracks_by_id(pool, user_id, ids).await?.into_iter().map(with_names).collect())
}

/// A song with no title tag (its title is its file name) gets what the file's
/// and folder's names say: the title without its track number, the number,
/// the artist, and from a folder named like a record ("(1986) Slayer - Reign
/// In Blood") the album. Tags always win; this only fills what they lack.
fn with_names(mut t: db::identify::ScopeTrack) -> db::identify::ScopeTrack {
    let Some(path) = t.file_path.clone() else { return t };
    if !names::title_is_file_name(&t.title, &path) {
        return t;
    }
    let mut dirs: Vec<&str> = path.split('/').collect();
    let file = dirs.pop().unwrap_or_default();
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let f = names::parse_file(stem);
    // The album's folder: the song's own, or its parent when that is a disc's ("CD2").
    let mut dir = dirs.pop();
    if dir.is_some_and(|d| folder_norm(&format!("x/{d}")) == "x") {
        dir = dirs.pop();
    }
    // A folder counts as a record's name only when it is written like one: an
    // artist and a title, or a year. "unknown", "mix" or "Music" name nothing.
    let d = dir.map(names::parse_folder).filter(|d| d.album_artist.is_some() || d.year.is_some()).unwrap_or_default();
    let various = |a: &str| is_various(a);
    t.from_names = true;
    if let Some(title) = f.title {
        t.title = title;
    }
    t.track_number = t.track_number.or(f.track_number);
    if t.artist.is_none() {
        t.artist = d.album_artist.clone().filter(|a| !various(a)).or(f.artist);
    }
    if t.album.is_none() {
        t.album = d.album.filter(|a| !names::is_generic_title(a));
    }
    if t.album_artist.is_none() {
        t.album_artist = d.album_artist;
    }
    t
}

/// "Various Artists", "VA", "Various": a compilation's album artist, never one
/// performer's name to be replaced by another's.
pub fn is_various(name: &str) -> bool {
    let n = name.trim().to_lowercase();
    matches!(n.as_str(), "various artists" | "various" | "va" | "v.a." | "v/a" | "různí interpreti" | "rôzni interpreti")
}

/// An album's name as files spell it, made comparable: case, "Disc 2" and
/// "CD1", bracketed notes ("[FLAC]", "(Remastered)") and punctuation aside.
fn album_norm(album: &str) -> String {
    let lower = album.to_lowercase();
    let mut out = String::with_capacity(lower.len());
    let mut depth = 0usize;
    for c in lower.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(if c.is_alphanumeric() { c } else { ' ' }),
            _ => {}
        }
    }
    let words: Vec<&str> = out.split_whitespace().collect();
    let mut kept = Vec::with_capacity(words.len());
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let disc_word = matches!(w, "disc" | "disk" | "cd");
        const SPELT: [&str; 10] = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
        if disc_word && words.get(i + 1).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()) || SPELT.contains(n)) {
            i += 2;
            continue;
        }
        // "cd1", "disc2" written as one word.
        if ["cd", "disc", "disk"].iter().any(|p| w.strip_prefix(p).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))) {
            i += 1;
            continue;
        }
        kept.push(w);
        i += 1;
    }
    kept.join(" ")
}

/// A song's directory, with a disc's own subdirectory ("CD1", "Disc 2") folded
/// into the album's: one album, one cluster.
fn folder_norm(folder: &str) -> String {
    let Some((parent, last)) = folder.rsplit_once('/') else { return folder.to_string() };
    let l = last.to_lowercase().replace([' ', '_', '-', '.'], "");
    let disc = ["cd", "disc", "disk"]
        .iter()
        .any(|p| l.strip_prefix(p).is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())));
    if disc { parent.to_string() } else { folder.to_string() }
}

/// The scope's songs in groups, each looked up once, as MusicBrainz Picard
/// clusters before a lookup:
///
/// - songs of one folder (a disc's subfolder counted in its album's) whose
///   album names match once [`album_norm`]ed are one album, even when they
///   ended up on different album entities: a folder tagged partly with release
///   ids, an album spelt three ways;
/// - a song without an album tag joins its folder's album when that folder
///   holds exactly one;
/// - an uploaded song (no folder) is grouped by its album entity, as before,
///   so two copies of an album are never merged;
/// - a group of one is looked up as that song: an album search on one title
///   finds any record that holds it.
///
/// Albums first, by label; then the songs on their own.
fn cluster(tracks: &[db::identify::ScopeTrack]) -> Vec<(&'static str, String, Vec<Uuid>)> {
    let mut albums: BTreeMap<String, Vec<&db::identify::ScopeTrack>> = BTreeMap::new();
    let mut untagged: BTreeMap<String, Vec<&db::identify::ScopeTrack>> = BTreeMap::new();
    let mut singles: Vec<&db::identify::ScopeTrack> = Vec::new();
    for t in tracks {
        let album = t.album.as_deref().map(album_norm).filter(|a| !a.is_empty());
        match (&t.folder, album, t.album_id) {
            (Some(folder), Some(album), _) => albums.entry(format!("dir:{}\u{1f}{album}", folder_norm(folder))).or_default().push(t),
            (Some(folder), None, _) => untagged.entry(folder_norm(folder)).or_default().push(t),
            (None, Some(_), Some(id)) => albums.entry(format!("id:{id}")).or_default().push(t),
            _ => singles.push(t),
        }
    }
    for (folder, songs) in untagged {
        let prefix = format!("dir:{folder}\u{1f}");
        let mut in_folder = albums.keys().filter(|k| k.starts_with(&prefix));
        match (in_folder.next().cloned(), in_folder.next()) {
            (Some(only), None) => albums.get_mut(&only).expect("listed").extend(songs),
            // A folder of untagged songs alone is most likely one record: looked
            // up song by song, then put on one release together (`one_release`).
            (None, _) if songs.len() >= 2 => {
                albums.entry(prefix.clone()).or_default().extend(songs);
            }
            _ => singles.extend(songs),
        }
    }

    let mut groups: Vec<(&'static str, String, Vec<Uuid>)> = Vec::new();
    for songs in albums.into_values() {
        if songs.len() < 2 {
            singles.extend(songs);
            continue;
        }
        let mut songs = songs;
        songs.sort_by(|a, b| (a.disc_number, a.track_number, &a.title).cmp(&(b.disc_number, b.track_number, &b.title)));
        let album = most_common(songs.iter().map(|t| t.album.as_deref()))
            .or_else(|| songs[0].folder.as_deref().map(|f| f.rsplit('/').next().unwrap_or(f).to_string()))
            .unwrap_or_default();
        let by = most_common(songs.iter().map(|t| t.album_artist.as_deref().or(t.artist.as_deref())));
        let label = match by {
            Some(by) => format!("{album} — {by}"),
            None => album,
        };
        groups.push(("album", label, songs.iter().map(|t| t.id).collect()));
    }
    groups.sort_by_key(|g| g.1.to_lowercase());
    groups.extend(singles.into_iter().map(|t| ("track", t.title.clone(), vec![t.id])));
    groups
}

fn file_track(t: &db::identify::ScopeTrack) -> FileTrack {
    FileTrack {
        id: t.id,
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        track_number: t.track_number,
        disc_number: t.disc_number,
        duration_ms: t.duration_secs.map(|s| s as u64 * 1000),
        from_names: t.from_names,
        isrc: t.isrc.clone(),
        barcode: t.barcode.clone(),
    }
}

/// Look one group up and store what it proposes.
async fn look_up(
    pool: &PgPool,
    source: &Identify<'_>,
    acoustid: Option<&crate::metadata::acoustid::AcoustId>,
    run: &db::identify::Run,
    group: &db::identify::Group,
    prefer: &Prefer,
) -> anyhow::Result<()> {
    let found = load(pool, run.user_id, &group.track_ids).await?;
    // The group's own order; a track deleted since the run started is left out.
    let files: Vec<FileTrack> = group
        .track_ids
        .iter()
        .filter_map(|id| found.iter().find(|t| t.id == *id).map(file_track))
        .collect();

    let mut proposals: Vec<Proposal> = Vec::new();
    let mut candidates = Vec::new();
    let mut chosen = None;
    let mut singles: Vec<usize> = (0..files.len()).collect();

    let artist = most_common(found.iter().map(|t| t.album_artist.as_deref().or(t.artist.as_deref())));
    // A cluster can hold songs whose album is spelt differently, or not at all:
    // the name most of them carry is the one to search for.
    let album = most_common(files.iter().map(|f| f.album.as_deref()));
    if let (true, Some(artist), Some(album)) = (group.kind == "album", artist, album) {
        let queries: Vec<AlbumTrackQuery> =
            files.iter().map(|f| AlbumTrackQuery { title: &f.title, duration_ms: f.duration_ms, artist: f.artist.as_deref() }).collect();
        // The barcode most of the files carry names the release outright.
        let barcode = most_common(files.iter().map(|f| f.barcode.as_deref()));
        candidates = source.identify_album_hinted(&artist, Some(&album), queries, barcode.as_deref(), prefer).await?;
        // An album that holds under half the group is not what the group is —
        // an unofficial compilation's songs each come from another record — so
        // its songs are looked up one by one instead.
        let best = matching::choose(&files, &candidates).filter(|c| candidates[*c].matched as usize * 2 >= files.len());
        if let Some(c) = best {
            let (props, left) = matching::album_proposals(&files, &candidates, c);
            proposals = props;
            singles = left;
            chosen = Some(c as i16);
        }
    }
    // The same recording already identified in another file: no lookup needed,
    // and it works for "Track 01" too. Album matches above stay as they are.
    let candidates_by_track = twins(pool, run.user_id, &singles.iter().map(|&i| files[i].id).collect::<Vec<_>>()).await?;
    // What each single lookup found, kept as the track's other recordings.
    let mut alternatives: std::collections::HashMap<Uuid, serde_json::Value> = std::collections::HashMap::new();
    for i in singles {
        let f = &files[i];
        if let Some(p) = candidates_by_track.get(&f.id).and_then(|t| {
            let scored: Vec<(f32, &db::identify::TwinCandidate)> = t.iter().map(|(s, c)| (*s, c)).collect();
            matching::twin_proposal(f, &scored)
        }) {
            proposals.push(p);
            continue;
        }
        // "Track 01" names nothing: a search finds recordings called "Track 01".
        if names::is_generic_title(&f.title) {
            proposals.push(Proposal { track_id: f.id, class: Class::None, reasons: vec!["generic_title"], proposal: None, keep_album: false });
            continue;
        }
        let found = source
            .identify_hinted(Some(&f.title), f.artist.as_deref(), f.album.as_deref(), f.duration_ms, TRACK_CANDIDATES, f.isrc.as_deref(), prefer)
            .await?;
        proposals.push(matching::track_proposal(f, &found));
        alternatives.insert(f.id, serde_json::to_value(&found)?);
    }

    // Nothing in the tags or names found it: ask AcoustID by the song's sound.
    if let Some(acoustid) = acoustid {
        by_sound(pool, source, acoustid, &files, &mut proposals, prefer).await?;
    }

    // An untagged folder found song by song: one release for all of it.
    // Only a folder nothing names an album for: a tagged album the lookup above
    // did not settle (a compilation, a classical box) keeps its own proposals.
    if group.kind == "album" && chosen.is_none() && files.iter().all(|f| f.album.is_none()) {
        if let Some((c, props)) = one_release(source, &files, &proposals, prefer).await? {
            candidates = c.0;
            chosen = Some(c.1 as i16);
            for p in props {
                if let Some(slot) = proposals.iter_mut().find(|x| x.track_id == p.track_id) {
                    *slot = p;
                }
            }
        }
    }

    // Found from a file's name alone: worth a look, never one click.
    for p in &mut proposals {
        if p.reasons.contains(&"fingerprint_twin") {
            continue; // found by its sound, not its name
        }
        if files.iter().any(|f| f.id == p.track_id && f.from_names) && p.proposal.is_some() {
            p.reasons.push("from_names");
            if p.class == Class::Sure {
                p.class = Class::Review;
            }
        }
    }
    let stored: Vec<db::identify::NewProposal> = proposals
        .iter()
        .map(|p| db::identify::NewProposal {
            track_id: p.track_id,
            class: p.class.as_str(),
            reasons: p.reasons.clone(),
            proposal: p.proposal.as_ref().map(|x| serde_json::to_value(x).unwrap_or_default()),
            keep_album: p.keep_album,
            alternatives: alternatives.remove(&p.track_id).unwrap_or_else(|| serde_json::json!([])),
            evidence: evidence_of(&files, p.track_id),
        })
        .collect();
    db::identify::save_group(pool, group, &serde_json::to_value(&candidates)?, chosen, &stored).await
}

/// One release for a folder whose songs were found one by one (by name, sound or
/// twin): the album most of them share an artist with, asked for by the titles
/// found. Only when it holds at least half the folder; every proposal stays for
/// review and keeps the reason it was found by.
#[allow(clippy::type_complexity)]
async fn one_release(
    source: &Identify<'_>,
    files: &[FileTrack],
    proposals: &[Proposal],
    prefer: &Prefer,
) -> anyhow::Result<Option<((Vec<crate::metadata::AlbumCandidate>, usize), Vec<Proposal>)>> {
    let found: Vec<(&FileTrack, &Proposal, &matching::ProposedTrack)> = files
        .iter()
        .filter_map(|f| {
            let p = proposals.iter().find(|p| p.track_id == f.id)?;
            Some((f, p, p.proposal.as_ref()?))
        })
        .collect();
    if found.len() < 2 || found.len() * 2 < files.len() {
        return Ok(None);
    }
    let Some(artist) = most_common(found.iter().map(|(_, _, x)| x.album_artist.as_deref().or(x.artist.as_deref()))) else {
        return Ok(None);
    };
    let album = most_common(found.iter().map(|(_, _, x)| x.album.as_deref()));
    // The files as the songs found: their titles, the file's own length and number.
    let known: Vec<FileTrack> = found
        .iter()
        .map(|(f, _, x)| FileTrack { title: x.title.clone(), artist: x.artist.clone(), album: None, ..(*f).clone() })
        .collect();
    let queries: Vec<AlbumTrackQuery> = known.iter().map(|f| AlbumTrackQuery { title: &f.title, duration_ms: f.duration_ms, artist: f.artist.as_deref() }).collect();
    let barcode = most_common(files.iter().map(|f| f.barcode.as_deref()));
    let candidates = source.identify_album_hinted(&artist, album.as_deref(), queries, barcode.as_deref(), prefer).await?;
    let Some(best) = matching::choose(&known, &candidates).filter(|c| candidates[*c].matched as usize * 2 >= files.len()) else {
        return Ok(None);
    };
    let (mut props, _) = matching::album_proposals(&known, &candidates, best);
    for p in &mut props {
        let origin = found.iter().find(|(f, _, _)| f.id == p.track_id).map(|(_, o, _)| o.reasons.clone()).unwrap_or_default();
        for r in origin {
            if !p.reasons.contains(&r) {
                p.reasons.push(r);
            }
        }
        // Found by name or sound, then fitted: never one click.
        p.class = Class::Review;
        if let (Some(x), Some((_, _, o))) = (p.proposal.as_mut(), found.iter().find(|(f, _, _)| f.id == p.track_id)) {
            x.artist = o.artist.clone();
            x.mb_artist_id = o.mb_artist_id.clone();
        }
        p.keep_album = false;
    }
    Ok(Some(((candidates, best), props)))
}

/// Proposals of class `none` replaced by what AcoustID recognises in the song's
/// fingerprint. A failing AcoustID leaves them as they were: it is a second
/// chance, not the run's source, and must not pause the run.
async fn by_sound(
    pool: &PgPool,
    source: &Identify<'_>,
    acoustid: &crate::metadata::acoustid::AcoustId,
    files: &[FileTrack],
    proposals: &mut [Proposal],
    prefer: &Prefer,
) -> anyhow::Result<()> {
    // Only songs nothing else says anything about: a generic title ("Track 01"),
    // a title from the file's name, or no artist. A tagged song the text search
    // missed is usually a live take or a "feat." spelling, and the sound then
    // names the studio recording: on canary that rewrote 76 right fields.
    let knows_nothing = |id: Uuid, p: &Proposal| {
        p.reasons.contains(&"generic_title")
            || files.iter().any(|f| f.id == id && (f.from_names || f.artist.as_deref().is_none_or(|a| a.trim().is_empty())))
    };
    // A weak text match for such a song is as good as none ("Aegis" for a file
    // named after Alanis Morissette's song): the sound decides if it is sure.
    let weak = |p: &Proposal| p.class == Class::Review && p.reasons.contains(&"weak");
    let unfound: Vec<(Uuid, bool)> = proposals
        .iter()
        .filter(|p| (p.class == Class::None || weak(p)) && knows_nothing(p.track_id, p))
        .map(|p| (p.track_id, weak(p)))
        .collect();
    if unfound.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = unfound.iter().map(|(id, _)| *id).collect();
    for (track_id, fingerprint, duration) in db::identify::fingerprints(pool, &ids).await? {
        let Some(file) = files.iter().find(|f| f.id == track_id) else { continue };
        let replaces_weak = unfound.iter().any(|(id, w)| *id == track_id && *w);
        let best = match acoustid.lookup(pool, &fingerprint, duration).await {
            // Over a text match, only a sure one: AcoustID's own "same recording".
            Ok(m) => m.into_iter().next().filter(|m| !replaces_weak || m.score >= SOUND_OVER_TEXT),
            Err(e) => {
                tracing::warn!(%track_id, "acoustid lookup failed: {e:#}");
                None
            }
        };
        let Some(best) = best else { continue };
        let Some(recording_id) = matching::pick_recording(file, &best.recordings).map(|r| r.id.as_str()) else { continue };
        // Like AcoustID itself, what follows is a second chance: a source too slow
        // for it leaves the song unfound, and the run goes on.
        let recording = match source.recording_preferring(recording_id, None, prefer).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(%track_id, "recording AcoustID named could not be read: {e:#}");
                continue;
            }
        };
        // music-metadata says the recording's dates itself since 2026-11-28. From an
        // older source a search by what the recording is called gives them; without it
        // the proposal still names the recording and its release.
        let found = if recording.first_release_date.is_some() {
            None
        } else {
            match source
                .identify_hinted(Some(&recording.title), recording.artist.as_deref(), None, file.duration_ms, TRACK_CANDIDATES, None, prefer)
                .await
            {
                Ok(found) => found.into_iter().find(|c| c.mb_recording_id == recording.mb_recording_id),
                Err(e) => {
                    tracing::warn!(%track_id, "no dates for the recording AcoustID named: {e:#}");
                    None
                }
            }
        };
        let p = matching::sound_proposal(file, recording, found.as_ref(), best.score);
        if let Some(slot) = proposals.iter_mut().find(|x| x.track_id == track_id) {
            *slot = p;
        }
    }
    Ok(())
}

/// Each song's identified twins by fingerprint, with how alike they are; only
/// those at least [`fingerprint::SAME_RECORDING`] alike.
async fn twins(
    pool: &PgPool,
    user_id: Uuid,
    track_ids: &[Uuid],
) -> anyhow::Result<std::collections::HashMap<Uuid, Vec<(f32, db::identify::TwinCandidate)>>> {
    use crate::music::fingerprint;
    let mut out: std::collections::HashMap<Uuid, Vec<(f32, db::identify::TwinCandidate)>> = Default::default();
    if track_ids.is_empty() {
        return Ok(out);
    }
    let mut decoded: std::collections::HashMap<String, Option<Vec<u32>>> = Default::default();
    for c in db::identify::twin_candidates(pool, user_id, track_ids).await? {
        for fp in [&c.fingerprint, &c.twin_fingerprint] {
            if !decoded.contains_key(fp) {
                decoded.insert(fp.clone(), fingerprint::decode(fp));
            }
        }
        let (Some(Some(a)), Some(Some(b))) = (decoded.get(&c.fingerprint), decoded.get(&c.twin_fingerprint)) else { continue };
        let s = fingerprint::similarity(a, b);
        if s >= fingerprint::SAME_RECORDING {
            out.entry(c.track_id).or_default().push((s, c));
        }
    }
    Ok(out)
}

fn evidence_of(files: &[FileTrack], track_id: Uuid) -> Option<&'static str> {
    files.iter().find(|f| f.id == track_id).map(matching::evidence)
}

fn most_common<'a>(values: impl Iterator<Item = Option<&'a str>>) -> Option<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for v in values.flatten().filter(|v| !v.trim().is_empty()) {
        *counts.entry(v).or_default() += 1;
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(v, _)| v.to_string())
}

/// Re-map a looked-up album group onto another of its candidates: the owner
/// chose another edition. Decided proposals stay as they are, and so do the
/// owner's own picks.
pub async fn choose_edition(pool: &PgPool, run: &db::identify::Run, group_id: Uuid, index: usize) -> anyhow::Result<bool> {
    let Some(group) = db::identify::find_group(pool, group_id).await? else { return Ok(false) };
    if group.run_id != run.id || group.kind != "album" {
        return Ok(false);
    }
    let candidates: Vec<crate::metadata::AlbumCandidate> = serde_json::from_value(group.candidates.clone())?;
    if index >= candidates.len() {
        return Ok(false);
    }
    let files = group_files(pool, run, &group).await?;
    put_on_edition(pool, &group, &files, &candidates, index).await?;
    Ok(true)
}

/// Search an album group's editions again with the owner's words — the tags'
/// album or artist is what is wrong — and put the group on the best of them.
/// `None` for a group that is not an album of this run; an empty list when
/// nothing was found, and then nothing changes.
pub async fn search_group(
    pool: &PgPool,
    source: &Identify<'_>,
    run: &db::identify::Run,
    group_id: Uuid,
    artist: Option<&str>,
    album: Option<&str>,
    prefer: &Prefer,
) -> anyhow::Result<Option<usize>> {
    let Some(group) = db::identify::find_group(pool, group_id).await? else { return Ok(None) };
    if group.run_id != run.id || group.kind != "album" {
        return Ok(None);
    }
    let found = load(pool, run.user_id, &group.track_ids).await?;
    let files = group_files(pool, run, &group).await?;
    let tagged = most_common(found.iter().map(|t| t.album_artist.as_deref().or(t.artist.as_deref())));
    let Some(artist) = artist.map(str::to_string).or(tagged) else { return Ok(Some(0)) };
    let album = album.map(str::to_string).or_else(|| files.first().and_then(|f| f.album.clone()));
    let queries: Vec<AlbumTrackQuery> =
        files.iter().map(|f| AlbumTrackQuery { title: &f.title, duration_ms: f.duration_ms, artist: f.artist.as_deref() }).collect();
    let barcode = most_common(files.iter().map(|f| f.barcode.as_deref()));
    let candidates = source.identify_album_hinted(&artist, album.as_deref(), queries, barcode.as_deref(), prefer).await?;
    let Some(best) = matching::choose(&files, &candidates) else { return Ok(Some(0)) };
    let mut group = group;
    group.candidates = serde_json::to_value(&candidates)?;
    put_on_edition(pool, &group, &files, &candidates, best).await?;
    Ok(Some(candidates.len()))
}

async fn group_files(pool: &PgPool, run: &db::identify::Run, group: &db::identify::Group) -> anyhow::Result<Vec<FileTrack>> {
    let found = load(pool, run.user_id, &group.track_ids).await?;
    Ok(group
        .track_ids
        .iter()
        .filter_map(|id| found.iter().find(|t| t.id == *id).map(file_track))
        .collect())
}

/// The group's pending proposals on candidate `index`, stored with the group's
/// candidates.
async fn put_on_edition(
    pool: &PgPool,
    group: &db::identify::Group,
    files: &[FileTrack],
    candidates: &[crate::metadata::AlbumCandidate],
    index: usize,
) -> anyhow::Result<()> {
    let (props, left) = matching::album_proposals(files, candidates, index);
    let mut stored: Vec<db::identify::NewProposal> = props
        .iter()
        .map(|p| db::identify::NewProposal {
            track_id: p.track_id,
            class: p.class.as_str(),
            reasons: p.reasons.clone(),
            proposal: p.proposal.as_ref().map(|x| serde_json::to_value(x).unwrap_or_default()),
            keep_album: p.keep_album,
            alternatives: serde_json::json!([]),
            evidence: evidence_of(files, p.track_id),
        })
        .collect();
    // Files this edition does not hold: nothing proposed on it.
    for i in left {
        stored.push(db::identify::NewProposal {
            track_id: files[i].id,
            class: Class::Review.as_str(),
            reasons: vec!["not_on_release"],
            proposal: None,
            keep_album: false,
            alternatives: serde_json::json!([]),
            evidence: Some(matching::evidence(&files[i])),
        });
    }
    db::identify::save_group(pool, group, &group.candidates, Some(index as i16), &stored).await
}

/// How an accept writes the song's own fields. MusicBrainz ids are written either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WriteMode {
    /// Every field the proposal has replaces the song's (the behaviour before revision 22).
    #[default]
    Replace,
    /// Only fields the song lacks are written: an empty one, or a title that is
    /// only the file's name. What the owner's tags say stays.
    FillEmpty,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AcceptOutcome {
    Accepted,
    /// Nothing to apply (a "none" proposal, or one without a match).
    NothingProposed,
    AlreadyDecided,
}

/// Apply one proposal: the same database write a single identify does, carrying
/// the run so the run can be reverted as one. The file's genre and, for
/// `keep_album`, its album, album artist and track number stay.
pub async fn accept(pool: &PgPool, user_id: Uuid, proposal_id: Uuid, mode: WriteMode) -> anyhow::Result<AcceptOutcome> {
    let Some(p) = db::identify::find_proposal(pool, proposal_id).await? else {
        return Ok(AcceptOutcome::NothingProposed);
    };
    if p.decision != "pending" {
        return Ok(AcceptOutcome::AlreadyDecided);
    }
    let Some(proposed) = p
        .proposal
        .as_ref()
        .and_then(|v| serde_json::from_value::<matching::ProposedTrack>(v.clone()).ok())
    else {
        return Ok(AcceptOutcome::NothingProposed);
    };
    let Some(track) = db::music::find_track_owned(pool, p.track_id, user_id).await? else {
        return Ok(AcceptOutcome::NothingProposed);
    };
    let keep = p.keep_album;
    let fill = mode == WriteMode::FillEmpty;
    let has = |v: &Option<String>| v.as_deref().is_some_and(|v| !v.trim().is_empty());
    let title_is_name = match db::identify::track_file_path(pool, track.id).await? {
        Some(path) => names::title_is_file_name(&track.title, &path),
        None => false,
    };
    let title = if fill && !track.title.trim().is_empty() && !title_is_name { &track.title } else { &proposed.title };
    let artist = if fill && has(&track.artist) { track.artist.as_deref() } else { proposed.artist.as_deref().or(track.artist.as_deref()) };
    let edition = match (track.album.as_deref(), proposed.album.as_deref()) {
        (Some(mine), Some(theirs)) => matching::names_an_edition(mine, theirs),
        _ => false,
    };
    let album = if keep || edition || (fill && has(&track.album)) { track.album.as_deref() } else { proposed.album.as_deref().or(track.album.as_deref()) };
    // An edition keeps its numbering too: track 4 of a deluxe edition's bonus disc is
    // not track 13 of the release MusicBrainz names.
    let track_number =
        if keep || edition || (fill && track.track_number.is_some()) { track.track_number } else { proposed.track_number.or(track.track_number) };
    // A compilation's "Various Artists" is never replaced by one performer's name.
    let keep_album_artist = keep || (fill && has(&track.album_artist)) || track.album_artist.as_deref().is_some_and(is_various);
    db::music::apply_musicbrainz_metadata(
        pool,
        track.id,
        user_id,
        title,
        artist,
        album,
        track.genre.as_deref(),
        track_number,
        &proposed.mb_recording_id,
        if keep { None } else { proposed.mb_release_id.as_deref() },
        proposed.mb_artist_id.as_deref(),
        if keep_album_artist { None } else { proposed.album_artist.as_deref() },
        if keep { None } else { proposed.mb_release_group_id.as_deref() },
        Some(p.run_id),
        None,
    )
    .await?;
    let set_disc = !keep && !edition && proposed.disc_number.is_some() && !(fill && track.disc_number.is_some());
    let set_dates = !keep && (proposed.release_date.is_some() || proposed.first_release_date.is_some());
    // The composer is the recording's, whatever album the song stays on.
    let composer = proposed.composer.as_deref().filter(|c| !c.trim().is_empty());
    let work = proposed.work.as_deref().zip(proposed.mb_work_id.as_deref()).filter(|(t, id)| !t.trim().is_empty() && !id.trim().is_empty());
    if set_disc || set_dates || composer.is_some() || work.is_some() {
        // In the run's batch, so the history has it and a revert's undo of it is no change.
        let mut tx = pool.begin().await?;
        db::edits::mark(&mut tx, &db::edits::Edit::in_batch(user_id, "run", p.run_id)).await?;
        if set_disc {
            db::music::set_disc(&mut *tx, track.id, proposed.disc_number, None).await?;
        }
        if set_dates {
            db::identify::set_release_dates(
                &mut tx,
                track.id,
                proposed.release_date.as_deref(),
                proposed.first_release_date.as_deref(),
                fill,
            )
            .await?;
        }
        if let Some(names) = composer {
            db::identify::add_composers(&mut tx, user_id, track.id, names, proposed.mb_composer_id.as_deref(), p.run_id).await?;
        }
        // The recording's, whatever album the song stays on; MusicBrainz's fact,
        // so a revert leaves it on the recording.
        if let Some((title, id)) = work {
            db::identify::set_work(&mut tx, user_id, track.id, title, id).await?;
        }
        tx.commit().await?;
    }
    db::identify::set_decision(pool, proposal_id, "accepted").await?;
    Ok(AcceptOutcome::Accepted)
}

/// Undo every accept of a run that still stands; the proposals become pending
/// again. Returns how many tracks went back.
pub async fn revert_run(pool: &PgPool, run: &db::identify::Run) -> anyhow::Result<usize> {
    let mut n = 0;
    // One batch: the history shows the run's undo as one change.
    let edit = db::edits::Edit::new(run.user_id, "revert");
    for track_id in db::identify::identified_by_run(pool, run.id).await? {
        if db::music::revert_identity(pool, track_id, run.user_id, &edit).await? == db::music::RevertOutcome::Reverted {
            n += 1;
        }
    }
    sqlx::query(
        "UPDATE identify_proposals SET decision = 'pending', decided_at = NULL
          WHERE run_id = $1 AND decision = 'accepted'",
    )
    .bind(run.id)
    .execute(pool)
    .await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(title: &str, album: Option<&str>, folder: Option<&str>, album_id: Option<u128>) -> db::identify::ScopeTrack {
        db::identify::ScopeTrack {
            id: Uuid::new_v4(),
            title: title.into(),
            artist: Some("Artist".into()),
            album: album.map(Into::into),
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_secs: Some(200),
            album_id: album_id.map(Uuid::from_u128),
            folder: folder.map(Into::into),
            file_path: None,
            from_names: false,
            isrc: None,
            barcode: None,
        }
    }

    #[test]
    fn album_names_compare_without_discs_notes_and_case() {
        assert_eq!(album_norm("Alchemy - Disc One"), "alchemy");
        assert_eq!(album_norm("Alchemy: Dire Straits Live (Disc Two)"), "alchemy dire straits live");
        assert_eq!(album_norm("Alchemy (Disc 2) [FLAC]"), "alchemy");
        assert_eq!(album_norm("ALCHEMY  CD1"), "alchemy");
        assert_eq!(album_norm("Back to Black (Deluxe Edition)"), "back to black");
        assert_eq!(folder_norm("f/Dire Straits/Alchemy/CD 2"), "f/Dire Straits/Alchemy");
        assert_eq!(folder_norm("f/Dire Straits/Alchemy/Disc_1"), "f/Dire Straits/Alchemy");
        assert_eq!(folder_norm("f/Dire Straits/Alchemy"), "f/Dire Straits/Alchemy");
    }

    #[test]
    fn a_folder_split_across_album_entities_is_one_cluster() {
        // Two songs tagged with a release id, one without: three album entities' worth of one album.
        let songs = [
            song("Alles aus Liebe", Some("Alles aus Liebe"), Some("f/Singles/1993"), Some(1)),
            song("Auf dem Weg", Some("Alles aus Liebe"), Some("f/Singles/1993"), Some(1)),
            song("5 Minuten", Some("alles aus liebe"), Some("f/Singles/1993"), Some(2)),
        ];
        let groups = cluster(&songs);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "album");
        assert_eq!(groups[0].2.len(), 3);
    }

    #[test]
    fn discs_in_their_own_folders_are_one_album_and_untagged_songs_join_it() {
        let songs = [
            song("One", Some("Alchemy (Disc 1)"), Some("f/Alchemy/CD1"), Some(1)),
            song("Two", Some("Alchemy (Disc 2)"), Some("f/Alchemy/CD2"), Some(2)),
            song("Bonus", None, Some("f/Alchemy"), None),
        ];
        let groups = cluster(&songs);
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].2.len(), 3);
    }

    #[test]
    fn uploads_stay_by_album_entity_and_lone_songs_are_looked_up_alone() {
        let songs = [
            song("A", Some("Same Name"), None, Some(1)),
            song("B", Some("Same Name"), None, Some(1)),
            song("C", Some("Same Name"), None, Some(2)),
            song("Lonely", Some("Other"), Some("f/x"), Some(3)),
            song("No album", None, None, None),
        ];
        let groups = cluster(&songs);
        let kinds: Vec<(&str, usize)> = groups.iter().map(|g| (g.0, g.2.len())).collect();
        // Two copies of "Same Name" (two entities) never merge; one of them is a single song.
        assert_eq!(kinds.iter().filter(|(k, n)| *k == "album" && *n == 2).count(), 1);
        assert_eq!(kinds.iter().filter(|(k, _)| *k == "track").count(), 3, "{kinds:?}");
    }

    #[test]
    fn a_folder_of_untagged_songs_is_one_group_named_after_it() {
        let songs = [
            song("Track 01", None, Some("f/Rips/Unknown album"), None),
            song("Track 02", None, Some("f/Rips/Unknown album"), None),
            song("Track 03", None, Some("f/Rips/Unknown album"), None),
            song("Alone", None, Some("f/Rips/Other"), None),
        ];
        let groups = cluster(&songs);
        let kinds: Vec<(&str, &str, usize)> = groups.iter().map(|g| (g.0, g.1.as_str(), g.2.len())).collect();
        assert!(kinds.contains(&("album", "Unknown album — Artist", 3)), "{kinds:?}");
        assert!(kinds.contains(&("track", "Alone", 1)), "{kinds:?}");
    }

    #[test]
    fn backoff_doubles_to_five_minutes() {
        assert_eq!(backoff(1), Duration::from_secs(5));
        assert_eq!(backoff(2), Duration::from_secs(10));
        assert_eq!(backoff(6), Duration::from_secs(160));
        assert_eq!(backoff(7), Duration::from_secs(300));
        assert_eq!(backoff(10), Duration::from_secs(300));
    }

    #[test]
    fn the_most_common_credit_names_the_album() {
        let v = [Some("Queen"), None, Some("Queen"), Some("Queen & Bowie")];
        assert_eq!(most_common(v.into_iter()).as_deref(), Some("Queen"));
        assert_eq!(most_common([None, Some(" ")].into_iter()), None);
    }
}
