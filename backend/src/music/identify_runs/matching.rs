// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a run proposes for a group of tracks, from what the source offered.
//! No I/O: the job feeds it candidates and writes what it returns.
//!
//! "Sure" is strict on purpose. Accepting every sure proposal is one click, and
//! the mistakes found tagging a real library by hand all had a recognisable
//! shape — a single-disc rip matched to a two-disc release, two files on one
//! track, a compilation song moved to its original album — so each of those is
//! a reason to look first, not a guess to make.

use crate::metadata::public::normalize;
use crate::metadata::acoustid::Recording as AcoustRecording;
use crate::metadata::{AlbumCandidate, MetadataCandidate, RecordingDetail};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A track as the run sees it.
#[derive(Debug, Clone)]
pub struct FileTrack {
    pub id: Uuid,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub duration_ms: Option<u64>,
    /// Title, artist or album came from the file's or folder's name.
    pub from_names: bool,
    /// The ISRC and barcode in its tags, when shaped like one.
    pub isrc: Option<String>,
    pub barcode: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Sure,
    Review,
    None,
}

/// What a file tells about itself, which decides how it is looked up (the
/// evidence classes of `library-identify-plan.md`, Phase 9): `tags`, `name`
/// (the title came from the file's name) or `sound` (the title names nothing:
/// only a fingerprint can tell).
pub fn evidence(file: &FileTrack) -> &'static str {
    if super::names::is_generic_title(&file.title) {
        "sound"
    } else if file.from_names {
        "name"
    } else {
        "tags"
    }
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Sure => "sure",
            Class::Review => "review",
            Class::None => "none",
        }
    }
}

/// Everything an accept writes, so accepting needs no lookup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ProposedTrack {
    pub mb_recording_id: String,
    pub title: String,
    /// The recording's artist when the source said; else the file's stays.
    pub artist: Option<String>,
    pub mb_artist_id: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub mb_release_id: Option<String>,
    pub mb_release_group_id: Option<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub year: Option<i32>,
    pub length_ms: Option<u64>,
    /// 0–100, the source's confidence for a single track; 100 for an album match.
    pub score: u8,
    /// The release's date and its release group's first ("1963-05-27" for a 2014
    /// reissue of Freewheelin'), as MusicBrainz writes partial dates. Accepting
    /// fills the album's and the release group's where nobody set them by hand.
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub first_release_date: Option<String>,
    /// The work and its composers: accepting credits them as composers where the
    /// song has none.
    #[serde(default)]
    pub work: Option<String>,
    #[serde(default)]
    pub mb_work_id: Option<String>,
    #[serde(default)]
    pub composer: Option<String>,
    /// The composers' MusicBrainz ids, "; "-separated in `composer`'s order.
    #[serde(default)]
    pub mb_composer_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub track_id: Uuid,
    pub class: Class,
    pub reasons: Vec<&'static str>,
    pub proposal: Option<ProposedTrack>,
    /// Set only the recording and keep the file's album (see `album_differs`).
    pub keep_album: bool,
}

/// The candidate a group should start on: the release the files' barcode names
/// when it holds at least half of them, then most tracks matched, then a release
/// with exactly as many tracks as the group, then one whose discs and track
/// numbers are the files' own, then the source's order.
pub fn choose(files: &[FileTrack], candidates: &[AlbumCandidate]) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .max_by_key(|(i, c)| {
            (
                c.barcode_match && c.matched as usize * 2 >= files.len(),
                c.matched,
                c.track_count as usize == files.len(),
                layout_mismatches(files, c) == 0,
                std::cmp::Reverse(*i),
            )
        })
        .map(|(i, _)| i)
}

/// Files whose disc and track number differ from where the release puts them.
/// A file with no track number has nothing to contradict.
fn layout_mismatches(files: &[FileTrack], c: &AlbumCandidate) -> usize {
    c.tracks
        .iter()
        .filter(|m| {
            files.get(m.index as usize).is_some_and(|f| {
                f.track_number.is_some_and(|n| (f.disc_number.unwrap_or(1), n) != (m.disc, m.position))
            })
        })
        .count()
}

/// Proposals for an album group on candidate `chosen`, plus the indexes of files
/// the release does not hold, for single-track lookups.
pub fn album_proposals(
    files: &[FileTrack],
    candidates: &[AlbumCandidate],
    chosen: usize,
) -> (Vec<Proposal>, Vec<usize>) {
    let Some(c) = candidates.get(chosen) else {
        return (Vec::new(), (0..files.len()).collect());
    };
    let n = files.len();

    let mut group_reasons: Vec<&'static str> = Vec::new();
    if c.track_count as usize != n {
        // The files are part of the release, or more than it.
        group_reasons.push("incomplete");
    }
    if (c.matched as usize) < n {
        group_reasons.push("partial");
    }
    // Another release group is a rival only when it is as good on both counts:
    // the box sets and collections that hold every song of an album (a 43-track
    // vinyl box, a 163-track collection) are not, when the album has exactly as
    // many tracks as the files.
    let exact = |x: &AlbumCandidate| x.track_count as usize == n;
    // The files' barcode names this release: no other is a rival.
    let rival = !c.barcode_match && candidates.iter().enumerate().any(|(i, o)| {
        i != chosen
            && o.mb_release_group_id != c.mb_release_group_id
            && o.matched >= c.matched
            && (exact(o) || !exact(c))
    });
    if rival {
        group_reasons.push("ambiguous");
    }
    let tagged_album = files.iter().find_map(|f| f.album.as_deref());
    let album_differs = tagged_album.is_some_and(|a| !same_title(a, &c.title));
    if album_differs {
        group_reasons.push("album_differs");
    }

    let mut taken: std::collections::HashMap<(i32, i32), usize> = std::collections::HashMap::new();
    for m in &c.tracks {
        *taken.entry((m.disc, m.position)).or_default() += 1;
    }

    let mut matched = vec![false; n];
    let mut out = Vec::new();
    for m in &c.tracks {
        let Some(f) = files.get(m.index as usize) else { continue };
        matched[m.index as usize] = true;
        let mut reasons = group_reasons.clone();
        if f.track_number.is_some_and(|t| (f.disc_number.unwrap_or(1), t) != (m.disc, m.position)) {
            reasons.push("layout");
        }
        if taken.get(&(m.disc, m.position)).copied().unwrap_or(0) > 1 {
            reasons.push("duplicate");
        }
        out.push(Proposal {
            track_id: f.id,
            class: if reasons.is_empty() { Class::Sure } else { Class::Review },
            reasons,
            proposal: Some(ProposedTrack {
                mb_recording_id: m.mb_recording_id.clone(),
                title: m.title.clone(),
                artist: None,
                mb_artist_id: None,
                album: Some(c.title.clone()),
                album_artist: c.artist.clone(),
                mb_release_id: Some(c.mb_release_id.clone()),
                mb_release_group_id: Some(c.mb_release_group_id.clone()),
                track_number: Some(m.position),
                disc_number: Some(m.disc),
                year: c.year,
                length_ms: m.duration_ms,
                score: 100,
                release_date: c.release_date.clone(),
                first_release_date: c.first_release_date.clone(),
                work: m.work.clone(),
                mb_work_id: m.mb_work_id.clone(),
                composer: m.composer.clone(),
                mb_composer_id: m.mb_composer_id.clone(),
            }),
            keep_album: album_differs,
        });
    }
    let leftovers = (0..n).filter(|i| !matched[*i]).collect();
    (out, leftovers)
}

