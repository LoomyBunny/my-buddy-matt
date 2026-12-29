#!/usr/bin/env python3
"""Run one unscanned Essentia pass after the app's initial Library scan.

The container supervisor starts this script beside the app. The app owns all
Library writes; this service invokes the existing batch runner, which imports
through loopback HTTP. Successful Tracks are skipped on every later start.
"""

from __future__ import annotations

from datetime import datetime, timezone
import os
import signal
import sqlite3
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, build_opener


@dataclass(frozen=True)
class ServiceConfig:
    app_base_url: str
    database: Path
    music_dir: Path
    output_dir: Path
    models_dir: Path
    log_path: Path
    poll_seconds: float
    script_dir: Path
    scan_started_after: datetime | None

    @classmethod
    def from_env(cls) -> "ServiceConfig":
        script_dir = Path(__file__).resolve().parent
        data_dir = Path(os.environ.get("DATA_DIR", "/data"))
        poll_seconds = float(os.environ.get("ENRICHMENT_POLL_SECONDS", "1"))
        if poll_seconds <= 0:
            raise ValueError("ENRICHMENT_POLL_SECONDS must be greater than zero")
        started_after = os.environ.get("ENRICHMENT_SCAN_STARTED_AFTER")
        return cls(
            app_base_url=os.environ.get(
                "APP_BASE_URL", f"http://127.0.0.1:{os.environ.get('PORT', '8080')}"
            ),
            database=Path(os.environ.get("DATABASE", str(data_dir / "app.db"))),
            music_dir=Path(os.environ.get("MUSIC_DIR", "/music")),
            output_dir=Path(
                os.environ.get("ENRICHMENT_OUTPUT_DIR", str(data_dir / "enrichment" / "output"))
            ),
            models_dir=Path(os.environ.get("MODELS_DIR", "/opt/essentia/models")),
            log_path=Path(
                os.environ.get("ENRICHMENT_LOG_PATH", str(data_dir / "enrichment" / "essentia.log"))
            ),
            poll_seconds=poll_seconds,
            script_dir=script_dir,
            scan_started_after=(
                parse_timestamp(started_after) if started_after is not None else None
            ),
        )


def log(message: str) -> None:
    print(message, flush=True)


def parse_timestamp(value: str) -> datetime:
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("scan timestamps must include a timezone")
    return parsed.astimezone(timezone.utc)


def validate_base_url(value: str) -> None:
    parsed = urlsplit(value)
    # Accessing .port also rejects malformed port values.
    _ = parsed.port
    if (
        parsed.scheme != "http"
        or parsed.hostname not in {"127.0.0.1", "localhost", "::1"}
        or parsed.username is not None
        or parsed.password is not None
        or parsed.query
        or parsed.fragment
    ):
        raise ValueError("APP_BASE_URL must be an HTTP loopback URL without credentials")


def runner_command(config: ServiceConfig) -> list[str]:
    # No Album/Track selector means automatic mode. Automatic mode imports each
    # result and selects only Tracks with no Enrichment row; --force is forbidden.
    return [
        sys.executable,
        str(config.script_dir / "essentia_batch.py"),
        "--database",
        str(config.database),
        "--music-dir",
        str(config.music_dir),
        "--output-dir",
        str(config.output_dir),
        "--models-dir",
        str(config.models_dir),
        "--base-url",
        config.app_base_url,
        "--log-file",
        str(config.log_path),
    ]


def read_scan_status(config: ServiceConfig) -> tuple[str, datetime] | None:
    """Read scan state without taking a write lock on the app's database."""

    try:
        uri = config.database.resolve(strict=True).as_uri() + "?mode=ro"
        connection = sqlite3.connect(uri, uri=True)
        try:
            connection.execute("PRAGMA query_only = ON")
            row = connection.execute(
                "SELECT state, started_at FROM scan_status WHERE id = 1"
            ).fetchone()
        finally:
            connection.close()
    except (OSError, sqlite3.Error):
        return None
    if row is None:
        return None
    return str(row[0]), parse_timestamp(str(row[1]))


