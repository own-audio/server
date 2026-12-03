// SPDX-License-Identifier: AGPL-3.0-or-later
//! Metadata module — external music metadata lookups via MusicBrainz + Cover
//! Art Archive, used by `music`'s "identify this track" flow.
//!
//! MusicBrainz previously had a client here (`47e4d83`) that was deleted as
//! collateral of an unrelated sharing-model rewrite (`6201e7c`) — this is a
//! from-scratch rebuild scoped to what the Music Implementation Plan needs
//! (search + apply for a single track), not a restore of the old surface
//! (artist/release browsing was dropped as unused).
pub mod acoustid;
pub mod apple_books;
pub mod books;
pub mod cover_art;
pub mod google_books;
pub mod itunes;
pub mod wikimedia;
pub mod mirror;
pub mod musicbrainz;
pub mod open_library;
pub mod public;
pub mod watermark;

/// Where "identify" asks: the private metadata service when it is set (the
/// hosted edition), else the public MusicBrainz API unless switched off.
pub enum Identify<'a> {
    Mirror(mirror::MetadataMirror<'a>),
    Public(public::MusicBrainz),
}

impl<'a> Identify<'a> {
    pub fn from_config(config: &'a crate::app::AppConfig) -> Option<anyhow::Result<Self>> {
        if let Some(metadata) = config.metadata.as_ref() {
            return Some(Ok(Self::Mirror(mirror::MetadataMirror::new(metadata))));
        }
        config.musicbrainz.enabled.then(|| public::MusicBrainz::new(&config.musicbrainz).map(Self::Public))
    }

    /// [`Self::identify`] with the file's ISRC and the run's edition preferences.
    /// The public API takes neither: it answers as [`Self::identify`] does.
    #[allow(clippy::too_many_arguments)]
    pub async fn identify_hinted(
        &self,
        title: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
        duration_ms: Option<u64>,
        limit: usize,
        isrc: Option<&str>,
        prefer: &Prefer,
    ) -> anyhow::Result<Vec<MetadataCandidate>> {
        match self {
            Self::Mirror(m) => m.identify_hinted(title, artist, album, duration_ms, limit, isrc, prefer).await,
            Self::Public(p) => p.identify(title, artist, album, duration_ms, limit).await,
        }
    }

    /// [`Self::identify_album`] with the files' barcode and the edition preferences.
    pub async fn identify_album_hinted(
        &self,
        artist: &str,
        album: Option<&str>,
        tracks: Vec<mirror::AlbumTrackQuery<'_>>,
        barcode: Option<&str>,
        prefer: &Prefer,
    ) -> anyhow::Result<Vec<AlbumCandidate>> {
        match self {
            Self::Mirror(m) => m.identify_album_hinted(artist, album, tracks, barcode, prefer).await,
            Self::Public(p) => p.identify_album(artist, album, tracks).await,
        }
    }

    /// Every release a recording is on, to choose the edition by hand. The public
    /// API's answer is not read for this: empty, and the console then offers none.
    pub async fn recording_releases(&self, mb_recording_id: &str) -> anyhow::Result<Vec<RecordingRelease>> {
        match self {
            Self::Mirror(m) => m.recording_releases(mb_recording_id).await,
            Self::Public(_) => Ok(Vec::new()),
        }
    }

    /// Every track of a release; `None` for an unknown release, and from a metadata
    /// service older than 2026-12-03.
    pub async fn release_tracks(&self, mb_release_id: &str) -> anyhow::Result<Option<ReleaseTracks>> {
        match self {
            Self::Mirror(m) => m.release_tracks(mb_release_id).await,
            Self::Public(p) => p.release_tracks(mb_release_id).await,
        }
    }

    /// [`Self::recording`], its release chosen with the edition preferences.
    pub async fn recording_preferring(&self, mb_recording_id: &str, mb_release_id: Option<&str>, prefer: &Prefer) -> anyhow::Result<RecordingDetail> {
        match self {
            Self::Mirror(m) => m.recording_preferring(mb_recording_id, mb_release_id, prefer).await,
            Self::Public(p) => p.recording(mb_recording_id, mb_release_id).await,
        }
    }