/// The proposal for one track from a recording search, best candidate first.
pub fn track_proposal(file: &FileTrack, found: &[MetadataCandidate]) -> Proposal {
    let none = || Proposal {
        track_id: file.id,
        class: Class::None,
        reasons: vec!["not_found"],
        proposal: None,
        keep_album: false,
    };
    // The source's fuzzy search also returns other songs that share words with
    // the title ("Norwegian Sparks (live at Rockefeller …)" for "Yellow (Live @
    // Rockefeller …)"); only a title like the file's is a candidate at all.
    let mut found: Vec<(&MetadataCandidate, f32)> = found
        .iter()
        .filter(|c| title_fits(&file.title, &c.title))
        .map(|c| (c, fit(file, c)))
        .collect();
    // The source ranks on title, artist and length alone; the file also has an
    // album and a track number. A recording its ISRC names comes first: an
    // identifier, not a likeness. Stable, so the source's order breaks ties.
    found.sort_by(|a, b| b.0.isrc_match.cmp(&a.0.isrc_match).then(b.1.total_cmp(&a.1)));
    let Some(&(top, top_fit)) = found.first() else { return none() };
    if top.score < 50 {
        return none();
    }
    let mut reasons: Vec<&'static str> = Vec::new();
    if top.score < 90 && !top.isrc_match {
        reasons.push("weak");
    }
    let gap = match (file.duration_ms, top.duration_ms) {
        (Some(a), Some(b)) => Some(a.abs_diff(b)),
        _ => None,
    };
    if gap.is_some_and(|g| g > 5_000) && !top.isrc_match {
        reasons.push("weak");
        reasons.dedup();
    }
    // The source's scores are relative — its best hit is 100 however poor — so
    // the artist is checked here: a search for "X 4" by Metallica (a bad tag
    // for "2 X 4") came back as another band's "X 4" at 100.
    if let (Some(a), Some(b)) = (file.artist.as_deref(), top.artist.as_deref()) {
        if !same_artist(a, b) {
            reasons.push("artist_differs");
        }
    }
    // A song from a compilation matched to its original album: keep the file's
    // album by default (decided 2026-10-11) and let the owner switch.
    let album_differs = match (file.album.as_deref(), top.album.as_deref()) {
        (Some(a), Some(b)) => !same_title(a, b),
        _ => false,
    };
    if album_differs {
        reasons.push("album_differs");
    }
    // Weak, by someone else and on another album: another orchestra's take on the
    // same symphony, another band's song of the same name. Not worth a review.
    if reasons.contains(&"weak") && reasons.contains(&"artist_differs") && album_differs {
        return none();
    }
    // A song is never sure from a search alone when a near-equal rival exists:
    // the same recording title by the same artist on another release.
    if found.get(1).is_some_and(|&(second, fit)| top_fit - fit < FIT_MARGIN
        && second.mb_recording_id != top.mb_recording_id
        && second.isrc_match == top.isrc_match)
    {
        reasons.push("ambiguous");
    }
    Proposal {
        track_id: file.id,
        class: if reasons.is_empty() { Class::Sure } else { Class::Review },
        reasons,
        proposal: Some(ProposedTrack {
            mb_recording_id: top.mb_recording_id.clone(),
            title: top.title.clone(),
            artist: fuller_credit(file.artist.as_deref(), top.artist.clone()),
            mb_artist_id: top.mb_artist_id.clone(),
            album: top.album.clone(),
            album_artist: top.album_artist.clone(),
            mb_release_id: top.mb_release_id.clone(),
            mb_release_group_id: top.mb_release_group_id.clone(),
            track_number: top.track_number,
            disc_number: None,
            year: top.year,
            length_ms: top.duration_ms,
            score: top.score,
            release_date: top.release_date.clone(),
            first_release_date: top.first_release_date.clone(),
            work: top.work.clone(),
            mb_work_id: top.mb_work_id.clone(),
            composer: top.composer.clone(),
            mb_composer_id: top.mb_composer_id.clone(),
        }),
        keep_album: album_differs,
    }
}

