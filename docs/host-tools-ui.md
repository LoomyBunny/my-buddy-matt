# Host-tools information architecture and integration

## Information architecture

The primary sidebar is for listening and browsing: Home, Library, Search, Mixes, Recent, Artists, and Albums. Metadata, MusicBrainz, and Credits are no longer equal-weight primary links. A separate **Host tools & settings** link opens `/host-tools`, which groups:

- **Library Metadata** → `/metadata`;
- **MusicBrainz tools** → the existing `/albums` destination, where the Host explicitly chooses one Album and then opens `/albums/:id/musicbrainz`;
- **Data Credits** → `/credits`.

The Album picker remains the existing Album destination rather than introducing a second, unbounded album list or weakening the one-explicit-Album MusicBrainz flow. `static/app.js` marks `/host-tools`, `/metadata*`, `/credits`, and `/albums/:id/musicbrainz` as the secondary `host-tools` navigation section; ordinary Album and Track browsing remains in the User/browse sections.

## Progressive disclosure and offline behavior

- Bare `GET /metadata` renders concise issue counts and Review actions. It runs the aggregate summary query but **not** the detail query. Supplying `issue` or `after` explicitly requests the advanced coverage/provenance tables and the existing bounded detail view. Detail pages remain keyset-paginated at 25 Tracks, with at most six displayed Artist credits and three invalid-identifier examples per Track.
- `/metadata/corrections/:track_id` shows current values and plain-language section choices first. Native `<details>` elements reveal original/effective comparisons, raw identifier Tag observations, identifiers and conflicts, all four correction forms, sonic Enrichment notes, and the append-only newest-100 history. The page links to its Album for verification evidence and attribution. No scanner claim is added for raw per-file core Tags that are not retained.
- `/albums/:id/musicbrainz` shows a concise offline summary first. Native disclosures retain the complete baseline, conflicts/diagnostics, per-file raw Tag observations and hashes, original versus confirmed/effective evidence links, verification, candidate search/confirmation/rejection, refresh, supplementary cache, and source/license/modification attribution. Supplementary response fields remain unused and undisplayed.
- These disclosures use HTML rather than a new JavaScript framework. Content remains in the server-rendered Askama response, so opening a section works without a provider request and does not change the offline GET contract.

Default copy uses everyday listening/Host language. Precise terms such as Effective Metadata, Track Identity, MBID, quarantined imports, sonic Enrichment, and license provenance remain in the advanced sections.

## Destructive action and accessibility

The Album cache Purge form requires a native confirmation checkbox describing exactly what is deleted and what is preserved. HTML `required` constraint validation works without JavaScript, and the POST handler independently rejects a missing or incorrect `confirmation=purge` value with HTTP 400 before calling the purge service. The existing same-origin and expected-authority guard runs first and remains unchanged. No confirmation was added to ordinary reversible feedback.

All template table headers have `scope="col"` or `scope="row"` as appropriate. Host evidence tables use keyboard-focusable `.table-scroll` regions with horizontal overflow containment. Global `pre` styling wraps long content and contains horizontal overflow. Wide tables retain their content rather than being clipped by the page.

## Shell and playback integration

This workstream intentionally changes the shared files below because it owns the required base/navigation implementation in its isolated worktree:

- `templates/base.html`: retain the User/browse primary nav, the single secondary `/host-tools` link, and `data-nav="host-tools"` when integrating with the shell workstream.
- `src/routes.rs`: retain `GET /host-tools`, `HostToolsTemplate`, and `host_tools_page`; existing Metadata, correction, Credits, Album MusicBrainz, and guarded POST routes remain, with the purge form's independent confirmation check.
- `static/app.js`: retain active-section handling for Search/Host tools. Exact destinations use `aria-current="page"`; a highlighted parent section on a child page uses `aria-current="location"`. The playback workstream also owns this file, so integrate both changes rather than replacing one with the other.
- `static/styles.css`: retain the secondary-nav, container-responsive Host cards, disclosure, summary, table-region, and `pre` containment rules alongside shell/player styles.

Internal links on the Host pages, the Album → MusicBrainz link, breadcrumbs, Review actions, and pagination carry `hx-get`, `hx-target="#content"`, `hx-swap="outerHTML"`, and `hx-push-url="true"`. Correction and explicit MusicBrainz POST forms use the same persistent-player HTMX fragment path. Non-HTMX clients retain their existing rendered-response or redirect behavior. Purge additionally requires the native checkbox and independent `confirmation=purge` server validation before any deletion; unconfirmed requests fail even when sent with HTMX headers. No playback Session or Queue logic is changed by these forms.

Successful correction/provider POSTs rerender the full content template, so its native disclosures return to their default closed state while the notice remains visible. This matches the Host workstream's native-reload behavior but is a UX risk to validate: a follow-up should preserve the activated disclosure if maintainers require it.

No schema, migration, provider transport, recommendation, correction-policy, or playback-queue changes are part of this work.

## Focused verification

`tests/test_host_tools_ui.py` uses only the Python standard library and makes no requests. These source contracts check navigation grouping, summary/detail query gates, retained actions and evidence, no-JS/server-validated purge confirmation, exact-page versus section `aria-current`, container-responsive Host cards, table scopes/containment, and HTMX-ready internal links; they are not rendered Rust or browser proof:

```sh
python3 tests/test_host_tools_ui.py -v
python3 tests/test_playback_ux.py -v
```

Rendered Rust assertions were added to the existing Metadata, correction, app-shell, and MusicBrainz tests. They require the normal compiled Rust test harness; no long suite or browser run is part of this integration's routine checks. Existing browser-script selectors were updated to request `/metadata?issue=all#details`, reopen only the correction section being exercised, use the secondary Host-tools link for keyboard/scroll clearance, and submit rather than live-filter Artist searches. Those browser suites remain unrun here.
