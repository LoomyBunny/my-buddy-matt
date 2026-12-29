from __future__ import annotations

import importlib.util
import os
from pathlib import Path
import signal
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "essentia_container_under_test", ROOT / "scripts" / "essentia_container.py"
)
assert SPEC is not None and SPEC.loader is not None
container = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = container
SPEC.loader.exec_module(container)


class EssentiaContainerTests(unittest.TestCase):
    def supervisor(self, root: str) -> container.ContainerSupervisor:
        supervisor = container.ContainerSupervisor()
        supervisor.opt_out_file = Path(root) / "opt-out"
        return supervisor

    def test_starts_enrichment_beside_app_unless_opted_out(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            supervisor = self.supervisor(temporary)
            with mock.patch.object(supervisor, "start_enrichment") as start:
                supervisor.sync_enrichment()
                start.assert_called_once_with()

            supervisor = self.supervisor(temporary)
            supervisor.opt_out_file.write_text("opt out")
            with mock.patch.object(supervisor, "start_enrichment") as start:
                supervisor.sync_enrichment()
                start.assert_not_called()

    def test_exited_runner_is_not_restarted_until_container_restart(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            supervisor = self.supervisor(temporary)
            process = mock.Mock()
            process.poll.return_value = 2
            process.returncode = 2
            supervisor.enrichment_process = process
            with mock.patch.object(supervisor, "start_enrichment") as start:
                supervisor.sync_enrichment()
                supervisor.sync_enrichment()
                start.assert_not_called()
            self.assertTrue(supervisor.enrichment_finished)
            self.assertIsNone(supervisor.enrichment_process)

    def test_opt_out_is_latched_until_the_next_container_start(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            supervisor = self.supervisor(temporary)
            supervisor.opt_out_file.write_text("opt out")
            with mock.patch.object(supervisor, "start_enrichment") as start:
                supervisor.sync_enrichment()
                supervisor.opt_out_file.unlink()
                supervisor.sync_enrichment()
                start.assert_not_called()
            self.assertTrue(supervisor.enrichment_finished)

    def test_enrichment_spawn_failure_does_not_stop_the_app(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            supervisor = self.supervisor(temporary)
            with mock.patch.object(
                supervisor, "start_enrichment", side_effect=OSError("missing Python")
            ):
                supervisor.sync_enrichment()
                supervisor.sync_enrichment()
            self.assertTrue(supervisor.enrichment_finished)
            self.assertIsNone(supervisor.enrichment_process)

    def test_enrichment_receives_this_app_process_start_boundary(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            supervisor = self.supervisor(temporary)
            supervisor.app_started_after = "2026-12-29T12:00:00+00:00"
            with mock.patch.object(container.subprocess, "Popen") as popen:
                supervisor.start_enrichment()
            environment = popen.call_args.kwargs["env"]
            self.assertEqual(
                environment["ENRICHMENT_SCAN_STARTED_AFTER"],
                "2026-12-29T12:00:00+00:00",
            )
            self.assertEqual(popen.call_args.kwargs["start_new_session"], True)

    def test_environment_can_disable_enrichment(self) -> None:
        with mock.patch.dict(os.environ, {"ENRICHMENT_ENABLED": "0"}, clear=True):
            supervisor = container.ContainerSupervisor()
        self.assertFalse(supervisor.enrichment_enabled)
        with mock.patch.dict(os.environ, {"ENRICHMENT_ENABLED": "invalid"}, clear=True):
            supervisor = container.ContainerSupervisor()
        self.assertFalse(supervisor.enrichment_enabled)

    def test_stop_signals_the_process_group(self) -> None:
        process = mock.Mock()
        process.poll.return_value = None
        process.pid = 54321
        with mock.patch.object(container.os, "killpg") as killpg:
            container.terminate_process_group(process)
        killpg.assert_called_once_with(54321, signal.SIGTERM)

    def test_opt_out_defaults_to_persistent_data_volume(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=True):
            supervisor = container.ContainerSupervisor()
        self.assertEqual(supervisor.opt_out_file, Path("/data/enrichment/opt-out"))

    def test_both_images_use_the_same_container_supervisor(self) -> None:
        for filename in ["Dockerfile", "Dockerfile.buildkit"]:
            with self.subTest(filename=filename):
                dockerfile = (ROOT / filename).read_text()
                self.assertIn("FROM python:3.12-slim-bookworm AS runtime", dockerfile)
                self.assertIn("scripts/essentia_service.py", dockerfile)
                self.assertIn(
                    'ENTRYPOINT ["/usr/local/bin/python", '
                    '"/opt/my-buddy-matt/essentia_container.py"]',
                    dockerfile,
                )

    def test_launcher_mounts_only_the_read_only_runtime_not_host_os(self) -> None:
        launcher = (ROOT / "scripts" / "start-app-with-enrichment.sh").read_text()
        self.assertIn('"$RUNTIME_ROOT":/opt/essentia:ro', launcher)
        self.assertIn('"$MUSIC_SOURCE":/music:ro', launcher)
        self.assertNotIn("--entrypoint", launcher)
        for host_path in ["/usr:", "/lib:", "/lib64:", "/scripts:", "docker.sock"]:
            self.assertNotIn(host_path, launcher)


if __name__ == "__main__":
    unittest.main()
