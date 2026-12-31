from __future__ import annotations

import contextlib
import copy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import io
import json
import math
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import threading
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "essentia_batch_under_test", ROOT / "scripts" / "essentia_batch.py"
)
assert SPEC is not None and SPEC.loader is not None
batch = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = batch
SPEC.loader.exec_module(batch)


class FakeArray:
    def __init__(self, values):
        self.values = values

    @property
    def ndim(self):
        return 2 if self.values and isinstance(self.values[0], list) else 1

    @property
    def shape(self):
        if self.ndim == 2:
            return (len(self.values), len(self.values[0]) if self.values else 0)
        return (len(self.values),)

    def mean(self, axis, dtype=None):
        assert axis == 0
        return FakeArray(
            [
                math.fsum(row[column] for row in self.values) / len(self.values)
                for column in range(self.shape[1])
            ]
        )

    def all(self):
        def flattened(values):
            for value in values:
                if isinstance(value, list):
                    yield from flattened(value)
                else:
                    yield value

        return all(flattened(self.values))

    def tolist(self):
        return self.values

    def __getitem__(self, index):
        return self.values[index]


class FakePoolValue:
    def __init__(self, value):
        self.value = value

    def tolist(self):
        return self.value


class FakePool:
    def __init__(self, values):
        self.values = values

    def descriptorNames(self):
        return list(self.values)

    def __getitem__(self, name):
        return self.values[name]


class FakeNumpy:
    float32 = object()

    @staticmethod
    def asarray(values, dtype=None):
        return values if isinstance(values, FakeArray) else FakeArray(values)

    @staticmethod
    def isfinite(values):
        def finite(value):
            if isinstance(value, list):
                return [finite(item) for item in value]
            return math.isfinite(value)

        return FakeArray(finite(values.values))


def fake_music_extractor_summary():
    return {
        "lowlevel": {
            "mfcc": {"mean": [0.25, -0.5]},
            "spectral_centroid": {"mean": 1400.0},
        },
        "tonal": {"hpcp": {"mean": [0.1, 0.2, 0.3]}},
        "rhythm": {"bpm": 120.0, "danceability": 0.75},
    }


class FakeAnalyzer:
    def __init__(self, fail_tracks=(), partial_tracks=(), on_analyze=None):
        self.fail_tracks = set(fail_tracks)
        self.partial_tracks = set(partial_tracks)
        self.on_analyze = on_analyze
        self.calls = []

    def identity(self):
        return {
            "implementation": "fake-essentia-analyzer-v1",
            "analyzer": {"name": "essentia", "version": "fake-1"},
            "models": batch.MODEL_PROVENANCE,
        }

    def analyze(self, source):
        self.calls.append(
            {
                "track_id": source.track_id,
                "media_file_id": source.media_file_id,
                "relative_path": source.relative_path,
                "sha256": source.sha256,
                "path": source.path,
            }
        )
        if self.on_analyze is not None:
            self.on_analyze(source)
        if source.track_id in self.fail_tracks:
            raise RuntimeError(f"fake analyzer failed for Track {source.track_id}")
        errors = []
        if source.track_id in self.partial_tracks:
            errors.append(
                batch.error_dict("loudness", "FakeLoudnessFailure", "fake loudness unavailable")
            )
        scores = [
            {
                "index": index,
                "label": f"genre_{index:02}",
                "score": (index % 11) / 10.0,
            }
            for index in range(batch.GENRE_COUNT)
        ]
        low_level = batch.null_low_level()
        if not errors:
            low_level.update(
                {
                    "bpm": 120.0,
                    "bpm_confidence": 1.5,
                    "key": "C",
                    "scale": "major",
                    "key_strength": 0.8,
                    "energy": {
                        "algorithm": "fake",
                        "definition": "fake test energy",
                        "sum_squared_samples": 4.0,
                        "rms": 0.25,
                        "rms_dbfs": -12.0,
                    },
                    "loudness": {
                        "algorithm": "fake",
                        "integrated_lufs": -14.0,
                        "loudness_range_lu": 4.0,
                        "true_peak_dbfs": -1.0,
                    },
                }
            )
        return {
            "status": "partial" if errors else "ok",
            "analyzer": {
                "name": "essentia",
                "version": "fake-1",
                "runtime": "fake analyzer; no Essentia imports",
            },
            "models": copy.deepcopy(batch.MODEL_PROVENANCE),
            "mean_embedding": [
                float(index) for index in range(batch.EMBEDDING_DIMENSIONS)
            ],
            "music_extractor_summary": fake_music_extractor_summary(),
            "genres": {
                "type": "multi-label",
                "aggregation": "fake arithmetic mean",
                "frame_count": 1,
                "threshold": 0.5,
                "score_semantics": "fake independent scores",
                "scores": scores,
                "labels_at_or_above_threshold": [
                    entry["label"] for entry in scores if entry["score"] >= 0.5
                ],
            },
            "low_level": low_level,
            "runtime": {"genre_wall_seconds": 0.0, "genre_peak_rss_bytes": 0},
            "warnings": ["fake analyzer warning"],
            "errors": errors,
        }


