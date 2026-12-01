// SPDX-License-Identifier: AGPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { findArtist, inAlbumOrder, songsOf } from "./artistSongs";
import type { ArtistSummary, MusicTrack } from "../../api/types";

const artist = (id: string, name: string): ArtistSummary => ({ id, artist: name, album_count: 0, track_count: 0 });
const song = (id: string, over: Partial<MusicTrack> = {}) =>
  ({ id, title: id, artist: null, album: null, album_id: null, ...over }) as unknown as MusicTrack;
const ids = (list: MusicTrack[]) => list.map((t) => t.id);

describe("findArtist", () => {
  const list = [artist("1", "LINKIN PARK"), artist("2", "Nirvana"), artist("3", "Nirvana")];
  it("finds one spelled another way", () => expect(findArtist(list, "Linkin Park")?.id).toBe("1"));
  it("tells two of one name apart by id", () => expect(findArtist(list, "Nirvana", "3")?.id).toBe("3"));
  it("falls back to the name for an id that is gone", () => expect(findArtist(list, "Nirvana", "9")?.id).toBe("2"));
  it("finds no one for a line naming several", () => expect(findArtist(list, "Nirvana feat. X")).toBeUndefined());
});

describe("songsOf", () => {
  const tracks = [
    song("upper", { artist: "LINKIN PARK" }),
    song("mixed", { artist: "Linkin Park" }),
    song("guest", { artist: "Jay-Z", album_id: "own" }),
    song("other", { artist: "Someone", album_id: "compilation" }),
  ];
  it("takes songs credited themselves or through their album, however they are spelled", () =>
    expect(ids(songsOf(tracks, "LINKIN PARK", { trackIds: ["upper", "mixed"], albumIds: ["own"] }))).toEqual(["upper", "mixed", "guest"]));
  it("goes by the name in any case without credits", () => expect(ids(songsOf(tracks, "linkin park"))).toEqual(["upper", "mixed"]));
  it("keeps songs with no artist under the server's name for them", () => expect(ids(songsOf([song("x")], "Unknown Artist"))).toEqual(["x"]));
});

describe("inAlbumOrder", () => {
  it("sorts by album, disc and number", () =>
    expect(
      ids(
        [
          song("b1", { album: "B", track_number: 1 }),
          song("a-d2", { album: "A", disc_number: 2, track_number: 1 }),
          song("a10", { album: "A", disc_number: 1, track_number: 10 }),
          song("a2", { album: "A", disc_number: 1, track_number: 2 }),
        ].sort(inAlbumOrder),
      ),
    ).toEqual(["a2", "a10", "a-d2", "b1"]));
  it("puts Track 2 before Track 10 without numbers", () =>
    expect(ids(["Track 1", "Track 10", "Track 2"].map((t) => song(t)).sort(inAlbumOrder))).toEqual(["Track 1", "Track 2", "Track 10"]));
});
