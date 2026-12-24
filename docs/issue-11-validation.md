# Issue #11 bounded real-corpus validation

## Status and scope

This is a validation report, not a production deduplication implementation or a rollout decision.

- Issue: https://github.com/LoomyBunny/my-buddy-matt/issues/11
- The NAS mount `/mnt/nas-music` was accessed read-only. No Library-wide audio scan or hash was performed.
- Temporary harnesses, derivatives, and output were kept under `/tmp/opencode`; no `sudo` or system-package installation was used.
- No production deduplication, canonicalization, Play Event migration, source-code change, test change, migration, issue-tracker change, or commit was performed as part of this validation.
- The real-file fingerprint harness used **Symphonia 0.5.5** and **chromaprint-next 0.1.0**, release mode on x86_64. Symphonia 0.6.1 was also checked, but the 0.5.5 harness did not compile against its changed API; no 0.6.1 real-file result is claimed below.

## Executive findings

1. **The exact-hash pass meets a lazy/bounded interpretation of “fast” for the measured candidate set, conditionally.** Four candidate pairs/eight files (296,478,818 bytes) took 840.006 ms on the first measured run and approximately 175 ms on each subsequent warm run. Lazy size-based candidate generation took 0.513 ms. This is not a whole-Library startup benchmark.
2. **Album 8173's reported pair is real and byte-identical.** Both 36,413,703-byte FLAC files have SHA-256 `bbbd840ada9c60ca216c41454c2fb57ce76deb7830a77de954850d600ad420a9`.
3. **FLAC and MP3 fingerprinting worked on the sampled real files when MP3 gapless handling was enabled.** With gapless handling disabled, MP3 decoded duration and fingerprints diverged from the FLAC/reference results. Opus decoding failed in Symphonia 0.5.5. AAC/M4A decoded but had a priming/duration discrepancy and is not cleared for matching.
4. **The controls do not establish production matching accuracy.** Exact raw-fingerprint equality would reject all four tested same-track lossy pairs, while bit-level comparison separated the tested same-track pairs from three negative controls. There are too few controls to estimate false-match or false-negative rates.
5. **License and architecture checks are not complete.** Symphonia is MPL-2.0; chromaprint-next is `MIT AND LGPL-2.1-or-later`, including an LGPL resampler. A containerized linux/amd64 build and runtime smoke test succeeded. linux/arm64 was not built or run because the available image/target/emulation prerequisites were absent.

## 1. Bounded real-corpus sample

The issue supplied these two album-8173 paths:

```text
/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac
/mnt/nas-music/processed music/Creed/Human Clay (1999)/Creed - Human Clay - 01 - Are You Ready.flac
```

The following read-only inspection and hash commands were run:

```bash
stat --printf='%n\n  size=%s bytes mode=%A mtime=%y\n' '/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac' '/mnt/nas-music/processed music/Creed/Human Clay (1999)/Creed - Human Clay - 01 - Are You Ready.flac'
sha256sum '/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac' '/mnt/nas-music/processed music/Creed/Human Clay (1999)/Creed - Human Clay - 01 - Are You Ready.flac'
```

Result: both files were 36,413,703 bytes and both hashes were:

```text
bbbd840ada9c60ca216c41454c2fb57ce76deb7830a77de954850d600ad420a9
```

Additional bounded samples were read from these known directories, not discovered by a Library walk:

- `Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac`
- `FreshSunday - Above The Noise - 2005 [b320]/FreshSunday - 01 - Not A Ghost.mp3`
- `FreshSunday - Above The Noise - 2005 [v0]/FreshSunday - 01 - Not A Ghost.mp3`
- `Freshsunday - Above The Noise (2005) [FLAC]/02 - FreshSunday - Melody Sings.flac` (negative control)
- `Dejalum - Singularities (2024) WEB FLAC/01 - Pure mathematician.flac`
- `Dejalum - Singularities (2024) WEB 320/01 - Pure mathematician.mp3`

A bounded format search was also run:

```bash
find /mnt/nas-music/downloads -maxdepth 3 -type f \( -iname '*.opus' -o -iname '*.ogg' -o -iname '*.m4a' -o -iname '*.aac' -o -iname '*.wav' \) -print -quit
```

It returned no path. This only covers that directory at that depth; it is not evidence that the NAS has no Opus or other formats elsewhere.

## 2. Exact SHA-256 and lazy candidate benchmark

### Scope and method

The benchmark used the first four FLAC tracks from each of the two exact album-8173 directories: eight files, four pairs, 296,478,818 bytes total. It did not traverse the Library.

