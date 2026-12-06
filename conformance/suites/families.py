# SPDX-License-Identifier: AGPL-3.0-or-later
"""Private/family folder model: who can see, stream and edit shared content.

Builds a family of three (owner, adult, kid), uploads a track privately,
shares it, and asserts who can see and stream it at each step. Then the same
for audiobooks, parental policies and grants, search and the private folder,
unsharing, and what happens to shared content when the owner leaves.
"""
from __future__ import annotations

import os
import uuid

import urllib.parse

from core import Ctx

NAME = "families"
PW = "FamilyTest123!"


def _has(items, key, value) -> bool:
    return any(i.get(key) == value for i in items)


def run(ctx: Ctx) -> None:
    sfx = ctx.sfx
    call, check = ctx.call, ctx.check

    owner_id, owner_email, owner_tok = ctx.make_family_admin("owner", PW)
    one_family = ctx.feature("one_family")
    adult_id, adult_email, adult_tok = ctx.make_user("adult", PW)
    kid_id, kid_email, kid_tok = ctx.make_user("kid", PW)

    ctx.log("\n[setup] owner invites adult + kid into their family")
    for email, tok in ((adult_email, adult_tok), (kid_email, kid_tok)):
        inv = call("POST", "/api/v1/family/invites", owner_tok, {"email": email, "role": "member"})
        call("POST", "/api/v1/family/invites/accept", tok, {"code": inv["code"]})
    fam = call("GET", "/api/v1/family", owner_tok)
    ids = {m["user_id"] for m in fam["members"]}
    if one_family:
        check("all three are in the install's family", {owner_id, adult_id, kid_id} <= ids)
    else:
        check("family has 3 members", len(fam["members"]) == 3, f"members={len(fam['members'])}")

    ctx.log("\n[private folder]")
    audio = b"ID3" + b"\x00" * 2048
    track = call("POST", "/api/v1/music/tracks/upload", owner_tok, multipart={
        "title": f"Private Song {sfx}", "artist": "Owner",
        "visibility": "private", "file": ("private.mp3", audio)})
    tid = track["id"]
    check("upload reports visibility=private", track["visibility"] == "private", track["visibility"])
    check("owner is marked as owner", track["is_owner"] is True)

    check("owner sees it in their list", _has(call("GET", "/api/v1/music/tracks", owner_tok), "id", tid))
    check("FAMILY ADMIN'S OTHER MEMBERS DO NOT SEE IT",
          not _has(call("GET", "/api/v1/music/tracks", adult_tok), "id", tid))
    check("kid does not see it", not _has(call("GET", "/api/v1/music/tracks", kid_tok), "id", tid))
    call("GET", f"/api/v1/music/tracks/{tid}", adult_tok, expect=(401, 403, 404))
    check("adult cannot fetch it directly", True)
    call("GET", f"/api/v1/music/tracks/{tid}/stream", adult_tok, expect=(401, 403, 404))
    check("adult cannot stream it", True)

    ctx.log("\n[shared folder]")
    shared = call("PUT", f"/api/v1/music/tracks/{tid}/visibility", owner_tok, {"visibility": "family"})
    check("visibility flips to family", shared["visibility"] == "family", shared["visibility"])
    check("adult now sees it", _has(call("GET", "/api/v1/music/tracks", adult_tok), "id", tid))
    check("kid now sees it", _has(call("GET", "/api/v1/music/tracks", kid_tok), "id", tid))
    adult_view = call("GET", f"/api/v1/music/tracks/{tid}", adult_tok)
    check("adult is NOT marked owner", adult_view["is_owner"] is False)
    call("GET", f"/api/v1/music/tracks/{tid}/stream", adult_tok, raw=True)
    check("adult can stream it", True)

    # Non-owners must not be able to edit or delete shared content.
    call("PUT", f"/api/v1/music/tracks/{tid}", adult_tok, {"title": "hijacked"}, expect=(401, 403, 404))
    check("adult cannot edit a shared track they do not own", True)
    call("DELETE", f"/api/v1/music/tracks/{tid}", adult_tok, expect=(401, 403, 404))
    check("adult cannot delete it", True)
    call("PUT", f"/api/v1/music/tracks/{tid}/visibility", adult_tok, {"visibility": "private"}, expect=(401, 403, 404))
    check("adult cannot change its visibility", True)

    ctx.log("\n[audiobooks]")
    book = call("POST", "/api/v1/audiobooks", owner_tok,
                {"title": f"Private Book {sfx}", "author": "Owner", "visibility": "private"})
    bid = book["id"]
    check("book created private", book["visibility"] == "private", book["visibility"])
    check("adult cannot see private book", not _has(call("GET", "/api/v1/audiobooks", adult_tok), "id", bid))
    call("PUT", f"/api/v1/audiobooks/{bid}/visibility", owner_tok, {"visibility": "family"})
    check("adult sees shared book", _has(call("GET", "/api/v1/audiobooks", adult_tok), "id", bid))

    ctx.log("\n[parental control]")
    call("PUT", f"/api/v1/family/members/{kid_id}/policy", owner_tok,
         {"media_kind": "audiobook", "policy": "deny_all"})
    check("kid loses shared books after deny_all", not _has(call("GET", "/api/v1/audiobooks", kid_tok), "id", bid))
    check("adult is unaffected", _has(call("GET", "/api/v1/audiobooks", adult_tok), "id", bid))

    call("PUT", f"/api/v1/family/members/{kid_id}/grants", owner_tok, {"media_kind": "audiobook", "allow": [bid]})
    check("explicit allow grant restores this one book", _has(call("GET", "/api/v1/audiobooks", kid_tok), "id", bid))

    # Only this suite's members: on a one-family server the install's admin is here too.
    ours = (owner_id, adult_id, kid_id)
    audience = [a for a in call("GET", f"/api/v1/family/content/audiobook/{bid}/audience", owner_tok)
                if a["user_id"] in ours]
    check("audience lists all three members", len(audience) == 3, f"audience={len(audience)}")
    check("audience shows everyone can listen", all(a["can_listen"] for a in audience))

    call("PUT", f"/api/v1/family/members/{kid_id}/grants", owner_tok, {"media_kind": "audiobook", "deny": [bid]})
    check("deny grant blocks the kid again", not _has(call("GET", "/api/v1/audiobooks", kid_tok), "id", bid))
    audience = [a for a in call("GET", f"/api/v1/family/content/audiobook/{bid}/audience", owner_tok)
                if a["user_id"] in ours]
    denied = [a for a in audience if not a["can_listen"]]
    check("audience reflects the denial", len(denied) == 1 and denied[0]["user_id"] == kid_id,
          f"denied={[a['user_id'] for a in denied]}")

    call("GET", f"/api/v1/family/members/{adult_id}/access", kid_tok, expect=(401, 403, 404))
    check("kid cannot read another member's restrictions", True)
    call("PUT", f"/api/v1/family/members/{kid_id}/policy", kid_tok,
         {"media_kind": "audiobook", "policy": "allow_all"}, expect=(401, 403))
    check("kid cannot lift their own restriction", True)

    ctx.log("\n[audiobook identify source]")
    src = call("GET", "/api/v1/family/settings/book-source", adult_tok)
    check("any member reads where identify looks",
          src.get("source") in ("openlibrary", "apple", "google") and "google_books_api_key" not in src, src)
    if ctx.feature("book_source_choice") and src["google_key_set"]:
        # On a one-family server this is the install's family; its own key is not ours to remove.
        check("the family has its own Google key; changing the source is left untested", True)
    elif ctx.feature("book_source_choice"):
        call("PUT", "/api/v1/family/settings/book-source", adult_tok, {"source": "apple"}, expect=(403,))
        check("a member who is not a family admin cannot change it", True)
        changed = call("PUT", "/api/v1/family/settings/book-source", owner_tok, {"source": "apple"})
        check("a family admin switches to Apple", changed["source"] == "apple", changed)
        if not src["server_google_key"]:
            call("PUT", "/api/v1/family/settings/book-source", owner_tok, {"source": "google"}, expect=(400,))
            check("Google without any key is refused", True)
        call("PUT", "/api/v1/family/settings/book-source", owner_tok,
             {"source": "google", "google_books_api_key": "not a key/"}, expect=(400,))
        check("something that cannot be a key is refused", True)
        keyed = call("PUT", "/api/v1/family/settings/book-source", owner_tok,
                     {"source": "google", "google_books_api_key": f"AIzaConformance{sfx}"})
        check("Google with the family's own key", keyed["source"] == "google" and keyed["google_key_set"] is True, keyed)
        check("the key is never sent back", f"AIzaConformance{sfx}" not in str(keyed)
              and f"AIzaConformance{sfx}" not in str(call("GET", "/api/v1/family/settings/book-source", owner_tok)))
        # Back to what the family had, without the test's key.
        reset = call("PUT", "/api/v1/family/settings/book-source", owner_tok,
                     {"source": src["source"], "google_books_api_key": None})
        check("the key is removed and the family's source is back",
              reset["source"] == src["source"] and reset["google_key_set"] is False, reset)
    else:
        check("without the choice it is Google", src["source"] == "google" and src["configurable"] is False, src)
        call("PUT", "/api/v1/family/settings/book-source", owner_tok, {"source": "apple"}, expect=(403,))
        check("and nobody can change it", True)

    ctx.log("\n[search + private folder]")
    hits = call("GET", f"/api/v1/library/search?q=Private%20Book%20{sfx}", adult_tok)
    check("adult finds the shared book in search", _has(hits, "id", bid))
    # A second track that is never shared, so the private folder has content
    # to list at this point (tid and bid are both shared right now).
    kept = call("POST", "/api/v1/music/tracks/upload", owner_tok, multipart={
        "title": f"Kept Private {sfx}", "artist": "Owner",
        "visibility": "private", "file": ("kept.mp3", audio)})
    priv = call("GET", "/api/v1/library/private", owner_tok)
    check("owner's private folder lists the never-shared track", _has(priv, "id", kept["id"]))
    check("shared track is not in the private folder", not _has(priv, "id", tid))
    check("shared book is not in the private folder", not _has(priv, "id", bid))
    check("private track stays out of another member's search",
          not _has(call("GET", f"/api/v1/library/search?q=Kept%20Private%20{sfx}", adult_tok), "id", kept["id"]))
    adult_priv = call("GET", "/api/v1/library/private", adult_tok)
    check("adult's private folder is empty", adult_priv == [], f"{adult_priv!r}"[:200])

    ctx.log("\n[unshare]")
    back = call("PUT", f"/api/v1/music/tracks/{tid}/visibility", owner_tok, {"visibility": "private"})
    check("visibility flips back to private", back["visibility"] == "private", back["visibility"])
    check("adult loses access again", not _has(call("GET", "/api/v1/music/tracks", adult_tok), "id", tid))
    _uploads_are_the_uploaders(ctx, owner_id, owner_tok, adult_tok, tid)

    ctx.log("\n[leaving the family]")
    call("PUT", f"/api/v1/music/tracks/{tid}/visibility", owner_tok, {"visibility": "family"})
    check("re-shared before departure", _has(call("GET", "/api/v1/music/tracks", adult_tok), "id", tid))
    if one_family:
        call("DELETE", f"/api/v1/family/members/{owner_id}", owner_tok, expect=(409,))
        check("nobody leaves the only family (409)", True)
        call("DELETE", f"/api/v1/family/members/{adult_id}", owner_tok, expect=(409,))
        check("nor is anyone removed into a second one", True)
        return
    # The last family admin may not leave, so hand the role over first.
    call("DELETE", f"/api/v1/family/members/{owner_id}", owner_tok, expect=(400,))
    check("last family admin is blocked from leaving", True)
    # Storage is spent only by members allowed to upload: presigned uploads and storing
    # podcast episodes are the same right (security hardening plan C1, C2).
    call("PUT", f"/api/v1/family/members/{adult_id}", owner_tok, {"can_upload": False})
    call("POST", "/api/v1/uploads/presign", adult_tok,
         {"kind": "music_track", "filename": "x.mp3", "content_type": "audio/mpeg", "size_bytes": 1000}, expect=(403,))
    ctx.check("a member without can_upload cannot presign an upload", True)
    call("PUT", f"/api/v1/family/members/{adult_id}", owner_tok, {"can_upload": True})
    # Paid work is the same kind of right (plan H4): a member without can_generate cannot start a
    # narration or a translation on a hosted server, whatever the body says.
    if ctx.feature("narration") or ctx.feature("translation"):
        call("PUT", f"/api/v1/family/members/{adult_id}", owner_tok, {"can_generate": False})
        if ctx.feature("narration"):
            call("POST", "/api/v1/audiobook-gen/jobs", adult_tok, multipart={"title": "x", "source": ("x.txt", b"x")}, expect=(403,))
            ctx.check("a member without can_generate cannot start a narration", True)
        if ctx.feature("translation"):
            call("POST", f"/api/v1/podcast-translate/episodes/{uuid.uuid4()}", adult_tok,
                 {"target_language": "cs", "voice_profile_id": "x"}, expect=(403,))
            ctx.check("a member without can_generate cannot start a translation", True)
        call("PUT", f"/api/v1/family/members/{adult_id}", owner_tok, {"can_generate": True})
    # A family's storage limit (STORAGE__FAMILY_QUOTA_BYTES, plan S1) refuses an upload that
    # would not fit with 402, before any link is issued. Only checkable when the suite is told
    # the server's limit (CI sets both).
    quota = os.environ.get("STORAGE__FAMILY_QUOTA_BYTES", "").strip()
    if quota.isdigit() and int(quota) > 0:
        over = {"kind": "music_track", "filename": "big.mp3", "content_type": "audio/mpeg", "size_bytes": int(quota) + 1}
        call("POST", "/api/v1/uploads/presign", owner_tok, over, expect=(402,))
        ctx.check("an upload past the family's storage limit is refused with 402", True)
    # The server never fetches its own network on a user's behalf (SSRF, plan C3).
    for bad in ("http://127.0.0.1:8080/health", "http://169.254.169.254/latest/meta-data/", "http://[::1]/", "file:///etc/passwd"):
        call("POST", "/api/v1/podcasts/subscribe", owner_tok, {"feed_url": bad}, expect=(400,))
    ctx.check("a podcast feed on a private or local address is refused with 400", True)

    call("PUT", f"/api/v1/family/members/{adult_id}", owner_tok, {"role": "family_admin"})
    call("DELETE", f"/api/v1/family/members/{owner_id}", owner_tok)
    check("adult loses access after the owner leaves",
          not _has(call("GET", "/api/v1/music/tracks", adult_tok), "id", tid))
    owner_track = call("GET", f"/api/v1/music/tracks/{tid}", owner_tok)
    check("owner keeps it, now private", owner_track["visibility"] == "private", owner_track["visibility"])


