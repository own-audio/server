// SPDX-License-Identifier: AGPL-3.0-or-later
import axios from "axios";
import api from "./client";

/* `GET /server` — what this server is and what it offers. The contract is
   own-audio-foss/docs/API_COMPATIBILITY.md §3: a key is true only when the
   feature is fully configured, unknown keys are ignored, missing keys are
   false. The console hides what is false; it never guesses from `edition`. */

export interface ServerFeatures {
  registration_open: boolean;
  /** `password_reset` (revision 7): "forgot password" links can be mailed. */
  auth: {
    local: boolean;
    google: boolean;
    apple: boolean;
    microsoft: boolean;
    password_reset?: boolean;
    /** Revision 7: new accounts get a confirmation link; `me.email_verified` says whether it was used. */
    email_verification?: boolean;
  };
  uploads: { presigned: boolean; multipart_max_bytes: number | null };
  music_identify: boolean;
  /** Revision 10: identify runs over a library, folder or album (`/api/v2/identify`). */
  identify_library: boolean;
  /** One song recognised by its sound through AcoustID (revision 30); absent before. */
  identify_by_sound?: boolean;
  /** Revision 15: the metadata organizer and edit history. */
  organizer: boolean;
  podcast_discovery: boolean;
  /** Revision 5: search works (maybe Apple's directory, without discovery's catalogue). */
  podcast_search: boolean;
  file_sync: boolean;
  library_folders: boolean;
  subsonic: boolean;
  mail: boolean;
  /** Revision 4: every account is in the install's one family; nobody leaves. */
  one_family: boolean;
  billing: boolean;
  payments: boolean;
  narration: boolean;
  translation: boolean;
  /** Translate a book (plan T1). Not sent yet: until it is, narration and translation together
   *  stand for it (`offersBookTranslation`). */
  book_translation?: boolean;
  /** Hosted: summarize an episode and answer questions about it, from its transcript. */
  summaries: boolean;
  /** Revision 22: concerts — chapter marks on music tracks, albums of release kind `live`. */
  track_chapters: boolean;
  /** Revision 25: a family admin picks where audiobook identify looks (`/family/settings/book-source`). */
  book_source_choice: boolean;
}

export interface ServerInfo {
  name: string;
  edition: string;
  version: string;
  api: { version: number; revision: number };
  features: ServerFeatures;
  deprecations: unknown[];
  /** Where the server is reached: `public` (the base URL) and the other addresses it answers on. */
  addresses?: { scope: string; url: string }[];
  /** Only on a public demo: the shared account visitors sign in with. */
  demo?: { email: string; password: string };
}

export const NO_FEATURES: ServerFeatures = {
  registration_open: false,
  auth: { local: true, google: false, apple: false, microsoft: false },
  uploads: { presigned: true, multipart_max_bytes: null },
  music_identify: false,
  identify_library: false,
  organizer: false,
  podcast_discovery: false,
  podcast_search: false,
  file_sync: true,
  library_folders: false,
  subsonic: true,
  mail: false,
  one_family: false,
  billing: false,
  payments: false,
  narration: false,
  translation: false,
  summaries: false,
  track_chapters: false,
  book_source_choice: false,
};

/* A server older than `GET /server` answers 404. The hosted console is
   deployed ahead of the hosted API (Pages on push, the API via canary and a
   manual promote), so for a while this console can meet such a server — and
   it must keep showing what it always showed there. Remove once production
   reports api.revision ≥ 1; native clients treat 404 as "nothing optional"
   instead, per the policy. */
const LEGACY_HOSTED: ServerInfo = {
  name: "own.audio",
  edition: "legacy",
  version: "",
  api: { version: 1, revision: 0 },
  features: { ...NO_FEATURES, billing: true, narration: true, translation: true },
  deprecations: [],
};

export async function getServerInfo(): Promise<ServerInfo> {
  try {
    const { data } = await api.get<ServerInfo>("/server");
    return { ...data, features: { ...NO_FEATURES, ...data.features } };
  } catch (e) {
    if (axios.isAxiosError(e) && e.response?.status === 404) return LEGACY_HOSTED;
    throw e;
  }
}
