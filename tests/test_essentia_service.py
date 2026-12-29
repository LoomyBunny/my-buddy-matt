from __future__ import annotations

from datetime import datetime, timedelta, timezone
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
    "essentia_service_under_test", ROOT / "scripts" / "essentia_service.py"
)
assert SPEC is not None and SPEC.loader is not None
service = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = service
SPEC.loader.exec_module(service)


START = datetime(2026, 12, 29, 12, 0, tzinfo=timezone.utc)


class EssentiaServiceTests(unittest.TestCase):
    def config(self, root: Path) -> service.ServiceConfig:
        return service.ServiceConfig(
            app_base_url="http://127.0.0.1:8888",
            database=root / "data" / "app.db",
            music_dir=root / "music",
            output_dir=root / "data" / "enrichment" / "output",
            models_dir=root / "runtime" / "models",
            log_path=root / "data" / "enrichment" / "essentia.log",
            poll_seconds=0.01,
            script_dir=ROOT / "scripts",
            scan_started_after=START,
        )

    def test_runner_command_uses_one_default_unscanned_importing_pass(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            config = self.config(Path(temporary))
            command = service.runner_command(config)
        self.assertNotIn("--album-id", command)
        self.assertNotIn("--track-id", command)
        self.assertNotIn("--no-auto-scan", command)
        self.assertNotIn("--force", command)
        self.assertNotIn("--import", command, "automatic mode implies import")
        self.assertIn("essentia_batch.py", command[1])
        self.assertEqual(command[command.index("--base-url") + 1], "http://127.0.0.1:8888")
        self.assertEqual(
            command[command.index("--output-dir") + 1],
            str(config.output_dir),
        )

    def test_non_loopback_import_target_is_rejected(self) -> None:
        for value in [
            "http://example.com",
            "https://127.0.0.1:8888",
            "http://user@127.0.0.1:8888",
            "http://127.0.0.1:8888/?target=remote",
        ]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                service.validate_base_url(value)

    def test_previous_containers_completed_scan_does_not_release_runner(self) -> None:
        previous = START - timedelta(seconds=1)
        self.assertEqual(service.scan_status_state("completed", previous, START), "waiting")
        self.assertEqual(service.scan_status_state("failed", previous, START), "waiting")
        self.assertEqual(service.scan_status_state("scanning", START, START), "waiting")
        self.assertEqual(service.scan_status_state("completed", START, START), "ready")
        self.assertEqual(service.scan_status_state("failed", START, START), "failed")

    def test_waits_for_current_scan_then_runs_exactly_one_batch(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            runner = service.ServiceRunner(self.config(Path(temporary)))
            with (
                mock.patch.object(runner, "wait_for_app", return_value=True),
                mock.patch.object(
                    service,
                    "read_scan_status",
                    side_effect=[
                        ("completed", START - timedelta(seconds=1)),
                        ("scanning", START),
                        ("completed", START + timedelta(seconds=1)),
                    ],
                ) as read_status,
                mock.patch.object(runner, "wait"),
                mock.patch.object(runner, "run_process", return_value=0) as run_process,
                mock.patch.object(service.signal, "signal"),
            ):
                self.assertEqual(runner.run(), 0)
            self.assertEqual(read_status.call_count, 3)
            run_process.assert_called_once_with(service.runner_command(runner.config))

    def test_failed_current_library_scan_does_not_start_enrichment(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            runner = service.ServiceRunner(self.config(Path(temporary)))
            with (
                mock.patch.object(runner, "wait_for_app", return_value=True),
                mock.patch.object(
                    service, "read_scan_status", return_value=("failed", START)
                ),
                mock.patch.object(runner, "run_process") as run_process,
                mock.patch.object(service.signal, "signal"),
            ):
                self.assertEqual(runner.run(), 2)
            run_process.assert_not_called()

    def test_default_url_uses_container_port_and_state_is_persistent(self) -> None:
        with mock.patch.dict(
            os.environ, {"PORT": "8888", "DATA_DIR": "/data"}, clear=True
        ):
            config = service.ServiceConfig.from_env()
        self.assertEqual(config.app_base_url, "http://127.0.0.1:8888")
        self.assertEqual(config.database, Path("/data/app.db"))
        self.assertEqual(config.output_dir, Path("/data/enrichment/output"))
        self.assertEqual(config.log_path, Path("/data/enrichment/essentia.log"))

    def test_stop_signals_the_whole_runner_process_group(self) -> None:
        process = mock.Mock()
        process.poll.return_value = None
        process.pid = 12345
        with mock.patch.object(service.os, "killpg") as killpg:
            service.terminate_process_group(process)
        killpg.assert_called_once_with(12345, signal.SIGTERM)

        process.poll.return_value = 0
        with mock.patch.object(service.os, "killpg") as killpg:
            service.terminate_process_group(process)
        killpg.assert_not_called()


if __name__ == "__main__":
    unittest.main()
