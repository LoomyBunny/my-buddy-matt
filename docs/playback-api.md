# Playback Session, Full Listen, Recent, prepared Up Next, and local recommendation API

This is the contract consumed by the player (#15 and #21) and Recent/dashboard (#16). The domain invariants are defined in `GLOSSARY.md` and `docs/adr/0007-session-scoped-full-listens-and-fixed-auto-play.md`.

All routes currently act as the default Host User. Timestamps in requests are RFC 3339; the API normalizes them to UTC with millisecond precision (for example, `2026-12-25T10:00:00.000Z`). Client-generated Session and Track Playback IDs must contain 1–128 ASCII letters, digits, `-`, `_`, `.`, or `:`.

Track Playback IDs occupy one per-User namespace across Session starting playbacks (including skipped starts) and Full Listen path IDs. Reusing an ID in another Session or for another Track returns `409`. Later Full Listens in the same Session may and must repeat its original `starting_track_playback_id`.

## Persistence and migration

Migration `0007_playback_sessions.sql` drops `play_events` and creates:

- `playback_sessions`: the original manual selection, starting Track and Track Playback ID, start/creation timestamps, and an idempotency fingerprint.
- `track_full_listens`: one row per `(user_id, track_playback_id)`, with Track/Album/Media File audit snapshots, library and reported durations, accumulated listening evidence, position, first-crossing time, recording time, and request fingerprint.

Raw history is deliberately deleted, not converted into synthetic Sessions. Library rows, saved Mixes, immutable Mix Track snapshots, and Enrichment are preserved. A Session is inserted in the same transaction as its first qualifying Full Listen; there is no operation that stores an empty Session. Track Skips and nonqualifying playback are not stored. There is no server-persisted active Playback Queue table.

## Record a Full Listen

```http
PUT /api/playback-sessions/{session_id}/track-playbacks/{track_playback_id}/full-listen
Content-Type: application/json
```

```json
{
  "session": {
    "selection": { "kind": "album", "id": 42 },
    "starting_track_id": 100,
    "starting_track_playback_id": "01JYZ7M4E6M4F8Y3N7Y6Z6Q7XK",
    "started_at": "2026-12-25T09:00:00Z"
  },
  "track_id": 101,
  "duration_ms": 240000,
  "listened_ms": 120000,
  "position_ms": 125000,
  "crossed_at": "2026-12-25T09:02:00Z"
}
```

`selection.kind` is `track`, `album`, or `mix`.

- A Track selection must select the starting Track.
- An Album selection must exist and contain the starting Track.
- A Mix selection must belong to the User, and the starting Track must be a member of its immutable snapshot.
- `track_id` is the Track that earned this Full Listen. It can differ from the starting Track for auto-play. Reusing the starting Track Playback ID for a different Track is a conflict.
- `duration_ms` is the player-reported media duration and is retained as audit evidence. Validation uses the Library duration when it is positive, otherwise the reported duration. The qualifying threshold is `ceil(duration_ms / 2)`; `duration_source` records which duration was used.
- `listened_ms` is accumulated actual media content heard, excluding pauses, buffering, and seeks. Repeated passages count. `position_ms` is the final media position and cannot exceed the reported duration.
- `crossed_at` is the first qualifying crossing for this Track Playback and cannot be earlier than `started_at`. The server preserves that first value; browser accumulation and seek exclusion are player responsibilities (#15).

Responses:

- `201 Created` when the Full Listen and, if necessary, its Session are stored.
- `200 OK` for an identical retry, returning the original row and original `crossed_at` without adding a row.
- `400 Bad Request` for malformed IDs, timestamps, evidence, or selection/context mismatches.
- `404 Not Found` for a missing or unplayable Track, Album, or Mix.
- `409 Conflict` when a Track Playback ID already earned a Full Listen with a different Session or evidence, or a Session ID is reused with different manual-start metadata. Changing `crossed_at`, `listened_ms`, or other fingerprinted evidence on a retry is therefore rejected rather than overwriting the first crossing.
- `422 Unprocessable Entity` with error code `full_listen_threshold_not_met` when the evidence is below the qualifying threshold. No empty Session is stored.

The response contains `id`, `session_id`, `track_playback_id`, a Track DTO, `duration_ms`, `reported_duration_ms`, `duration_source`, `listened_ms`, `position_ms`, `crossed_at`, `recorded_at`, `is_autoplay`, `mix_id`, and `counts_toward_mix`. `is_autoplay` is derived by comparing the Track Playback ID with the Session's starting Track Playback ID. `counts_toward_mix` is true only when the Session selected that Mix and the listened Track belongs to its snapshot.

A distinct Track Playback can earn another Full Listen for the same Track; callback retries cannot.

## Save a Mix Candidate independently

```http
POST /api/mix-candidates/save
Content-Type: application/json

{ "generation_key": "2026-12-26:discovery:...", "track_id": 100 }
```

The Track must belong to the still-available ephemeral Candidate. The first save stores the immutable Mix and all Mix Track snapshots and returns `201` with `{ "mix_id", "generation_key", "created": true }`. An idempotent retry returns `200`, the same Mix ID, and `created: false`. Invalid, stale, cross-User, or non-member requests return `400`.

This operation is separate from Full Listen submission. It requires no raw `started` event and creates neither a Playback Session nor a Full Listen.

## Recent and audit queries

Recent has two representations of the same earned Full Listen rows. **The default is flat:** `/recent` and dashboard **Continue Listening** show individual Full Listens, so multiple qualifying Tracks from one Session are separate entries. **`GET /recent?view=sessions` is the optional grouped representation:** Sessions are ordered by their latest Full Listen and qualifying Tracks are nested under the original manual selection. This is a presentation choice only; Session attribution, Mix Play rules, and persistence are unchanged (see ADR-0007's 2026-12-31 amendment).

### Grouped Sessions (optional `?view=sessions`)

```http
GET /api/playback-sessions?limit=25&cursor=v1.123
GET /api/playback-sessions/{session_id}
```

The list returns only Sessions with at least one Full Listen, ordered by latest `crossed_at` descending and then latest Full Listen ID descending. `limit` defaults to 25 and must be 1–100. `cursor` is optional and opaque; pass back `next_cursor` unchanged. Do not construct cursors from Session IDs.

```json
{
  "sessions": [
    {
      "id": "client-session-id",
      "selection": { "kind": "album", "id": 42, "title": "Album", "url": "/albums/42" },
      "starting_track": { "id": 100, "title": "Start", "artist_names": "Artist", "url": "/tracks/100" },
      "starting_track_playback_id": "start-playback-id",
      "started_at": "2026-12-25T09:00:00.000Z",
      "created_at": "2026-12-25T09:02:00.000Z",
      "latest_full_listen_at": "2026-12-25T09:20:00.000Z",
      "full_listen_count": 3,
      "autoplay_full_listen_count": 2,
      "full_listens": []
    }
  ],
  "next_cursor": "v1.123",
  "has_more": true,
  "limit": 25
}
```

Each Session's `full_listens` array is ordered by `crossed_at`, then Full Listen ID. It includes only qualifying Tracks, so a skipped starting Track is absent while the original Album/Mix and starting-Track metadata remain intact. `autoplay_full_listen_count` counts qualifying Track Playbacks other than the starting one. `next_cursor` is null and `has_more` is false at exhaustion. Keyset pagination uses both timestamp and Full Listen ID, so equal timestamps do not cause duplicates or omissions. Continue until `has_more` is false; there is no silent 100-Session history cap.

The single-Session route returns the same Session object or `404`.

The server-rendered `GET /recent` page accepts the same `limit` and opaque `cursor` query parameters and defaults to 25 flat Full Listens ordered by `crossed_at` descending and Full Listen ID descending, including deterministic ties. `GET /recent?view=sessions` explicitly selects the grouped Session view. **Older** and **Newest** links preserve the selected view and pass `next_cursor` unchanged through HTMX. The dashboard's Continue Listening section previews five flat Full Listens with the same context and ordering; `/mixes` embeds no Recent history. Flat view renders Track title, Artist/Album/listening context, Manual start/Autoplay and optional Mix attribution, localized timestamps, and exact RFC 3339 values in its disclosure. Session view renders the original manual selection and starting Track, autoplay Full Listen counts, and a native expandable ordered list of qualifying Tracks. Sessions without Full Listens and Track Skips are absent from both representations.

### Flat Full Listen audit feed

```http
GET /api/full-listens?limit=25&cursor=v1.123
```

This uses the same limit/cursor rules and returns:

```json
{
  "full_listens": [],
  "next_cursor": null,
  "has_more": false,
  "limit": 25
}
```

Rows are ordered by `crossed_at` descending and ID descending. The default flat Recent page and dashboard Continue Listening consume this feed; `?view=sessions` consumes the grouped Session query above.

### Listening aggregates

- `GET /api/tracks/{id}/listening-stats` and `GET /api/albums/{id}/listening-stats` derive count, first/last Full Listen, and summed listening evidence from `track_full_listens`. First-ever milestones use `MIN(crossed_at)`; no raw callback flag is stored.
- `GET /api/mixes/{id}/play-stats` counts only Full Listens whose Session selected that Mix and whose Track belongs to that Mix. Outside listens and unrelated post-Mix recommendations add zero. Two qualifying member Tracks produce `Mix +2`.
- Popular 30, Popular 90, Deep Cuts, Discovery, recency windows, and genre profiles all read these Full Listen rows, never raw callback counts.

## Prepared Up Next lists (#20)

Successful local Library scans prepare bounded, ordered Up Next prefixes in app-owned SQLite. Preparation is local, deterministic, batched, and resumable; it makes no outbound provider requests and does not write Media Files, Track Identity, Full Listens, Playback Sessions, Mix Plays, saved Mixes, or Enrichment. The active Playback Queue remains client-held and is not these prepared lists.

### Read one Track's prepared list

```http
GET /api/tracks/{id}/up-next
```

A missing Track returns `404`. An existing Track returns `200` with one of four statuses:

- `ready`: `candidates` contains the stored prefix in position order. An empty array is a valid exhausted list, not missing data.
- `pending`: this anchor has not been processed in the current run.
- `unavailable`: the retained Track has no available Preferred Media File and was explicitly marked unavailable.
- `stale`: the stored list's scanner generation, ranker version, ranking date, weights, or ranking-input revision is no longer current. No candidates are returned.

```json
{
  "status": "ready",
  "anchor_track_id": 100,
  "candidates": [
    {
      "id": 103,
      "title": "Next Track",
      "artist_names": "Artist",
      "album_id": 43,
      "album_title": "Next Album",
      "duration_ms": 240000,
      "url": "/tracks/103",
      "audio_url": "/tracks/103/audio",
      "album_placeholder_svg": "<svg …>",
      "score": 0.73,
      "score_display": "0.730"
    }
  ],
  "provenance": {
    "scanner_generation": "64-character-content-hash",
    "ranker_version": "local-up-next-v3",
    "ranking_date": "2026-12-26",
    "input_fingerprint": "64-character-input-hash",
    "input_revision": 4,
    "prepared_at": "2026-12-26T10:00:00.000Z"
  },
  "current_provenance": {
    "scanner_generation": "64-character-content-hash",
    "ranker_version": "local-up-next-v3",
    "ranking_date": "2026-12-26",
    "input_fingerprint": "64-character-input-hash",
    "input_revision": 4,
    "prepared_at": null
  },
  "refill_run_id": 7,
  "refill_after_position": 24
}
```

`provenance` describes the stored list; `current_provenance` describes the current run and input revision. They differ for stale data. One SQLite read snapshot covers state, provenance, and candidates, so a concurrent rescan cannot mix rows from different runs. The read performs only prepared-header/item/cursor SELECTs and never invokes ranking. Application write transactions use `BEGIN IMMEDIATE` to prevent deferred read-to-write snapshot upgrades during concurrent preparation. The anchor is excluded at preparation time and storage enforces candidate uniqueness. Album/Mix/already-queued exclusions are applied as a stable filter by the playback consumer, without reordering the remaining stored candidates.

For a `ready` list, `refill_run_id` and `refill_after_position` pin the Session's single possible continuation to this immutable run and its exclusive prepared-list cursor. v3 list positions index the anchor's own total order (genuine shared-genre matches first, then neutral global-order backfill). A ready empty list uses cursor `-1`. Both fields are null for `pending`, `unavailable`, and `stale` responses. These credentials do not make a stale new read valid and are not a server-held Session Queue.

### Processing status and validity

```http
GET /api/up-next/status
```

The response includes `state`, `scanner_generation`, `ranker_version`, `ranking_date`, `input_revision`, `total_tracks`, `scored_tracks`, `score_cursor`, `ordered_tracks`, `order_cursor_track_id`, `completed_tracks`, `last_track_id`, `reused_tracks`, `candidate_limit`, `batch_size`, `order_ready`, `worker_token`, and `failure_message`. States include `pending`, `scanning`, `processing`, `completed`, `stale`, and `failed`. Scan completion and Up Next completion are separate: current per-Track lists can be read while later batches are still processing.

The scanner generation is a deterministic hash of the Library projection used by ranking, not a counter incremented at scan start. An unchanged restart/rescan therefore resumes or reuses the same run and preserves `prepared_at`. Changed Library content creates a new generation and explicitly fences old lists. New Full Listens and imported Enrichment increment the input revision in the same transaction as their own writes; idempotent Full Listen retries do not. Genre/history weight or UTC-date changes also make old data stale; Mix-only sonic/diversity weight changes do not affect prepared v3 ordering. A successful rescan prepares a new input revision; changing history does not start an unbounded automatic ranking loop.

`local-up-next-v3` persists a top-eight local genre profile and genre/history base scores in keyset batches. The worker materializes the global `(base_score DESC, Track ID ASC)` order in keyset batches too, checkpointing its score/Track cursor and position after every batch. It then snapshots each Track's Effective Metadata genres and materializes a per-genre base ordering once per run in a single fenced transaction. Anchor batches lead with **genuine matches** — Tracks sharing at least one effective normalized genre with the anchor — merged from only the first `candidate_limit + 1` rows of each shared genre in global `(base_score DESC, Track ID ASC)` order (the extra row absorbs the anchor's own prefix position), then fill remaining slots with **neutral backfill** from the global base order, skipping the anchor and the genuine matches already listed. Any single shared genre counts; unknown Metadata is neutral (unknown candidates appear only as backfill), and an anchor with no known genre keeps the global-prefix fallback. There is no full-Library Rust snapshot, per-anchor greedy rescan, per-anchor window query, or complete per-anchor ordering; storage grows with Track–genre pairs rather than anchors × Library. Unplayed Tracks receive zero local-history score (no count and no recency credit), while played-Track count/recency behavior is unchanged. This base ordering is deliberately versioned separately from `local-mix-v1`, which applies request-specific exclusions and anchored sonic/diversity transitions. Generation hashing is also keyset-batched. Scoring, ordering, genre, and anchor cursors persist independently, so restart resumes every phase without recomputing completed batches. Each scan/preparation attempt has a random worker token checked before run installation and by every fence, progress, and failure write; older overlapping attempts cannot adopt a newer cursor, double-count work, or fail a newer run. Completed-run read validity does not require token equality, so unchanged scans can reuse completed work only while every current list belongs to that run. Reinstalling an older A run after an intervening B run replays any overwritten anchor ownership from the persistent scoring/order checkpoints rather than trusting A's obsolete anchor cursor. Anchor queries use forced batch-first join order to avoid quadratic SQLite plans. The default candidate limit is 25 and the default batch size is 256. Tests can bound them with `MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT` and `MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE`; `MY_BUDDY_MATT_TEST_UP_NEXT_DELAY_MS` and `MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR` provide deterministic restart coverage, with `scoring-` and `order-` marking those phases separately from anchor gates.

### Exhaustion-only refill (#22)

```http
POST /api/playback-sessions/{session_id}/up-next/refill
Content-Type: application/json
```

```json
{
  "anchor_track_id": 100,
  "run_id": 7,
  "after_position": 24,
  "exclude_track_ids": [100, 101, 102],
  "queue_index": 2,
  "final_track_playback_id": "01JYZ7M4E6M4F8Y3N7Y6Z6Q7XK"
}
```

The player sends this request once, only after every entry in its ready Queue has played or been skipped. `run_id` and `after_position` must come from that Session's initial ready read. `exclude_track_ids` is the duplicate-free Session Queue in order, including selected context and skipped Tracks; IDs must be positive and the anchor must be first. `queue_index` must identify its final zero-based entry, and `final_track_playback_id` identifies that entry's Track Playback. The Session ID and Track Playback ID follow the same 1–128 character rule as Full Listen requests. Sessions without Full Listens need not exist in `playback_sessions`, because the active Queue remains client-held.

The service uses only the existing local SQLite run and its materialized base and per-genre orders. It performs no stateless recommendation request, production re-ranking, provider request, or Media File write. Before writing, it verifies that the original run/list is still current, the attested index is the final Queue entry, and every stored candidate through `after_position` is in the ordered exclusion set. A non-final index—including a fully populated Queue at index zero—or an inconsistent prefix returns `409` with code `up_next_not_exhausted` and prepares nothing. Candidates after the cursor are ignored for this consistency check so another Session may share later work without invalidating an identical retry. A missing anchor returns `404`; an old run, unavailable list, or otherwise incompatible snapshot returns `409` with code `up_next_not_ready`; malformed IDs/cursors return `400`.

The final index and Track Playback ID are structured **client exhaustion attestation**, analogous to player-reported Full Listen evidence. Queue membership alone is not consumption evidence, and the server does not independently verify media playback or Track Skips: those remain client-held under ADR-0007. The player's exhaustion transition is therefore the authority for when this endpoint is called; the server validates the attestation's shape and exclusion consistency rather than claiming independent proof of listening.

A successful response is:

```json
{
  "status": "ready",
  "session_id": "client-session-id",
  "anchor_track_id": 100,
  "run_id": 7,
  "candidates": [],
  "provenance": {
    "scanner_generation": "64-character-content-hash",
    "ranker_version": "local-up-next-v3",
    "ranking_date": "2026-12-26",
    "input_fingerprint": "64-character-input-hash",
    "input_revision": 4,
    "prepared_at": "2026-12-26T10:00:00.000Z"
  },
  "current_provenance": {
    "scanner_generation": "64-character-content-hash",
    "ranker_version": "local-up-next-v3",
    "ranking_date": "2026-12-26",
    "input_fingerprint": "64-character-input-hash",
    "input_revision": 5,
    "prepared_at": null
  },
  "after_position": 24,
  "next_position": 49,
  "prepared_count": 25,
  "reused_count": 0,
  "exhausted": false
}
```

The next batch is bounded by the run's existing `candidate_limit`. The service deterministically recomputes the bounded prefix of the anchor's total order (genuine shared-genre matches first in global `(base_score DESC, Track ID ASC)` order, then neutral global-order backfill) and appends the rows after the cursor, excluding the anchor and every requested Session Track from the response. The player independently applies the same stable exclusion/duplicate filter before appending. `next_position` is the last prepared-list position in the stored batch, before Session-specific response filtering. `exhausted` describes the remaining total order, not whether Session filtering happened to leave an empty response.

New candidate rows use the existing `up_next_candidates` table and append at their total-order indices, so existing rows are never reordered. `prepared_count` reports rows inserted by this call; `reused_count` reports rows already shared by another request. An identical request retry returns the same candidates and cursor with `prepared_count: 0`, and does not rewrite provenance. `up_next_lists.prepared_at` changes only when at least one row is inserted. Together with the unchanged run provenance, these rows are the durable refill progress/provenance record; no migration or Session Queue table is added. An unchanged restart/rescan reuses the completed run and these rows byte-for-byte.

Full Listens, feedback, and Enrichment can advance `current_provenance.input_revision` while playback continues. The refill deliberately remains pinned to the original run rather than re-ranking the active Queue. This exception does not change new prepared-read validity: those reads remain `stale`, and a newer scan/run rejects the old Session's refill. The response exposes both provenance values so this distinction is visible.

The browser stores one promise and an `AbortController` per Session. Repeated `ended`/skip events share the pending request. Existing Queue entries, index, and current Track do not change while it is pending. A valid nonempty result appends only unseen Tracks and then advances normally; an empty filtered result ends as exhausted. A new manual selection or full reload aborts and invalidates the old result by Session identity/generation. An already-received local transaction may finish and retain reusable shared work, but its late response cannot enter the new Session. HTTP errors and malformed responses end cleanly with visible status and no refill retry or polling loop. Full Listen submission and Recent retain their existing independent idempotency/retry behavior.

## Metadata-genre continuation

```http
POST /api/tracks/{anchor_track_id}/genre-continuation
Content-Type: application/json
```

```json
{
  "after_track_id": 100,
  "exclude_track_ids": [100, 101, 102]
}
```

This route is used only after the selected context, prepared Up Next prefix, and any permitted refill have been exhausted. It returns at most one playable Track sharing any scanner-normalized `track_genres` value with the anchor. Matching does not use sonic Enrichment genre scores or per-User genre corrections; display corrections are still applied to the returned DTO. Blank and `unknown` genres are neutral and never match one another. A Track must have a valid Preferred Media File join.

`after_track_id` is a non-negative exclusive keyset cursor. The player initializes it to the boundary Track ID and then uses each response's cursor. `exclude_track_ids` contains at most 50 positive, duplicate-free Track IDs; unknown IDs are harmless. The service checks each anchor genre through `track_genres_normalized(normalized_value, track_id)`, orders by Track ID, and stops at the first eligible row. If no row follows the cursor, it makes one wrap pass from ID zero while still excluding the cursor and recent Tracks. It never uses `ORDER BY RANDOM()` or sorts the Library. Excluded or unavailable rows can require advancing through index entries, so this is not a constant-time guarantee.

A successful response is:

```json
{
  "track": {
    "id": 103,
    "title": "Next Track",
    "artist_names": "Artist",
    "album_id": 43,
    "album_title": "Next Album",
    "duration_ms": 240000,
    "url": "/tracks/103",
    "audio_url": "/tracks/103/audio",
    "album_placeholder_svg": "<svg …>",
    "score": 0.0,
    "score_display": "0.000"
  },
  "anchor_track_id": 100,
  "matched_genres": ["rock"],
  "after_track_id": 103,
  "wrapped": false,
  "exhausted": false
}
```

`matched_genres` is the sorted intersection with the anchor. `wrapped` reports whether the wrap path was used. When no eligible Track remains, `track` is null, `matched_genres` is empty, `exhausted` is true, and the cursor is unchanged. Invalid cursors or exclusion windows return `400`; a missing anchor returns `404`; failures return a JSON error with `continuation_failed`.

The player pins the original boundary Track as the anchor for the entire phase, preventing genre drift. Its rolling history contains at most the last 50 started Tracks, including played and skipped Tracks, and both client and server reject repeats inside that window. Starting a continuation Track triggers one prefetch for the following Track. Natural ends, skips, and toggle retries share that request; late responses are fenced by Session identity/generation and aborted by a new manual selection or full reload. The visible Queue collapses to the current continuation Track so memory does not grow indefinitely, while the original Session selection and starting-Track attribution remain unchanged. Empty results end cleanly. A failed background prefetch does not interrupt healthy playback; the failure is presented at the boundary and is not retried automatically.

## Stateless local recommendations

This endpoint remains separate from prepared Up Next and is not used to construct player Queues (#21).

```http
POST /api/recommendations/local
Content-Type: application/json
```

```json
{
  "selection": { "kind": "mix", "id": 42 },
  "current_track_id": 100,
  "exclude_track_ids": [100, 101, 102],
  "limit": null
}
```

- `selection` and `current_track_id` follow the same context rules as Session creation. The current/starting Track must be playable (have a Preferred Media File).
- `exclude_track_ids` defaults to empty and must contain positive Track IDs. Duplicates are collapsed; unknown IDs are harmless. The server always excludes the current Track and the entire selected Track/Album/Mix context in addition to this list, preventing context/recommendation repeats even if the client omits an ID.
- `limit` must be a positive integer or null. Null or omission returns the complete post-context ordering in one response; there is no arbitrary maximum or `MIX_SIZE` truncation. A finite limit is applied after ranking, so it returns a prefix of the complete ordering for the same local inputs.
- Only playable Library Tracks are returned. Invalid input returns `400`; a missing context or unplayable/missing current Track returns `404`.

The response is:

```json
{
  "tracks": [
    {
      "id": 103,
      "title": "Next Track",
      "artist_names": "Artist",
      "album_id": 43,
      "album_title": "Next Album",
      "duration_ms": 240000,
      "url": "/tracks/103",
      "audio_url": "/tracks/103/audio",
      "album_placeholder_svg": "<svg …>",
      "score": 0.73,
      "score_display": "0.730"
    }
  ],
  "returned_count": 1,
  "total_matching": 1,
  "exhausted": true,
  "ranking_profile": {
    "name": "local-mix-v1",
    "theme": "rock",
    "history_window": "all_time",
    "ranking_date": "2026-12-26",
    "anchor_track_id": 100
  }
}
```

`total_matching` is the number of playable, non-excluded Tracks before applying `limit`. `exhausted` is true when every matching Track was returned, including the empty case; it is false when a finite limit leaves more Tracks. Track DTOs are in queue order and include all metadata and the direct audio URL needed by the player.

The `local-mix-v1` profile uses only local SQLite state: the existing all-time Full Listen genre profile, all-time Full Listen count/recency, configured genre/history/sonic/diversity weights, and greedy adjacent sonic transitions with Artist/Album penalties. The current Track anchors the first transition. Recency is evaluated at UTC midnight on `ranking_date`, and Track ID is the deterministic tie-breaker, so identical local state and configuration produce identical ordering and scores throughout that UTC day. The endpoint performs no outbound calls and writes no Session, Full Listen, Candidate, or Queue state.

### Fixed client-held Queue procedure for #21 and #22

1. At manual Session start, synchronously capture and stably de-duplicate the selected Track, ordered Album, or saved Mix context. Start the first Track's `src`/`load`/`play` in the original User-action call stack with that context as the immediate Queue. Individual Track controls outside the dedicated Album page, including Candidate and saved-Mix Track buttons and Replay, supply a one-Track context. An individual Track button on the dedicated Album page instead supplies that Track and the following Album Tracks in displayed order, without earlier Tracks or wraparound, then enters Genre Continuation at the Album boundary; dedicated Album/Mix controls supply their full ordered context.
2. After selected playback is dispatched for a Session with Up Next enabled, make one `GET /api/tracks/{starting_track_id}/up-next` read for that manual Session. The player does not call `/api/recommendations/local`, rank Tracks, or construct a stateless recommendation ordering. The player's `data-up-next-state` is `loading` while this initial read is outstanding. Dedicated-Album-page individual Track continuation instead sets `data-up-next-state` to `disabled` and makes no Up Next read; its final Album Track enters Genre Continuation.
3. For a valid `ready` response with the matching anchor, stably filter the anchor, all selected-context and already-queued Track IDs (including skipped Tracks), and candidate duplicates. Append the remaining candidates in stored order without reloading the current Track or reordering existing entries, then set `data-up-next-state` to `ready`. A ready empty array is valid. Responses belonging to a newer, exhausted, or otherwise inactive Session are ignored.
4. Missing, pending, unavailable, stale, malformed, and failed reads set `data-up-next-state` to `fallback` and retain the already-playing context: one Track for an individual selection outside the dedicated Album page, or only the existing Album/Mix context for a dedicated selection. There is no ranking fallback, request retry loop, or exhaustion refill for these fallback Sessions. Dedicated-Album-page individual Track continuation does not enter this fallback path because it never reads Up Next. Exhausting any of these context-only fallbacks enters Genre Continuation rather than making a ranking request.
5. Before exhaustion, skips, auto-play, HTMX navigation, and Full Listens issue no refill/recommendation requests and do not reorder existing Queue entries. At exhaustion of a ready Queue with refill credentials, the player enters `data-queue-state="refilling"` and `data-up-next-refill-state="pending"`, then makes the single request documented above. Repeated events share it. Existing entries and the current Track remain fixed while pending.
6. A valid refill response stably filters every Session Track and duplicate, appends the remainder in response order, sets refill state to `ready`, and advances to the first appended Track. Empty results set refill state to `exhausted` and enter Genre Continuation. Failure sets refill state to `failed`, preserves the final content sample/history, shows an error, ends cleanly, and never retries the refill or enters Genre Continuation. A Session that already used its refill enters Genre Continuation at its next exhaustion instead of requesting another batch.
7. Full Listens may make future prepared reads stale, but do not re-rank the active Queue or its Session-pinned refill. Replay starts a fresh manual Track Session and may make one new prepared read/refill. A new manual selection or full browser reload ends the old Session, aborts its pending refill, and ignores late results.
8. After every selected/prepared boundary is exhausted, Genre Continuation uses the route above with the final Track as its pinned anchor and a rolling 50-Track exclusion window. It does not call prepared Up Next, refill, or `/api/recommendations/local`. The player prefetches one candidate during continuation playback, shares pending requests across repeated boundaries, independently filters recent IDs, and stops on an empty result or visible failure. A new manual selection or full reload aborts this phase and resets its window.

The server deliberately does not store this active Queue or Genre Continuation history.

## Playback-preserving navigation and Queue visibility

Ordinary internal links and forms use the existing Askama/HTMX fragment pattern, so they do not remount the player or end the active Session. `#content` is the explicit HTMX history element: cache hits and cache-miss responses replace only its contents, never the sibling player, audio elements, client Session, or Queue. Legacy body snapshots are discarded once. Raw history cache-miss XHRs carry a navigation generation and a capture-phase load guard, so an aborted or out-of-order response cannot install stale content, titles, or focus after newer navigation. HTMX POST actions render the updated fragment directly; non-HTMX POST clients retain their existing redirect behavior. External attribution links remain ordinary external navigation. Dashboard Daily Mix cards link to stable `/mixes?candidate={kind}#mix-candidate-{kind}` Candidate URLs, and hash navigation focuses the target after an HTMX swap or history restore rather than the generic page H1.

The selected Candidate detail and saved-Mix detail own **Play Mix** controls that synchronously capture their complete rendered Track context in order before any prepared Up Next append. Candidate summary cards expose only Open Mix and a first-Track trigger; they do not offer a context-incomplete Play Mix button. Individual Candidate and saved-Mix Track buttons remain Track-only selections. An unsaved Candidate Play Mix starts audio immediately with a provisional first-Track selection, but its Session selection is not fingerprint-final until confirmed, ready media playback has triggered the Candidate save and that save has returned a valid immutable Mix ID. Qualifying Full Listens during a slow save retain their first-crossing evidence in a Session-local pending list; no Full Listen is submitted as either Track or Mix while the save is unresolved. Success adopts the saved Mix before releasing pending listens in Queue order, including later Queue Tracks. Saved Candidates and immutable Mixes bypass this gate.

A Candidate save failure (including exhaustion of its initial attempt plus two automatic retries for network/5xx failures) never pauses or replaces audio. The persistent player shows the accessible alert **“Mix not saved; listening history paused”** and a **Retry** control. Listens that crossed while unresolved are marked **unrecorded** and are not backfilled after Retry. Further listens remain blocked while failed or retry-pending. Retry success adopts the saved Mix before any later Full Listen, including later Queue Tracks, and a persistent status explains that earlier Full Listens remain unrecorded. Individual Candidate Track saves are independent: they retain intentional Track attribution and do not pause history or show the dedicated Play Mix warning. Candidate saving still occurs only after confirmed, ready media playback, never merely from viewing or clicking a control with failed/blockable audio.

The persistent player's native **Up Next** disclosure renders only the upcoming entries in the existing client-held Session Queue. It remains available in the desktop player and the compact player's expanded Details layout. Prepared appends, skips, auto-play, refills, Genre Continuation, and new selections update that view without creating a server-held Queue or changing playback order. A ResizeObserver plus explicit player/Queue updates maintains `--player-height`, including an open Queue, so main/sidebar clearance follows the measured player. Track controls have Track/Artist/context-specific accessible names; the current row exposes its loading/playing/paused/ended/error state visually and through `aria-current` plus a described state label. Album context controls are labeled **Play Album**, **Play from here**, and **Play Mix** as appropriate.