    pub async fn identify(
        &self,
        title: Option<&str>,
        artist: Option<&str>,
        album: Option<&str>,
        duration_ms: Option<u64>,
        limit: usize,
    ) -> anyhow::Result<Vec<MetadataCandidate>> {
        match self {
            Self::Mirror(m) => m.identify(title, artist, album, duration_ms, limit).await,
            Self::Public(p) => p.identify(title, artist, album, duration_ms, limit).await,
        }
    }

    pub async fn identify_album(
        &self,
        artist: &str,
        album: Option<&str>,
        tracks: Vec<mirror::AlbumTrackQuery<'_>>,
    ) -> anyhow::Result<Vec<AlbumCandidate>> {
        match self {
            Self::Mirror(m) => m.identify_album(artist, album, tracks).await,
            Self::Public(p) => p.identify_album(artist, album, tracks).await,
        }
    }

    pub async fn recording(&self, mb_recording_id: &str, mb_release_id: Option<&str>) -> anyhow::Result<RecordingDetail> {
        match self {
            Self::Mirror(m) => m.recording(mb_recording_id, mb_release_id).await,
            Self::Public(p) => p.recording(mb_recording_id, mb_release_id).await,
        }
    }
}

use serde::{Deserialize, Serialize};

/// One release a recording is on, as music-metadata lists them: what tells an
/// edition from another and where on it the recording sits.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RecordingRelease {
    pub mb_release_id: String,
    pub mb_release_group_id: String,
    pub title: String,
    /// What MusicBrainz says tells this edition apart: "deluxe edition".
    pub disambiguation: Option<String>,
    pub artist: Option<String>,
    /// Official, Promotion, Bootleg, Pseudo-Release.
    pub status: Option<String>,
    pub release_type: Option<String>,
    #[serde(default)]
    pub secondary_types: Vec<String>,
    pub country: Option<String>,
    /// Its earliest date, as MusicBrainz writes partial dates.
    pub date: Option<String>,
    #[serde(default)]
    pub formats: Vec<String>,
    pub barcode: Option<String>,
    pub disc: i32,
    pub position: i32,
    pub track_count: i32,
    pub duration_ms: Option<u64>,
    pub cover_art_url: Option<String>,
}

/// A release with every track on it, disc by disc: to pair files with tracks by
/// hand when an album identify left some out or paired them wrong (revision 23).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReleaseTracks {
    pub mb_release_id: String,
    pub mb_release_group_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub tracks: Vec<ReleaseTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ReleaseTrack {
    pub disc: i32,
    pub position: i32,
    /// As printed on the release: "A1", "3".
    pub number: String,
    pub title: String,
    pub artist: Option<String>,
    pub mb_recording_id: String,
    pub duration_ms: Option<u64>,
}

/// Which edition stands for a recording or an album when several fit equally:
/// the first listed country (MusicBrainz's codes: ISO 3166-1, XE Europe, XW
/// worldwide), then the first listed medium format ("cd", "vinyl", "digital").
/// After official and studio album, before the earliest date.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Prefer {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub countries: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formats: Vec<String>,
}

impl Prefer {
    pub fn is_empty(&self) -> bool {
        self.countries.is_empty() && self.formats.is_empty()
    }
}

/// One feed from the Podcast Index catalogue, as `music-metadata` returns it.
///
/// **Mirrors `PodcastFeedSummary` in the music-metadata repo, and nothing
/// enforces that.** The two crates build independently, so a field renamed
/// there and not here fails at runtime as a deserialization error. Every field
/// is optional or defaulted for exactly that reason: this type is only ever
/// used to enrich a feed that already exists, so tolerating a partial answer
/// is better than failing a subscribe over a field we did not need.
#[derive(Debug, Clone, Deserialize)]
pub struct PodcastCatalogEntry {
    pub id: i64,
    /// The feed URL. Required, not optional: this is what a client passes back
    /// to `/podcasts/subscribe`, so a search result without it is useless.
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub language_base: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub popularity_score: i32,
    #[serde(default)]
    pub episode_count: i32,
    #[serde(default)]
    pub podcast_guid: Option<String>,
    #[serde(default)]
    pub itunes_id: Option<i64>,
}

/// One catalogue category and how many feeds sit in it.
#[derive(Debug, Clone, Deserialize, Serialize, utoipa::ToSchema)]
pub struct PodcastCategoryCount {
    pub category: String,
    pub feed_count: i64,
    /// Feeds in this category that published within the last year. This is the
    /// number worth showing a user — `feed_count` is mostly abandoned shows.
    pub active_count: i64,
}