Two lazy candidate generators were measured separately:

- **Size-only:** `stat` each path and yield pairs with an already-seen size.
- **Metadata:** run `ffprobe` for title/artist/album on the same eight files, normalize those fields, and lazily yield pairs with the same normalized key. The `ffprobe` extraction and the subsequent normalization/grouping were timed separately. This is an external-metadata benchmark, not a Symphonia metadata benchmark.

Exact hashing streamed each file in 1 MiB chunks through Python `hashlib.sha256`. Each run hashed each of the eight files once.

Commands:

```bash
python3 /tmp/opencode/validation/hash_benchmark.py
python3 /tmp/opencode/validation/metadata_candidates.py
```

The benchmark scripts were temporary files; their scope and method are stated here so the results do not depend on those files remaining available.

### Measured results

| Measurement | Result |
|---|---:|
| Files / candidate pairs | 8 / 4 |
| Bytes hashed per run | 296,478,818 |
| Lazy size-based candidate generation | 0.512843 ms |
| `ffprobe` metadata extraction for eight files | 351.303287 ms |
| Lazy normalized metadata grouping after extraction | 0.120484 ms |
| SHA-256 run 1 | 840.006 ms; 336.6 MiB/s |
| SHA-256 run 2 | 174.781 ms; 1,617.7 MiB/s |
| SHA-256 run 3 | 174.869 ms; 1,616.89 MiB/s |

The first run is not proven to be a cold-cache measurement; the later runs were warm. All four pairs had equal hashes in the final run. The four distinct hashes were:

```text
01 Are You Ready?: bbbd840ada9c60ca216c41454c2fb57ce76deb7830a77de954850d600ad420a9
02 What If:       75e49f3812c597525a22b0650744c96b58ba80dc2bf4e58d2f479eac73cf795e
03 Beautiful:     1c4d704f102324bdca81b5fdd04d9f6e50a561ac45af388fc48fbf2001a3db34
04 Say I:         e2c72ba0f7fee6a7ad8e2d4ef191f2e3f56e99036c715a832fdfdcad21a19ee0
```

### Interpretation and extrapolation limit

For an explicitly bounded candidate set, with lazy candidate generation and a persistent hash cache, the measured exact-hash pass is fast enough to be a candidate validation pass. It does **not** justify hashing the full Library at startup.

No whole-Library time estimate is made: the Library's total candidate bytes, candidate count, metadata availability, cache state, network behavior, and concurrent workload were not measured. In particular, the 351 ms `ffprobe` pass covered only eight files and must not be multiplied into a Library-wide estimate. A future benchmark must report candidate bytes and counts, cold and warm runs, metadata extraction through the actual implementation, memory use, and concurrency.

## 3. Symphonia + chromaprint-next real-file results

### Harness configuration

The temporary Rust harness used:

- Symphonia `0.5.5` with `flac`, `mp3`, `ogg`, `vorbis`, `pcm`, `wav`, `isomp4`, `aac`, and `alac` features.
- `chromaprint-next 0.1.0`, whose library name is `chromaprint`.
- `Algorithm::default()` (Test2).
- `FormatOptions { enable_gapless: true, ..Default::default() }` for the primary results.
- Full-file decode, interleaved PCM conversion to `i16`, streaming fingerprint input, and raw fingerprint output.

Build command:

```bash
CARGO_HOME=/tmp/opencode/cargo-home CARGO_TARGET_DIR=/tmp/opencode/validation/target cargo build --release --manifest-path /tmp/opencode/validation/Cargo.toml
```

The primary eight-file command was:

```bash
/tmp/opencode/validation/target/release/nas-validation '/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac' '/mnt/nas-music/processed music/Creed/Human Clay (1999)/Creed - Human Clay - 01 - Are You Ready.flac' '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac' '/mnt/nas-music/FreshSunday - Above The Noise - 2005 [b320]/FreshSunday - 01 - Not A Ghost.mp3' '/mnt/nas-music/FreshSunday - Above The Noise - 2005 [v0]/FreshSunday - 01 - Not A Ghost.mp3' '/mnt/nas-music/Dejalum - Singularities (2024) WEB FLAC/01 - Pure mathematician.flac' '/mnt/nas-music/Dejalum - Singularities (2024) WEB 320/01 - Pure mathematician.mp3' '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/02 - FreshSunday - Melody Sings.flac'
```

All eight rows had `ok=true` and `decode_errors=0` with gapless handling enabled.

