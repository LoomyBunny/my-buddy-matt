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
A file inside a **Library**'s local folder. Media files are read-only inputs: the app never modifies them.
_Avoid_: Source file, asset

**Tag**:
A key/value attribute embedded in a **Media File**, such as title, artist, album, or genre.
_Avoid_: ID3, embedded metadata

**Metadata**:
The descriptive attributes the app holds for a library item, assembled from its **Tags** and **Enrichment**.
_Avoid_: Info, details

**Enrichment**:
Derived data the app computes about a **Media File** — normalized genres, mood, sonic features, lyric keywords — stored separately from the file.
_Avoid_: Analysis, processing

**Artist**:
The credited creator of a **Track** or **Album**.
_Avoid_: Performer, band, creator

**Album**:
A release grouping one or more **Tracks** by an **Artist**.
_Avoid_: Record, release

**Track**:
A single playable audio recording in a **Library**, belonging to an **Album** by an **Artist**.
_Avoid_: Song, audio file

**Play Event**:
A recorded interaction between a **User** and a **Track** — started, progress, completed, or skipped — with its timestamp and playback position.
_Avoid_: Listen, scrobble

**Full Listen**:
A **Play Event** that reaches at least 50% of the **Track**'s duration.
_Avoid_: Complete play

**Mix**:
A saved, generated playlist of **Tracks** built from a theme, request, or tag query, storing its selection inputs (including sonic metadata) and its resulting track list. A Mix may be branched from another Mix.
_Avoid_: Generated playlist, temporary playlist