/// One MusicBrainz recording candidate, returned from a search.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct MetadataCandidate {
    pub mb_recording_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub mb_artist_id: Option<String>,
    pub album: Option<String>,
    pub mb_release_id: Option<String>,
    pub duration_ms: Option<u64>,
    pub genre: Option<String>,
    pub track_number: Option<i32>,
    pub year: Option<i32>,
    /// Not verified with a HEAD request — a speculative Cover Art Archive
    /// URL built from `mb_release_id`. May 404; the client should treat it
    /// as best-effort. [`musicbrainz::get_cover_art_url`] does the real
    /// check, used only for the single release chosen at apply time.
    pub cover_art_url: Option<String>,
    pub score: u8,
    /// MusicBrainz lists the file's ISRC for this recording (asked with
    /// [`Identify::identify_hinted`]); older services leave it out.
    #[serde(default)]
    pub isrc_match: bool,
    /// How well it fits the song, 0–100: the weights a run ranks by for a search
    /// (title, length, album, artist), AcoustID's own score for a match by sound.
    /// Set by this server, not the source (revision 22).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_percent: Option<u8>,
    /// The chosen release's group type (Album, Single, EP, Other) and secondary
    /// types (Live, Compilation, …), from a metadata service since 2026-11-29.
    #[serde(default)]
    pub release_type: Option<String>,
    #[serde(default)]
    pub secondary_types: Vec<String>,
    /// The chosen release's artist credit and release group, its earliest date and
    /// the release group's first, as MusicBrainz writes partial dates ("1963-05-27").
    /// `None` from a metadata service older than 2026-11-27, hence `default`.
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub mb_release_group_id: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub first_release_date: Option<String>,
    /// The work performed (the whole work for a part: a symphony for its movement) and its
    /// composers, "; "-separated. `None` from a source older than 2026-11-28.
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

/// One album a group of tracks could be, from the metadata service's
/// `v1/albums/identify`. Mirrors its `AlbumCandidate` field for field — the
/// same unenforced contract as [`MetadataCandidate`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlbumCandidate {
    pub mb_release_id: String,
    pub mb_release_group_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub year: Option<i32>,
    /// The release's earliest date and its release group's first. `None` from a
    /// metadata service older than 2026-11-27.
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub first_release_date: Option<String>,
    pub primary_type: Option<String>,
    pub secondary_types: Vec<String>,
    pub status: Option<String>,
    pub track_count: i32,
    pub matched: u32,
    pub editions: u32,
    /// The edition's country code, medium formats and barcode, and whether that
    /// barcode is the files' (asked with [`Identify::identify_album_hinted`]).
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub barcode: Option<String>,
    #[serde(default)]
    pub barcode_match: bool,
    pub cover_art_url: Option<String>,
    pub tracks: Vec<AlbumTrackMatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlbumTrackMatch {
    /// Position in the request's track list.
    pub index: u32,
    pub mb_recording_id: String,
    pub title: String,
    pub disc: i32,
    pub position: i32,
    pub duration_ms: Option<u64>,
    /// The work performed (the whole work for a part: a symphony for its movement) and its
    /// composers, "; "-separated. `None` from a source older than 2026-11-28.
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

/// The full detail for one recording, fetched by id at apply time so the
/// server never trusts a client-supplied copy of search-result fields.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RecordingDetail {
    pub mb_recording_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub mb_artist_id: Option<String>,
    pub album: Option<String>,
    pub mb_release_id: Option<String>,
    pub genre: Option<String>,
    pub track_number: Option<i32>,
    /// The chosen release's artist credit — "George Ezra" for a track the recording credits to
    /// "George Ezra feat. First Aid Kit". `None` from a metadata service older than 2026-09-24,
    /// hence `default`: the apply then leaves the album artist alone.
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub mb_release_group_id: Option<String>,
    /// The disc of the chosen release the recording is on.
    #[serde(default)]
    pub disc_number: Option<i32>,
    /// The chosen release's group type and secondary types (Live, Compilation, …).
    #[serde(default)]
    pub release_type: Option<String>,
    #[serde(default)]
    pub secondary_types: Vec<String>,
    /// Length, the release's and the release group's first dates, the work and its
    /// composers, as on a candidate. `None` from a metadata service older than 2026-11-28.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub first_release_date: Option<String>,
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
