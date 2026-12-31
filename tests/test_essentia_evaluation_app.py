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
import struct
import sys
import tempfile
import time
import unittest
from unittest import mock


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
ARMS = ("off", "current", "embedding", "summary", "combined")
EXPERIMENTAL_ARMS = ("embedding", "summary", "combined")
SUMMARY_WEIGHTS = {"mfcc": 0.25, "chroma": 0.25, "spectral": 0.25, "rhythm": 0.25}


def fake_sha(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def fake_embedding(first: float, second: float) -> bytes:
    """Match the production 1280-float32 little-endian mean_embedding BLOB."""
    values = [first, second] + [0.0] * (1280 - 2)
    return struct.pack("<1280f", *values)


def fake_summary(
    *,
    bpm: float,
    danceability: float,
    spectral_centroid: float,
    spectral_rolloff: float,
    mfcc_mean: list[float],
    hpcp_mean: list[float],
) -> str:
    """Match the MusicExtractor summary shape used by production scoring."""
    return json.dumps(
        {
            "lowlevel": {
                "mfcc": {"mean": mfcc_mean},
                "spectral_centroid": {"mean": spectral_centroid},
                "spectral_rolloff": {"mean": spectral_rolloff},
            },
            "tonal": {"hpcp": {"mean": hpcp_mean}},
            "rhythm": {"bpm": bpm, "danceability": danceability},
        },
        sort_keys=True,
    )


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
            "embedding": 0.60,
            "summary": 0.25,
            "sonic_combined": 0.15,
            "summary_weights": dict(SUMMARY_WEIGHTS),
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
        self.assertEqual(spec.embedding_weight, 0.0)
        self.assertEqual(spec.summary_weight, 0.0)
        self.assertEqual(dict(spec.summary_weights), SUMMARY_WEIGHTS)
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
        embedding_model_sha256 = fake_sha("shared-fake-embedding-model")
        embeddings = {
            1: (1.0, 0.0),
            2: (1.0, 0.0),  # Embedding-similar to the anchor, unlike current sonic.
            3: (-1.0, 0.0),
        }
        summaries = {
            1: fake_summary(
                bpm=120.0,
                danceability=0.5,
                spectral_centroid=1500.0,
                spectral_rolloff=3000.0,
                mfcc_mean=[1.0, 2.0, 3.0],
                hpcp_mean=[1.0, 0.0, 0.0],
            ),
            2: fake_summary(
                bpm=160.0,
                danceability=0.5,
                spectral_centroid=1550.0,
                spectral_rolloff=3100.0,
                mfcc_mean=[1.1, 2.1, 3.1],
                hpcp_mean=[1.0, 0.0, 0.0],
            ),
            # Track 3 matches current BPM/key/energy/loudness, but is otherwise
            # summary-dissimilar. MFCC/chroma/spectral outweigh its rhythm win.
            3: fake_summary(
                bpm=120.0,
                danceability=0.5,
                spectral_centroid=8000.0,
                spectral_rolloff=12000.0,
                mfcc_mean=[900.0, 900.0, 900.0],
                hpcp_mean=[0.0, 1.0, 0.0],
            ),
        }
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
                        "sha256": embedding_model_sha256,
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
            embedding = fake_embedding(*embeddings[track_id])
            self.assertEqual(len(embedding), 1280 * 4)
            connection.execute(
                "UPDATE track_enrichment "
                "SET mean_embedding = ?, music_extractor_summary_json = ? WHERE track_id = ?",
                (embedding, summaries[track_id], track_id),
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
                    "manual_comparisons": [
                        {
                            "preferred_track_id": 2,
                            "alternative_track_id": 3,
                            "reviewer": "Fake Reviewer",
                            "reviewed_at": "2026-01-01T00:00:00Z",
                            "rationale": "deterministic fake pairwise preference for adapter verification",
                        }
                    ],
                }
            ],
        }
        criteria = [
            {
                "metric": "arms.off.explicit_feedback_primary.macro_recall_at_25",
                "operator": ">=",
                "value": 0.0,
                "rationale": "fake adapter assertion only; not a quality threshold",
            }
        ]
        expected_manual_rates = {
            "embedding": 1.0,
            "summary": 1.0,
            "combined": 1.0,
        }
        for arm in EXPERIMENTAL_ARMS:
            criteria.append(
                {
                    "metric": f"arms.{arm}.manual_preferences.preferred_higher_rate",
                    "operator": "==",
                    "value": expected_manual_rates[arm],
                    "rationale": "deterministic fake manual comparison; not production quality evidence",
                }
            )
        for arm in EXPERIMENTAL_ARMS:
            criteria.append(
                {
                    "metric": (
                        f"{arm}_minus_current.explicit_feedback_primary.macro_ndcg_at_25"
                    ),
                    "operator": ">",
                    "value": 0.0,
                    "rationale": "fake adapter must improve held-out liked-Track NDCG over current",
                }
            )
        decision = {
            "schema_version": evaluation.DECISION_SCHEMA,
            "status": "PRE_REGISTERED",
            "acceptance_threshold": {
                "status": "PRE_REGISTERED",
                "primary_signal": "explicit_feedback",
                "criteria": criteria,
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
        arm_directories = {arm: output / f"sonic-{arm}" for arm in ARMS}
        prepared_copy_hashes = {}
        specs = {}
        child_environments = {}
        real_popen = evaluation.subprocess.Popen

        def factory(spec):
            if not prepared_copy_hashes:
                # All copies exist before the first child can initialize and
                # migrate its own DB. Prove byte identity at that boundary.
                self.assertEqual(
                    {
                        path.name
                        for path in output.iterdir()
                        if path.is_dir() and path.name.startswith("sonic-")
                    },
                    {path.name for path in arm_directories.values()},
                )
                for arm, directory in arm_directories.items():
                    prepared_copy_hashes[arm] = evaluation.sha256_file(
                        directory / "data" / "app.db"
                    )
                self.assertEqual(len(set(prepared_copy_hashes.values())), 1)
                self.assertEqual(
                    prepared_copy_hashes["off"],
                    evaluation.sha256_file(output / "prepared" / "ranking-base.db"),
                )
            specs[spec.name] = spec
            return evaluation.AppRanker(spec, self.binary)

        def capturing_popen(*args, **kwargs):
            environment = dict(kwargs["env"])
            data_dir = Path(environment["DATA_DIR"])
            matching_arms = [
                arm
                for arm, directory in arm_directories.items()
                if directory / "data" == data_dir
            ]
            self.assertEqual(len(matching_arms), 1)
            child_environments[matching_arms[0]] = environment
            return real_popen(*args, **kwargs)

        def music_state():
            return {
                path.name: (
                    evaluation.sha256_file(path),
                    path.stat().st_mode,
                    path.stat().st_mtime_ns,
                )
                for path in music.iterdir()
            }

        music_state_before = music_state()
        with mock.patch.object(evaluation.subprocess, "Popen", new=capturing_popen):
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
        self.assertEqual(set(record["arms"]), set(ARMS))
        self.assertEqual(record["arms"]["off"]["track_ids"], [2, 3])
        self.assertEqual(
            record["arms"]["current"]["track_ids"],
            [3, 2],
            "current sonic weight must prefer the BPM-matching Track 3 over ID order",
        )
        for arm in EXPERIMENTAL_ARMS:
            self.assertEqual(
                record["arms"][arm]["track_ids"],
                [2, 3],
                f"{arm} must prefer the embedding/summary-similar Track 2",
            )
            self.assertNotEqual(
                record["arms"][arm]["track_ids"],
                record["arms"]["current"]["track_ids"],
                f"{arm} must change the current sonic ordering",
            )
        for arm in ARMS:
            arm_record = record["arms"][arm]
            track_ids = arm_record["track_ids"]
            response = arm_record["response"]
            self.assertEqual(len(track_ids), 2)
            self.assertEqual(set(track_ids), {2, 3})
            self.assertEqual({track["id"] for track in response["tracks"]}, {2, 3})
            self.assertEqual(response["returned_count"], 2)
            self.assertEqual(response["total_matching"], 2)
            self.assertTrue(response["exhausted"])

        expected_tiers = {
            "off": {"sonic": 0.0, "embedding": 0.0, "summary": 0.0},
            "current": {"sonic": 0.15, "embedding": 0.0, "summary": 0.0},
            "embedding": {"sonic": 0.15, "embedding": 0.60, "summary": 0.0},
            "summary": {"sonic": 0.15, "embedding": 0.0, "summary": 0.25},
            "combined": {"sonic": 0.15, "embedding": 0.60, "summary": 0.25},
        }
        self.assertEqual(set(specs), set(ARMS))
        self.assertEqual(set(child_environments), set(ARMS))
        for arm in ARMS:
            spec = specs[arm]
            tier = expected_tiers[arm]
            self.assertEqual(spec.data_dir, arm_directories[arm] / "data")
            self.assertEqual(spec.music_dir, music)
            self.assertEqual(spec.scan_gate_dir, arm_directories[arm] / "scan-gate")
            self.assertEqual(spec.sonic_weight, tier["sonic"])
            self.assertEqual(spec.embedding_weight, tier["embedding"])
            self.assertEqual(spec.summary_weight, tier["summary"])
            self.assertEqual(dict(spec.summary_weights), SUMMARY_WEIGHTS)
            expected_environment = {
                "MIX_GENRE_WEIGHT": "0.45",
                "MIX_HISTORY_WEIGHT": "0.35",
                "MIX_SONIC_WEIGHT": str(tier["sonic"]),
                "MIX_EMBEDDING_WEIGHT": str(tier["embedding"]),
                "MIX_SUMMARY_WEIGHT": str(tier["summary"]),
                "MIX_SUMMARY_MFCC_WEIGHT": "0.25",
                "MIX_SUMMARY_CHROMA_WEIGHT": "0.25",
                "MIX_SUMMARY_SPECTRAL_WEIGHT": "0.25",
                "MIX_SUMMARY_RHYTHM_WEIGHT": "0.25",
                "MIX_DIVERSITY_WEIGHT": "0.05",
                "MIX_SIZE": str(evaluation.TOP_K),
            }
            for key, value in expected_environment.items():
                self.assertEqual(child_environments[arm].get(key), value, f"{arm} {key}")

        for arm in EXPERIMENTAL_ARMS:
            manual = report["metrics"]["arms"][arm]["manual_preferences"]
            self.assertEqual(manual["comparison_count"], 1)
            self.assertEqual(manual["decisive_comparison_count"], 1)
            self.assertEqual(manual["preferred_higher_rate"], expected_manual_rates[arm])
        for arm in EXPERIMENTAL_ARMS:
            self.assertGreater(
                report["metrics"][f"{arm}_minus_current"]["explicit_feedback_primary"][
                    "macro_ndcg_at_25"
                ],
                0.0,
            )
        self.assertEqual(report["decision"]["go_no_go"], "PENDING")
        self.assertFalse(report["decision"]["decision_recorded_by_maintainer"])
        self.assertEqual(report["decision"]["criteria_evaluation"][0]["status"], "PASS")
        self.assertTrue(
            all(
                result["status"] == "PASS"
                for result in report["decision"]["criteria_evaluation"]
            )
        )
        self.assertTrue(report["decision"]["all_criteria_passed"])
        self.assertEqual(report["recommendation"]["decision"], "GO")
        self.assertTrue(report["recommendation"]["maintainer_decision_required"])

        self.assertEqual(evaluation.sha256_file(source), source_hash)
        self.assertTrue(report["source"]["database_unchanged"])
        for suffix in ("-wal", "-shm"):
            self.assertFalse(Path(f"{source}{suffix}").exists())
        self.assertEqual(
            report["source"]["source_snapshot_sha256"],
            evaluation.sha256_file(output / "prepared" / "source-snapshot.db"),
        )
        self.assertEqual(len(set(prepared_copy_hashes.values())), 1)
        self.assertEqual(
            report["source"]["identical_copy_sha256_before_ranker_start"],
            prepared_copy_hashes["off"],
        )
        for arm, directory in arm_directories.items():
            gate = directory / "scan-gate"
            self.assertTrue((gate / "waiting-0").is_file())
            self.assertFalse((gate / "release-0").exists())
            connection = evaluation.read_only_connection(directory / "data" / "app.db")
            try:
                self.assertIsNone(
                    connection.execute(
                        "SELECT 1 FROM recommendation_feedback WHERE id = 1"
                    ).fetchone()
                )
                for track_id in (1, 2, 3):
                    embedding, summary = connection.execute(
                        "SELECT mean_embedding, music_extractor_summary_json "
                        "FROM track_enrichment WHERE track_id = ?",
                        (track_id,),
                    ).fetchone()
                    self.assertEqual(len(embedding), 1280 * 4)
                    self.assertIsInstance(json.loads(summary), dict)
            finally:
                connection.close()
        self.assertEqual(music_state(), music_state_before)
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
