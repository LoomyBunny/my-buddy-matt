#!/usr/bin/env python3
import argparse
import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "persistence_rehearsal.py"
SPEC = importlib.util.spec_from_file_location("persistence_rehearsal", SCRIPT)
rehearsal = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(rehearsal)


class RehearsalGuardrailTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="my-buddy-matt-rehearsal-test-")
        self.work = Path(self.temporary.name)
        self.addCleanup(self.temporary.cleanup)

    def test_cli_requires_explicit_disposable_opt_in_before_any_docker_call(self):
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "fixture",
                "--old-image",
                "unused",
                "--new-image",
                "unused",
            ],
            text=True,
            capture_output=True,
            check=False,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--execute-disposable", result.stderr)

    def test_names_are_unique_and_never_use_live_instance_names(self):
        first = rehearsal.Drill(self.work / "first", False)
        second = rehearsal.Drill(self.work / "second", False)
        self.addCleanup(first.close)
        self.addCleanup(second.close)

        self.assertNotEqual(first.token, second.token)
        self.assertTrue(first.name("candidate").startswith("matt-persistence-"))
        self.assertNotEqual(first.name("candidate"), second.name("candidate"))
        self.assertNotIn(first.name("candidate"), {"my-buddy-matt-nas", "my-buddy-matt"})
        self.assertTrue(first.volume().startswith("matt-persistence-"))

    def test_live_style_volume_is_refused_before_docker(self):
        drill = rehearsal.Drill(self.work, False)
        self.addCleanup(drill.close)
        with mock.patch.object(rehearsal, "docker") as docker:
            with self.assertRaises(rehearsal.RehearsalError):
                drill.preflight_volume_database("my-buddy-matt-nas-data", "unused")
            with self.assertRaises(rehearsal.RehearsalError):
                drill.seed_volume_from_backup(
                    "my-buddy-matt-nas-data", "unused", self.work / "backup"
                )
        docker.assert_not_called()

    def test_volume_cleanup_requires_separate_opt_in(self):
        retained = rehearsal.Drill(self.work / "retained", False)
        retained.volumes.add("matt-persistence-retained-data")
        with mock.patch.object(rehearsal.subprocess, "run") as run:
            retained.close()
        run.assert_not_called()
        self.assertTrue((retained.work / "report.json").is_file())

        cleaned = rehearsal.Drill(self.work / "cleaned", True)
        cleaned.volumes.add("matt-persistence-cleaned-data")
        with mock.patch.object(rehearsal.subprocess, "run") as run:
            run.return_value = subprocess.CompletedProcess([], 0, "", "")
            cleaned.close()
        run.assert_called_once()
        self.assertEqual(
            run.call_args.args[0],
            ["docker", "volume", "rm", "matt-persistence-cleaned-data"],
        )
        self.assertFalse(run.call_args.kwargs["check"])
        report = json.loads((cleaned.work / "report.json").read_text())
        self.assertEqual(report["checks"]["disposable_volume_cleanup"], "requested")
        self.assertTrue(cleaned.work.is_dir(), "evidence directory must be retained")

    def test_failed_container_cleanup_is_retained_and_retried(self):
        drill = rehearsal.Drill(self.work / "retry", False)
        container = "matt-persistence-retry-container"
        drill.containers.add(container)
        with mock.patch.object(rehearsal.subprocess, "run") as run:
            run.side_effect = [
                subprocess.CompletedProcess([], 1, "", "temporary failure"),
                subprocess.CompletedProcess([], 0, "", ""),
            ]
            with self.assertRaisesRegex(rehearsal.RehearsalError, "temporary failure"):
                drill.close()
            self.assertIn(container, drill.containers)
            report = json.loads((drill.work / "report.json").read_text())
            self.assertIn("temporary failure", report["cleanup_errors"][0])

            drill.close()

        self.assertNotIn(container, drill.containers)
        self.assertEqual(run.call_count, 2)
        report = json.loads((drill.work / "report.json").read_text())
        self.assertNotIn("cleanup_errors", report)

    def test_refill_retry_validation_covers_every_stored_field(self):
        first = {
            "status": "ready",
            "session_id": "fixture-refill-session",
            "anchor_track_id": 4,
            "run_id": 3,
            "candidates": [{"id": 2}, {"id": 3}],
            "provenance": {
                "scanner_generation": "scanner",
                "ranker_version": "local-up-next-v3",
                "ranking_date": "2026-12-28",
                "input_fingerprint": "fingerprint",
                "input_revision": 5,
                "prepared_at": "2026-12-28T00:00:00.000Z",
            },
            "current_provenance": {"input_revision": 5},
            "after_position": 2,
            "next_position": 4,
            "prepared_count": 2,
            "reused_count": 0,
            "exhausted": False,
        }
        retry = copy.deepcopy(first)
        retry["prepared_count"] = 0
        retry["reused_count"] = 2
        retry["current_provenance"] = {"input_revision": 99}
        rehearsal.validate_refill_retry(first, retry)

        mutations = [
            lambda response: response.__setitem__("exhausted", True),
            lambda response: response.__setitem__("after_position", 99),
            lambda response: response.__setitem__("session_id", "other-session"),
            lambda response: response["provenance"].__setitem__("scanner_generation", "changed"),
            lambda response: response["provenance"].__setitem__("input_revision", 99),
        ]
        for mutate in mutations:
            with self.subTest(mutate=mutate):
                changed = copy.deepcopy(retry)
                mutate(changed)
                with self.assertRaises(rehearsal.RehearsalError):
                    rehearsal.validate_refill_retry(first, changed)

    def test_start_disables_pulls_and_mounts_music_read_only(self):
        music = self.work / "music"
        data = self.work / "data"
        music.mkdir()
        data.mkdir()
        drill = rehearsal.Drill(
            self.work / "drill", False, {"MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT": "2"}
        )
        calls = []

        def fake_docker(*args, check=True):
            calls.append(args)
            if args[0] == "run":
                return "disposable-container\n"
            if args[0] == "port":
                return "127.0.0.1:49152\n"
            return ""

        with mock.patch.object(rehearsal, "docker", side_effect=fake_docker):
            name, base_url = drill.start("candidate", "local-image", music, data=data)
        drill.containers.clear()
        drill.close()

        self.assertEqual(base_url, "http://127.0.0.1:49152")
        self.assertTrue(name.startswith("matt-persistence-"))
        run_args = calls[0]
        self.assertIn("--pull=never", run_args)
        self.assertIn(f"{music.resolve()}:/music:ro", run_args)
        self.assertIn(f"{data.resolve()}:/data", run_args)
        self.assertIn("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT=2", run_args)
        self.assertIn("ENRICHMENT_ENABLED=0", run_args)

    def test_enrichment_environment_override_wins_over_default(self):
        drill = rehearsal.Drill(
            self.work / "drill", False, {"ENRICHMENT_ENABLED": "1"}
        )
        self.addCleanup(drill.close)
        self.assertEqual(drill.environment["ENRICHMENT_ENABLED"], "1")

    def test_fixture_drill_preserves_default_enrichment_opt_out(self):
        drill = rehearsal.Drill(self.work / "drill", False)
        self.addCleanup(drill.close)
        args = argparse.Namespace(old_image="old", new_image="new")

        class StopDrill(Exception):
            pass

        # Stop immediately after fixture_drill configures its environment and
        # resolves the first image, before any container or Music operation.
        with mock.patch.object(rehearsal, "image_id", side_effect=StopDrill):
            with self.assertRaises(StopDrill):
                rehearsal.fixture_drill(args, drill)
        self.assertEqual(drill.environment["ENRICHMENT_ENABLED"], "0")
        self.assertEqual(drill.environment["MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE"], "2")
        self.assertEqual(
            drill.environment["MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT"], "2"
        )


if __name__ == "__main__":
    unittest.main()