def scan_status_state(
    state: str, started_at: datetime, scan_started_after: datetime | None
) -> str:
    """Ignore a previous container's completed/failed scan during app startup."""

    if scan_started_after is not None and started_at < scan_started_after:
        return "waiting"
    if state == "completed":
        return "ready"
    if state == "failed":
        return "failed"
    return "waiting"


class ServiceRunner:
    def __init__(self, config: ServiceConfig):
        self.config = config
        self.stopping = False
        self.process: subprocess.Popen[bytes] | None = None

    def request_stop(self, _signum: int, _frame: object) -> None:
        self.stopping = True
        process = self.process
        if process is not None and process.poll() is None:
            terminate_process_group(process)

    def wait(self, seconds: float) -> None:
        deadline = time.monotonic() + seconds
        while not self.stopping:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            time.sleep(min(0.2, remaining))

    def run_process(self, command: list[str]) -> int:
        self.process = subprocess.Popen(command, start_new_session=True)
        process = self.process
        try:
            while process.poll() is None:
                if self.stopping:
                    terminate_process_group(process)
                time.sleep(0.1)
            return int(process.returncode)
        finally:
            self.process = None

    def wait_for_app(self) -> bool:
        validate_base_url(self.config.app_base_url)
        opener = build_opener(ProxyHandler({}))
        url = self.config.app_base_url.rstrip("/") + "/healthz"
        announced = False
        while not self.stopping:
            try:
                with opener.open(url, timeout=2) as response:
                    if response.status == 200:
                        log(f"App is healthy at {self.config.app_base_url}")
                        return True
            except OSError:
                pass
            if not announced:
                log("Waiting for the app health endpoint")
                announced = True
            self.wait(self.config.poll_seconds)
        return False

    def wait_for_library_scan(self) -> bool:
        """Wait for this app process's initial scan, not an older completed row."""

        previous_notice: str | None = None
        while not self.stopping:
            try:
                status = read_scan_status(self.config)
                if status is None:
                    notice = "Waiting for the app to initialize its Library database"
                    ready = False
                    failed = False
                else:
                    state, started_at = status
                    disposition = scan_status_state(
                        state, started_at, self.config.scan_started_after
                    )
                    ready = disposition == "ready"
                    failed = disposition == "failed"
                    if ready:
                        notice = "Initial Library scan completed; starting Enrichment selection"
                    elif failed:
                        notice = "Initial Library scan failed; Enrichment will not run"
                    elif self.config.scan_started_after is not None and started_at < self.config.scan_started_after:
                        notice = "Waiting for this container's initial Library scan"
                    else:
                        notice = f"Waiting for the initial Library scan (state: {state})"
                if notice != previous_notice:
                    log(notice)
                    previous_notice = notice
                if ready:
                    return True
                if failed:
                    return False
            except (OSError, ValueError) as error:
                log(f"Cannot read Library scan status: {error}")
                return False
            self.wait(self.config.poll_seconds)
        return False

    def run(self) -> int:
        signal.signal(signal.SIGTERM, self.request_stop)
        signal.signal(signal.SIGINT, self.request_stop)
        if not self.wait_for_app() or not self.wait_for_library_scan():
            return 0 if self.stopping else 2
        log("Starting one automatic pass over Tracks with no Enrichment row")
        result = self.run_process(runner_command(self.config))
        if self.stopping:
            return 0
        log(f"Enrichment pass exited with code {result}; next retry is the next container start")
        return result


def terminate_process_group(process: subprocess.Popen[bytes]) -> None:
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


def main() -> int:
    try:
        config = ServiceConfig.from_env()
        validate_base_url(config.app_base_url)
    except (OSError, ValueError) as error:
        log(f"Invalid Enrichment service configuration: {error}")
        return 2
    return ServiceRunner(config).run()


if __name__ == "__main__":
    raise SystemExit(main())
