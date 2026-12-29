#!/usr/bin/env python3
"""Supervise the app and one startup Enrichment scan in the same container."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import os
import signal
import subprocess
import sys
import time
from pathlib import Path


def log(message: str) -> None:
    print(message, flush=True)


def terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


def stop_process_group(process: subprocess.Popen[bytes], timeout: float = 8) -> None:
    terminate_process_group(process)
    deadline = time.monotonic() + timeout
    while process.poll() is None and time.monotonic() < deadline:
        time.sleep(0.1)
    if process.poll() is None:
        log(f"Process {process.pid} did not stop after SIGTERM; sending SIGKILL")
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    process.wait()


def enabled_from_env() -> bool:
    value = os.environ.get("ENRICHMENT_ENABLED", "1").strip().casefold()
    if value in {"1", "true", "yes", "on"}:
        return True
    if value in {"0", "false", "no", "off"}:
        return False
    raise ValueError("ENRICHMENT_ENABLED must be 1/0, true/false, yes/no, or on/off")


class ContainerSupervisor:
    def __init__(self) -> None:
        self.app_binary = os.environ.get("APP_BINARY", "/usr/local/bin/my-buddy-matt")
        self.script_dir = Path(__file__).resolve().parent
        self.opt_out_file = Path(
            os.environ.get("ENRICHMENT_OPT_OUT_FILE", "/data/enrichment/opt-out")
        )
        try:
            self.enrichment_enabled = enabled_from_env()
        except ValueError as error:
            # Enrichment configuration must never prevent the app from starting.
            log(f"Disabling Enrichment: {error}")
            self.enrichment_enabled = False
        self.app_process: subprocess.Popen[bytes] | None = None
        self.enrichment_process: subprocess.Popen[bytes] | None = None
        self.app_started_after: str | None = None
        self.enrichment_finished = False
        self.stopping = False

    def request_stop(self, _signum: int, _frame: object) -> None:
        self.stopping = True

    def start_app(self) -> None:
        # The service uses this to distinguish this app's initial scan from the
        # completed scan row left by the previous container.
        # scan_status stores milliseconds; include the current millisecond so
        # truncation cannot make a just-started scan look older than this bound.
        self.app_started_after = (
            datetime.now(timezone.utc) - timedelta(milliseconds=1)
        ).isoformat()
        log(f"Starting app binary {self.app_binary}")
        self.app_process = subprocess.Popen([self.app_binary], start_new_session=True)

    def start_enrichment(self) -> None:
        log("Starting the same-container Enrichment service")
        environment = os.environ.copy()
        if self.app_started_after is not None:
            environment["ENRICHMENT_SCAN_STARTED_AFTER"] = self.app_started_after
        self.enrichment_process = subprocess.Popen(
            [sys.executable, str(self.script_dir / "essentia_service.py")],
            start_new_session=True,
            env=environment,
        )
        self.enrichment_finished = False

    def stop_enrichment(self) -> None:
        process = self.enrichment_process
        if process is None:
            return
        log("Stopping Enrichment runner")
        stop_process_group(process)
        self.enrichment_process = None

    def sync_enrichment(self) -> None:
        if not self.enrichment_enabled:
            return
        if self.opt_out_file.exists():
            if not self.enrichment_finished:
                log(f"Host opt-out present at {self.opt_out_file}; Enrichment is latched off")
            self.enrichment_finished = True
            if self.enrichment_process is not None:
                self.stop_enrichment()
            return
        if self.enrichment_finished:
            return

        process = self.enrichment_process
        if process is not None and process.poll() is not None:
            log(
                f"Enrichment service exited with code {process.returncode}; "
                "the app will stay running and the next retry is the next container start"
            )
            self.enrichment_process = None
            self.enrichment_finished = True
            return
        if self.enrichment_process is None:
            try:
                self.start_enrichment()
            except (OSError, ValueError) as error:
                log(f"Could not start Enrichment; the app will stay running: {error}")
                self.enrichment_process = None
                self.enrichment_finished = True

    def run(self) -> int:
        signal.signal(signal.SIGTERM, self.request_stop)
        signal.signal(signal.SIGINT, self.request_stop)
        self.start_app()
        try:
            while not self.stopping:
                app = self.app_process
                if app is not None and app.poll() is not None:
                    log(f"App exited with code {app.returncode}; stopping Enrichment")
                    self.stop_enrichment()
                    return int(app.returncode)
                self.sync_enrichment()
                time.sleep(0.2)
        finally:
            self.stop_enrichment()
            if self.app_process is not None and self.app_process.poll() is None:
                log("Stopping app binary")
                stop_process_group(self.app_process)
        return 0


def main() -> int:
    try:
        return ContainerSupervisor().run()
    except ValueError as error:
        log(f"Invalid container configuration: {error}")
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
