from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import math
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "essentia_evaluation_under_test", ROOT / "scripts" / "essentia_evaluation.py"
)
assert SPEC is not None and SPEC.loader is not None
evaluation = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = evaluation
SPEC.loader.exec_module(evaluation)


BASE_COMMIT = "9508e8cc64a71204cd0e93f5a230992765936f4f"
GENRES = ("rock", "jazz", "electronic")


def fake_sha(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


class FakeRanker:
    """Deterministic stand-in for the existing HTTP ranker; no Essentia."""

    def __init__(self, spec, drop_track=False):
        self.spec = spec
        self.drop_track = drop_track
        self.calls = []
        self.connection = evaluation.read_only_connection(spec.data_dir / "app.db")

    def rank(self, request):
        self.calls.append(copy.deepcopy(request))
        current = request["current_track_id"]
        excluded = set(request["exclude_track_ids"]) | {current}
        track_ids = [
            row[0]
            for row in self.connection.execute(
                "SELECT t.id FROM tracks t JOIN media_files preferred "
                "ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id "
                "ORDER BY t.id"
            )
            if row[0] not in excluded
        ]
        if self.spec.name == "current" and current != 13:
            track_ids.reverse()
        if self.drop_track and track_ids:
            track_ids.pop()
        tracks = [
            {
                "id": track_id,
                "title": f"Track {track_id}",
                "artist_names": f"Artist {track_id}",
                "album_id": track_id,
                "album_title": f"Album {track_id}",
                "score": float(len(track_ids) - index),
            }
            for index, track_id in enumerate(track_ids)
        ]
        return {
            "tracks": tracks,
            "returned_count": len(tracks),
            "total_matching": len(tracks),
            "exhausted": True,
            "ranking_profile": {
                "name": "local-mix-v1",
                "theme": "fake",
                "history_window": "all_time",
                "ranking_date": "2026-12-27",
                "anchor_track_id": current,
            },
        }

    def close(self):
        self.connection.close()


class EssentiaEvaluationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(
            prefix="essentia-evaluation-test-", dir="/tmp/opencode"
        )
        self.root = Path(self.temporary.name)
        self.music = self.root / "music"
        self.music.mkdir()
        self.source = self.root / "source.db"
        self.decision_path = self.root / "decision.json"
        self.manifest_path = self.root / "manifest.json"
        self.fake_binary = self.root / "fake-ranker-binary"
        self.fake_binary.write_bytes(b"deterministic fake ranker; not executable by the real adapter\n")
        self.source_hash = None
        self.rankers = []
        self._create_fixture()
        self.source_hash = evaluation.sha256_file(self.source)

    def tearDown(self):
        self.temporary.cleanup()

    def _create_fixture(self):
        connection = sqlite3.connect(self.source)
        connection.executescript(
            """
            PRAGMA journal_mode = OFF;
            PRAGMA synchronous = OFF;
            BEGIN;
            CREATE TABLE users (
                id INTEGER PRIMARY KEY,
                display_name TEXT NOT NULL,
                role TEXT NOT NULL
            );
            CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
            CREATE TABLE albums (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL,
                album_artist_id INTEGER NOT NULL
            );
            CREATE TABLE tracks (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL,
                album_id INTEGER NOT NULL,
                preferred_media_file_id INTEGER,
                duration_ms INTEGER NOT NULL,
                genre TEXT
            );
            CREATE TABLE media_files (
                id INTEGER PRIMARY KEY,
                track_id INTEGER NOT NULL,
                path TEXT NOT NULL
            );
            CREATE TABLE track_artists (
                track_id INTEGER NOT NULL,
                artist_id INTEGER NOT NULL,
                position INTEGER NOT NULL,
                PRIMARY KEY (track_id, artist_id)
            );
            CREATE TABLE track_genres (
                track_id INTEGER NOT NULL,
                normalized_value TEXT NOT NULL,
                source TEXT NOT NULL,
                PRIMARY KEY (track_id, normalized_value)
            );
            CREATE TABLE track_enrichment (
                track_id INTEGER PRIMARY KEY,
                analyzer_name TEXT,
                analyzer_version TEXT,
                model_version TEXT,
                source_media_file_id INTEGER,
                source_sha256 TEXT,
                bpm REAL,
                musical_key TEXT,
                energy REAL,
                lufs REAL,
                genre_scores_json TEXT,
                provenance_json TEXT
            );
            CREATE TABLE recommendation_feedback (
                id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                track_id INTEGER,
                artist_id INTEGER,
                source_track_id INTEGER,
                anchor_track_id INTEGER,
                signal TEXT NOT NULL,
                context TEXT NOT NULL,
                schema_version INTEGER NOT NULL,
                ranker_version TEXT NOT NULL
            );
            CREATE TABLE playback_sessions (
                user_id INTEGER NOT NULL,
                id TEXT NOT NULL,
                selection_kind TEXT NOT NULL,
                selected_track_id INTEGER,
                selected_album_id INTEGER,
                selected_mix_id INTEGER,
                starting_track_id INTEGER NOT NULL,
                started_at TEXT NOT NULL,
                PRIMARY KEY (user_id, id)
            );
            CREATE TABLE mixes (
                id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                mix_type TEXT NOT NULL,
                theme TEXT NOT NULL,
                generation_key TEXT NOT NULL,
                selection_inputs_json TEXT NOT NULL,
                weights_json TEXT NOT NULL
            );
            CREATE TABLE mix_tracks (
                mix_id INTEGER NOT NULL,
                position INTEGER NOT NULL,
                track_id INTEGER NOT NULL,
                PRIMARY KEY (mix_id, position)
            );
            CREATE TABLE track_full_listens (
                id INTEGER PRIMARY KEY,
                user_id INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                track_playback_id TEXT NOT NULL,
                track_id INTEGER NOT NULL,
                crossed_at TEXT NOT NULL
            );
            INSERT INTO users (id, display_name, role) VALUES (1, 'Fake Host', 'host');
            INSERT INTO mixes VALUES (
                1, 1, 'discovery', 'fake', 'fake-mix', '{}', '{}'
            );
            INSERT INTO mix_tracks VALUES (1, 0, 5);
            COMMIT;
            """
        )
        for track_id in range(1, 19):
            genre = GENRES[(track_id - 1) // 6]
            path = self.music / f"track-{track_id}.flac"
            path.write_bytes(f"fake read-only audio {track_id}".encode("utf-8"))
            connection.execute("INSERT INTO artists VALUES (?, ?)", (track_id, f"Artist {track_id}"))
            connection.execute(
                "INSERT INTO albums VALUES (?, ?, ?)",
                (track_id, f"Album {track_id}", track_id),
            )
            connection.execute(
                "INSERT INTO tracks VALUES (?, ?, ?, ?, ?, ?)",
                (track_id, f"Track {track_id}", track_id, track_id, 180_000, genre),
            )
            connection.execute(
                "INSERT INTO media_files VALUES (?, ?, ?)",
                (track_id, track_id, path.name),
            )
            connection.execute(
                "INSERT INTO track_artists VALUES (?, ?, 0)", (track_id, track_id)
            )
            connection.execute(
                "INSERT INTO track_genres VALUES (?, ?, 'embedded-tag')", (track_id, genre)
            )
            if track_id <= 10 and track_id != 6:
                self._add_enrichment(connection, track_id, stale=False)
            elif track_id == 11:
                self._add_enrichment(connection, track_id, stale=True)
        sessions = (
            (1, "s1", "track", 1, None, None, 1),
            (1, "mix-session", "mix", None, None, 1, 1),
            (1, "s7", "track", 7, None, None, 7),
            (1, "s13", "track", 13, None, None, 13),
        )
        for user_id, session_id, kind, track_id, album_id, mix_id, starting_track_id in sessions:
            connection.execute(
                "INSERT INTO playback_sessions VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (
                    user_id,
                    session_id,
                    kind,
                    track_id,
                    album_id,
                    mix_id,
                    starting_track_id,
                    "2026-01-01T00:00:00Z",
                ),
            )
        for listen_id, track_id, session_id in (
            (1, 4, "s1"),
            (2, 5, "mix-session"),
            (3, 10, "s7"),
            (4, 16, "s13"),
            (99, 6, "s1"),
        ):
            connection.execute(
                "INSERT INTO track_full_listens VALUES (?, 1, ?, ?, ?, ?)",
                (
                    listen_id,
                    session_id,
                    f"playback-{listen_id}",
                    track_id,
                    "2026-01-02T00:00:00Z",
                ),
            )
        feedback = (
            (1, 2, None, None, 1, "like"),
            (2, 3, None, None, 1, "dislike"),
            (3, 8, None, None, 7, "like"),
            (4, None, 9, 7, 7, "exclude_artist"),
            (5, 14, None, None, 13, "like"),
            (6, 15, None, None, 13, "not_interested"),
            (99, 6, None, None, 1, "like"),
            (100, 18, None, None, 13, "dislike"),
        )
        for row_id, track_id, artist_id, source_track_id, anchor, signal in feedback:
            connection.execute(
                "INSERT INTO recommendation_feedback VALUES (?, 1, ?, ?, ?, ?, ?, 'fake-context', 1, 'explicit-feedback-v1')",
                (row_id, track_id, artist_id, source_track_id, anchor, signal),
            )
        connection.commit()
        connection.close()

    def _add_enrichment(self, connection, track_id, *, stale):
        scores = {
            f"genre_{index:02}": (index % 11) / 10.0 for index in range(87)
        }
        if track_id == 5:
            scores = {"rock": 0.8, "jazz": 0.2}
        elif track_id == 7:
            scores = {}
        provenance = {
            "analyzer": {"name": "fake-essentia", "version": "fake-1"},
            "runtime": {"kind": "deterministic fake", "real_inference": False},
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
            "INSERT INTO track_enrichment VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (
                track_id,
                "fake-essentia",
                "fake-1",
                "fake-1",
                999 if stale else track_id,
                fake_sha(f"source-{track_id}"),
                None if track_id == 2 else 120.0 + track_id,
                None if track_id == 3 else "C major",
                None if track_id == 4 else 0.5,
                None if track_id == 5 else -14.0,
                json.dumps(scores),
                json.dumps(provenance),
            ),
        )

    def manifest(self):
        strata = []
        for genre_index, genre in enumerate(GENRES):
            start = genre_index * 6 + 1
            strata.append(
                {
                    "genre": genre,
                    "track_ids": list(range(start, start + 6)),
                    "reviewer": "Fake Reviewer",
                    "reviewed_at": "2026-01-01T00:00:00Z",
                    "rationale": f"deterministic fake {genre} stratum",
                }
            )
        all_ids = list(range(1, 19))
        return {
            "schema_version": evaluation.MANIFEST_SCHEMA,
            "sample": {
                "id": "fake-three-genre-sample",
                "reviewer": "Fake Reviewer",
                "reviewed_at": "2026-01-01T00:00:00Z",
                "representative_rationale": "fake deterministic coverage of three genres; not real evidence",
                "manual_review_complete": True,
                "volkerball_only": False,
                "genre_strata": strata,
            },
            "ranking": {
                "user_id": 1,
                "source_commit": BASE_COMMIT,
                "expected_ranker_version": "local-mix-v1",
                "expected_feedback_ranker_version": "explicit-feedback-v1",
                "binary_sha256": evaluation.sha256_file(self.fake_binary),
                "weights": {
                    "genre": 0.45,
                    "history": 0.35,
                    "sonic_current": 0.15,
                    "diversity": 0.05,
                },
            },
            "cases": [
                {
                    "case_id": "rock-case",
                    "genre_stratum": "rock",
                    "selection": {"kind": "track", "id": 1},
                    "current_track_id": 1,
                    "candidate_track_ids": [
                        track_id for track_id in all_ids if track_id not in {1, 18}
                    ],
                    "exclude_track_ids": [],
                    "feedback_ids": [1, 2],
                    "full_listen_ids": [1, 2],
                    "mix_plays": [
                        {"full_listen_id": 2, "mix_id": 1, "session_id": "mix-session"}
                    ],
                    "manual_comparisons": [
                        {
                            "preferred_track_id": 2,
                            "alternative_track_id": 3,
                            "reviewer": "Fake Reviewer",
                            "reviewed_at": "2026-01-01T00:00:00Z",
                            "rationale": "fake pairwise preference",
                        }
                    ],
                },
                {
                    "case_id": "jazz-case",
                    "genre_stratum": "jazz",
                    "selection": {"kind": "track", "id": 7},
                    "current_track_id": 7,
                    "candidate_track_ids": [
                        track_id for track_id in all_ids if track_id not in {7, 18}
                    ],
                    "exclude_track_ids": [],
                    "feedback_ids": [3, 4],
                    "full_listen_ids": [3],
                    "mix_plays": [],
                    "manual_comparisons": [
                        {
                            "preferred_track_id": 8,
                            "alternative_track_id": 9,
                            "reviewer": "Fake Reviewer",
                            "reviewed_at": "2026-01-01T00:00:00Z",
                            "rationale": "fake pairwise preference",
                        }
                    ],
                },
                {
                    "case_id": "electronic-missing-case",
                    "genre_stratum": "electronic",
                    "selection": {"kind": "track", "id": 13},
                    "current_track_id": 13,
                    "candidate_track_ids": [14, 15, 16],
                    "exclude_track_ids": [],
                    "feedback_ids": [5, 6],
                    "full_listen_ids": [4],
                    "mix_plays": [],
                    "manual_comparisons": [
                        {
                            "preferred_track_id": 14,
                            "alternative_track_id": 15,
                            "reviewer": "Fake Reviewer",
                            "reviewed_at": "2026-01-01T00:00:00Z",
                            "rationale": "fake pairwise preference",
                        }
                    ],
                },
            ],
        }

    def decision(self):
        return {
            "schema_version": evaluation.DECISION_SCHEMA,
            "status": "PRE_REGISTERED",
            "acceptance_threshold": {
                "status": "PRE_REGISTERED",
                "primary_signal": "explicit_feedback",
                "criteria": [
                    {
                        "metric": "current_minus_off.explicit_feedback_primary.macro_recall_at_25",
                        "operator": ">=",
                        "value": 0.0,
                        "rationale": "fake test criterion only; not a real maintainer threshold",
                    }
                ],
                "rationale": "fake pre-registration for deterministic tests",
            },
            "pre_registration": {
                "registered_by": "Fake Maintainer",
                "registered_at": "2026-01-01T00:00:00Z",
                "results_seen": False,
            },
            "go_no_go": {"status": "PENDING", "decision": None},
        }

    def write_inputs(self, manifest=None, decision=None):
        self.manifest_path.write_text(
            json.dumps(manifest if manifest is not None else self.manifest()), encoding="utf-8"
        )
        self.decision_path.write_text(
            json.dumps(decision if decision is not None else self.decision()), encoding="utf-8"
        )

    def run_evaluation(self, name="run", *, manifest=None, decision=None, drop_track=False):
        self.write_inputs(manifest, decision)
        output = self.root / name

        def factory(spec):
            ranker = FakeRanker(spec, drop_track=drop_track)
            self.rankers.append(ranker)
            return ranker

        report = evaluation.execute_evaluation(
            manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
            decision=evaluation.load_pre_registered_decision(self.decision_path),
            decision_path=self.decision_path,
            source_db=self.source,
            music_dir=self.music,
            output_dir=output,
            ranker_factory=factory,
            provenance={
                "data_mode": "DETERMINISTIC_FAKE_DATA",
                "binary_sha256": evaluation.sha256_file(self.fake_binary),
                "manifest_sha256": evaluation.sha256_file(self.manifest_path),
                "require_binary_match": True,
                "ranker_implementation": "fake-ranker-v1; no production scoring",
            },
        )
        return report, output

    def execute_current(self, name, *, manifest=None, decision=None, factory=None, provenance=None):
        self.write_inputs(manifest, decision)
        return evaluation.execute_evaluation(
            manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
            decision=evaluation.load_pre_registered_decision(self.decision_path),
            decision_path=self.decision_path,
            source_db=self.source,
            music_dir=self.music,
            output_dir=self.root / name,
            ranker_factory=factory or (lambda spec: self.fail("ranker must not start")),
            provenance=provenance or {
                "data_mode": "DETERMINISTIC_FAKE_DATA",
                "binary_sha256": evaluation.sha256_file(self.fake_binary),
                "ranker_implementation": "fake-ranker-v1; no production scoring",
            },
        )

    def test_end_to_end_fake_evaluation_is_paired_held_out_and_pending(self):
        report, output = self.run_evaluation()
        self.assertEqual(report["status"], "METRICS_COMPLETE__MAINTAINER_DECISION_PENDING")
        self.assertEqual(report["decision"]["go_no_go"], "PENDING")
        self.assertFalse(report["decision"]["decision_recorded_by_maintainer"])
        self.assertEqual(report["evaluation_date"], "2026-12-27")
        self.assertEqual(
            report["source"]["source_snapshot_sha256"],
            evaluation.sha256_file(output / "prepared" / "source-snapshot.db"),
        )
        self.assertEqual(report["source"]["manifest_sha256"], evaluation.sha256_file(self.manifest_path))
        self.assertIn("criteria_evaluation", report["decision"])
        self.assertEqual(len(report["cases"]), 3)
        self.assertEqual(len(self.rankers), 2)
        self.assertEqual([len(ranker.calls) for ranker in self.rankers], [3, 3])
        self.assertEqual(
            report["decision"]["pre_registered_decision_sha256"],
            evaluation.sha256_file(self.decision_path),
        )
        self.assertEqual(
            evaluation.sha256_file(output / "pre-registered-decision.json"),
            report["decision"]["pre_registered_decision_sha256"],
        )
        self.assertEqual(
            evaluation.sha256_file(output / "pre-registered-manifest.json"),
            report["source"]["manifest_sha256"],
        )
        for record in report["rankings_record"]:
            off = set(record["arms"]["off"]["track_ids"])
            current = set(record["arms"]["current"]["track_ids"])
            self.assertEqual(off, current)
        primary = report["metrics"]["arms"]["off"]["explicit_feedback_primary"]
        self.assertEqual(primary["evaluated_case_count"], 3)
        self.assertEqual(primary["relevant_count"], 3)
        self.assertEqual(primary["negative_count"], 3)
        self.assertEqual(
            report["metrics"]["arms"]["off"][
                "same_anchor_cross_selection_mix_plays_supporting_only"
            ]["relevant_count"],
            1,
        )
        self.assertEqual(
            report["metrics"]["arms"]["off"]["manual_preferences"]["comparison_count"], 3
        )
        missing_case = next(
            case for case in report["cases"] if case["case_id"] == "electronic-missing-case"
        )
        self.assertTrue(missing_case["arms"]["off"]["missing_data"]["all_low_level_missing"])
        self.assertTrue(
            missing_case["arms"]["off"]["missing_data"][
                "all_missing_ordering_matches_current"
            ]
        )
        self.assertEqual(report["coverage"]["library"]["total_tracks"], 18)
        self.assertEqual(report["coverage"]["library"]["playable_tracks"], 18)
        self.assertIn(
            "bpm", report["coverage"]["library"]["low_level_descriptors"]
        )
        self.assertIn(
            "valid_87_class_scores",
            report["coverage"]["library"]["experimental_87_class_genre_inference"],
        )
        self.assertEqual(report["model_provenance"]["status"], "RECORDED_FROM_CURRENT_ENRICHMENT")
        first_provenance = report["model_provenance"]["records"][0]
        self.assertEqual(first_provenance["sql_identity"]["analyzer_name"], "fake-essentia")
        self.assertEqual(first_provenance["sql_identity"]["analyzer_version"], "fake-1")
        self.assertEqual(first_provenance["sql_identity"]["model_version"], "fake-1")
        provenance_text = json.dumps(report["model_provenance"])
        self.assertIn(fake_sha("embedding-1"), provenance_text)
        self.assertIn(fake_sha("classifier-1"), provenance_text)
        self.assertNotIn(
            "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1",
            provenance_text,
        )
        self.assertEqual(evaluation.sha256_file(self.source), self.source_hash)
        for arm in ("sonic-off", "sonic-current"):
            connection = evaluation.read_only_connection(output / arm / "data" / "app.db")
            try:
                remaining_feedback = {
                    row[0]
                    for row in connection.execute("SELECT id FROM recommendation_feedback")
                }
                remaining_listens = {
                    row[0] for row in connection.execute("SELECT id FROM track_full_listens")
                }
            finally:
                connection.close()
            self.assertEqual(remaining_feedback, {99, 100})
            self.assertEqual(remaining_listens, {99})
        self.assertEqual(
            evaluation.sha256_file(output / "sonic-off" / "data" / "app.db"),
            evaluation.sha256_file(output / "sonic-current" / "data" / "app.db"),
        )
        for track_id in range(1, 19):
            self.assertEqual(
                (self.music / f"track-{track_id}.flac").read_bytes(),
                f"fake read-only audio {track_id}".encode("utf-8"),
            )
        markdown = (output / "report.md").read_text(encoding="utf-8")
        self.assertIn("Go/no-go: PENDING", markdown)
        self.assertIn("low-level descriptors", markdown)
        self.assertIn("experimental 87-class genre inference", markdown)

    def test_recall_ndcg_and_negative_avoidance_use_top_25(self):
        ranking = list(range(1, 31))
        relevant = {2, 25, 26}
        self.assertAlmostEqual(evaluation.recall_at_k(ranking, relevant), 2 / 3)
        expected_dcg = 1 / math.log2(3) + 1 / math.log2(26)
        expected_ideal = 1 + 1 / math.log2(3) + 1 / math.log2(4)
        self.assertAlmostEqual(
            evaluation.ndcg_at_k(ranking, relevant), expected_dcg / expected_ideal
        )
        self.assertEqual(
            evaluation.negative_label_avoidance_fraction(ranking, {1, 30}), 0.5
        )
        metrics = evaluation.ranking_metrics(ranking, relevant, {1, 30})
        self.assertEqual(metrics["negative_top25_violation_rate"], 1 / 25)
        self.assertEqual(metrics["negative_top25_avoidance_rate"], 24 / 25)
        self.assertIsNone(evaluation.recall_at_k(ranking, set()))
        self.assertIsNone(evaluation.ndcg_at_k(ranking, set()))
        self.assertIsNone(evaluation.negative_label_avoidance_fraction(ranking, set()))
        all_negative = evaluation.ranking_metrics(
            list(range(1, 26)), set(), set(range(1, 101))
        )
        self.assertEqual(all_negative["negative_label_avoidance_fraction"], 0.75)
        self.assertEqual(all_negative["negative_top25_violation_rate"], 1.0)
        self.assertEqual(all_negative["negative_top25_avoidance_rate"], 0.0)
        no_negative = evaluation.ranking_metrics(ranking, relevant)
        self.assertIsNone(no_negative["negative_top25_violation_rate"])
        self.assertIsNone(no_negative["negative_top25_avoidance_rate"])
        self.assertEqual(no_negative["negative_evaluated_top25_count"], 0)

    def test_pending_decision_template_is_rejected_before_any_output(self):
        decision = self.decision()
        decision["status"] = "PENDING"
        decision["acceptance_threshold"]["status"] = "PENDING"
        decision["acceptance_threshold"]["criteria"] = []
        self.write_inputs(decision=decision)
        output = self.root / "pending-must-not-run"
        with self.assertRaisesRegex(evaluation.EvaluationError, "PRE_REGISTERED"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=decision,
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=output,
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )
        self.assertFalse(output.exists())
        self.assertEqual(self.rankers, [])

    def test_single_genre_and_volkerball_only_samples_are_rejected(self):
        single = self.manifest()
        single["sample"]["genre_strata"] = single["sample"]["genre_strata"][:1]
        self.write_inputs(manifest=single)
        with self.assertRaisesRegex(evaluation.EvaluationError, "at least two"):
            evaluation.load_manifest(self.manifest_path)
        volkerball = self.manifest()
        volkerball["sample"]["volkerball_only"] = True
        self.write_inputs(manifest=volkerball)
        with self.assertRaisesRegex(evaluation.EvaluationError, "not representative"):
            evaluation.load_manifest(self.manifest_path)

    def test_unreviewed_candidate_is_rejected(self):
        manifest = self.manifest()
        manifest["cases"][0]["candidate_track_ids"].append(19)
        self.write_inputs(manifest=manifest)
        with self.assertRaisesRegex(evaluation.EvaluationError, "reviewed sample"):
            evaluation.load_manifest(self.manifest_path)

    def test_candidate_pool_mismatch_fails_closed_without_report(self):
        with self.assertRaisesRegex(evaluation.EvaluationError, "candidate pool mismatch"):
            self.run_evaluation(name="mismatch", drop_track=True)
        self.assertFalse((self.root / "mismatch" / "report.json").exists())
        self.assertFalse((self.root / "mismatch" / "report.md").exists())

    def test_mix_play_requires_mix_membership(self):
        connection = sqlite3.connect(self.source)
        connection.execute("DELETE FROM mix_tracks WHERE mix_id = 1 AND track_id = 5")
        connection.commit()
        connection.close()
        self.write_inputs()
        with self.assertRaisesRegex(evaluation.EvaluationError, "not a member"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "bad-mix-play",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )

    def test_mix_play_requires_mix_session_context(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "UPDATE playback_sessions SET selection_kind = 'track', selected_track_id = 1, "
            "selected_mix_id = NULL WHERE id = 'mix-session'"
        )
        connection.commit()
        connection.close()
        self.write_inputs()
        with self.assertRaisesRegex(evaluation.EvaluationError, "not attributed"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "bad-mix-context",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )

    def test_feedback_must_be_scoped_to_case_anchor(self):
        connection = sqlite3.connect(self.source)
        connection.execute("UPDATE recommendation_feedback SET anchor_track_id = 7 WHERE id = 1")
        connection.commit()
        connection.close()
        self.write_inputs()
        with self.assertRaisesRegex(evaluation.EvaluationError, "not scoped"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "bad-anchor",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )

    def test_training_negative_feedback_cannot_silently_change_pool(self):
        manifest = self.manifest()
        manifest["cases"][2]["candidate_track_ids"].append(18)
        self.write_inputs(manifest=manifest)
        with self.assertRaisesRegex(evaluation.EvaluationError, "training feedback"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "training-negative",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )

    def test_contradictory_explicit_labels_are_rejected(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "INSERT INTO recommendation_feedback VALUES "
            "(7, 1, 3, NULL, NULL, 1, 'like', 'fake-context', 1, 'explicit-feedback-v1')"
        )
        connection.commit()
        connection.close()
        manifest = self.manifest()
        manifest["cases"][0]["feedback_ids"].append(7)
        self.write_inputs(manifest=manifest)
        with self.assertRaisesRegex(evaluation.EvaluationError, "contradictory"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "contradictory",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )

    def test_missing_model_hashes_remain_missing(self):
        connection = sqlite3.connect(self.source)
        connection.execute("UPDATE track_enrichment SET provenance_json = '{}'")
        connection.commit()
        connection.close()
        report, _ = self.run_evaluation(name="missing-provenance")
        records = report["model_provenance"]["records"]
        self.assertTrue(records)
        for record in records:
            self.assertIsNone(record["models"]["embedding"]["sha256"])
            self.assertIsNone(record["models"]["classifier"]["sha256"])
            self.assertTrue(record["issues"])
        self.assertNotIn(fake_sha("embedding-1"), json.dumps(records))

    def test_output_outside_disposable_root_is_rejected_without_creation(self):
        self.write_inputs()
        output = Path("/tmp") / f"essentia-evaluation-forbidden-{self.root.name}"
        with self.assertRaisesRegex(evaluation.EvaluationError, "/tmp/opencode"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=output,
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )
        self.assertFalse(output.exists())

    def test_cross_context_history_becomes_history_only_holdout_not_labels(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "INSERT INTO track_full_listens VALUES (5, 1, 's7', 'playback-5', 4, '2026-01-03T00:00:00Z')"
        )
        connection.execute(
            "INSERT INTO track_full_listens VALUES (6, 1, 's7', 'playback-6', 2, '2026-01-03T00:00:00Z')"
        )
        connection.commit()
        connection.close()
        report, output = self.run_evaluation(name="cross-context-history")
        self.assertEqual(
            report["evaluation_labels"]["history_only_full_listen_ids"], [5, 6]
        )
        self.assertEqual(
            report["evaluation_labels"]["label_row_ids"]["full_listen_ids"],
            [1, 2, 3, 4],
        )
        self.assertEqual(report["metrics"]["label_counts"]["full_listen_label_row_count"], 3)
        snapshot = evaluation.read_only_connection(output / "prepared" / "source-snapshot.db")
        try:
            self.assertIsNotNone(
                snapshot.execute("SELECT 1 FROM track_full_listens WHERE id = 5").fetchone()
            )
        finally:
            snapshot.close()
        for arm in ("sonic-off", "sonic-current"):
            connection = evaluation.read_only_connection(output / arm / "data" / "app.db")
            try:
                self.assertEqual(
                    [row[0] for row in connection.execute("SELECT id FROM track_full_listens")],
                    [99],
                )
            finally:
                connection.close()

    def test_all_listens_can_be_held_out_with_rows_and_unique_tracks_reported(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "INSERT INTO track_full_listens VALUES (5, 1, 's1', 'playback-5', 4, '2026-01-03T00:00:00Z')"
        )
        connection.commit()
        connection.close()
        manifest = self.manifest()
        manifest["cases"][0]["full_listen_ids"] = [1, 2, 5]

        def factory(spec):
            ranker = FakeRanker(spec)
            self.rankers.append(ranker)
            return ranker

        report = self.execute_current("all-listens-held-out", manifest=manifest, factory=factory)
        self.assertEqual(report["metrics"]["label_counts"]["full_listen_label_row_count"], 4)
        self.assertEqual(report["metrics"]["label_counts"]["mix_play_label_row_count"], 1)
        self.assertEqual(
            report["metrics"]["arms"]["off"][
                "held_out_full_listens_supporting_only"
            ]["relevant_count"],
            3,
        )
        self.assertEqual(
            report["metrics"]["arms"]["off"][
                "held_out_full_listens_supporting_only"
            ]["relevant_count"],
            3,
            "Recall/NDCG denominators are unique Tracks, not listen occurrences",
        )

    def test_mix_play_must_share_the_case_anchor(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "UPDATE playback_sessions SET starting_track_id = 7 WHERE id = 'mix-session'"
        )
        connection.commit()
        connection.close()
        with self.assertRaisesRegex(evaluation.EvaluationError, "different anchor"):
            self.execute_current("cross-anchor-mix")

    def test_general_full_listen_must_match_case_selection(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "UPDATE playback_sessions SET selection_kind = 'album', selected_track_id = NULL, "
            "selected_album_id = 1 WHERE id = 's1'"
        )
        connection.commit()
        connection.close()
        with self.assertRaisesRegex(evaluation.EvaluationError, "case selection context"):
            self.execute_current("wrong-listen-context")

    def test_album_feedback_context_is_rejected_as_unverifiable(self):
        manifest = self.manifest()
        manifest["cases"][0]["selection"] = {"kind": "album", "id": 1}
        with self.assertRaisesRegex(evaluation.EvaluationError, "cannot be verified"):
            self.execute_current("album-feedback", manifest=manifest)

    def test_wal_sidecar_source_is_rejected(self):
        Path(str(self.source) + "-wal").write_bytes(b"un checkpointed fake WAL")
        with self.assertRaisesRegex(evaluation.EvaluationError, "sidecar"):
            self.execute_current("wal-source")
        self.assertFalse((self.root / "wal-source" / "report.json").exists())

    def test_binary_hash_mismatch_is_rejected_before_output(self):
        manifest = self.manifest()
        manifest["ranking"]["binary_sha256"] = "0" * 64
        self.write_inputs(manifest=manifest)
        with self.assertRaisesRegex(evaluation.EvaluationError, "differs from the pre-recorded"):
            evaluation.execute_evaluation(
                manifest=evaluation.load_manifest(self.manifest_path),
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "binary-mismatch",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={
                    "data_mode": "DETERMINISTIC_FAKE_DATA",
                    "binary_sha256": evaluation.sha256_file(self.fake_binary),
                    "require_binary_match": True,
                    "ranker_implementation": "fake",
                },
            )
        self.assertFalse((self.root / "binary-mismatch").exists())
        with self.assertRaisesRegex(evaluation.EvaluationError, "does not match"):
            evaluation.preflight_binary(
                self.fake_binary, "0" * 64, manifest["ranking"]["weights"]
            )

    def test_malformed_pre_registered_criteria_are_rejected(self):
        for field, value in (
            ("metric", "x"),
            (
                "metric",
                "current_minus_off.same_anchor_cross_selection_mix_plays_supporting_only.macro_recall_at_25",
            ),
            ("operator", "?"),
            ("value", None),
        ):
            with self.subTest(field=field):
                decision = self.decision()
                decision["acceptance_threshold"]["criteria"][0][field] = value
                self.write_inputs(decision=decision)
                with self.assertRaises(evaluation.EvaluationError):
                    evaluation.load_pre_registered_decision(self.decision_path)

    def test_criterion_evaluation_distinguishes_pass_fail_and_not_meaningful(self):
        criterion = self.decision()["acceptance_threshold"]["criteria"][0]
        report = {
            "metrics": {
                "current_minus_off": {
                    "explicit_feedback_primary": {"macro_recall_at_25": 0.25}
                }
            }
        }
        criterion["operator"] = ">="
        criterion["value"] = 0.2
        self.assertEqual(evaluation.evaluate_criteria(report, [criterion])[0]["status"], "PASS")
        criterion["value"] = 0.3
        self.assertEqual(evaluation.evaluate_criteria(report, [criterion])[0]["status"], "FAIL")
        report["metrics"]["current_minus_off"]["explicit_feedback_primary"][
            "macro_recall_at_25"
        ] = None
        self.assertEqual(
            evaluation.evaluate_criteria(report, [criterion])[0]["status"],
            "NOT_MEANINGFUL",
        )

    def test_cleanup_attempts_both_rankers_and_fails_closed(self):
        closed = []

        class CloseFailRanker(FakeRanker):
            def close(self):
                super().close()
                closed.append(self.spec.name)
                if self.spec.name == "off":
                    raise RuntimeError("fake close failure")

        def factory(spec):
            ranker = CloseFailRanker(spec)
            self.rankers.append(ranker)
            return ranker

        with self.assertRaisesRegex(evaluation.EvaluationError, "cleanup failed"):
            self.execute_current("cleanup-failure", factory=factory)
        self.assertEqual(closed, ["off", "current"])
        self.assertFalse((self.root / "cleanup-failure" / "report.json").exists())

    def test_manifest_mutation_before_execution_is_rejected(self):
        self.write_inputs()
        loaded = evaluation.load_manifest(self.manifest_path)
        changed = json.loads(self.manifest_path.read_text(encoding="utf-8"))
        changed["sample"]["id"] = "mutated-after-load"
        self.manifest_path.write_text(json.dumps(changed), encoding="utf-8")
        with self.assertRaisesRegex(evaluation.EvaluationError, "differs from the exact manifest"):
            evaluation.execute_evaluation(
                manifest=loaded,
                manifest_path=self.manifest_path,
                decision=evaluation.load_pre_registered_decision(self.decision_path),
                decision_path=self.decision_path,
                source_db=self.source,
                music_dir=self.music,
                output_dir=self.root / "manifest-mutation",
                ranker_factory=lambda spec: self.fail("ranker must not start"),
                provenance={},
            )
        self.assertFalse((self.root / "manifest-mutation").exists())

    def test_app_ranker_rechecks_binary_before_spawn(self):
        spec = evaluation.ArmSpec(
            name="binary-mutation",
            data_dir=self.root,
            music_dir=self.music,
            scan_gate_dir=self.root / "binary-gate",
            log_path=self.root / "binary.log",
            weights=self.manifest()["ranking"]["weights"],
            sonic_weight=0.15,
            binary_sha256="0" * 64,
        )
        with mock.patch.object(evaluation.subprocess, "Popen") as popen:
            with self.assertRaisesRegex(evaluation.EvaluationError, "binary changed"):
                evaluation.AppRanker(spec, self.fake_binary)
            popen.assert_not_called()

    def test_preflight_temp_is_removed_when_close_fails(self):
        created_roots = []

        class CloseFailApp:
            def __init__(self, spec, binary):
                self.spec = spec
                spec.scan_gate_dir.mkdir(parents=True)
                (spec.scan_gate_dir / "waiting-0").write_bytes(b"fake gate")
                created_roots.append(spec.scan_gate_dir.parent)

            def close(self):
                raise RuntimeError("fake preflight close failure")

        with mock.patch.object(evaluation, "AppRanker", CloseFailApp):
            with self.assertRaisesRegex(RuntimeError, "fake preflight close"):
                evaluation.preflight_binary(
                    self.fake_binary,
                    evaluation.sha256_file(self.fake_binary),
                    self.manifest()["ranking"]["weights"],
                )
        self.assertEqual(len(created_roots), 1)
        self.assertFalse(created_roots[0].exists())

    def test_clean_wal_mode_source_without_sidecars_uses_immutable_backup(self):
        connection = sqlite3.connect(self.source)
        mode = connection.execute("PRAGMA journal_mode=WAL").fetchone()[0]
        self.assertEqual(str(mode).lower(), "wal")
        connection.commit()
        connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
        connection.close()
        self.assertFalse(Path(str(self.source) + "-wal").exists())
        self.assertFalse(Path(str(self.source) + "-shm").exists())
        before, _ = evaluation.freeze_source(
            self.source, self.root / "clean-wal-snapshot.db"
        )
        self.assertEqual(evaluation.frozen_source_state(self.source), before)

    def test_source_symlink_is_rejected(self):
        self.write_inputs()
        link = self.root / "source-link.db"
        link.symlink_to(self.source)
        with self.assertRaisesRegex(evaluation.EvaluationError, "symlinks are forbidden"):
            evaluation.prepare_evaluation(
                evaluation.load_manifest(self.manifest_path),
                link,
                self.root / "symlink-output",
                self.music,
            )
        self.assertFalse((self.root / "symlink-output").exists())

    def test_null_sql_model_version_is_not_a_conflict(self):
        connection = sqlite3.connect(self.source)
        connection.execute(
            "UPDATE track_enrichment SET model_version = NULL WHERE track_id = 1"
        )
        connection.commit()
        connection.close()
        report, _ = self.run_evaluation(name="null-model-version")
        record = next(
            record
            for record in report["model_provenance"]["records"]
            if 1 in record["track_ids"]
        )
        self.assertIsNone(record["sql_identity"]["model_version"])
        self.assertFalse(
            any("conflicts" in issue for issue in record["issues"]),
            record["issues"],
        )


if __name__ == "__main__":
    unittest.main()
