# my-buddy-matt

A self-hosted media streaming and recommendation app. A host runs an instance against a local media library and shares it with invited members.

## Language

**Instance**:
A single running deployment of the app, owned by one **Host** and serving one **Library**.
_Avoid_: Server, node

**User**:
A listener identity on an **Instance** that owns **Play Events** and **Mixes**. An instance starts with one default User, the **Host**; later, Host and **Member** accounts are Users.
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

**Play Event**:
A recorded interaction between a **User** and a **Track** — started, progress, completed, or skipped — with its timestamp and playback position expressed as a percentage of the **Track**'s duration.
_Avoid_: Listen, scrobble

**Full Listen**:
A logical indication that a **User** has heard at least 50% of a **Track**. Two related but distinct measurements exist: the `full_listen` column on a **Play Event** marks the *earliest-ever* qualifying event (a one-time milestone — "have I ever fully heard this?"), while Mix eligibility counts *every* qualifying **Play Event** in a time window (a frequency — "how many times have I fully heard this recently?"). Both derive from the same threshold: `position_ms * 2 >= duration_ms`.
_Avoid_: Complete play

**Mix Candidate**:
An ephemeral, unsaved generated playlist of **Tracks** shown to a **User**. Viewing or refreshing a Candidate saves nothing; Candidates are discarded when unused. Four daily kinds exist: Popular 30, Popular 90, Deep Cuts, and Discovery.
_Avoid_: Generated playlist, temporary playlist, draft Mix

**Mix**:
A saved, immutable snapshot of a **Mix Candidate**, created when the **User** first plays a Track from that Candidate. Stores its selection inputs (including sonic metadata and weights) and its resulting track list. Subsequent **Play Events** on Tracks in the Mix associate with it.
_Avoid_: Generated playlist, temporary playlist