/// The proposal for a song whose fingerprint matches an identified one's: the
/// same recording, `sure` without a lookup. On another album than the file's,
/// only the recording is set and the file keeps its album (a compilation's copy).
/// Twins that disagree on the recording make it a review.
pub fn twin_proposal(file: &FileTrack, twins: &[(f32, &crate::db::identify::TwinCandidate)]) -> Option<Proposal> {
    let &(best_score, best) = twins.iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    let mut reasons = vec!["fingerprint_twin"];
    if twins.iter().any(|(s, t)| t.mb_recording_id != best.mb_recording_id && best_score - s < FIT_MARGIN) {
        reasons.push("ambiguous");
    }
    let keep_album = match (file.album.as_deref(), best.album.as_deref()) {
        (Some(mine), Some(theirs)) => !same_title(mine, theirs),
        (Some(_), None) => true,
        _ => false,
    };
    Some(Proposal {
        track_id: file.id,
        class: if reasons.len() == 1 { Class::Sure } else { Class::Review },
        reasons,
        proposal: Some(ProposedTrack {
            mb_recording_id: best.mb_recording_id.clone(),
            title: best.title.clone(),
            artist: fuller_credit(file.artist.as_deref(), best.artist.clone()),
            mb_artist_id: best.mb_artist_id.clone(),
            album: best.album.clone(),
            album_artist: best.album_artist.clone(),
            mb_release_id: best.mb_release_id.clone(),
            mb_release_group_id: best.mb_release_group_id.clone(),
            track_number: best.track_number,
            disc_number: best.disc_number,
            year: None,
            length_ms: None,
            score: (best_score * 100.0).round() as u8,
            release_date: None,
            first_release_date: None,
            work: None,
            mb_work_id: None,
            composer: None,
            mb_composer_id: None,
        }),
        keep_album,
    })
}

/// Which of the recordings AcoustID links to one sound the file is: the one its
/// title fits best, then the one closest in length. AcoustID keeps the songs of a
/// split or a covers album together ("I Hate You" and "Sick Boy" for Slayer's
/// Sick Boy), and its order says nothing about which is meant.
pub fn pick_recording<'a>(file: &FileTrack, recordings: &'a [AcoustRecording]) -> Option<&'a AcoustRecording> {
    order_recordings(file, recordings).into_iter().next()
}

/// AcoustID's recordings for one sound in [`pick_recording`]'s order, best first.
pub fn order_recordings<'a>(file: &FileTrack, recordings: &'a [AcoustRecording]) -> Vec<&'a AcoustRecording> {
    let named = !super::names::is_generic_title(&file.title);
    let title = |r: &AcoustRecording| match (named, r.title.as_deref()) {
        (true, Some(t)) => dice(&title_key(&file.title), &title_key(t)),
        _ => 0.0,
    };
    let off = |r: &AcoustRecording| match (file.duration_ms, r.duration_ms) {
        (Some(a), Some(b)) => a.abs_diff(b),
        _ => u64::MAX,
    };
    // Ties keep AcoustID's order (a stable sort).
    let mut out: Vec<&AcoustRecording> = recordings.iter().collect();
    out.sort_by(|a, b| title(b).total_cmp(&title(a)).then(off(a).cmp(&off(b))));
    out
}

/// The proposal for a song AcoustID recognised by its sound: the recording it
/// named, on the release our source prefers for it. Always reviewed — the sound
/// says which recording, not which of its albums the file is from. On another
/// album than the file's, only the recording is set.
pub fn sound_proposal(file: &FileTrack, recording: RecordingDetail, found: Option<&MetadataCandidate>, score: f32) -> Proposal {
    let mut proposed = chosen(recording, found);
    proposed.artist = fuller_credit(file.artist.as_deref(), proposed.artist);
    proposed.score = (score * 100.0).round().clamp(0.0, 100.0) as u8;
    if let Some(c) = found.filter(|c| c.mb_recording_id == proposed.mb_recording_id && c.mb_release_id == proposed.mb_release_id) {
        proposed.album_artist = proposed.album_artist.or_else(|| c.album_artist.clone());
        proposed.mb_release_group_id = proposed.mb_release_group_id.or_else(|| c.mb_release_group_id.clone());
    }
    let keep_album = match (file.album.as_deref(), proposed.album.as_deref()) {
        (Some(mine), Some(theirs)) => !same_title(mine, theirs),
        _ => false,
    };
    Proposal { track_id: file.id, class: Class::Review, reasons: vec!["acoustid"], proposal: Some(proposed), keep_album }
}

/// The proposal for a recording the owner picked: what MusicBrainz says of it
/// by id, with the year and length a search found for it where it did.
pub fn chosen(recording: RecordingDetail, found: Option<&MetadataCandidate>) -> ProposedTrack {
    let found = found.filter(|c| c.mb_recording_id == recording.mb_recording_id);
    // The release date only when the search found it on the same release.
    let release_date = recording.release_date.clone().or_else(|| {
        found
            .filter(|c| c.mb_release_id.is_some() && c.mb_release_id == recording.mb_release_id)
            .and_then(|c| c.release_date.clone())
    });
    let year = release_date.as_deref().and_then(|d| d.get(..4)?.parse().ok()).or_else(|| found.and_then(|c| c.year));
    ProposedTrack {
        mb_recording_id: recording.mb_recording_id,
        title: recording.title,
        artist: recording.artist,
        mb_artist_id: recording.mb_artist_id,
        album: recording.album,
        album_artist: recording.album_artist,
        mb_release_id: recording.mb_release_id,
        mb_release_group_id: recording.mb_release_group_id,
        track_number: recording.track_number,
        disc_number: None,
        year,
        length_ms: recording.duration_ms.or_else(|| found.and_then(|c| c.duration_ms)),
        score: 100,
        release_date,
        first_release_date: recording.first_release_date.or_else(|| found.and_then(|c| c.first_release_date.clone())),
        work: recording.work.or_else(|| found.and_then(|c| c.work.clone())),
        mb_work_id: recording.mb_work_id.or_else(|| found.and_then(|c| c.mb_work_id.clone())),
        // The ids from where the names came from, so they stay in step.
        mb_composer_id: if recording.composer.is_some() {
            recording.mb_composer_id
        } else {
            found.and_then(|c| c.mb_composer_id.clone())
        },
        composer: recording.composer.or_else(|| found.and_then(|c| c.composer.clone())),
    }
}

