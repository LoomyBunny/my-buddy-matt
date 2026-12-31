# Essentia MTG-Jamendo feasibility spike

**Outcome: feasible locally.** The exact official 87-class MTG-Jamendo genre head and its required Discogs-EffNet extractor ran successfully on one complete FLAC using a local Python 3.12 venv and CPU inference. No separate TensorFlow Python installation or static extractor was needed.

## Scope and safety

- All spike writes are under `/tmp/opencode/essentia-spike`; no repository source, ADR, migration, or production data was written.
- Exactly **16 sequential HTTP requests** were made to official Essentia/PyPI hosts only. There were no parallel requests, crawling, model-zoo downloads, or extra models.
- **AcousticBrainz and MusicBrainz were not contacted.**
- Only the two required model graphs were downloaded. They remain local for personal, noncommercial evaluation; no model redistribution or paid feature is proposed.
- The source FLAC was opened read-only. Its SHA-256 before and after analysis was identical: `bbbd840ada9c60ca216c41454c2fb57ce76deb7830a77de954850d600ad420a9`.
- Exact download/execution commands: [`COMMANDS.md`](COMMANDS.md). Machine-readable URLs, response headers, sizes, and hashes: [`provenance.json`](provenance.json).

## Official model identification

The current official [Essentia models page](https://essentia.upf.edu/models.html) identifies the following pair; these are the current Discogs-EffNet models, not the older MusiCNN path.

| Role | Exact artifact | Version / release | Framework metadata | Bytes | Inference interface |
|---|---|---:|---:|---:|---|
| Genre classifier | `mtg_jamendo_genre-discogs-effnet-1.pb` | `1` / 2022-11-20 | TensorFlow 2.8.0 | 2,803,280 | `TensorflowPredict2D`; input `model/Placeholder` `[1280]`; output `model/Sigmoid` `[87]` |
| Required embedding extractor | `discogs-effnet-bs64-1.pb` | `1` / 2022-02-17 | TensorFlow 2.8.0 | 18,366,619 | `TensorflowPredictEffnetDiscogs`; 16 kHz mono; fixed batch 64; output `PartitionedCall:1` `[64,1280]` |

The classifier is **multi-label**: 87 independent sigmoid scores, not a softmax and not mutually exclusive genres. Its metadata reports the MTG-Jamendo genre subset (55,215 full tracks), test PR-AUC 0.20 and ROC-AUC 0.88. The classifier metadata contains a legacy nested extractor URL; the current model page and extractor metadata agree on the working `/models/feature-extractors/discogs-effnet/` URL used here.

Primary hashes:

| Artifact | SHA-256 |
|---|---|
| Classifier graph | `a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e` |
| Extractor graph | `3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1` |
| Classifier metadata | `b0ae89110ddbdba5ed3ad375910b1cffc738436fbb4138ac4c2801b48fc5ec59` |
| Extractor metadata | `a35003202384735c33154e20264267f9941705218a7b93202b655a1d408d4ff6` |
| `essentia-tensorflow` wheel | `6812425191f47ac7a5c566484f86a67890d581977e4969d1af83dc2dbc1f56ee` |

<details>
<summary>SHA-256 for all 16 downloaded files</summary>

```text
aa940ccc328d45f8b21283c4ee59421bb820c8cb6013964b5efbab4a5c04a4c1  artifacts/essentia-models.html
b0ae89110ddbdba5ed3ad375910b1cffc738436fbb4138ac4c2801b48fc5ec59  artifacts/mtg_jamendo_genre-discogs-effnet-1.json
a35003202384735c33154e20264267f9941705218a7b93202b655a1d408d4ff6  artifacts/discogs-effnet-bs64-1.json
f0c076094cc08acb265ea3304ec522cf331917d19bdd271ed69f10ef174f3ea4  artifacts/MODEL-LICENSE.txt
ab9986a92e7f6094896328b9e8019318b6e36bacff57e10fd04508b0427fa458  artifacts/essentia-machine-learning.html
a98fe4b637f53efe1359e02e36e72fe6d4c4d405628900c5a0a6ef3a47feb70b  artifacts/pypi-essentia-tensorflow.json
a365fa86ae54247419084eeceeb18fb2906aa6f506e0e07503449d8766eb8945  artifacts/pypi-essentia.json
6812425191f47ac7a5c566484f86a67890d581977e4969d1af83dc2dbc1f56ee  artifacts/essentia_tensorflow-2.1b6.dev1389-cp312-cp312-manylinux_2_17_x86_64.manylinux2014_x86_64.whl
b4d628bc49016ac939477ffd7a90281c977e363ecc193254283b6122ada9d0d1  artifacts/pypi-numpy-1.26.4.json
9892adc947bdb92026942f7fb006914c06e5a1a020b764cc9722037bf61b3ad6  artifacts/pypi-pyyaml-6.0.2.json
d8de39dd52b73048d81a8fd78022ee2bc72f8b568bcf0d88e5d5069c302b1208  artifacts/pypi-six-1.17.0.json
675d61ffbfa78604709862923189bad94014bef562cc35cf61d3a07bba02a7ed  artifacts/numpy-1.26.4-cp312-cp312-manylinux_2_17_x86_64.manylinux2014_x86_64.whl
80bab7bfc629882493af4aa31a4cfa43a4c57c83813253626916b8c7ada83476  artifacts/PyYAML-6.0.2-cp312-cp312-manylinux_2_17_x86_64.manylinux2014_x86_64.whl
4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274  artifacts/six-1.17.0-py2.py3-none-any.whl
a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e  artifacts/mtg_jamendo_genre-discogs-effnet-1.pb
3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1  artifacts/discogs-effnet-bs64-1.pb
```

</details>

The same manifest is available as [`SHA256SUMS.txt`](SHA256SUMS.txt). All four Python wheel hashes match the hashes published in PyPI metadata.

## Runtime and licenses

- Runtime: `essentia-tensorflow==2.1b6.dev1389` (reported by Essentia as `2.1-beta6-dev`), CPython 3.12 manylinux x86_64 wheel, 291,541,743 bytes. It bundles `libtensorflow` 2.5.0; no separate TensorFlow package was installed.
- Dependencies: NumPy 1.26.4 (17,950,613 bytes; SHA-256 `675d61ffbfa78604709862923189bad94014bef562cc35cf61d3a07bba02a7ed`), PyYAML 6.0.2 (767,542 bytes; `80bab7bfc629882493af4aa31a4cfa43a4c57c83813253626916b8c7ada83476`), and six 1.17.0 (11,050 bytes; `4721f391ed90541fddacab5acf947aa0d3dc7d27b2e1e8eda2be8970586c3274`).
- The wheel metadata declares **AGPL-3.0-only**. Its `COPYING.txt`/`AUTHORS` and the dependency license notices are preserved under [`licenses/`](licenses/).
- **Model license conflict:** the official model page says MTG models are **CC BY-NC-SA 4.0**. The downloaded [`MODEL-LICENSE.txt`](artifacts/MODEL-LICENSE.txt) heading and legal text say **CC BY-NC-ND 4.0**, while its line 17 links to BY-NC-SA. This spike does not resolve that inconsistency. Keep use local/noncommercial and do not redistribute the models; seek MTG clarification before production or distribution.

## Real-file results

Input: `/mnt/nas-music/downloads/lidarr/Creed - Human Clay (1999) [FLAC] {Wind-Up - EK 91269}/01 - Are You Ready.flac`  
FLAC, stereo 44.1 kHz/16-bit, 36,413,703 bytes, 285.133333 seconds. Only this one file was evaluated, in full.

### Genre inference

Status: **ok**. The 16 kHz mono load contained 4,562,134 samples. The extractor produced **286 × 1280** embeddings and the classifier produced **286 × 87** frame scores. Reported scores below are arithmetic means over the 286 timestamps.

| Rank | Label | Mean score |
|---:|---|---:|
| 1 | `rock` | 0.665515 |
| 2 | `alternative` | 0.194030 |
| 3 | `hardrock` | 0.174423 |
| 4 | `metal` | 0.155031 |
| 5 | `pop` | 0.128644 |
| 6 | `indie` | 0.114557 |
| 7 | `grunge` | 0.082151 |
| 8 | `progressive` | 0.074294 |
| 9 | `poprock` | 0.071400 |
| 10 | `punkrock` | 0.067573 |

At an **illustrative, uncalibrated** threshold of 0.5, only `rock` is selected. All 87 scores, per-label frame minima/maxima, class order, and stage timings are in [`genre-results.json`](genre-results.json); this is a feasibility result, not a ground-truth quality assessment.

### Low-level descriptors

| Descriptor | Result | Source |
|---|---|---|
| BPM | 144.991440; confidence 1.635439; 677 ticks | Essentia `RhythmExtractor2013(method="multifeature")`, 44.1 kHz mono |
| Key | D major; strength 0.836215 | Essentia `KeyExtractor` |
| Energy | sum of squared samples 772,658.5; RMS 0.247885; RMS -12.114990 dBFS | Essentia `Energy` on the complete mono signal |
| Integrated loudness | -8.3 LUFS; LRA 4.3 LU | FFmpeg 6.1.1 `ebur128=peak=true` |
| True peak | +2.0 dBFS | FFmpeg `ebur128=peak=true`; preserved without normalization |

Essentia's `Loudness` algorithm is Stevens power-law loudness, not EBU R128 LUFS, so FFmpeg was used for the LUFS value. Full low-level output is in [`lowlevel-results.json`](lowlevel-results.json) and [`lufs-results.json`](lufs-results.json).

### Runtime, memory, and failures

| Stage | Wall time | Internal measured time | Peak RSS |
|---|---:|---:|---:|
| Genre load + embedding + classification | 4.14 s | 3.260470 s | 795,607,040 bytes (758.75 MiB) |
| Essentia BPM/key/energy | 4.73 s | 3.899986 s | 404,586,496 bytes (385.84 MiB) |
| FFmpeg loudness | 2.43 s | — | 56,823,808 bytes (54.19 MiB) |

These are single-run observations on this host, not benchmarks. **No analysis stage failed.** Non-fatal warnings were missing CUDA/libcudart and no CUDA device (CPU inference succeeded), plus TensorFlow CPU allocator warnings. Raw stderr and `/usr/bin/time -v` output are under [`logs/`](logs/).

## Commands

The exact 16 download commands, offline installation command, analysis wrappers, and FFmpeg command are in [`COMMANDS.md`](COMMANDS.md). The core local execution was:

```bash
python3 -m venv /tmp/opencode/essentia-spike/venv
/tmp/opencode/essentia-spike/venv/bin/python -m pip install --no-index --no-deps <the-four-local-wheels>
/usr/bin/time -v -o /tmp/opencode/essentia-spike/logs/genre-time.txt \
  /tmp/opencode/essentia-spike/venv/bin/python /tmp/opencode/essentia-spike/analyze_genres.py
/usr/bin/time -v -o /tmp/opencode/essentia-spike/logs/lowlevel-time.txt \
  /tmp/opencode/essentia-spike/venv/bin/python /tmp/opencode/essentia-spike/analyze_lowlevel.py
ffmpeg -hide_banner -nostats -i '<source.flac>' -filter_complex ebur128=peak=true -f null -
```

The literal, fully expanded installation and redirection commands are preserved in `COMMANDS.md`; the Python implementations are saved verbatim as `analyze_genres.py` and `analyze_lowlevel.py`.

## Recommended sidecar JSON contract

Use `<track-filename>.essentia.json`, written atomically and keyed by the **source SHA-256**, not a mutable path. Version the schema and pin the analyzer, extractor, and classifier by version and SHA-256. Preserve:

1. source hash/duration and analyzer/runtime versions;
2. model names, versions, URLs, and hashes;
3. all 87 label/index/score entries in metadata class order, multi-label semantics, frame count, aggregation, and the chosen threshold;
4. the optional 1280-value `mean_embedding`, calculated as the arithmetic mean over embedding timestamps (missing/null remains backward-compatible and imports as SQL `NULL`);
5. the optional aggregate-only `music_extractor_summary`, with required MFCC/spectral/HPCP/rhythm paths and a 200 KiB compact-JSON bound (missing/null remains backward-compatible and imports as SQL `NULL`);
6. BPM/confidence, key/scale/strength, explicitly defined energy/RMS, and LUFS/LRA/true peak with the loudness algorithm named;
7. wall time/peak RSS where available and structured warnings/errors; legacy/partial sidecars use `null` for unavailable optional descriptors.

For newly generated runner-v3 Enrichment, MusicExtractor is required: a stage failure rejects that Track's sidecar. Missing/null summary data is a legacy import compatibility path, not permission to silently omit a failed stage.

- JSON Schema: [`sidecar-schema.json`](sidecar-schema.json)
- Concrete valid example for this run, including all 87 scores: [`sidecar.example.json`](sidecar.example.json)
- Recorded MusicExtractor output, size measurements, and approved ABBA timing evidence: [`music-extractor-summary-measurement.md`](music-extractor-summary-measurement.md), [`music-extractor-summary.example.json`](music-extractor-summary.example.json), and [`music-extractor-abba-report.json`](music-extractor-abba-report.json)
- The example passes local `jsonschema` validation and structural checks for 87 unique, ordered labels and source-hash equality.

**Recommendation:** proceed with a local-only sidecar spike using the pinned wheel/graph hashes and offline inference. Revalidate accuracy and runtime on a representative labeled set before relying on recommendations, and resolve the model-license discrepancy before any production distribution.