| Sample | Codec | Declared/decoded seconds | Fingerprint items | Elapsed ms* |
|---|---|---:|---:|---:|
| Creed downloads track 01 | FLAC | 285.133333 / 285.133333 | 2,281 | 359 |
| Creed processed track 01 | FLAC | 285.133333 / 285.133333 | 2,281 | 337 |
| FreshSunday track 01 FLAC | FLAC | 219.520000 / 219.520000 | 1,752 | 261 |
| FreshSunday track 01 b320 | MP3 | 219.520000 / 219.520000 | 1,752 | 312 |
| FreshSunday track 01 v0 | MP3 | 219.520000 / 219.520000 | 1,752 | 305 |
| Dejalum track 01 FLAC | FLAC | 377.142857 / 377.142857 | 3,025 | 440 |
| Dejalum track 01 320 | MP3 | 377.142857 / 377.142857 | 3,025 | 535 |
| FreshSunday track 02 FLAC (negative) | FLAC | 254.520000 / 254.520000 | 2,034 | 286 |

\* Elapsed time includes Symphonia decode, PCM conversion, and fingerprint generation; it is not an exact-hash measurement and is not a production benchmark.

### Matching and negative controls

The comparison metric below is a zero-shift bit Hamming distance:

```text
sum(popcount(left_word XOR right_word)) / (32 * min(left_length, right_length))
```

It is a validation metric, not a production Chromaprint matching algorithm or a tuned threshold.

| Control | Raw arrays exactly equal? | Bit Hamming distance | SimHash values |
|---|---|---:|---|
| Creed exact duplicate pair | Yes | 0.000000 | 3691816295 / 3691816295 |
| FreshSunday FLAC vs b320, same track | No | 0.000963 | 4252017958 / 4252017958 |
| FreshSunday FLAC vs v0, same track | No | 0.002105 | 4252017958 / 4252017958 |
| FreshSunday b320 vs v0, same track | No | 0.002247 | 4252017958 / 4252017958 |
| Dejalum FLAC vs 320, same track | No | 0.000961 | 672440423 / 672440423 |
| FreshSunday track 01 vs track 02, negative | No | 0.489013 | 4252017958 / 1834007846 |
| Creed track 01 vs FreshSunday track 01, negative | No | 0.503799 | 3691816295 / 4252017958 |
| FreshSunday track 01 vs Dejalum track 01, negative | No | 0.504370 | 4252017958 / 672440423 |

The installed `fpcalc 1.5.1` was used as an additional reference, not as a replacement for the Rust test. Commands used included:

```bash
fpcalc -length 1000 -raw '/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac'
fpcalc -length 1000 -plain '/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac'
```

With gapless handling enabled, Rust-vs-`fpcalc` bit Hamming distances were approximately:

- Creed FLAC: 0.0000411.
- FreshSunday FLAC: 0.00001784; b320 MP3: 0; v0 MP3: 0.00007135.
- Dejalum FLAC: 0.00003099; 320 MP3: 0.
- FreshSunday negative track: 0.00032264.

### Gapless and duration coverage

The first primary run used Symphonia 0.5.5's default `enable_gapless=false`. For FreshSunday track 01:

- FLAC decoded duration: 219.520000 seconds.
- MP3 decoded duration: 219.559184 seconds, a 0.039184-second / 1,728-frame difference.
- Rust MP3-vs-`fpcalc` bit Hamming distance was about 0.03025 (b320) and 0.03059 (v0), despite equal SimHash values.

After setting `enable_gapless=true`, both MP3s decoded to 9,680,832 frames / 219.520000 seconds, matching FLAC, and the b320 Rust fingerprint matched `fpcalc` bit-for-bit. This makes gapless handling a required validation gate for MP3, not an optional detail.

For the eight primary real files with gapless handling enabled, Symphonia's declared and decoded durations matched in the table above. That statement is limited to those files and to Symphonia's post-gapless duration metadata; it is not a universal duration-coverage guarantee.

### False-match and false-negative findings

- **Observed exact-comparison false negatives:** all four tested same-track lossy pairs had different raw fingerprint arrays despite low bit Hamming distances. An exact raw-array equality rule would therefore reject them.
- **Observed negative controls:** the three tested different-track/artist pairs had zero-shift bit Hamming distances of 0.489013, 0.503799, and 0.504370; none was near the exact-duplicate/same-track range.
- **Not measured:** production false-match rate, false-negative rate, optimal alignment, threshold, behavior on short/silent files, generic or missing tags, distinct releases with similar audio, or SimHash collisions. SimHash is only 32 bits and is not sufficient evidence of identity.
- Unresolved matches must remain separate with diagnostics; this harness did not implement or validate canonical aliases or Play Event preservation.

