"""Opt-in existing-binary adapter test using only disposable fake data.

Set MY_BUDDY_MATT_TEST_APP_BINARY to an already built executable to run it.
No real Music, Library, Essentia runtime, model, container, or external service
is used. The default Python suite skips this test.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import time
import unittest


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "essentia_evaluation_app_under_test", ROOT / "scripts" / "essentia_evaluation.py"
)
assert SPEC is not None and SPEC.loader is not None
evaluation = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = evaluation
SPEC.loader.exec_module(evaluation)

BINARY = os.environ.get("MY_BUDDY_MATT_TEST_APP_BINARY")
BASE_COMMIT = "9508e8cc64a71204cd0e93f5a230992765936f4f"


def fake_sha(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


@unittest.skipUnless(BINARY, "set MY_BUDDY_MATT_TEST_APP_BINARY for the fake-data app adapter test")
class EssentiaEvaluationAppTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(
            prefix="essentia-evaluation-app-test-", dir="/tmp/opencode"
        )
        self.root = Path(self.temporary.name)
        self.binary = Path(BINARY).resolve(strict=True)
        self.weights = {
            "genre": 0.45,
            "history": 0.35,
            "sonic_current": 0.15,
            "diversity": 0.05,
        }

    def tearDown(self):
        self.temporary.cleanup()

    def seed_empty_migrated_database(self) -> Path:
        data_dir = self.root / "seed-data"
        music_dir = self.root / "seed-music"
        data_dir.mkdir()
        music_dir.mkdir()
        spec = evaluation.ArmSpec(
            name="seed",
            data_dir=data_dir,
            music_dir=music_dir,
            scan_gate_dir=self.root / "seed-gate",
            log_path=self.root / "seed.log",
            weights=self.weights,
            sonic_weight=0.15,
        )
        app = evaluation.AppRanker(spec, self.binary)
        try:
            (spec.scan_gate_dir / "release-0").write_bytes(b"release empty fake scan")
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                status, body = app._request("GET", "/api/up-next/status")
                if status == 200 and json.loads(body).get("state") == "completed":
                    break
                time.sleep(0.05)
            else:
                self.fail("empty fake seed scan did not complete")
        finally:
            app.close()
        source = self.root / "source.db"
        seed_connection = sqlite3.connect(data_dir / "app.db")
        source_connection = sqlite3.connect(source)
        try:
            seed_connection.backup(source_connection)
        finally:
            source_connection.close()
            seed_connection.close()
        return source

    def populate_three_fake_tracks(self, source: Path) -> Path:
        music = self.root / "music"
        music.mkdir()
        connection = sqlite3.connect(source)
        connection.execute("PRAGMA foreign_keys = ON")
        for track_id, genre, bpm in (
            (1, "fake-rock", 120.0),
            (2, "fake-jazz", 160.0),
            (3, "fake-electronic", 120.0),
        ):
            path = music / f"{track_id}.flac"
            path.write_bytes(f"fake audio {track_id}".encode("utf-8"))
            path.chmod(0o444)
            connection.execute(
                "INSERT INTO artists (id, name) VALUES (?, ?)",
                (track_id, f"Fake Artist {track_id}"),
            )
            connection.execute(
                "INSERT INTO albums (id, title, album_artist_id) VALUES (?, ?, ?)",
                (track_id, f"Fake Album {track_id}", track_id),
            )
            connection.execute(
                "INSERT INTO tracks "
                "(id, preferred_media_file_id, normalized_identity_key, title, album_id, genre, duration_ms) "
                "VALUES (?, ?, ?, ?, ?, ?, ?)",
                (
                    track_id,
                    track_id,
                    f"fake-identity-{track_id}",
                    f"Fake Track {track_id}",
                    track_id,
                    genre,
                    180_000,
                ),
            )
            connection.execute(
                "INSERT INTO media_files "
                "(id, track_id, path, file_size, modified_ns, fidelity_rank) VALUES (?, ?, ?, ?, ?, ?)",
                (
                    track_id,
                    track_id,
                    path.name,
                    path.stat().st_size,
                    path.stat().st_mtime_ns,
                    1,
                ),
            )
            connection.execute(
                "INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)",
                (track_id, track_id),
            )
            connection.execute(
                "INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, ?, ?)",
                (track_id, genre, "fake-tag"),
            )
            provenance = {
                "analyzer": {"name": "fake-essentia", "version": "fake-1"},
                "runtime": {"kind": "fake direct DB fixture", "real_inference": False},
                "models": {
                    "embedding": {
                        "name": "fake-embedding",
                        "version": "fake-1",
                        "sha256": fake_sha(f"embedding-{track_id}"),
                    },
                    "classifier": {
                        "name": "fake-classifier",
                        "version": "fake-1",
                        "sha256": fake_sha(f"classifier-{track_id}"),
                    },
                },
            }
            connection.execute(
                "INSERT INTO track_enrichment "
                "(track_id, analyzer_name, analyzer_version, model_version, source_media_file_id, "
                "source_media_file_path, source_sha256, bpm, musical_key, energy, lufs, lra, "
                "true_peak, genre_scores_json, features_json, provenance_json) "
                "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    track_id,
                    "fake-essentia",
                    "fake-1",
                    "fake-1",
                    track_id,
                    path.name,
                    fake_sha(f"source-{track_id}"),
                    bpm,
                    "C major",
                    0.5,
                    -14.0,
                    0.0,
                    0.0,
                    "{}",
                    "{}",
                    json.dumps(provenance),
                ),
            )
        connection.execute(
            "INSERT INTO recommendation_feedback "
            "(id, user_id, track_id, anchor_track_id, signal, context, schema_version, ranker_version) "
            "VALUES (1, 1, 2, 1, 'like', 'fake-app-test', 1, 'explicit-feedback-v1')"
        )
        connection.commit()
        connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
        connection.execute("PRAGMA journal_mode=DELETE").fetchone()
        connection.close()
        return music

    def test_existing_binary_weights_gate_holdout_and_shutdown(self):
        source = self.seed_empty_migrated_database()
        music = self.populate_three_fake_tracks(source)
        source_hash = evaluation.sha256_file(source)
        manifest = {
            "schema_version": evaluation.MANIFEST_SCHEMA,
            "sample": {
                "id": "fake-app-adapter-test-not-quality-evidence",
                "reviewer": "Fake Reviewer",
                "reviewed_at": "2026-01-01T00:00:00Z",
                "representative_rationale": "three fake strata for adapter verification only",
                "manual_review_complete": True,
                "volkerball_only": False,
                "genre_strata": [
                    {
                        "genre": genre,
                        "track_ids": [track_id],
                        "reviewer": "Fake Reviewer",
                        "reviewed_at": "2026-01-01T00:00:00Z",
                        "rationale": "fake adapter fixture",
                    }
                    for track_id, genre in (
                        (1, "fake-rock"),
                        (2, "fake-jazz"),
                        (3, "fake-electronic"),
                    )
                ],
            },
            "ranking": {
                "user_id": 1,
                "source_commit": BASE_COMMIT,
                "expected_ranker_version": "local-mix-v1",
                "expected_feedback_ranker_version": "explicit-feedback-v1",
                "binary_sha256": evaluation.sha256_file(self.binary),
                "weights": self.weights,
            },
            "cases": [
                {
                    "case_id": "fake-sonic-order",
                    "genre_stratum": "fake-rock",
                    "selection": {"kind": "track", "id": 1},
                    "current_track_id": 1,
                    "candidate_track_ids": [2, 3],
                    "exclude_track_ids": [],
                    "feedback_ids": [1],
                    "full_listen_ids": [],
                    "mix_plays": [],
                    "manual_comparisons": [],
                }
            ],
        }
        decision = {
            "schema_version": evaluation.DECISION_SCHEMA,
            "status": "PRE_REGISTERED",
            "acceptance_threshold": {
                "status": "PRE_REGISTERED",
                "primary_signal": "explicit_feedback",
                "criteria": [
                    {
                        "metric": "arms.off.explicit_feedback_primary.macro_recall_at_25",
                        "operator": ">=",
                        "value": 0.0,
                        "rationale": "fake adapter assertion only; not a quality threshold",
                    }
                ],
                "rationale": "fake adapter test only",
            },
            "pre_registration": {
                "registered_by": "Fake Maintainer",
                "registered_at": "2026-01-01T00:00:00Z",
                "results_seen": False,
            },
            "go_no_go": {"status": "PENDING", "decision": None},
        }
        manifest_path = self.root / "manifest.json"
        decision_path = self.root / "decision.json"
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        decision_path.write_text(json.dumps(decision), encoding="utf-8")
        preflight = evaluation.preflight_binary(
            self.binary, manifest["ranking"]["binary_sha256"], self.weights
        )
        output = self.root / "output"

        def factory(spec):
            return evaluation.AppRanker(spec, self.binary)

        report = evaluation.execute_evaluation(
            manifest=evaluation.load_manifest(manifest_path),
            manifest_path=manifest_path,
            decision=evaluation.load_pre_registered_decision(decision_path),
            decision_path=decision_path,
            source_db=source,
            music_dir=music,
            output_dir=output,
            ranker_factory=factory,
            provenance={
                "data_mode": "DETERMINISTIC_FAKE_DB_EXISTING_RANKER_ADAPTER_TEST",
                "binary_sha256": evaluation.sha256_file(self.binary),
                "binary_preflight": preflight,
                "manifest_sha256": evaluation.sha256_file(manifest_path),
                "require_binary_match": True,
                "ranker_implementation": "existing binary; fake data only",
            },
        )
        record = report["rankings_record"][0]
        self.assertEqual(record["arms"]["off"]["track_ids"], [2, 3])
        self.assertEqual(
            record["arms"]["current"]["track_ids"],
            [3, 2],
            "current sonic weight must prefer the BPM-matching Track 3 over ID order",
        )
        self.assertEqual(report["decision"]["go_no_go"], "PENDING")
        self.assertEqual(report["decision"]["criteria_evaluation"][0]["status"], "PASS")
        self.assertEqual(evaluation.sha256_file(source), source_hash)
        self.assertEqual(
            report["source"]["source_snapshot_sha256"],
            evaluation.sha256_file(output / "prepared" / "source-snapshot.db"),
        )
        for arm in ("sonic-off", "sonic-current"):
            gate = output / arm / "scan-gate"
            self.assertTrue((gate / "waiting-0").is_file())
            self.assertFalse((gate / "release-0").exists())
            connection = evaluation.read_only_connection(output / arm / "data" / "app.db")
            try:
                self.assertIsNone(
                    connection.execute(
                        "SELECT 1 FROM recommendation_feedback WHERE id = 1"
                    ).fetchone()
                )
            finally:
                connection.close()
        for track_id in (1, 2, 3):
            self.assertEqual(
                (music / f"{track_id}.flac").read_bytes(),
                f"fake audio {track_id}".encode("utf-8"),
            )
        self.assertEqual(
            report["model_provenance"]["records"][0]["sql_identity"]["analyzer_version"],
            "fake-1",
        )


if __name__ == "__main__":
    unittest.main()
