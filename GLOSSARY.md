# my-buddy-matt

A self-hosted media streaming and recommendation app. A host runs an instance against a local media library and shares it with invited members.

## Language

**Instance**:
A single running deployment of the app, owned by one **Host** and serving one **Library**.
_Avoid_: Server, node

**User**:
An identity on an **Instance** that owns **Playback Sessions**, **Full Listens**, and **Mixes**. An Instance starts with one default User, the **Host**; later, Host and **Member** accounts are Users.
_Avoid_: Account, listener

**Host**:
The **User** who runs an **Instance**, owns its **Library**, and decides which **Members** are invited.
_Avoid_: Admin, owner

**Member**:
A **User** invited to an **Instance** by its **Host**, able to browse and stream its **Library**.
_Avoid_: Friend, guest

**Library**:
The collection of media files discovered in an **Instance**'s configured local folder.
_Avoid_: Catalog, collection

**Media File**:
A file inside a **Library**'s local folder, representing one encoding of a **Track** at a particular path. A **Track** may have multiple **Media Files**; Media Files are read-only inputs: the app never deletes, renames, rewrites, or retags them.
_Avoid_: Source file, asset, Track version

**Preferred Media File**:
The **Media File** selected to represent a **Track** for browsing and playback when multiple **Media Files** represent that **Track**.
_Avoid_: Canonical file, best file

**Tag**:
A key/value attribute embedded in a **Media File**, such as title, artist, album, or genre.
_Avoid_: ID3, embedded metadata

**Metadata**:
The descriptive attributes the app holds for a library item, assembled from its **Tags** and **Enrichment**.
_Avoid_: Info, details

**Enrichment**:
Derived data the app computes about a **Track** or **Media File** — normalized genres, sonic features, mood, lyric keywords — stored separately from the file. Sonic Enrichment is Track-level and sourced from the Track's **Preferred Media File**; only one active evaluation exists per Track.
_Avoid_: Analysis, processing

**Enrichment Queue**:
The **Host**'s ordered collection of explicitly selected **Enrichment Batches**, distinct from the **Playback Queue**.
_Avoid_: Playback Queue, automatic analysis queue

**Enrichment Batch**:
A bounded, explicit **Host** selection of **Track** IDs for sonic **Enrichment**, with a persistent outcome for every requested ID.
_Avoid_: Enrichment job, Library-wide analysis

**Enrichment Batch Item**:
The selection, source provenance, progress, and outcome for one requested **Track** ID within an **Enrichment Batch**.
_Avoid_: Analysis task, file job

**Metadata Correction**:
An explicit, source-provenanced **User** overlay for descriptive **Metadata**. It preserves the original **Media File**, **Track Identity**, history, and **Enrichment**; it is not an automatic repair or file retagging operation.
_Avoid_: Automatic repair, canonical retagging

**Effective Metadata**:
The per-**User** view assembled from scanner **Metadata**, **Enrichment**, and active **Metadata Correction** rows. Missing or cleared values remain unknown and neutral rather than becoming exclusion criteria.
_Avoid_: Canonical metadata, identity metadata

**Artist**:
The credited creator of a **Track** or **Album**.
_Avoid_: Performer, band, creator

**Album**:
A release grouping one or more **Tracks** by an **Artist**.
_Avoid_: Record, release

**Track**:
A single logical audio recording in a **Library**, belonging to an **Album** by an **Artist** and represented by zero or more available **Media Files**. A **Track** is retained even when none of its **Media Files** is available; in that state it is excluded from browsing and recommendations.
_Avoid_: Song, audio file, Media File

**Track Identity**:
The normalized combination of a **Track**'s title, **Album**, and ordered **Artist** credits. **Media Files** with the same **Track Identity** represent the same **Track**, regardless of path, encoding, or duration.
_Avoid_: Path identity, fingerprint identity, duration identity

**MusicBrainz ID (MBID)**:
An identifier assigned by MusicBrainz to an external music entity. MBIDs are advisory evidence for local **Artists**, **Albums**, and **Tracks** until explicitly verified; they do not replace **Track Identity**.
_Avoid_: MBID-based automatic merging

