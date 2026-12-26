# MusicBrainz/Picard pilot contract

Issue #17 is an offline-first, read-only identity-evidence pilot. It does not replace ADR-0005 Track Identity. Verification writes only `musicbrainz_*` tables. The local scan adds `identifier_version`/`content_sha256` provenance to app-owned `media_files` rows and writes `media_file_identifier_observations`; it never writes Media File bytes or changes Full Listens, Playback Sessions, Mix Plays, saved Mixes, Enrichment, or Mix ranking.

## Offline import and baseline

Migration `0008_musicbrainz_pilot.sql` adds a one-time identifier import to the existing local scan. Scanning performs no network I/O. ID3v2 and Vorbis values retain format, raw namespace/key/value, exact value hex, global order, validation result, file size/mtime/SHA-256, and scan time. Repeated values are not deduplicated. ID3 frames are read directly because Lofty's FrameList can deduplicate repeated TXXX descriptions.

- ID3 `UFID:http://musicbrainz.org` and Vorbis `MUSICBRAINZ_TRACKID` are **Recording** MBIDs.
- ID3 `TXXX:MusicBrainz Release Track Id` and Vorbis `MUSICBRAINZ_RELEASETRACKID` are **Release Track** MBIDs.
- Ordered multi-value Artist IDs remain ordered and are compared pairwise with exact credits.

`GET /api/musicbrainz/albums/{id}/baseline` and `GET /albums/{id}/musicbrainz` are offline. They report identifier coverage, malformed/conflicting declarations, normalized identity keys, file provenance, Full Listen coverage, actual stored Playback Sessions, and context-scoped Mix Plays. ADR-0007 stores only Sessions with a Full Listen; the baseline does not invent empty Sessions or count raw callbacks.

## Explicit one-Album actions

All network actions are POST forms scoped to one Album and serialized. Startup, scanning, browsing, and Mix generation never call them.

- `/albums/{id}/musicbrainz/verify` with optional `release_mbid`: without an MBID, exactly one consistent declared Release MBID is required. Zero/multiple declarations produce a conflict without automatic selection.
- `/albums/{id}/musicbrainz/search` with `query` and optional `refresh`: stores candidates only, with one-based positions. A separate confirmation is always required.
- `/albums/{id}/musicbrainz/confirm` with `release_mbid`: the MBID must belong to that Album's candidates. Exact validation covers the complete one-to-one Release/Release Track/Recording/Artist mapping, ordered credits/MBIDs, position, title, duration (2,000 ms tolerance), ISRC, and barcode. Extra or unmatched remote Tracks prevent confirmation. States are `confirmed`, `rejected`, and `conflict`; at most one candidate is confirmed per Album.
- `/albums/{id}/musicbrainz/candidates/{mbid}/reject`: rejects only that candidate. Rejecting an unselected candidate does not overwrite another Release's confirmed snapshot.
- `/albums/{id}/musicbrainz/refresh`: explicitly refreshes only the current verification's core responses. Search and supplementary variants are unchanged.
- `/albums/{id}/musicbrainz/purge`: explicitly purges this Album's links and derived verification. Raw versions shared by another Album remain intact.
- `/albums/{id}/musicbrainz/supplementary` with `entity_type`, exact `mbid`, and optional `refresh`: retains raw supplementary data without parsing supplementary fields into product data.

The production User-Agent is `MyBuddyMatt/<version> (https://github.com/LoomyBunny/my-buddy-matt)`. One shared serializer holds one in-flight call and spaces request starts at least one second apart. A transient request may be retried once within the same explicit run after `Retry-After`; cached transient responses also block earlier retries. Tests inject mocks and make no real outbound calls.

## Versioned raw cache and licensing

`musicbrainz_raw_responses` is keyed by `(provider, entity_type, mbid, request_variant, version)`. `musicbrainz_album_raw_responses` links each Album to the exact version it fetched. A linked version wins over newer global versions, so one Album's refresh cannot change another Album's offline result or provenance. New Albums can share a usable global version; every cache hit, including transient responses, is linked before return. Refresh creates a new version rather than overwriting a shared row. Purge deletes only orphaned versions.

Exact variants include `release-core-v1`, `recording-core-v1`, `artist-core-v1`, and supplementary counterparts. Name searches have no entity MBID: the MBID key is empty and a normalized-query SHA-256 is included in `release-search-v1:<hash>`.

Every row retains its raw body as a BLOB, source/final URL, fetch time, license class/URL, redirect state, modification notice, and JSON provenance. Successful responses have no expiry and remain until explicit refresh/purge. Definitive 404 responses expire after 24 hours. HTTP 429/503 and other transient failures honor `Retry-After` and never become permanent not-found results. Redirects are retained as `redirect` conflicts with `Location` provenance and are never followed inside curl or outside the shared throttle.

Core variants are CC0 1.0. Confirmed core Release/Release Track facts are stored in a derived core-only snapshot and exposed as product Metadata only in the `confirmed` state. Supplementary variants are accepted only for this noncommercial pilot under CC BY-NC-SA 3.0, with attribution and ShareAlike for distributed adaptations; commercial use needs separate permission. Supplementary tags/genres/ratings/annotations are never parsed into recommendations or displayed. `/credits` links both licenses, and per-Album views link sources and describe raw/derived modifications. No third-party images are cached or served, and Mix ranking/explanations/A/B behavior is unchanged.