class FakeImporter:
    def __init__(self, fail_media_files=(), on_import=None):
        self.fail_media_files = set(fail_media_files)
        self.on_import = on_import
        self.calls = []

    def import_sidecar(self, media_file_id, sidecar):
        self.calls.append(
            {"media_file_id": media_file_id, "sidecar": copy.deepcopy(sidecar)}
        )
        if self.on_import is not None:
            self.on_import(media_file_id, sidecar)
        if media_file_id in self.fail_media_files:
            raise batch.BatchError(
                "import", "FakeImportFailed", f"fake import failed for Media File {media_file_id}"
            )
        return {
            "track_id": int(sidecar["source"]["filename"].split("-")[0])
            if sidecar["source"]["filename"].split("-")[0].isdigit()
            else self._track_id(media_file_id),
            "analyzer_version": sidecar["analyzer"]["version"],
            "genre_count": len(sidecar["genres"]["scores"]),
            "top_genres": ["genre_10"],
            "source_sha256": sidecar["source"]["sha256"],
        }

    def _track_id(self, media_file_id):
        # Test fixtures use media_file_id = track_id * 10 for preferred files.
        return media_file_id // 10


class EssentiaBatchTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="essentia-batch-test-")
        self.root = Path(self.temporary.name)
        self.music = self.root / "music"
        self.data = self.root / "data"
        self.output = self.root / "output"
        self.music.mkdir()
        self.data.mkdir()
        self.database = self.data / "app.db"
        self.connection = sqlite3.connect(self.database)
        self.connection.executescript(
            """
            CREATE TABLE albums (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL
            );
            CREATE TABLE tracks (
                id INTEGER PRIMARY KEY,
                preferred_media_file_id INTEGER,
                title TEXT NOT NULL,
                album_id INTEGER NOT NULL REFERENCES albums(id),
                duration_ms INTEGER NOT NULL
            );
            CREATE TABLE media_files (
                id INTEGER PRIMARY KEY,
                track_id INTEGER NOT NULL REFERENCES tracks(id),
                path TEXT NOT NULL UNIQUE,
                file_size INTEGER NOT NULL,
                modified_ns INTEGER NOT NULL,
                fidelity_rank INTEGER NOT NULL DEFAULT 0,
                content_sha256 TEXT
            );
            CREATE TABLE track_enrichment (
                track_id INTEGER PRIMARY KEY REFERENCES tracks(id),
                analyzer_name TEXT NOT NULL,
                source_media_file_id INTEGER REFERENCES media_files(id),
                source_media_file_path TEXT,
                source_sha256 TEXT NOT NULL
            );
            INSERT INTO albums (id, title) VALUES (1, 'Test Album'), (2, 'Other Album');
            """
        )
        self.connection.commit()

    def tearDown(self):
        self.connection.close()
        self.temporary.cleanup()

    def add_track(
        self,
        track_id,
        *,
        album_id=1,
        preferred_content=b"preferred audio",
        alternate_content=b"alternate audio",
        preferred_name=None,
    ):
        preferred_name = preferred_name or f"{track_id}-preferred.flac"
        alternate_name = f"{track_id}-alternate.flac"
        preferred_path = self.music / preferred_name
        alternate_path = self.music / alternate_name
        preferred_path.write_bytes(preferred_content)
        alternate_path.write_bytes(alternate_content)
        preferred_id = track_id * 10
        alternate_id = track_id * 10 + 1
        self.connection.execute(
            "INSERT INTO tracks (id, title, album_id, duration_ms) VALUES (?, ?, ?, ?)",
            (track_id, f"Track {track_id}", album_id, 180_000),
        )
        # Insert the non-preferred encoding first/with the lower ID to ensure
        # selection follows tracks.preferred_media_file_id, not row order.
        for media_id, path, content in (
            (alternate_id, alternate_path, alternate_content),
            (preferred_id, preferred_path, preferred_content),
        ):
            stat_result = path.stat()
            self.connection.execute(
                """
                INSERT INTO media_files
                    (id, track_id, path, file_size, modified_ns, fidelity_rank, content_sha256)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    media_id,
                    track_id,
                    path.name,
                    len(content),
                    stat_result.st_mtime_ns,
                    1 if media_id == preferred_id else 0,
                    batch.sha256_bytes(content),
                ),
            )
        self.connection.execute(
            "UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?",
            (preferred_id, track_id),
        )
        self.connection.commit()
        return preferred_id, alternate_id, preferred_path, alternate_path

    def options(self, **overrides):
        values = {
            "database": self.database,
            "music_dir": self.music,
            "output_dir": self.output,
            "track_ids": (1,),
            "import_enabled": True,
        }
        values.update(overrides)
        return batch.BatchOptions(**values)

    def auto_options(self, **overrides):
        return self.options(track_ids=(), auto_unscanned=True, **overrides)

    def mark_enriched(
        self,
        track_id,
        media_file_id,
        relative_path,
        *,
        source_hash=None,
        analyzer_name="essentia",
    ):
        source_hash = source_hash or batch.sha256_file(self.music / relative_path)
        self.connection.execute(
            """
            INSERT INTO track_enrichment
                (track_id, analyzer_name, source_media_file_id,
                 source_media_file_path, source_sha256)
            VALUES (?, ?, ?, ?, ?)
            """,
            (track_id, analyzer_name, media_file_id, relative_path, source_hash),
        )
        self.connection.commit()

    def test_album_uses_preferred_file_and_posts_exact_import_payload(self):
        preferred_id, alternate_id, preferred_path, alternate_path = self.add_track(1)
        original_preferred = preferred_path.read_bytes()
        original_alternate = alternate_path.read_bytes()
        original_database = batch.sha256_file(self.database)
        analyzer = FakeAnalyzer()
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                payload = json.loads(body)
                requests.append(
                    {
                        "path": self.path,
                        "content_type": self.headers["Content-Type"],
                        "payload": payload,
                    }
                )
                media_id = payload["media_file_id"]
                response = {
                    "track_id": 1 if media_id == preferred_id else 999,
                    "analyzer_version": payload["sidecar"]["analyzer"]["version"],
                    "genre_count": len(payload["sidecar"]["genres"]["scores"]),
                    "top_genres": ["genre_10"],
                    "source_sha256": payload["sidecar"]["source"]["sha256"],
                }
                encoded = json.dumps(response).encode()
                self.send_response(201)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            report = batch.run_batch(
                self.options(
                    album_id=1,
                    track_ids=(),
                    base_url=f"http://127.0.0.1:{server.server_port}",
                ),
                analyzer,
            )
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

        self.assertEqual(report["summary"]["failed"], 0, report)
        self.assertEqual(report["summary"]["imported"], 1)
        self.assertEqual(len(analyzer.calls), 1)
        self.assertEqual(analyzer.calls[0]["media_file_id"], preferred_id)
        self.assertNotEqual(analyzer.calls[0]["media_file_id"], alternate_id)
        self.assertEqual(analyzer.calls[0]["relative_path"], preferred_path.name)
        self.assertEqual(len(requests), 1)
        request = requests[0]
        self.assertEqual(request["path"], "/api/enrichment/import")
        self.assertEqual(request["content_type"], "application/json")
        self.assertEqual(set(request["payload"]), {"media_file_id", "sidecar"})
        self.assertEqual(request["payload"]["media_file_id"], preferred_id)
        sidecar = request["payload"]["sidecar"]
        self.assertEqual(sidecar["schema_version"], batch.SCHEMA_VERSION)
        self.assertEqual(
            sidecar["source"]["sha256"], batch.sha256_file(preferred_path)
        )
        self.assertNotEqual(
            sidecar["source"]["sha256"], batch.sha256_file(alternate_path)
        )
        self.assertEqual(len(sidecar["genres"]["scores"]), 87)
        self.assertEqual(
            len(sidecar["mean_embedding"]), batch.EMBEDDING_DIMENSIONS
        )
        self.assertEqual(sidecar["mean_embedding"][:3], [0.0, 1.0, 2.0])
        self.assertEqual(
            sidecar["music_extractor_summary"], fake_music_extractor_summary()
        )
        self.assertLessEqual(
            len(batch.canonical_json(sidecar["music_extractor_summary"])),
            batch.MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES,
        )
        self.assertEqual(sidecar["analyzer"]["name"], "essentia")
        self.assertEqual(sidecar["analyzer"]["version"], "fake-1")
        self.assertEqual(
            sidecar["models"]["embedding"]["sha256"], batch.EMBEDDING_SHA256
        )
        self.assertEqual(
            sidecar["models"]["classifier"]["sha256"], batch.CLASSIFIER_SHA256
        )
        self.assertEqual(preferred_path.read_bytes(), original_preferred)
        self.assertEqual(alternate_path.read_bytes(), original_alternate)
        self.assertEqual(batch.sha256_file(self.database), original_database)

    def test_explicit_ids_partial_and_per_track_failures_do_not_abort(self):
        self.add_track(1)
        self.add_track(2)
        self.add_track(3)
        analyzer = FakeAnalyzer(fail_tracks={2}, partial_tracks={3})
        importer = FakeImporter()

        report = batch.run_batch(
            self.options(track_ids=(1, 999, 2, 3)), analyzer, importer
        )

        self.assertEqual([call["track_id"] for call in analyzer.calls], [1, 2, 3])
        self.assertEqual(
            [call["media_file_id"] for call in importer.calls], [10, 30]
        )
        self.assertEqual(report["summary"]["selected"], 4)
        self.assertEqual(report["summary"]["failed"], 2)
        self.assertEqual(report["summary"]["partial"], 1)
        self.assertEqual(report["summary"]["imported"], 2)
        by_id = {record["track_id"]: record for record in report["tracks"]}
        self.assertEqual(by_id[999]["errors"][0]["stage"], "selection")
        self.assertEqual(by_id[999]["import"], "not-attempted")
        self.assertEqual(by_id[2]["errors"][0]["stage"], "analysis")
        self.assertEqual(by_id[2]["import"], "not-attempted")
        self.assertEqual(by_id[3]["sidecar_status"], "partial")
        self.assertEqual(by_id[3]["import"], "imported")
        self.assertEqual(by_id[3]["errors"][0]["stage"], "loudness")
        partial_sidecar = importer.calls[1]["sidecar"]
        self.assertEqual(partial_sidecar["status"], "partial")
        self.assertEqual(partial_sidecar["errors"][0]["type"], "FakeLoudnessFailure")

    def test_resume_is_idempotent_and_force_reanalyzes(self):
        self.add_track(1)
        analyzer = FakeAnalyzer()
        importer = FakeImporter()

        first = batch.run_batch(self.options(), analyzer, importer)
        sidecar_path = Path(first["tracks"][0]["sidecar_path"])
        original_sidecar = sidecar_path.read_bytes()
        second = batch.run_batch(self.options(), analyzer, importer)

        self.assertEqual(first["summary"]["analyzed"], 1)
        self.assertEqual(second["summary"]["reused"], 1)
        self.assertEqual(second["summary"]["already_imported"], 1)
        self.assertEqual(len(analyzer.calls), 1)
        self.assertEqual(len(importer.calls), 1)
        self.assertEqual(sidecar_path.read_bytes(), original_sidecar)

        forced = batch.run_batch(self.options(force=True), analyzer, importer)
        self.assertEqual(forced["summary"]["analyzed"], 1)
        self.assertEqual(forced["summary"]["imported"], 1)
        self.assertEqual(len(analyzer.calls), 2)
        self.assertEqual(len(importer.calls), 2)
        self.assertEqual(list(self.output.glob(".*.tmp")), [])

    def test_interrupted_import_resumes_without_reanalysis(self):
        preferred_id, _, _, _ = self.add_track(1)
        analyzer = FakeAnalyzer()
        failing_importer = FakeImporter(fail_media_files={preferred_id})

        first = batch.run_batch(self.options(), analyzer, failing_importer)
        self.assertEqual(first["summary"]["failed"], 1)
        self.assertEqual(first["tracks"][0]["errors"][0]["stage"], "import")
        self.assertEqual(first["tracks"][0]["analysis"], "analyzed")
        self.assertEqual(first["tracks"][0]["import"], "failed")
        self.assertIsNotNone(first["tracks"][0]["source_sha256"])
        state = json.loads((self.output / "batch-state.json").read_text())
        self.assertFalse(state["tracks"]["1"]["imported"])
        sidecar_path = Path(first["tracks"][0]["sidecar_path"])
        self.assertTrue(sidecar_path.is_file())
        original_sidecar = sidecar_path.read_bytes()

        successful_importer = FakeImporter()
        second = batch.run_batch(self.options(), analyzer, successful_importer)
        self.assertEqual(second["summary"]["reused"], 1)
        self.assertEqual(second["summary"]["imported"], 1)
        self.assertEqual(second["summary"]["failed"], 0)
        self.assertEqual(len(analyzer.calls), 1)
        self.assertEqual(len(successful_importer.calls), 1)
        self.assertEqual(sidecar_path.read_bytes(), original_sidecar)

    def test_tampered_sidecar_hash_is_never_reused_or_imported(self):
        self.add_track(1)
        analyzer = FakeAnalyzer()
        importer = FakeImporter()
        first = batch.run_batch(self.options(), analyzer, importer)
        sidecar_path = Path(first["tracks"][0]["sidecar_path"])
        tampered = json.loads(sidecar_path.read_text())
        tampered["source"]["sha256"] = "0" * 64
        sidecar_path.write_text(json.dumps(tampered))

        second = batch.run_batch(self.options(), analyzer, importer)

        self.assertEqual(second["summary"]["analyzed"], 1)
        self.assertEqual(second["summary"]["failed"], 0)
        self.assertEqual(len(analyzer.calls), 2)
        self.assertEqual(len(importer.calls), 2)
        actual_hash = batch.sha256_file(self.music / "1-preferred.flac")
        self.assertEqual(
            importer.calls[-1]["sidecar"]["source"]["sha256"], actual_hash
        )
        self.assertNotEqual(
            importer.calls[-1]["sidecar"]["source"]["sha256"], "0" * 64
        )

    def test_source_change_during_analysis_is_structured_and_not_imported(self):
        _, _, preferred_path, _ = self.add_track(1)

        def change_source(source):
            source.path.write_bytes(b"changed while analyzer was running")

        analyzer = FakeAnalyzer(on_analyze=change_source)
        importer = FakeImporter()
        report = batch.run_batch(self.options(), analyzer, importer)

        self.assertEqual(report["summary"]["failed"], 1)
        self.assertEqual(len(importer.calls), 0)
        error = report["tracks"][0]["errors"][0]
        self.assertEqual(error["stage"], "source")
        self.assertEqual(error["type"], "SourceChanged")
        self.assertIn("changed during analysis", error["message"])
        self.assertEqual(list(self.output.glob("*.essentia.json")), [])

    def test_preferred_file_change_before_import_is_stale_then_resumes_on_new_file(self):
        preferred_id, alternate_id, _, alternate_path = self.add_track(1)

        def change_preference(source):
            self.connection.execute(
                "UPDATE tracks SET preferred_media_file_id = ? WHERE id = 1",
                (alternate_id,),
            )
            self.connection.commit()

        analyzer = FakeAnalyzer(on_analyze=change_preference)
        importer = FakeImporter()
        first = batch.run_batch(self.options(), analyzer, importer)
        self.assertEqual(first["summary"]["failed"], 1)
        self.assertEqual(first["tracks"][0]["errors"][0]["type"], "StalePreferredSource")
        self.assertEqual(len(importer.calls), 0)

        # The next user-initiated run selects the new Preferred Media File;
        # the old sidecar/state cannot satisfy the new source identity.
        second = batch.run_batch(self.options(), FakeAnalyzer(), importer)
        self.assertEqual(second["summary"]["failed"], 0, second)
        self.assertEqual(second["summary"]["analyzed"], 1)
        self.assertEqual(importer.calls[-1]["media_file_id"], alternate_id)
        self.assertNotEqual(importer.calls[-1]["media_file_id"], preferred_id)
        self.assertEqual(
            importer.calls[-1]["sidecar"]["source"]["sha256"],
            batch.sha256_file(alternate_path),
        )

    def test_resume_state_is_bound_to_the_selected_library(self):
        self.add_track(1)
        batch.run_batch(
            self.options(import_enabled=False), FakeAnalyzer(), FakeImporter()
        )
        other_database = self.data / "other.db"
        shutil.copyfile(self.database, other_database)

        with self.assertRaises(batch.BatchError) as caught:
            batch.run_batch(
                self.options(database=other_database, import_enabled=False),
                FakeAnalyzer(),
                FakeImporter(),
            )
        self.assertEqual(caught.exception.kind, "StateLibraryMismatch")

    def test_auto_unscanned_skips_every_enriched_track(self):
        preferred_ids = {}
        alternate_ids = {}
        for track_id in range(1, 6):
            preferred, alternate, _, _ = self.add_track(track_id)
            preferred_ids[track_id] = preferred
            alternate_ids[track_id] = alternate

        # Current, stale, and scanner-hash-less results are all complete for
        # automatic startup purposes. Only an explicit run may analyze them again.
        self.mark_enriched(1, preferred_ids[1], "1-preferred.flac")
        self.mark_enriched(2, alternate_ids[2], "2-alternate.flac")
        self.mark_enriched(4, preferred_ids[4], "4-preferred.flac")
        self.connection.execute(
            "UPDATE media_files SET content_sha256 = NULL WHERE id = ?",
            (preferred_ids[4],),
        )
        # Track 3 has no Enrichment. A retained Track without a Preferred Media
        # File is not eligible even when it has no Enrichment.
        self.connection.execute(
            "UPDATE tracks SET preferred_media_file_id = NULL WHERE id = 5"
        )
        self.connection.commit()
        analyzer = FakeAnalyzer()
        importer = FakeImporter()

        report = batch.run_batch(self.auto_options(), analyzer, importer)

        self.assertEqual([call["track_id"] for call in analyzer.calls], [3])
        self.assertEqual(
            [call["media_file_id"] for call in analyzer.calls],
            [preferred_ids[3]],
        )
        self.assertEqual(
            [call["media_file_id"] for call in importer.calls],
            [preferred_ids[3]],
        )
        self.assertEqual(report["summary"]["selected"], 1)
        self.assertEqual(report["summary"]["analyzed"], 1)
        self.assertEqual(report["summary"]["already_scanned"], 0)
        self.assertEqual(report["summary"]["imported"], 1)
        self.assertEqual(report["summary"]["failed"], 0)
        self.assertEqual([record["track_id"] for record in report["tracks"]], [3])

    def test_auto_rechecks_enrichment_after_analysis_before_import(self):
        preferred_id, _, _, _ = self.add_track(1)

        def competing_import(_source):
            self.mark_enriched(1, preferred_id, "1-preferred.flac")

        importer = FakeImporter()
        report = batch.run_batch(
            self.auto_options(),
            FakeAnalyzer(on_analyze=competing_import),
            importer,
        )

        self.assertEqual(importer.calls, [])
        self.assertEqual(report["tracks"][0]["import"], "not-required")
        self.assertEqual(report["summary"]["failed"], 0)

    def test_auto_conditional_import_preserves_a_competing_row(self):
        preferred_id, _, preferred_path, _ = self.add_track(1)
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                requests.append(payload)
                connection = sqlite3.connect(self.server.database)
                try:
                    connection.execute(
                        """
                        INSERT INTO track_enrichment
                            (track_id, analyzer_name, source_media_file_id,
                             source_media_file_path, source_sha256)
                        VALUES (1, 'essentia', ?, ?, ?)
                        """,
                        (
                            preferred_id,
                            preferred_path.name,
                            batch.sha256_file(preferred_path),
                        ),
                    )
                    connection.commit()
                finally:
                    connection.close()
                encoded = b"Track 1 already has Enrichment"
                self.send_response(409)
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.database = self.database
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            report = batch.run_batch(
                self.auto_options(base_url=f"http://127.0.0.1:{server.server_port}"),
                FakeAnalyzer(),
            )
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=5)

        self.assertEqual(len(requests), 1)
        self.assertIs(requests[0]["require_absent"], True)
        self.assertEqual(report["tracks"][0]["import"], "already-present")
        self.assertEqual(report["summary"]["imported"], 0)
        self.assertEqual(report["summary"]["failed"], 0)

    def test_auto_mode_requires_import_and_rejects_force(self):
        self.add_track(1)
        with self.assertRaises(batch.BatchError) as caught:
            batch.run_batch(
                self.options(track_ids=(), auto_unscanned=True, import_enabled=False),
                FakeAnalyzer(),
                FakeImporter(),
            )
        self.assertEqual(caught.exception.kind, "AutomaticImportRequired")

        with self.assertRaises(batch.BatchError) as caught:
            batch.run_batch(
                self.auto_options(force=True), FakeAnalyzer(), FakeImporter()
            )
        self.assertEqual(caught.exception.kind, "AutomaticForceRejected")

    def test_main_defaults_to_auto_unscanned_and_implies_import(self):
        self.add_track(1)
        report = {
            "summary": {
                "selected": 0,
                "analyzed": 0,
                "reused": 0,
                "imported": 0,
                "already_imported": 0,
                "already_scanned": 0,
                "partial": 0,
                "failed": 0,
            },
            "tracks": [],
        }
        argv = [
            "--database",
            str(self.database),
            "--music-dir",
            str(self.music),
            "--output-dir",
            str(self.output),
            "--models-dir",
            str(self.root / "models"),
        ]
        with (
            mock.patch.object(batch, "EssentiaAnalyzer", return_value=FakeAnalyzer()),
            mock.patch.object(batch, "run_batch", return_value=report) as run,
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(batch.main(argv), 0)

        options = run.call_args.args[0]
        self.assertTrue(options.auto_unscanned)
        self.assertTrue(options.import_enabled)
        self.assertIsNone(options.album_id)
        self.assertEqual(options.track_ids, ())

    def test_main_empty_and_opted_out_auto_runs_do_not_initialize_essentia(self):
        _, alternate_id, _, _ = self.add_track(1)
        argv = [
            "--database",
            str(self.database),
            "--music-dir",
            str(self.music),
            "--output-dir",
            str(self.output),
            "--models-dir",
            str(self.root / "models"),
        ]
        with (
            mock.patch.object(
                batch,
                "EssentiaAnalyzer",
                side_effect=AssertionError("Essentia must not be initialized"),
            ),
            contextlib.redirect_stdout(io.StringIO()) as output,
        ):
            self.assertEqual(batch.main([*argv, "--no-auto-scan"]), 0)
            self.assertIn("disabled", output.getvalue())

            # Even stale Enrichment counts as scanned for automatic startup.
            self.mark_enriched(1, alternate_id, "1-alternate.flac")
            self.assertEqual(batch.main(argv), 0)
            self.assertIn("no unscanned", output.getvalue())

    def test_mean_embedding_is_the_arithmetic_mean_of_every_frame(self):
        matrix = FakeArray(
            [
                [float(column) for column in range(batch.EMBEDDING_DIMENSIONS)],
                [
                    float(column + 2)
                    for column in range(batch.EMBEDDING_DIMENSIONS)
                ],
            ]
        )

        mean = batch.compute_mean_embedding(matrix, FakeNumpy())

        self.assertEqual(len(mean), batch.EMBEDDING_DIMENSIONS)
        self.assertEqual(
            mean,
            [
                float(column + 1)
                for column in range(batch.EMBEDDING_DIMENSIONS)
            ],
        )

    def test_mean_embedding_rejects_wrong_shapes_and_non_finite_values(self):
        with self.assertRaisesRegex(RuntimeError, "unexpected embedding shape"):
            batch.compute_mean_embedding(
                FakeArray([[0.0] * (batch.EMBEDDING_DIMENSIONS - 1)]),
                FakeNumpy(),
            )
        non_finite = [[0.0] * batch.EMBEDDING_DIMENSIONS]
        non_finite[0][0] = math.nan
        with self.assertRaisesRegex(RuntimeError, "non-finite"):
            batch.compute_mean_embedding(FakeArray(non_finite), FakeNumpy())

    def test_music_extractor_pool_becomes_nested_summary_json(self):
        pool = FakePool(
            {
                "lowlevel.mfcc.mean": FakePoolValue([0.25, -0.5]),
                "lowlevel.spectral_centroid.mean": FakePoolValue(1400.0),
                "tonal.hpcp.mean": FakePoolValue([0.1, 0.2, 0.3]),
                "rhythm.bpm": FakePoolValue(120.0),
                "rhythm.danceability": 0.75,
                "metadata.version.extractor": "music 2.0",
            }
        )

        summary = batch.music_extractor_summary_from_pool(pool)

        self.assertEqual(summary["lowlevel"]["mfcc"]["mean"], [0.25, -0.5])
        self.assertEqual(
            summary["lowlevel"]["spectral_centroid"]["mean"], 1400.0
        )
        self.assertEqual(summary["tonal"]["hpcp"]["mean"], [0.1, 0.2, 0.3])
        self.assertEqual(summary["rhythm"]["bpm"], 120.0)
        self.assertEqual(summary["rhythm"]["danceability"], 0.75)
        self.assertEqual(summary["metadata"]["version"]["extractor"], "music 2.0")

    def test_enrichment_emits_summary_and_never_reads_frames_pool(self):
        class FakeEs:
            @staticmethod
            def MonoLoader(**kwargs):
                return lambda: [0.1, 0.2]

            @staticmethod
            def RhythmExtractor2013(**kwargs):
                return lambda audio: (120.0, None, 1.5)

            @staticmethod
            def KeyExtractor():
                return lambda audio: ("C", "major", 0.8)

            @staticmethod
            def Energy():
                return lambda audio: sum(value * value for value in audio)

        class FramesMustNotBeRead:
            def descriptorNames(self):
                raise AssertionError("frames pool must be discarded without inspection")

        class FakeMusicExtractor:
            def __init__(self):
                self.calls = []

            def __call__(self, path):
                self.calls.append(path)
                return (
                    FakePool(
                        {
                            "lowlevel.mfcc.mean": [0.25, -0.5],
                            "lowlevel.spectral_centroid.mean": 1400.0,
                            "tonal.hpcp.mean": [0.1, 0.2, 0.3],
                            "rhythm.bpm": 120.0,
                            "rhythm.danceability": 0.75,
                        }
                    ),
                    FramesMustNotBeRead(),
                )

        analyzer = object.__new__(batch.EssentiaAnalyzer)
        analyzer.es = FakeEs()
        analyzer.np = FakeNumpy()
        analyzer.embedding_model = lambda audio: [[0.0] * batch.EMBEDDING_DIMENSIONS]
        analyzer.classifier_model = lambda embeddings: [[0.5] * batch.GENRE_COUNT]
        analyzer.music_extractor = FakeMusicExtractor()
        analyzer.classes = [f"genre_{index}" for index in range(batch.GENRE_COUNT)]
        analyzer.threshold = 0.5
        analyzer.essentia_version = "fake-1"
        analyzer.runtime_version = "fake-1"
        analyzer.numpy_version = "fake-1"
        analyzer.ffmpeg_version = "fake-1"
        analyzer._loudness = lambda path: {
            "algorithm": "fake",
            "integrated_lufs": -14.0,
            "loudness_range_lu": 4.0,
            "true_peak_dbfs": -1.0,
        }
        source = batch.AnalysisSource(
            track_id=1,
            media_file_id=10,
            path=Path("song.flac"),
            relative_path="song.flac",
            sha256="a" * 64,
            duration_seconds=1.0,
        )

        enrichment = analyzer.analyze(source)

        self.assertEqual(analyzer.music_extractor.calls, [str(source.path)])
        self.assertEqual(
            enrichment["music_extractor_summary"], fake_music_extractor_summary()
        )
        self.assertGreaterEqual(
            enrichment["runtime"]["music_extractor_wall_seconds"], 0.0
        )
        self.assertIn("music_extractor_peak_rss_bytes", enrichment["runtime"])

    def test_native_essentia_logging_is_suppressed(self):
        fake_essentia = mock.Mock()
        fake_essentia.ENone = 0

        batch.suppress_essentia_logging(fake_essentia)

        self.assertEqual(fake_essentia.log.debugLevels, 0)
        self.assertFalse(fake_essentia.log.infoActive)
        self.assertFalse(fake_essentia.log.warningActive)
        self.assertFalse(fake_essentia.log.errorActive)

    def test_runner_log_is_bounded_and_rotated(self):
        log_path = self.root / "logs" / "essentia.log"
        with (
            mock.patch.object(batch, "LOG_MAX_BYTES", 1024),
            mock.patch.object(batch, "LOG_BACKUP_COUNT", 2),
        ):
            batch.configure_logging(
                log_path,
                self.music,
                (self.database, self.output / "batch-state.json"),
            )
            try:
                for index in range(100):
                    batch.emit(f"Track {index}: " + "x" * 100)
            finally:
                batch.close_logging()

        logs = sorted(log_path.parent.glob("essentia.log*"))
        self.assertEqual(len(logs), 3)
        self.assertTrue(all(path.stat().st_size <= 1024 for path in logs))
        self.assertIn("Track 99", log_path.read_text())
        self.assertEqual(batch.LOGGER.handlers, [])

    def test_mean_embedding_sidecar_validation_is_optional_and_strict(self):
        self.add_track(1)
        report = batch.run_batch(
            self.options(import_enabled=False), FakeAnalyzer(), FakeImporter()
        )
        sidecar = json.loads(Path(report["tracks"][0]["sidecar_path"]).read_text())
        source_sha256 = sidecar["source"]["sha256"]

        legacy = copy.deepcopy(sidecar)
        del legacy["mean_embedding"]
        batch.validate_sidecar(legacy, source_sha256)
        legacy["mean_embedding"] = None
        batch.validate_sidecar(legacy, source_sha256)

        cases = {
            "short": [0.0] * (batch.EMBEDDING_DIMENSIONS - 1),
            "long": [0.0] * (batch.EMBEDDING_DIMENSIONS + 1),
            "boolean": [True] + [0.0] * (batch.EMBEDDING_DIMENSIONS - 1),
            "non_numeric": ["bad"]
            + [0.0] * (batch.EMBEDDING_DIMENSIONS - 1),
            "object": {},
        }
        for name, value in cases.items():
            with self.subTest(name=name):
                invalid = copy.deepcopy(sidecar)
                invalid["mean_embedding"] = value
                with self.assertRaises(batch.BatchError) as caught:
                    batch.validate_sidecar(invalid, source_sha256)
                self.assertEqual(caught.exception.kind, "InvalidSidecar")

    def test_music_extractor_summary_validation_is_optional_and_strict(self):
        self.add_track(1)
        report = batch.run_batch(
            self.options(import_enabled=False), FakeAnalyzer(), FakeImporter()
        )
        sidecar = json.loads(Path(report["tracks"][0]["sidecar_path"]).read_text())
        source_sha256 = sidecar["source"]["sha256"]
        sidecar["music_extractor_summary"] = fake_music_extractor_summary()
        batch.validate_sidecar(sidecar, source_sha256)

        legacy = copy.deepcopy(sidecar)
        del legacy["music_extractor_summary"]
        batch.validate_sidecar(legacy, source_sha256)
        legacy["music_extractor_summary"] = None
        batch.validate_sidecar(legacy, source_sha256)

        missing = copy.deepcopy(sidecar)
        del missing["music_extractor_summary"]["lowlevel"]["mfcc"]["mean"]
        wrong_type = copy.deepcopy(sidecar)
        wrong_type["music_extractor_summary"]["rhythm"]["bpm"] = [120.0]
        non_finite = copy.deepcopy(sidecar)
        non_finite["music_extractor_summary"]["rhythm"]["danceability"] = math.nan
        overflowing_integer = copy.deepcopy(sidecar)
        overflowing_integer["music_extractor_summary"]["rhythm"]["bpm"] = 10**10000
        oversized = copy.deepcopy(sidecar)
        oversized["music_extractor_summary"]["padding"] = "x" * 204800
        for name, invalid_summary in {
            "missing": missing["music_extractor_summary"],
            "wrong_type": wrong_type["music_extractor_summary"],
            "non_finite": non_finite["music_extractor_summary"],
            "overflowing_integer": overflowing_integer["music_extractor_summary"],
            "oversized": oversized["music_extractor_summary"],
        }.items():
            with self.subTest(name=name):
                invalid = copy.deepcopy(sidecar)
                invalid["music_extractor_summary"] = invalid_summary
                with self.assertRaises(batch.BatchError) as caught:
                    batch.validate_sidecar(invalid, source_sha256)
                self.assertEqual(caught.exception.kind, "InvalidSidecar")

    def test_recorded_music_extractor_summary_matches_contract(self):
        summary = json.loads(
            (
                ROOT
                / "docs"
                / "research"
                / "essentia-spike"
                / "music-extractor-summary.example.json"
            ).read_text()
        )

        batch.validate_music_extractor_summary(summary)

        def descriptor_count(value):
            if isinstance(value, dict):
                return sum(descriptor_count(item) for item in value.values())
            return 1

        self.assertEqual(descriptor_count(summary), 584)
        self.assertEqual(len(batch.canonical_json(summary)), 106139)

    def test_generated_sidecar_matches_repository_json_schema(self):
        try:
            import jsonschema
        except ImportError:
            self.skipTest("optional jsonschema package is not installed")
        self.add_track(1)
        report = batch.run_batch(
            self.options(import_enabled=False), FakeAnalyzer(), FakeImporter()
        )
        sidecar = json.loads(Path(report["tracks"][0]["sidecar_path"]).read_text())
        schema = json.loads(
            (
                ROOT
                / "docs"
                / "research"
                / "essentia-spike"
                / "sidecar-schema.json"
            ).read_text()
        )
        jsonschema.Draft202012Validator(
            schema, format_checker=jsonschema.FormatChecker()
        ).validate(sidecar)

    def test_read_only_library_rejects_writes_and_output_cannot_be_in_music(self):
        self.add_track(1)
        library = batch.ReadOnlyLibrary(self.database)
        try:
            with self.assertRaises(sqlite3.OperationalError):
                library.connection.execute("INSERT INTO albums (id, title) VALUES (99, 'no')")
        finally:
            library.close()

        with self.assertRaises(batch.BatchError) as caught:
            batch.run_batch(
                self.options(output_dir=self.music / "sidecars"), FakeAnalyzer()
            )
        self.assertEqual(caught.exception.kind, "OutputInsideMusicDir")
        with self.assertRaises(batch.BatchError) as caught:
            batch.run_batch(
                self.options(report_path=self.music / "report.json"), FakeAnalyzer()
            )
        self.assertEqual(caught.exception.kind, "OutputInsideMusicDir")
        for report_path in (self.database, self.output / "batch-state.json"):
            with self.subTest(report_path=report_path):
                with self.assertRaises(batch.BatchError) as caught:
                    batch.run_batch(
                        self.options(report_path=report_path), FakeAnalyzer()
                    )
                self.assertEqual(caught.exception.kind, "InvalidReportPath")
        with self.assertRaises(batch.BatchError) as caught:
            batch.HttpImporter("http://127.0.0.1:8080", float("nan"))
        self.assertEqual(caught.exception.kind, "InvalidTimeout")


if __name__ == "__main__":
    unittest.main()