## 4. Format and Opus coverage

The native sample covered FLAC and MP3. To supplement it without writing to the NAS, 30-second derivatives were made under `/tmp/opencode/validation/formats` from the real FreshSunday FLAC:

```bash
ffmpeg -v error -y -i '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac' -t 30 -c:a libopus -b:a 128k /tmp/opencode/validation/formats/sample.opus
ffmpeg -v error -y -i '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac' -t 30 -c:a libvorbis -q:a 5 /tmp/opencode/validation/formats/sample.ogg
ffmpeg -v error -y -i '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac' -t 30 -c:a aac -b:a 192k /tmp/opencode/validation/formats/sample.m4a
ffmpeg -v error -y -i '/mnt/nas-music/Freshsunday - Above The Noise (2005) [FLAC]/01 - FreshSunday - Not A Ghost.flac' -t 30 -c:a pcm_s16le /tmp/opencode/validation/formats/sample.wav
```

These are derived test fixtures, not additional native-corpus samples.

| Format | Symphonia 0.5.5 result | Duration/coverage finding | Reference comparison |
|---|---|---|---|
| Opus | Probe found codec `4101`; decoder failed: `unsupported feature: core (codec):unsupported codec`; zero decoded frames | 0% decoded coverage of the 30.0065-second probe duration | `fpcalc` produced 221 fingerprint items; Rust did not |
| Ogg Vorbis | Success; 221 items; zero decode errors | 30.000000 seconds decoded/declared | Rust vs `fpcalc`: 0 bit Hamming distance; Rust source-prefix vs Ogg: about 0.00806 |
| AAC/M4A | Decode succeeded; 221 items; zero decode errors | Symphonia declared 30.023220 s and decoded 30.023401 s, while `ffprobe` reported 30.000000 s | Rust vs `fpcalc`: about 0.02545; Rust source-prefix vs M4A: about 0.02842; unresolved priming/duration issue |
| WAV/PCM | Success; 221 items; zero decode errors | 30.000000 seconds decoded/declared | Rust vs `fpcalc`: about 0.0001414; Rust source-prefix vs WAV: 0 |

The AAC result must not be represented as full format validation. Opus must either be supported by a deliberately selected decoder or remain an explicit unsupported/diagnostic path; partial or empty fingerprints must not be treated as matches.

## 5. Crate and license metadata

Metadata was inspected with Cargo and the crates.io API. Relevant results:

| Crate | Version | License metadata | Other metadata |
|---|---|---|---|
| `symphonia` | 0.5.5 (tested) | MPL-2.0 | `rust_version=1.53` |
| Symphonia core/MP3/AAC/ISOMP4 crates | 0.5.5 | MPL-2.0 | Same tested dependency family |
| `chromaprint-next` | 0.1.0 (tested) | `MIT AND LGPL-2.1-or-later` | Library name `chromaprint` |
| `symphonia` | 0.6.1 (metadata only) | MPL-2.0 | `rust-version=1.85`; real-file harness not validated |

The chromaprint-next README states that most of the crate is MIT, but `src/audio/resample.rs` is a port of FFmpeg's `av_resample` under LGPL-2.1-or-later; the combined work is therefore labeled `MIT AND LGPL-2.1-or-later`. This requires license review before production adoption. No legal approval is claimed.

Commands/metadata sources included:

```bash
CARGO_HOME=/tmp/opencode/cargo-home cargo info symphonia@0.6.1
CARGO_HOME=/tmp/opencode/cargo-home cargo metadata --locked --format-version 1 --manifest-path /tmp/opencode/validation/Cargo.toml
```

The crates.io API endpoints used were `https://crates.io/api/v1/crates/symphonia` and `https://crates.io/api/v1/crates/chromaprint-next`.

A separate attempted build of the 0.5.5 harness against Symphonia 0.6.1:

```bash
CARGO_HOME=/tmp/opencode/cargo-home CARGO_TARGET_DIR=/tmp/opencode/validation-06/target cargo build --release --manifest-path /tmp/opencode/validation-06/Cargo.toml
```

failed with API errors including missing `SampleBuffer`, `DecoderOptions`, `CODEC_TYPE_NULL`, `probe::Hint`, `n_frames`/`time_base`, `FormatOptions.enable_gapless`, `Probe::format`, and `CodecRegistry::make`. This is a harness/API migration blocker, not proof that Symphonia 0.6.1 cannot decode the files. The version must be pinned and the harness adapted before using 0.6.1 results.

