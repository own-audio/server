// SPDX-License-Identifier: AGPL-3.0-or-later
import type { ArtistSummary, MusicTrack } from "../../api/types";

/** What an artist is credited on: single songs, and whole albums. */
export interface ArtistCredits {
  trackIds: string[];
  albumIds: string[];
}

const UNKNOWN = "Unknown Artist";
const fold = (s: string) => s.toLocaleLowerCase();

/** The artist an address names. A link from a song carries the spelling of its
 *  tags ("Linkin Park"), not the artist's ("LINKIN PARK"); `id` tells apart two
 *  artists of one name. */
export function findArtist(artists: ArtistSummary[], name: string, id?: string | null): ArtistSummary | undefined {
  return (
    (id ? artists.find((a) => a.id === id) : undefined) ??
    artists.find((a) => a.artist === name) ??
    artists.find((a) => fold(a.artist) === fold(name))
  );
}

/** An artist's songs as the artist list counts them: credited on the song or on
 *  its album. Without credits (offline, or a line that names no one artist),
 *  the songs whose artist is spelled so, in any case. */
export function songsOf(tracks: MusicTrack[], name: string, credits?: ArtistCredits): MusicTrack[] {
  if (!credits) return tracks.filter((tr) => fold(tr.artist ?? UNKNOWN) === fold(name));
  const trackIds = new Set(credits.trackIds);
  const albumIds = new Set(credits.albumIds);
  return tracks.filter((tr) => trackIds.has(tr.id) || (!!tr.album_id && albumIds.has(tr.album_id)));
}

/** Album by album, each in its own order; "Track 2" before "Track 10". */
export function inAlbumOrder(a: MusicTrack, b: MusicTrack): number {
  return (
    (a.album ?? "").localeCompare(b.album ?? "", undefined, { numeric: true }) ||
    (a.album_id ?? "").localeCompare(b.album_id ?? "") ||
    (a.disc_number ?? 0) - (b.disc_number ?? 0) ||
    (a.track_number ?? 0) - (b.track_number ?? 0) ||
    a.title.localeCompare(b.title, undefined, { numeric: true })
  );
}