**Playback Session**:
A period of playback begun by a **User**'s explicit selection of a **Track**, **Album**, or **Mix** and ended by another explicit selection, a full browser reload, or exhaustion of the **Playback Queue** and any subsequent **Genre Continuation**. Auto-played Tracks belong to the same Session; HTMX navigation does not end it.
_Avoid_: Play Event, listening session

**Playback Queue**:
The fixed, Session-local sequence of **Tracks** formed when a **Playback Session** starts, with selected **Album** or **Mix** Tracks first and **Up Next** candidates afterward. An individual **Track** selected on its dedicated **Album** page instead queues that Track and the following Album Tracks only, without **Up Next** continuation. One bounded exhaustion refill may append previously unseen Tracks to other eligible Queues without reordering existing entries; a Session receives at most one refill, and a Track is not repeated within it. Any subsequent **Genre Continuation** is separate from this fixed Queue.
_Avoid_: Dynamic queue, endless queue

**Up Next**:
The ordered **Track** candidates eligible to follow another Track in a **Playback Queue**. The anchor Track and duplicates are excluded; selected context and already-queued Tracks are filtered without reordering the remaining candidates.
_Avoid_: Endless radio, dynamic recommendations

**Genre Continuation**:
Auto-played **Tracks** sharing normalized **Metadata** genre with the **Track** that exhausted a **Playback Queue**. It belongs to the same **Playback Session** and avoids repeats within a bounded recent-Track window, independently of **Up Next** and sonic **Enrichment**.
_Avoid_: Endless radio, sonic radio

**Prepared Up Next List**:
A bounded, persistent snapshot of **Up Next** candidates for one anchor **Track**, with scanner-generation and ranking-input provenance. Candidates sharing an **Effective Metadata** genre with the anchor lead the list; remaining slots are neutral global-order backfill, and an anchor with no known genre keeps the global-prefix fallback. Exhaustion refills append bounded continuations to the same snapshot. It is distinct from the active **Playback Queue** and may be ready, pending, unavailable, or stale.
_Avoid_: Saved Mix, server-held Session Queue

**Track Playback**:
One playback of a **Track** within a **Playback Session**, from its selection or auto-play until another Track begins or the Session ends. At most one **Full Listen** can be earned per Track Playback.
_Avoid_: Play Event, song play

**Track Skip**:
A **Track Playback** that ends before earning a **Full Listen**. Track Skips are not recorded; an explicit User skip advances to the next Track in the same **Playback Session**.
_Avoid_: Skipped Play Event

**Full Listen**:
An indication that a **Track Playback** has accumulated actual playback of at least 50% of the **Track**'s media duration. Repeated passages count; pauses, buffering, and seeks do not, and playback speed is measured as media content heard rather than wall-clock time.
_Avoid_: Complete play, position threshold

**Mix Play**:
A **Full Listen** attributed to a **Mix** when its **Track** belongs to that Mix and occurs in a **Playback Session** where the **User** selected that Mix. Listens outside the Mix and unrelated post-Mix recommendations do not count.
_Avoid_: Mix view, global Track-play derivation

**Recent**:
The **User**-facing listening history of earned **Full Listens**. The default flat view orders individual Full Listens by crossing time descending and Full Listen ID descending, with Track/Artist/listening context; multiple Full Listens from one **Playback Session** therefore appear as separate entries. The optional Session-grouped view (`?view=sessions`) instead orders Sessions by their latest Full Listen and groups their qualifying Tracks under the original manual selection. Dashboard **Continue Listening** uses the same flat default. Sessions without Full Listens and Track Skips are absent from both views.
_Avoid_: Recent Plays, Play Event history

**Mix Candidate**:
An ephemeral, unsaved generated playlist of **Tracks** shown to a **User**. Viewing or refreshing a Candidate saves nothing; Candidates are discarded when unused. Four daily kinds exist: Popular 30, Popular 90, Deep Cuts, and Discovery.
_Avoid_: Generated playlist, temporary playlist, draft Mix

**Mix**:
A saved, immutable snapshot of a **Mix Candidate**, created when the **User** first plays a Track from that Candidate. It stores its selection inputs (including sonic metadata and weights) and resulting track list; **Mix Plays** are attributed through **Playback Sessions**.
_Avoid_: Generated playlist, temporary playlist