## 6. linux/amd64 and linux/arm64 feasibility

The host and Docker daemon were x86_64. `docker buildx` was unavailable (`docker: unknown command: docker buildx`), so the check used `docker run`, not a multi-platform image build.

The available image inspection showed:

```text
rust:1-bookworm: os=linux arch=amd64
```

### linux/amd64: passed the bounded checks

This offline containerized build used the temporary source and Cargo cache mounts:

```bash
docker run --rm --pull=never --platform linux/amd64 --network none -v /tmp/opencode/validation:/work -v /tmp/opencode/cargo-home:/cargo-home -w /work -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR=/work/target-amd64-container rust:1-bookworm sh -c 'rustc --version && cargo build --release --locked --offline'
```

Result: Rust 1.100.1; build finished successfully in 13.69 seconds. A subsequent container runtime smoke test on the derived Ogg file also succeeded:

```bash
docker run --rm --pull=never --platform linux/amd64 --network none -v /tmp/opencode/validation:/work rust:1-bookworm /work/target-amd64-container/release/nas-validation /work/formats/sample.ogg
```

Result: `ok=true`, 30.0 seconds decoded, 221 fingerprint items. This is not a full production image build or a NAS-mounted integration test.

### linux/arm64: blocked, not validated

The explicit arm64 container check was:

```bash
docker run --rm --pull=never --platform linux/arm64 rust:1-bookworm rustc --version
```

It failed with exit 125 because the available image is linux/amd64 and did not match the requested platform. No arm64 image was pulled.

The native target check was:

```bash
rustup target list --installed
CARGO_HOME=/tmp/opencode/cargo-home CARGO_TARGET_DIR=/tmp/opencode/validation/target-arm64-check cargo check --locked --offline --target aarch64-unknown-linux-gnu --manifest-path /tmp/opencode/validation/Cargo.toml
```

Only `x86_64-unknown-linux-gnu` was installed. The Cargo check failed with E0463 because `aarch64-unknown-linux-gnu` was not installed. `qemu-aarch64-static` and `aarch64-linux-gnu-gcc` were also not found. Therefore linux/arm64 compile, container, NEON/scalar runtime, and performance remain unverified; no arm64 compatibility claim is made.

## 7. Limitations and recommended next gates

### Limitations of this validation

- The corpus sample is small and heavily FLAC/MP3-oriented; it is not a representative sample of every codec, tag quality, release, or file layout.
- The exact-hash benchmark is short, mostly warm-cache, and limited to eight files/four pairs. It does not measure a full-Library candidate scan, cold NAS behavior, or startup latency.
- The metadata candidate benchmark used `ffprobe`, not the proposed production metadata implementation.
- The fingerprint harness used a custom zero-shift bit-Hamming comparison. It did not tune or validate a production matching threshold, alignment policy, or duration-coverage policy.
- AAC/M4A priming and Opus support remain unresolved. Symphonia 0.6.1 was not real-file tested.
- License review and linux/arm64 validation remain outstanding. No production infrastructure or rollout policy is selected here.

### Recommended gates for the user's decision

1. **Version and license gate:** pin the exact Symphonia/chromaprint-next versions; adapt and rerun the real-corpus harness if choosing 0.6.1; obtain explicit review of the LGPL-2.1-or-later resampler and the combined license.
2. **Decoder gate:** require gapless-aware MP3 tests, resolve AAC/M4A priming/duration behavior, and either add tested Opus decoding or keep Opus explicitly unsupported with diagnostics. Require decoded-duration coverage accounting before fingerprint acceptance.
3. **Matching-quality gate:** build a larger labeled corpus with same-track transcodes, different tracks, distinct releases, edits/remixes, generic/missing tags, short and silent files. Measure false matches and false negatives, alignment, and duration coverage; do not use raw equality or SimHash alone as proof.
4. **Lazy exact-hash gate:** benchmark the actual candidate generator and persistent cache with reported candidate counts/bytes, cold and warm runs, concurrency, memory, and startup behavior. Preserve the prohibition on a full-Library hash scan at startup.
5. **Architecture gate:** run the pinned build and real-file tests on linux/arm64 using a native runner or a verified emulated/container setup; test both NEON and scalar paths where applicable.
6. **Rollout gate:** until those gates pass, limit exact-hash work to a lazy, bounded candidate pass and leave broader/unresolved matches separate with diagnostics. Canonical version selection and immutable Play Event aliases require their own integration tests before rollout.