/// A MusicBrainz id of `kind` ("recording", "release") from what someone
/// pasted: the bare id, or a musicbrainz.org link to it.
pub fn mbid(input: &str, kind: &str) -> Option<String> {
    let s = input.trim();
    let id = match s.find(&format!("/{kind}/")) {
        Some(at) => s[at + kind.len() + 2..].split(['/', '?', '#']).next()?,
        None if !s.contains('/') => s,
        None => return None,
    };
    Uuid::parse_str(id).ok().map(|u| u.to_string())
}

/// The file's credit where it names the found artist and more ("NFK feat. East End
/// Rockers" for "NFK"): MusicBrainz credits the guest on another recording, or not
/// at all, and writing its shorter credit would drop a name the owner's tag has.
fn fuller_credit(file: Option<&str>, found: Option<String>) -> Option<String> {
    match (file.map(str::trim).filter(|f| !f.is_empty()), found) {
        (Some(f), Some(b)) => {
            let (x, y) = (normalize(f), normalize(&b));
            let longer = x.len() > y.len() && !y.is_empty() && format!(" {x} ").contains(&format!(" {y} "));
            Some(if longer { f.to_string() } else { b })
        }
        (_, found) => found,
    }
}

/// The same artist, or one credit inside the other ("Wings" in "Paul McCartney
/// & Wings").
fn same_artist(a: &str, b: &str) -> bool {
    let (x, y) = (normalize(a), normalize(b));
    !x.is_empty() && !y.is_empty() && (x == y || format!(" {y} ").contains(&format!(" {x} ")) || format!(" {x} ").contains(&format!(" {y} ")))
}

/// Two album titles the same once case, punctuation and a trailing
/// "(Remastered)" or "[Deluxe]" are set aside.
fn same_title(a: &str, b: &str) -> bool {
    let (x, y) = (cut(a), cut(b));
    !x.is_empty() && x == y && version(a) == version(b)
}

/// What a bracketed suffix says about the recordings, as against an edition of
/// the same ones: "Bratříčku, zavírej vrátka! (live)" is another album than
/// "Bratříčku, zavírej vrátka", "The Fall [Deluxe Edition]" is not.
fn version(t: &str) -> Option<&'static str> {
    const MARKERS: &[&str] =
        &["live", "acoustic", "unplugged", "demo", "demos", "remix", "remixes", "remixed", "instrumental", "karaoke"];
    let suffix = normalize(&t[t.find(['(', '['])?..]);
    suffix.split(|c: char| !c.is_alphanumeric()).find_map(|w| MARKERS.iter().find(|m| **m == w).copied())
}

fn cut(t: &str) -> String {
    normalize(t.find(['(', '[']).map_or(t, |i| &t[..i]))
}

/// The file's album names an edition the proposed title leaves out: "The Fall
/// [Deluxe Edition]" for "The Fall", "X&Y (Japanese Tour Special Edition)" for
/// "X&Y". MusicBrainz puts the edition in a disambiguation, not the title, so
/// writing its title would lose what the owner can still see in the file.
pub fn names_an_edition(file_album: &str, proposed: &str) -> bool {
    let suffix = |t: &str| t.find(['(', '[']).map(|i| normalize(&t[i..])).unwrap_or_default();
    same_title(file_album, proposed) && !suffix(file_album).is_empty() && suffix(file_album) != suffix(proposed)
}

/// Picard's `match_min_margin`: a runner-up this close makes the best ambiguous.
const FIT_MARGIN: f32 = 0.02;

/// How well a candidate fits the file, 0–1, weighted as Picard weighs a track
/// (`metadata-inspiration-picard.md`): title 13, length 10 (linear to 30 s off),
/// album 5, artist 4, and the track number 4 when the album is the file's. A
/// field either side lacks is left out, except a length only the file has. Another artist costs ×0.6, as in Picard.
fn fit(file: &FileTrack, c: &MetadataCandidate) -> f32 {
    fit_with(file, c, true)
}

/// [`fit`], the title left out when `by_title` is false: a title like "Track 03"
/// says nothing, and every chapter called "Track 03" would fit it perfectly.
fn fit_with(file: &FileTrack, c: &MetadataCandidate, by_title: bool) -> f32 {
    let (mut sum, mut weight) = if by_title { (13.0 * dice(&title_key(&file.title), &title_key(&c.title)), 13.0) } else { (0.0, 0.0) };
    // A length the candidate lacks counts half, as music-metadata scores it: left
    // out, a live take MusicBrainz has no length for outscored the studio recording
    // seven seconds off ("Mary Jane's Last Dance").
    if let Some(a) = file.duration_ms {
        sum += 10.0 * c.duration_ms.map_or(0.5, |b| (1.0 - a.abs_diff(b) as f32 / 30_000.0).max(0.0));
        weight += 10.0;
    }
    let mut same_album = false;
    if let (Some(a), Some(b)) = (file.album.as_deref(), c.album.as_deref()) {
        same_album = same_title(a, b);
        sum += 5.0 * if same_album { 1.0 } else { dice(&cut(a), &cut(b)) };
        weight += 5.0;
    }
    let mut artist_differs = false;
    if let (Some(a), Some(b)) = (file.artist.as_deref(), c.artist.as_deref()) {
        let s = if same_artist(a, b) { 1.0 } else { dice(&normalize(a), &normalize(b)) };
        artist_differs = s < 0.5;
        sum += 4.0 * s;
        weight += 4.0;
    }
    if let (true, Some(a), Some(b)) = (same_album, file.track_number, c.track_number) {
        sum += if a == b { 4.0 } else { 0.0 };
        weight += 4.0;
    }
    let f = sum / weight;
    if artist_differs { f * 0.6 } else { f }
}

