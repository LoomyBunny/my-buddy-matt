# MusicExtractor summary size and Enrichment wall-time measurements

- **Size fixture recorded:** 2026-12-30
- **ABBA timing run:** 2026-12-31
- **Scope:** one local FLAC; not recommendation quality or a representative Library-wide benchmark.

## Source and runtime

- Track: Cosmo Sheldrake — *Wriggle (Instrumental)*
- Media File: 26,963,000 bytes; SHA-256 `beeb1ef6a1bcbf2f2f75daddecb53db2b19700032d883200d2633870f073913a`
- Duration reported by Essentia: **271.586669921875 seconds** (about 4.53 minutes)
- Essentia: **2.1-beta6-dev**
- Essentia Git provenance: `v2.1_beta5-1389-g36ec3d92`
- Extractor: **music 2.0**
- Algorithm: default `essentia.standard.MusicExtractor`, which returned `(summary_pool, frames_pool)`

The aggregate output from the size fixture is preserved as [`music-extractor-summary.example.json`](music-extractor-summary.example.json). Its file SHA-256 is `e16cfd1c68295d53f5d653165a9180e72cc1ff63f4aacd032b9f1c9996c2af58`. The test suite reads this recorded output and checks the required descriptor paths, descriptor count, and compact size.

## Historical output-size measurement

| Output | Descriptors / values | Bytes |
|---|---:|---:|
| Summary pool, compact key-sorted JSON | 584 descriptors / 5,150 scalar values | **106,139** |
| Summary pool, indented JSON fixture | same data | **154,336** |
| Frames pool, indented JSON | per-frame data | **116,677,085** |

Compact JSON here means Python 3 `json.dumps` with UTF-8, sorted keys, no ASCII-only escaping, no NaN/Infinity, and separators `(',', ':')`. Python and Rust `serde_json` can format floating-point exponents differently, and default Rust parsing can shift a number by one ULP, so their compact byte sequences, exact objects, and hashes are not assumed to be identical. Each trust boundary independently enforces the byte limit, and database provenance always describes the exact Rust-serialized column value.

The frames output was measured to demonstrate why it must not be persisted; it is **not** included in the repository or imported by the app. The summary contains the required `lowlevel.mfcc.mean`, `lowlevel.spectral_centroid.mean`, `tonal.hpcp.mean`, `rhythm.bpm`, and `rhythm.danceability` paths and remains below the **204,800-byte (200 KiB)** application and database limit.

## Persistent-footprint audit correction

Parent #33's original approximately 6.2 GB summary estimate corresponds to one compact copy per Track. The current design also retains the complete indented sidecar under `/data/enrichment/output` for resume and provenance, while the importer stores compact summary JSON in SQLite. **If the measured fixture sizes were applied uniformly to every Track**, those two summary copies would give this scenario estimate:

`59,931 × (106,139 + 154,336) = 15,610,527,225 bytes` — approximately **15.61 GB decimal** across 59,931 Tracks.

This is a fixture-based scenario, **not a measured Library minimum or total**. One 4.5-minute Track does not establish every Track's descriptor count or serialized size, and Python and Rust compact bytes are not assumed identical. The scenario also excludes the mean embedding and its sidecar JSON, all other sidecar content, SQLite overhead, and retained old-source sidecars. New imports avoid a second raw embedding copy in SQL `provenance_json` by retaining only its BLOB byte count and SHA-256; the resumable sidecar still contains the original Enrichment payload. The historical approval below records the original estimate, not approval of this scenario. Any future whole-Library Enrichment run requires separate explicit maintainer review of measured persistent-data requirements; none is authorized here.

## Approved ABBA Enrichment wall-time measurement

A maintainer explicitly approved one local, single-track A/B measurement. The run used the existing pinned models and runtime, CPU only (`CUDA_VISIBLE_DEVICES=''`), read-only source audio, no live database, no network, and disposable outputs under `/tmp/opencode`. It did not perform a whole-Library run. The 120-second cap was not reached; total driver wall time was **65.168851 seconds**.

**Historical long-check gate:** the maintainer explicitly approved this single-track ABBA run and its 120-second cap. The separate large, direct data-impact rationale recorded at the time was parent issue #33's estimate of about **6.2 GB additional summary storage across 59,931 Tracks** (about 7.2 GB total new data). The audit correction above supersedes that storage estimate; it does not retroactively change the historical evidence or authorize a larger run. This check directly measured the per-Track summary bytes and CPU wall time and remained limited to one read-only Media File and disposable outputs.

The order was **v2 → v3 → v3 → v2** (ABBA) to reduce warm-cache and order bias. Enrichment wall time excludes process initialization; initialization and driver wall time are recorded separately. The source SHA-256 was identical before and after every run. Full machine-readable evidence is in [`music-extractor-abba-report.json`](music-extractor-abba-report.json).

| Run | Runner | Init seconds | Enrichment seconds | MusicExtractor seconds | Peak RSS bytes | Summary bytes |
|---|---:|---:|---:|---:|---:|---:|
| v2-first | 2 | 3.786881 | 10.770236 | — | 820,383,744 | — |
| v3-first | 3 | 1.030087 | 19.641426 | 9.006240 | 789,630,976 | 106,145 |
| v3-second | 3 | 1.030823 | 17.712865 | 8.495083 | 787,308,544 | 106,114 |
| v2-second | 2 | 0.919502 | 9.175664 | — | 788,791,296 | — |

### Result

| Measurement | Runner v2 | Runner v3 | Delta (v3 − v2) |
|---|---:|---:|---:|
| Median Enrichment wall time | **9.972950 s** | **18.677146 s** | **+8.704196 s / +87.278042%** |

The median MusicExtractor stage time in the two v3 runs was **8.750661 seconds**, close to the total median delta. All four runs returned `status: ok` with no errors. Both v3 runs produced **584 descriptors** and non-null summaries within the storage bound.

Summary compact sizes were **106,114–106,145 bytes**, with distinct hashes:

- v3-first: `7c9e679c442a34fa30b300ca3c90221bbc3316c8cd40b5e56f09b16710364ad4`
- v3-second: `e6df7599829acb73d272e15f7a74ed382cdc093f9a84ac1f5186d1a9e25a489e`

Therefore byte-deterministic summary output is **not** claimed, and the historical fixture is not expected to be byte-identical to every new run. Peak RSS is a process high-water mark; this small sample does not establish either a memory increase or decrease.

### Limitations

- One Track and two runs per version do not support a representative Library-wide timing or memory extrapolation.
- ABBA ordering reduces but does not eliminate warm-cache and system-load bias.
- This closes the issue's single-track wall-time measurement criterion; it is not a recommendation-quality evaluation or authorization for whole-Library Enrichment.
- Additional real pinned-model runs and any whole-Library run remain separate maintainer actions.
