# Local artwork

## Read-only resolution

`GET /artists/:id/artwork`, `/albums/:id/artwork`, and `/tracks/:id/artwork` resolve artwork on demand from the configured Music Library. There is no schema, artwork persistence, outbound client, or display-title file lookup. Candidate paths come from stored Track/Album/Artist relationships and Preferred Media Files. Audio and sidecars are opened read-only; raster MIME comes from magic bytes, and SVG/HTML or unsupported data is never served as artwork.

For each candidate Media File, same-directory sidecars are considered before embedded pictures. Album/Track stems are `cover`, `folder`, `front`, and `album`; Artist sidecars try `artist` and `band` first. Embedded Artist/Lead Artist/Band pictures receive priority within the embedded set. JPEG, PNG, WebP, GIF, and BMP are recognized. Missing, malformed, unsupported, truncated, timed-out, or budget-exhausted images reveal deterministic inline SVG placeholders. Images are decorative when adjacent text already names the entity.

The Track player may supply a displayed Album title solely as a fallback-placeholder hint, capped at 512 characters. Real raster artwork is still returned when that hint is long. If no artwork exists and the hint is empty/overlong, the endpoint returns HTTP 400 rather than covering the caller's inline SVG with a raw scanner-title SVG; the image error path preserves the inline fallback. Search/browse results use their displayed scanner names consistently.

## Bounds and overload behavior

Candidate SQL is limited to 16 Media Files and eight directories. An overlong Source is declined. Each directory enumeration is limited to 64 entries (512 across a request), and matching sidecar collection is limited to 16 candidates per directory (128 across a request). Paths are limited to 32 normal components and 4096 bytes. If enumeration or candidate collection overflows, the complete sidecar set for that directory is discarded rather than selecting a filesystem-order-dependent prefix; resolution then tries embedded artwork or the placeholder. Candidate ordering is explicitly sorted by stem, extension, lowercase name, and raw name.

One aggregate **64 MiB actual-read budget** and **5 second cooperative deadline** cover the whole resolution: all candidates, sidecar reads, and parser reads/seeks. The budget is not reset per file. A parser input window is capped at 16 MiB; reaching the end of a truncated window rejects the embedded result so a partial picture cannot become a valid response merely because its magic bytes remain intact. Parent filesystem operations check the deadline before and after each step; a permanently stuck kernel/NFS wait cannot be preempted by these cooperative checks.

Resolution has two process-local parser permits, at most eight unique jobs, and at most 32 total callers waiting. Identical Music-root/Source-kind/Media-File-path requests coalesce onto one job and result; placeholder text is not part of the resolution key. The resolver requires no AppState or schema change. A full waiter or unique-job queue returns a typed `Busy` error, which `serve_artwork` maps to **503 Service Unavailable** with `Retry-After: 1`. Normal missing/malformed/budget fallback remains a placeholder response.

## Containment and accepted local-writer risk

Relative paths reject absolute, parent, and non-normal components. Candidate audio, sidecars, and the Music root are canonicalized and must remain beneath the canonical Music root; the opened file must be a regular file. This rejects internal, external, and symlinked parent paths in normal operation.

**Accepted risk for the trusted local filesystem model:** the canonicalize-then-open check is not atomic against a local writer that swaps a checked path to a symlink between the check and reopen. The deployment model mounts Music read-only and trusts the local Host; eliminating this race would require descriptor-relative `openat`/`O_NOFOLLOW` containment and is deferred. Untrusted write access to the Music mount is outside the current threat model.

Sidecar-before-embedded ordering can allow generic Album art to mask Artist-specific embedded art. It is documented behavior, not an accidental integration change; changing that priority requires an explicit product decision and fixture coverage.

## Validation

`cargo test --offline --lib artwork::tests` covers MIME/magic validation, deterministic sidecars, embedded extraction, bounded seeks, parent/symlink rejection, aggregate byte/deadline limits, enumeration overflow, and queue limits. Full HTTP endpoint, app-shell, browser decoded-image/event behavior, deployment, live DB, and persistence validation remain separate checks.
