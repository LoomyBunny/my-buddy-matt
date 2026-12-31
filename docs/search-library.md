# Search and Library browse

## Submit-based global Search

`GET /search?q=...` trims the query and rejects values over 200 Unicode characters. Blank queries render guidance rather than running a search. Matching uses `instr(lower(column), lower(?))` and prefix `substr` checks, so `%` and `_` are literal characters, not SQL wildcards. SQLite `lower()` and the Rust ranking helper provide ASCII-oriented case handling only; full Unicode casefolding is not claimed.

Direct Artist names and Album/Track titles precede Artist-expanded results. Exact, prefix, and substring relevance then apply with deterministic SQL tie-breakers. Global Album and Track expansion requires an available Preferred Media File. Album-title matches do not expand to their Tracks. Artists/Albums browse remains direct name/title-only; in particular, Albums browse does not use Artist expansion.

Best Matches are capped at six and repeat rows shown in the complete category sections. Direct/relevance groups are filled before lower-ranked groups. Diversity applies only inside an identical direct/relevance group and cannot displace a better match. Raw title and ID tie-breakers keep case-only ordering deterministic.

`artist_page`, `album_page`, and `track_page` are independent, 25 items each. Missing, zero, negative, malformed, and overflowing page values become page 1; positive out-of-range pages clamp to the last page. Generated links preserve the other categories' actual pages and percent-encode the query. Totals, ranges, and Previous/Next links come from the same bounded result page. Best Matches appear only when all three actual pages are page 1.

## Artists, Albums, and Library preview

`GET /artists?q=...&page=...` and `GET /albums?q=...&page=...` use the same 25-item pagination and clamping rules. Their shared form allows a blank submission so a filtered browse can be cleared. Global Search requires a query. Every form has an explicit action, query, visible label, input ID, and requiredness context; no template relies on an undefined top-level `query` field.

The Library Artist preview renders at most 25 rows and links to View all Artists with the total. **Scaling debt remains:** `load_library_data` still loads the full Artist table before truncating the preview, and the daily-Artist cache also starts from that full table. The preview cap does not solve backend memory/query scaling.

## HTMX state and focus

Search forms and pagination links own their pending/error live regions. Generic form handling and Track Feedback handling do not duplicate them. Request state is keyed by XHR and a generation counter. Only the latest successful full-`#content` search swap can focus its result announcement. Explicit `data-search-focus` hooks select the overall announcement for a new global Search, the activated category's own summary for Artist/Album/Track pagination, and the above-results summary for Artists/Albums browse; the overall total and below-row browse pager are not fallback targets for those actions. A valid hash anchor takes priority, followed by the intentional Search announcement, then the generic page H1/content. Small Feedback and scan fragments do not consume Search focus or change the document title, and initial load does not move focus.

`htmx:abort`, `htmx:sendAbort`, unsuccessful `afterRequest`, timeout, response, and network paths clear visible pending state idempotently. Superseded requests are aborted at the browser XHR layer and tracked as retired; a WeakMap also orders every full-content request. `beforeSwap` rejects late Search and older non-search navigation swaps so they cannot replace newer content, change the title, cancel the latest request, or focus stale results. This does **not** cancel database work already running inside Rust; server-side query cancellation remains a separate design question.

## Artwork in results

Best Matches and every category/browse row retain an inline deterministic SVG beneath a same-origin local artwork image. Best Match Tracks use their Album title for fallback initials, not their Track title. Artwork lookup uses stored entity IDs and Preferred Media File relationships, never display titles. Missing, malformed, unsupported, or failed images reveal the inline fallback.

## Verification boundary

`src/search.rs` contains in-memory SQLite ranking/pagination tests, including production-SQL literal wildcard cases and case-only Best Match ties. `tests/test_playback_ux.py` and `tests/test_host_tools_ui.py` are fast source contracts, not rendered or browser proof. `node tests/search_coordinator_test.mjs` executes the actual coordinator functions with fake XHR/DOM objects to check latest-focus, stale-swap, navigation, abort, and error behavior; it is not a real HTMX/browser integration test. Compiled Askama/Rust tests and real delayed-response browser tests remain required for template fields, ranking routes, pending/error/abort timing, stale-response suppression, focus, artwork decoding, and persistent-player behavior.