def _uploads_are_the_uploaders(ctx: Ctx, owner_id: str, owner_tok: str, adult_tok: str, private_tid: str) -> None:
    """A file only becomes an item for whoever uploaded it. A key inside the household's storage
    used to be enough: a member who guessed another's (an older upload's key is
    `music/<user>/<file name>`) made a track of it and played their private audio."""
    call, check = ctx.call, ctx.check
    ctx.log("\n[uploads are the uploader's]")
    family = call("GET", "/api/v2/me", owner_tok)["family"]["id"]
    audio = b"ID3" + b"\x00" * 2048
    call("POST", "/api/v1/music/tracks/upload", owner_tok, multipart={
        "title": f"Guessable {ctx.sfx}", "artist": "Owner", "visibility": "private",
        "file": (f"guess-{ctx.sfx}.mp3", audio)})
    guessed = f"f/{family}/music/{owner_id}/guess-{ctx.sfx}.mp3"
    st, _h, _b = ctx.request("POST", "/api/v1/music/tracks/from-upload", adult_tok,
                             {"object_key": guessed, "original_filename": "x.mp3"})
    check("another member cannot make a track of a multipart upload's key", st in (401, 403, 404), str(st))

    key = ctx.presign_upload(owner_tok, "music_track", f"mine-{ctx.sfx}.mp3")
    refusals = {
        "from-upload": ctx.request("POST", "/api/v1/music/tracks/from-upload", adult_tok, {"object_key": key, "original_filename": "x.mp3"})[0],
        "complete": ctx.request("POST", "/api/v1/uploads/complete", adult_tok, {"object_key": key})[0],
        "v2 tracks": ctx.request("POST", "/api/v2/tracks", adult_tok, {"upload_id": key, "filename": "x.mp3"})[0],
        "audiobooks from-uploads": ctx.request("POST", "/api/v1/audiobooks/from-uploads", adult_tok,
                                               {"title": f"Taken {ctx.sfx}", "files": [{"object_key": key, "relative_path": "01.mp3"}]})[0],
        "companion": ctx.request("POST", "/api/v1/sync/files", adult_tok, {"object_key": key, "path": f"Music/x-{ctx.sfx}/cover.jpg"})[0],
    }
    check("another member's presigned upload is refused everywhere it could become theirs",
          all(st in (401, 403, 404) for st in refusals.values()), str(refusals))
    made = call("POST", "/api/v1/music/tracks/from-upload", owner_tok, {"object_key": key, "original_filename": f"mine-{ctx.sfx}.mp3"}, expect=(201,))
    check("…and it is still the uploader's to make a track of", bool(made.get("id")))
    completed = ctx.presign_upload(owner_tok, "music_track", f"done-{ctx.sfx}.mp3")
    call("POST", "/api/v1/uploads/complete", owner_tok, {"object_key": completed}, expect=(201,))
    st, _h, _b = ctx.request("POST", "/api/v1/music/tracks/from-upload", adult_tok, {"object_key": completed, "original_filename": "x.mp3"})
    check("a completed upload is not another member's either", st in (401, 403, 404), str(st))
    call("POST", "/api/v1/music/tracks/from-upload", owner_tok, {"object_key": completed, "original_filename": f"done-{ctx.sfx}.mp3"}, expect=(201,))
    check("the uploader completes, then makes a track, as the web console does", True)

    if not ctx.feature("subsonic"):
        return
    shared = call("POST", "/api/v2/playlists", owner_tok, {"name": f"Shared {ctx.sfx}", "visibility": "family", "track_ids": [made["id"]]})
    key = call("GET", "/api/v1/users/me/subsonic-key", adult_tok)["api_key"]

    def rest(view: str, **params) -> dict:
        q = urllib.parse.urlencode({**params, "apiKey": key, "v": "1.16.1", "c": "families", "f": "json"}, doseq=True)
        return call("GET", f"/rest/{view}.view?{q}")["subsonic-response"]
    renamed = rest("updatePlaylist", playlistId=shared["id"], name="taken")
    removed = rest("updatePlaylist", playlistId=shared["id"], songIndexToRemove=0)
    after = call("GET", f"/api/v2/playlists/{shared['id']}", owner_tok)
    check("Subsonic: a member cannot rename or empty another member's shared playlist",
          renamed.get("status") == "failed" and removed.get("status") == "failed"
          and after.get("name") == f"Shared {ctx.sfx}" and after.get("track_count") == 1,
          f"{renamed.get('error')} {removed.get('error')} {after.get('name')} {after.get('track_count')}")
    probe = rest("createPlaylist", name=f"Probe {ctx.sfx}", songId=private_tid)
    count = (probe.get("playlist") or {}).get("songCount")
    check("Subsonic: a song the caller cannot see is left out of a new playlist", count == 0, str(count))
    if probe.get("playlist"):
        rest("deletePlaylist", id=probe["playlist"]["id"])
    call("DELETE", f"/api/v2/playlists/{shared['id']}", owner_tok)