/// A search's candidates in the order a run would rank them for these words:
/// title, length, album, artist as in [`fit`], and a little for the year the
/// owner typed, which only breaks near-ties. Stable, so the source's order
/// stays among equals.
pub fn rank_search(
    title: &str,
    artist: Option<&str>,
    album: Option<&str>,
    duration_ms: Option<u64>,
    year: Option<i32>,
    found: &mut [MetadataCandidate],
) {
    let file = FileTrack {
        id: Uuid::nil(),
        title: title.to_string(),
        artist: artist.map(str::to_string),
        album: album.map(str::to_string),
        track_number: None,
        disc_number: None,
        duration_ms,
        from_names: false,
        isrc: None,
        barcode: None,
    };
    let first_year = |c: &MetadataCandidate| c.first_release_date.as_deref().and_then(|d| d.get(..4)?.parse().ok()).or(c.year);
    let by_title = !super::names::is_generic_title(title);
    for c in found.iter_mut() {
        c.match_percent = Some((fit_with(&file, c, by_title) * 100.0).round().clamp(0.0, 100.0) as u8);
    }
    let score = |c: &MetadataCandidate| fit_with(&file, c, by_title) + if year.is_some() && first_year(c) == year { 0.05 } else { 0.0 };
    found.sort_by(|a, b| score(b).total_cmp(&score(a)));
}

/// A recording looked up by id as a candidate, `percent` its match (AcoustID's
/// score for a match by sound).
pub fn candidate_of(d: RecordingDetail, percent: u8) -> MetadataCandidate {
    MetadataCandidate {
        year: d.release_date.as_deref().and_then(|x| x.get(..4)?.parse().ok()),
        mb_recording_id: d.mb_recording_id,
        title: d.title,
        artist: d.artist,
        mb_artist_id: d.mb_artist_id,
        album: d.album,
        mb_release_id: d.mb_release_id,
        duration_ms: d.duration_ms,
        genre: d.genre,
        track_number: d.track_number,
        cover_art_url: None,
        score: 100,
        isrc_match: false,
        match_percent: Some(percent),
        release_type: d.release_type,
        secondary_types: d.secondary_types,
        album_artist: d.album_artist,
        mb_release_group_id: d.mb_release_group_id,
        release_date: d.release_date,
        first_release_date: d.first_release_date,
        work: d.work,
        mb_work_id: d.mb_work_id,
        composer: d.composer,
        mb_composer_id: d.mb_composer_id,
    }
}

fn title_key(t: &str) -> String {
    let c = cut(t);
    if c.is_empty() { normalize(t) } else { c }
}

/// Shared character pairs (Dice coefficient), spaces ignored: 1 for the same
/// letters, 0 for nothing in common.
fn dice(a: &str, b: &str) -> f32 {
    let pairs = |s: &str| {
        let c: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
        c.windows(2).map(|w| (w[0], w[1])).collect::<Vec<_>>()
    };
    let (x, mut y) = (pairs(a), pairs(b));
    if x.is_empty() || y.is_empty() {
        return if a.trim() == b.trim() && !a.trim().is_empty() { 1.0 } else { 0.0 };
    }
    let total = x.len() + y.len();
    let mut shared = 0;
    for p in &x {
        if let Some(i) = y.iter().position(|q| q == p) {
            y.swap_remove(i);
            shared += 1;
        }
    }
    2.0 * shared as f32 / total as f32
}

