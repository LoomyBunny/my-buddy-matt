# MusicBrainz raw caching and supplementary data license

For the noncommercial pilot, we retain successful raw MusicBrainz responses until explicit User refresh or purge so later Metadata needs do not cause repeated requests. We explicitly accept CC BY-NC-SA 3.0 for supplementary data, including attribution, license/provenance metadata, and ShareAlike for distributed adaptations; commercial use requires separate permission, while core data remains CC0.

**Considered Options**: We rejected core-only caching because it could require repeating requests for supplementary fields later. We rejected automatic refresh crawling because outbound calls require explicit User initiation under ADR-0004.

**Consequences**: Cache entries are keyed by provider, entity, MusicBrainz ID, and request variant and retain source, fetch-time, license, and redirect provenance. Definitive not-found responses expire after 24 hours; transient 429/503 responses honor `Retry-After` and never become permanent not-found results. A persistent Credits page and per-Album verification details provide attribution, license links, sources, and modification notices. Tags, genres, ratings, and annotations may be cached but remain unused and undisplayed until separate work.