/// The same song title, give or take spelling: one inside the other, or most
/// character pairs shared (Dice ≥ 0.5) once a trailing "(live)" is set aside.
/// Lenient on purpose — typos, mojibake and "Talkin'" pass; another song doesn't.
fn title_fits(file: &str, found: &str) -> bool {
    let (a, b) = (title_key(file), title_key(found));
    if a.is_empty() || b.is_empty() {
        return true;
    }
    if format!(" {a} ").contains(&format!(" {b} ")) || format!(" {b} ").contains(&format!(" {a} ")) {
        return true;
    }
    dice(&a, &b) >= 0.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::AlbumTrackMatch;

    fn file(n: i32, title: &str) -> FileTrack {
        FileTrack {
            id: Uuid::from_u128(n as u128),
            title: title.into(),
            artist: Some("Bob Dylan".into()),
            album: Some("Blonde on Blonde".into()),
            track_number: Some(n),
            disc_number: None,
            duration_ms: None,
            from_names: false,
            isrc: None,
            barcode: None,
        }
    }

    fn release(group: &str, discs: &[i32], matched: u32) -> AlbumCandidate {
        // `discs`: tracks per disc, matched in order to files 0..
        let mut tracks = Vec::new();
        let mut index = 0;
        for (d, count) in discs.iter().enumerate() {
            for p in 1..=*count {
                if index < matched {
                    tracks.push(AlbumTrackMatch {
                        index,
                        mb_recording_id: format!("rec-{index}"),
                        title: format!("Song {index}"),
                        disc: d as i32 + 1,
                        position: p,
                        duration_ms: None,
                        work: None,
                        mb_work_id: None,
                        composer: None,
                        mb_composer_id: None,
                    });
                }
                index += 1;
            }
        }
        AlbumCandidate {
            mb_release_id: format!("{group}-{}", discs.len()),
            mb_release_group_id: group.into(),
            title: "Blonde on Blonde".into(),
            artist: Some("Bob Dylan".into()),
            year: Some(1966),
            release_date: None,
            first_release_date: None,
            primary_type: Some("Album".into()),
            secondary_types: vec![],
            status: Some("Official".into()),
            track_count: discs.iter().sum(),
            matched,
            editions: 2,
            cover_art_url: None,
            tracks,
            country: None,
            formats: vec![],
            barcode: None,
            barcode_match: false,
        }
    }

    fn files(n: i32) -> Vec<FileTrack> {
        (1..=n).map(|i| file(i, &format!("Song {i}"))).collect()
    }

    #[test]
    fn a_title_that_names_nothing_counts_for_nothing() {
        let mut found = vec![found(100, "Ascendant Sun", "chapter")];
        found[0].title = "Track 03".into();
        found[0].duration_ms = Some(182_000);
        rank_search("Track 03", Some("Slayer"), None, Some(182_000), None, &mut found);
        // Length and artist only, and the artist is another one.
        assert!(found[0].match_percent.unwrap() < 50, "{:?}", found[0].match_percent);
    }

    #[test]
    fn a_search_ranks_the_album_typed_over_another_as_long() {
        let mut found = vec![found(100, "War With Death", "other"), found(100, "Decade of Aggression Live", "live")];
        found[0].duration_ms = Some(217_000);
        found[1].duration_ms = Some(218_000);
        rank_search("Bluebird", Some("Bonnie Raitt"), Some("Decade of Aggression (Disc 2)"), Some(217_000), None, &mut found);
        assert_eq!(found[0].mb_recording_id, "live");
    }

    #[test]
    fn a_tag_crediting_a_guest_keeps_the_guest() {
        assert_eq!(fuller_credit(Some("NFK feat. East End Rockers"), Some("NFK".into())).as_deref(), Some("NFK feat. East End Rockers"));
        assert_eq!(fuller_credit(Some("Wings"), Some("Paul McCartney & Wings".into())).as_deref(), Some("Paul McCartney & Wings"));
        assert_eq!(fuller_credit(Some("PRODIGY"), Some("The Prodigy".into())).as_deref(), Some("The Prodigy"));
        assert_eq!(fuller_credit(Some("NFKX"), Some("NFK".into())).as_deref(), Some("NFK"));
        assert_eq!(fuller_credit(None, Some("NFK".into())).as_deref(), Some("NFK"));
    }

    #[test]
    fn a_one_disc_rip_prefers_the_one_disc_edition() {
        // Blonde on Blonde: the 2-LP original first, the 1-CD edition second.
        let cands = [release("bob", &[8, 6], 14), release("bob", &[14], 14)];
        let fs = files(14);
        assert_eq!(choose(&fs, &cands), Some(1));
        let (props, left) = album_proposals(&fs, &cands, 1);
        assert!(left.is_empty());
        assert!(props.iter().all(|p| p.class == Class::Sure), "{props:?}");
    }

    #[test]
    fn the_wrong_layout_is_a_reason_to_look() {
        let cands = [release("bob", &[8, 6], 14)];
        let (props, _) = album_proposals(&files(14), &cands, 0);
        let layout = props.iter().filter(|p| p.reasons.contains(&"layout")).count();
        assert_eq!(layout, 6, "disc 2's six tracks are 9–14 on the files");
        assert!(props.iter().filter(|p| p.class == Class::Sure).count() == 8);
    }

    #[test]
    fn part_of_an_album_is_reviewed_and_the_rest_goes_track_by_track() {
        let cands = [release("bob", &[14], 4)];
        let (props, left) = album_proposals(&files(5), &cands, 0);
        assert_eq!(props.len(), 4);
        assert!(props.iter().all(|p| p.reasons.contains(&"incomplete") && p.reasons.contains(&"partial")));
        assert_eq!(left, vec![4]);
    }

    #[test]
    fn another_album_matching_as_well_makes_it_ambiguous() {
        let mut other = release("other", &[3], 3);
        other.title = "Greatest Hits".into();
        let cands = [release("bob", &[3], 3), other];
        let (props, _) = album_proposals(&files(3), &cands, 0);
        assert!(props.iter().all(|p| p.reasons.contains(&"ambiguous")));
    }

    #[test]
    fn a_box_set_holding_the_album_is_no_rival() {
        // What the hosted mirror answers for Master of Puppets: the album, then a
        // 43-track box and a 163-track collection that hold all eight songs too.
        let mut box_set = release("box", &[43], 8);
        box_set.title = "Limited Edition Vinyl Box Set".into();
        let mut collection = release("coll", &[163], 8);
        collection.title = "The Metallica Collection".into();
        let cands = [release("bob", &[8], 8), box_set, collection];
        let (props, _) = album_proposals(&files(8), &cands, 0);
        assert!(props.iter().all(|p| p.class == Class::Sure), "{:?}", props[0].reasons);
    }

    #[test]
    fn two_files_on_one_track_are_duplicates() {
        let mut c = release("bob", &[2], 2);
        c.tracks[1].position = 1; // both files matched to track 1
        let (props, _) = album_proposals(&files(2), &[c], 0);
        assert!(props.iter().all(|p| p.reasons.contains(&"duplicate")));
    }

    fn found(score: u8, album: &str, id: &str) -> MetadataCandidate {
        MetadataCandidate {
            mb_recording_id: id.into(),
            title: "Bluebird".into(),
            artist: Some("Bonnie Raitt".into()),
            mb_artist_id: None,
            album: Some(album.into()),
            mb_release_id: Some("rel".into()),
            duration_ms: Some(209_000),
            genre: None,
            track_number: Some(1),
            year: Some(1971),
            cover_art_url: None,
            score,
            album_artist: None,
            mb_release_group_id: None,
            release_date: None,
            first_release_date: None,
            work: None,
            mb_work_id: None,
            composer: None,
            mb_composer_id: None,
            isrc_match: false,
            match_percent: None,
            release_type: None,
            secondary_types: vec![],
        }
    }

    #[test]
    fn the_recording_the_isrc_names_comes_first_and_is_not_weak() {
        let f = bluebird();
        let mut by_code = found(70, "Some Compilation", "coded");
        by_code.isrc_match = true;
        by_code.duration_ms = Some(240_000);
        let p = track_proposal(&f, &[found(100, "Give It Up", "plain"), by_code]);
        let x = p.proposal.expect("found");
        assert_eq!(x.mb_recording_id, "coded");
        assert!(!p.reasons.contains(&"weak"), "{:?}", p.reasons);
    }

    #[test]
    fn the_release_the_barcode_names_is_chosen_without_a_rival() {
        let files = files(2);
        let a = release("a", &[2], 2);
        let mut b = release("b", &[2], 2);
        b.barcode_match = true;
        let candidates = vec![a, b];
        assert_eq!(choose(&files, &candidates), Some(1));
        let (props, _) = album_proposals(&files, &candidates, 1);
        assert!(props.iter().all(|p| !p.reasons.contains(&"ambiguous")), "{props:?}");
    }

    fn bluebird() -> FileTrack {
        let mut f = file(1, "Bluebird");
        f.artist = Some("Bonnie Raitt".into());
        f
    }

    #[test]
    fn another_artist_is_never_sure() {
        let mut f = file(2, "X 4");
        f.artist = Some("Metallica".into());
        f.album = None;
        let mut other = found(100, "Industry", "a");
        other.artist = Some("Guy Boulanger".into());
        other.title = "X 4".into();
        let p = track_proposal(&f, &[other]);
        assert_eq!(p.class, Class::Review);
        assert!(p.reasons.contains(&"artist_differs"));
        assert!(same_artist("Wings", "Paul McCartney & Wings"));
        assert!(!same_artist("Metallica", "Guy Boulanger"));
    }

    #[test]
    fn a_compilation_song_keeps_its_album_and_is_reviewed() {
        let mut f = bluebird();
        f.album = Some("'70s Soft Rock Essentials".into());
        f.duration_ms = Some(209_100);
        let p = track_proposal(&f, &[found(100, "Bonnie Raitt (Remastered)", "a")]);
        assert_eq!(p.class, Class::Review);
        assert!(p.keep_album && p.reasons == vec!["album_differs"]);
    }

    #[test]
    fn a_clean_single_is_sure_and_nothing_is_none() {
        let mut f = bluebird();
        f.album = Some("Bonnie Raitt".into());
        f.duration_ms = Some(209_100);
        let p = track_proposal(&f, &[found(100, "Bonnie Raitt (Remastered)", "a"), found(80, "Live", "b")]);
        assert_eq!((p.class, p.keep_album), (Class::Sure, false), "{:?}", p.reasons);
        assert_eq!(track_proposal(&f, &[]).class, Class::None);
        assert_eq!(track_proposal(&f, &[found(40, "x", "a")]).class, Class::None);
    }

    #[test]
    fn near_equal_rival_recordings_are_reviewed() {
        let mut f = bluebird();
        f.album = None;
        let p = track_proposal(&f, &[found(100, "A", "a"), found(98, "B", "b")]);
        assert!(p.reasons.contains(&"ambiguous"));
    }

    #[test]
    fn the_files_album_and_number_pick_among_equals() {
        // The source scores both 100; the file says which release it is.
        let mut f = bluebird();
        f.album = Some("Give It Up".into());
        f.track_number = Some(4);
        f.duration_ms = Some(209_000);
        let mut live = found(100, "Road Tested", "live");
        live.duration_ms = Some(260_000);
        let mut studio = found(100, "Give It Up", "studio");
        studio.track_number = Some(4);
        let p = track_proposal(&f, &[live, studio]);
        let chosen = p.proposal.unwrap();
        assert_eq!(chosen.mb_recording_id, "studio");
        assert!(!p.reasons.contains(&"ambiguous"), "{:?}", p.reasons);
    }

    fn twin(recording: &str, album: &str) -> crate::db::identify::TwinCandidate {
        crate::db::identify::TwinCandidate {
            track_id: Uuid::from_u128(1),
            fingerprint: String::new(),
            twin_fingerprint: String::new(),
            title: "Come and Get Your Love".into(),
            artist: Some("Redbone".into()),
            album: Some(album.into()),
            album_artist: Some("Redbone".into()),
            track_number: Some(1),
            disc_number: Some(1),
            mb_recording_id: recording.into(),
            mb_artist_id: None,
            mb_release_id: Some("rel".into()),
            mb_release_group_id: None,
        }
    }

    #[test]
    fn a_fingerprint_twin_gives_the_recording() {
        let mut f = file(8, "Track 08");
        f.album = Some("Guardians of the Galaxy: Awesome Mix Vol. 1".into());
        let on_album = twin("redbone", "Wovoka");
        let p = twin_proposal(&f, &[(0.95, &on_album)]).unwrap();
        assert_eq!((p.class, p.keep_album), (Class::Sure, true), "a compilation's copy keeps its album");
        assert_eq!(p.proposal.as_ref().unwrap().mb_recording_id, "redbone");
        f.album = None;
        assert!(!twin_proposal(&f, &[(0.95, &on_album)]).unwrap().keep_album);
        // Two twins that are different recordings: look first.
        let other = twin("live", "Live");
        let p = twin_proposal(&f, &[(0.95, &on_album), (0.94, &other)]).unwrap();
        assert_eq!(p.class, Class::Review);
        assert!(twin_proposal(&f, &[]).is_none());
    }

    #[test]
    fn a_song_known_by_its_sound_is_reviewed_on_the_preferred_release() {
        let f = file(1, "Track 01");
        let mut f = f;
        f.album = None;
        f.artist = None;
        let detail = RecordingDetail {
            mb_recording_id: "rec".into(),
            title: "Blowin’ in the Wind".into(),
            artist: Some("Bob Dylan".into()),
            mb_artist_id: None,
            album: Some("The Freewheelin’ Bob Dylan".into()),
            mb_release_id: Some("rel".into()),
            genre: None,
            track_number: Some(1),
            album_artist: None,
            mb_release_group_id: None,
            ..Default::default()
        };
        let mut c = found(92, "The Freewheelin’ Bob Dylan", "rec");
        c.mb_release_id = Some("rel".into());
        c.album_artist = Some("Bob Dylan".into());
        c.first_release_date = Some("1963-05-27".into());
        let p = sound_proposal(&f, detail, Some(&c), 0.97);
        assert_eq!((p.class, p.reasons.clone(), p.keep_album), (Class::Review, vec!["acoustid"], false));
        let x = p.proposal.unwrap();
        assert_eq!((x.score, x.album_artist.as_deref(), x.first_release_date.as_deref()), (97, Some("Bob Dylan"), Some("1963-05-27")));
    }

    #[test]
    fn another_song_sharing_words_is_no_candidate() {
        let mut f = bluebird();
        f.title = "Yellow (Live @ Rockefeller Music Hall)".into();
        let mut other = found(100, "Trouble", "a");
        other.title = "Norwegian Sparks (live at Rockefeller Music Hall)".into();
        assert_eq!(track_proposal(&f, &[other]).class, Class::None);
        assert!(title_fits("Talking World War III Blues", "Talkin’ World War III Blues"));
        assert!(title_fits("Kцlner (Dicke)", "Kölner (Dicke)"));
        assert!(title_fits("don t let the sun go down on me", "Don't Let the Sun Go Down on Me"));
        assert!(title_fits("03 GUANO   BONUS", "Bonus"));
        assert!(!title_fits("Symphony No. 4", "Sinfonie No. 6"));
    }

    #[test]
    fn another_performer_on_another_album_is_not_found() {
        // Beethoven's 4th tagged with the composer as artist, matched to
        // another orchestra's recording on another album.
        let mut f = bluebird();
        f.artist = Some("Ludwig van Beethoven".into());
        f.album = Some("Symphonies No.4 & 5".into());
        let mut other = found(80, "Symphonien 1 - 9", "a");
        other.artist = Some("Wiener Philharmoniker, Karl Böhm".into());
        assert_eq!(track_proposal(&f, &[other.clone()]).class, Class::None);
        // On no album to contradict it, it is still worth a look.
        f.album = None;
        assert_eq!(track_proposal(&f, &[other]).class, Class::Review);
    }

    #[test]
    fn of_acoustids_recordings_the_one_the_file_names_is_picked() {
        let rec = |id: &str, title: &str, secs: u64| AcoustRecording { id: id.into(), title: Some(title.into()), duration_ms: Some(secs * 1000) };
        let both = [rec("hate", "I Hate You", 136), rec("sick", "Sick Boy", 134)];
        let mut f = file(1, "10   Sick Boy");
        f.duration_ms = Some(134_000);
        assert_eq!(pick_recording(&f, &both).unwrap().id, "sick");
        // "Track 01" says nothing: the length decides, then AcoustID's order.
        f.title = "Track 01".into();
        f.duration_ms = Some(136_500);
        assert_eq!(pick_recording(&f, &both).unwrap().id, "hate");
        f.duration_ms = None;
        assert_eq!(pick_recording(&f, &both).unwrap().id, "hate");
        assert!(pick_recording(&f, &[]).is_none());
    }

    #[test]
    fn a_candidate_without_a_length_does_not_beat_one_a_little_off() {
        let mut f = file(1, "Mary Jane's Last Dance");
        f.artist = Some("Tom Petty and the Heartbreakers".into());
        f.album = None;
        f.duration_ms = Some(270_000);
        let cand = |len: Option<u64>| {
            let mut c = found(100, "x", "x");
            c.title = "Mary Jane’s Last Dance".into();
            c.artist = f.artist.clone();
            c.duration_ms = len;
            c
        };
        assert!(fit(&f, &cand(Some(263_000))) > fit(&f, &cand(None)));
    }

    #[test]
    fn a_live_album_is_another_album_not_an_edition() {
        assert!(!same_title("Bratříčku, zavírej vrátka! (live)", "Bratříčku, zavírej vrátka"));
        assert!(!names_an_edition("Bratříčku, zavírej vrátka! (live)", "Bratříčku, zavírej vrátka"));
        assert!(!same_title("MTV Unplugged [Unplugged]", "MTV Unplugged"));
        assert!(same_title("Alive (Live)", "Alive (Live)"));
        assert!(same_title("The Fall [Deluxe Edition]", "The Fall"));
        // A word inside the title is no marker.
        assert!(same_title("Live Through This (Deluxe)", "Live Through This"));
    }

    #[test]
    fn an_edition_in_the_files_album_is_kept() {
        assert!(names_an_edition("The Fall [Deluxe Edition]", "The Fall"));
        assert!(names_an_edition("X&Y (Japanese Tour Special Edition)", "X&Y"));
        assert!(!names_an_edition("The Fall", "The Fall"));
        assert!(!names_an_edition("Dekuji", "Děkuji"));
        assert!(!names_an_edition("Greatest Hits (2004)", "Blonde on Blonde"));
    }

    #[test]
    fn a_pasted_link_or_bare_id_gives_the_recording() {
        let id = "b1a9c0e9-d987-4042-ae91-78d6a3267d69";
        assert_eq!(mbid(id, "recording").as_deref(), Some(id));
        assert_eq!(mbid(&format!(" https://musicbrainz.org/recording/{id} "), "recording").as_deref(), Some(id));
        assert_eq!(mbid(&format!("https://musicbrainz.org/recording/{}/edit?x=1", id.to_uppercase()), "recording").as_deref(), Some(id));
        assert_eq!(mbid(&format!("https://musicbrainz.org/release/{id}"), "recording"), None);
        assert_eq!(mbid("track 02", "recording"), None);
    }
}
