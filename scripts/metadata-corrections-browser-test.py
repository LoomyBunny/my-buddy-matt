#!/usr/bin/env python3
"""Firefox acceptance for the explicit offline Metadata Correction workflow.

Boots BIN with a unique disposable DATA_DIR and read-only MUSIC_DIR under
/tmp/opencode. After route integration, BIN defaults to the real app binary.
The workstream verification can instead point BIN at an external harness that
merges metadata_coverage::corrections::router without editing shared routes.
No provider, container, live DB, npm package, or Media File write is used.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request

ROOT = Path(__file__).resolve().parent.parent
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
RECORDING = "33333333-3333-4333-8333-333333333333"


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request_json(url, method="GET", body=None, timeout=30):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with OPENER.open(request, timeout=timeout) as response:
            payload = json.load(response)
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{method} {url}: {error.read().decode()}") from error
    value = payload.get("value")
    if isinstance(value, dict) and value.get("error"):
        raise RuntimeError(f"{method} {url}: {value['error']}")
    return value


def http_ok(url):
    try:
        with OPENER.open(url, timeout=1) as response:
            return 200 <= response.status < 400
    except Exception:
        return False


def wait_until(predicate, message, timeout=20):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except Exception as error:
            last_error = error
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {message}; last error: {last_error}")


class App:
    def __init__(self, binary, data_dir, music_dir, port, log_dir):
        self.binary = binary
        self.data_dir = data_dir
        self.music_dir = music_dir
        self.port = port
        self.log_dir = log_dir
        self.process = None
        self.log = None
        self.start()

    def start(self):
        self.log = (self.log_dir / f"app-{time.time_ns()}.log").open("wb")
        env = os.environ.copy()
        env.update(
            DATA_DIR=str(self.data_dir),
            MUSIC_DIR=str(self.music_dir),
            PORT=str(self.port),
            EXPECTED_AUTHORITIES=f"127.0.0.1:{self.port}",
        )
        self.process = subprocess.Popen(
            [str(self.binary)],
            env=env,
            stdout=self.log,
            stderr=subprocess.STDOUT,
        )
        wait_until(
            lambda: http_ok(f"http://127.0.0.1:{self.port}/healthz"),
            "app health",
        )
        self.wait_for_initial_scan()

    def wait_for_initial_scan(self):
        db_path = self.data_dir / "app.db"

        def completed():
            if not db_path.exists():
                return False
            with sqlite3.connect(db_path) as connection:
                row = connection.execute(
                    "SELECT state FROM scan_status WHERE id = 1"
                ).fetchone()
            # The external minimal harness has no scan worker or scan_status row.
            return row is None or row[0] == "completed"

        wait_until(completed, "initial scan completion")

    def stop(self):
        if self.process is not None and self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=10)
        if self.log is not None:
            self.log.close()
        self.process = None


class Browser:
    def __init__(self, driver_port, firefox):
        self.base = f"http://127.0.0.1:{driver_port}"
        options = {"args": ["-headless"]}
        if firefox:
            options["binary"] = firefox
        value = request_json(
            f"{self.base}/session",
            "POST",
            {
                "capabilities": {
                    "alwaysMatch": {
                        "browserName": "firefox",
                        "moz:firefoxOptions": options,
                    }
                }
            },
            timeout=60,
        )
        self.session = value["sessionId"]
        self.root = f"{self.base}/session/{self.session}"
        request_json(
            f"{self.root}/timeouts",
            "POST",
            {"pageLoad": 15000, "script": 10000, "implicit": 0},
        )

    def close(self):
        request_json(self.root, "DELETE")

    def navigate(self, url):
        request_json(f"{self.root}/url", "POST", {"url": url}, timeout=30)
        wait_until(
            lambda: self.execute("return document.readyState") == "complete",
            "page load",
        )
        wait_until(
            lambda: self.execute("return Boolean(document.getElementById('player'))"),
            "player initialization",
        )

    def source(self):
        return request_json(f"{self.root}/source")

    def find(self, selector):
        value = request_json(
            f"{self.root}/element",
            "POST",
            {"using": "css selector", "value": selector},
        )
        return value[ELEMENT_KEY]

    def click(self, element):
        request_json(f"{self.root}/element/{element}/click", "POST", {})

    def type(self, element, text):
        request_json(
            f"{self.root}/element/{element}/value",
            "POST",
            {"text": text, "value": list(text)},
        )

    def attribute(self, element, name):
        return request_json(f"{self.root}/element/{element}/attribute/{name}")

    def execute(self, script, *args):
        return request_json(
            f"{self.root}/execute/sync", "POST", {"script": script, "args": list(args)}
        )

    def scroll(self, element):
        self.execute(
            "arguments[0].scrollIntoView({block: 'center'});",
            {ELEMENT_KEY: element},
        )


def make_media(music_dir):
    """Create a disposable valid FLAC with known Tags using only local ffmpeg."""
    ffmpeg = os.environ.get("FFMPEG") or shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("ffmpeg is required to create the disposable FLAC fixture")
    destination = music_dir / "read-only.flac"
    subprocess.run(
        [
            ffmpeg,
            "-v",
            "error",
            "-y",
            "-i",
            str(ROOT / "tests/fixtures/track.flac"),
            "-map",
            "0:a",
            "-c:a",
            "copy",
            "-metadata",
            "title=Original Title",
            "-metadata",
            "artist=Original Artist",
            "-metadata",
            "album=Original Album",
            "-metadata",
            "album_artist=Original Artist",
            "-metadata",
            "genre=Unknown",
            "-metadata",
            "track=1",
            "-metadata",
            "disc=1",
            "-metadata",
            "date=2024",
            str(destination),
        ],
        check=True,
    )
    return destination


def normalized(value):
    return unicodedata.normalize("NFC", value.strip()).casefold()


def identity_component(tag, value):
    value = normalized(value)
    return f"{tag}{len(value.encode('utf-8'))}:{value};"


def seed_library(data_dir, music_dir):
    media_path = music_dir / "read-only.flac"
    with sqlite3.connect(data_dir / "app.db", timeout=10) as connection:
        connection.execute("PRAGMA foreign_keys = ON")
        host_id = connection.execute(
            "SELECT id FROM users WHERE role = 'host'"
        ).fetchone()[0]
        existing = connection.execute(
            "SELECT t.id FROM tracks t JOIN media_files mf ON mf.track_id = t.id \
             WHERE mf.path = 'read-only.flac'"
        ).fetchone()
        if existing is not None:
            # The real app's initial read-only scan already created the row.
            return existing[0], host_id
        identity_key = (
            "v1|"
            + identity_component("t", "Original Title")
            + identity_component("a", "Original Album")
            + "n1|"
            + identity_component("r", "Original Artist")
        )
        artist_id = connection.execute(
            "INSERT INTO artists (name) VALUES ('Original Artist')"
        ).lastrowid
        album_id = connection.execute(
            "INSERT INTO albums (title, album_artist_id) VALUES ('Original Album', ?)",
            (artist_id,),
        ).lastrowid
        track_id = connection.execute(
            "INSERT INTO tracks \
             (preferred_media_file_id, normalized_identity_key, title, album_id, duration_ms) \
             VALUES (NULL, ?, 'Original Title', ?, 1000)",
            (identity_key, album_id),
        ).lastrowid
        connection.execute(
            "INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)",
            (track_id, artist_id),
        )
        media_id = connection.execute(
            "INSERT INTO media_files \
             (track_id, path, file_size, modified_ns, fidelity_rank, genres_version, \
              identifier_version, content_sha256) \
             VALUES (?, 'read-only.flac', ?, ?, 0, 1, 1, ?)",
            (
                track_id,
                media_path.stat().st_size,
                media_path.stat().st_mtime_ns,
                hashlib.sha256(media_path.read_bytes()).hexdigest(),
            ),
        ).lastrowid
        connection.execute(
            "UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?",
            (media_id, track_id),
        )
        connection.execute(
            "INSERT INTO track_genres (track_id, normalized_value, source) \
             VALUES (?, 'unknown', 'embedded-tag')",
            (track_id,),
        )
        connection.execute(
            "INSERT INTO media_file_genres \
             (media_file_id, position, raw_value, normalized_value, source) \
             VALUES (?, 0, 'Unknown', 'unknown', 'embedded-tag')",
            (media_id,),
        )
        connection.commit()
        return track_id, host_id


def protected_snapshot(data_dir):
    tables = {
        "artists": "id",
        "albums": "id",
        "tracks": "id",
        "media_files": "id",
        "track_artists": "track_id, position, artist_id",
        "track_genres": "track_id, normalized_value",
        "media_file_genres": "media_file_id, position",
        "media_file_identifier_observations": "media_file_id, value_order",
        "track_enrichment": "track_id",
        "playback_sessions": "user_id, id",
        "track_full_listens": "id",
        "mixes": "id",
        "mix_tracks": "mix_id, position",
        "recommendation_feedback": "id",
        "musicbrainz_album_verifications": "album_id",
        "musicbrainz_track_verifications": "album_id, track_id",
    }
    with sqlite3.connect(data_dir / "app.db") as connection:
        # SELECT * deliberately covers every column, including Mix Play's
        # session/mix-track derivation and all saved Mix snapshot fields.
        return {
            table: connection.execute(
                f"SELECT * FROM {table} ORDER BY {order}"
            ).fetchall()
            for table, order in tables.items()
        }


def correction_count(data_dir):
    with sqlite3.connect(data_dir / "app.db") as connection:
        return connection.execute("SELECT COUNT(*) FROM metadata_corrections").fetchone()[0]


def input_revision(data_dir):
    with sqlite3.connect(data_dir / "app.db") as connection:
        return connection.execute(
            "SELECT input_revision FROM up_next_state WHERE id = 1"
        ).fetchone()[0]


def submit_form(browser, data_dir, section, raw_selector, value, expected, marker):
    # Each HTMX response intentionally restores concise disclosures. Reopen only
    # the section this explicit test action needs before interacting with it.
    browser.execute("document.getElementById(arguments[0]).open = true;", section)
    raw = browser.find(f"#{section} {raw_selector}")
    browser.type(raw, value)
    button = browser.find(f"#{section} button[type='submit']")
    browser.scroll(button)
    browser.click(button)
    wait_until(lambda: correction_count(data_dir) == expected, f"{section} commit")
    wait_until(lambda: marker in browser.source(), f"{section} rendered result")


def metric_percentage(source, metric):
    match = re.search(
        rf'<tr data-metric="{re.escape(metric)}">(.*?)</tr>', source, re.DOTALL
    )
    assert match, f"missing metric {metric}"
    percentages = re.findall(r"\d+\.\d%", match.group(1))
    assert percentages, f"missing percentage for {metric}: {match.group(1)}"
    return percentages[0]


def main():
    binary = Path(os.environ.get("BIN", ROOT / "target/debug/my-buddy-matt"))
    firefox = os.environ.get("FIREFOX")
    geckodriver = os.environ.get("GECKODRIVER") or shutil.which("geckodriver")
    if not binary.exists():
        raise RuntimeError(f"BIN does not exist: {binary}; build it or set BIN")
    if not geckodriver:
        raise RuntimeError("geckodriver is required")
    if not firefox and not shutil.which("firefox"):
        raise RuntimeError("Firefox is required (set FIREFOX)")

    Path("/tmp/opencode").mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="metadata-corrections-browser-", dir="/tmp/opencode") as temp:
        root = Path(temp)
        data_dir = root / "data"
        music_dir = root / "music"
        log_dir = root / "logs"
        data_dir.mkdir()
        music_dir.mkdir()
        log_dir.mkdir()
        make_media(music_dir)
        port = free_port()
        driver_port = free_port()
        app = App(binary, data_dir, music_dir, port, log_dir)
        driver_log = (log_dir / "geckodriver.log").open("wb")
        driver = subprocess.Popen(
            [geckodriver, "--port", str(driver_port)],
            stdout=driver_log,
            stderr=subprocess.STDOUT,
        )
        browser = None
        try:
            wait_until(
                lambda: http_ok(f"http://127.0.0.1:{driver_port}/status"),
                "geckodriver status",
            )
            track_id, host_id = seed_library(data_dir, music_dir)
            media_path = music_dir / "read-only.flac"
            media_path.chmod(0o444)
            music_dir.chmod(0o555)
            before_media = (media_path.read_bytes(), media_path.stat().st_mtime_ns)
            before_protected = protected_snapshot(data_dir)
            base = f"http://127.0.0.1:{port}"
            browser = Browser(driver_port, firefox)
            browser.navigate(f"{base}/metadata?issue=all#details")
            wait_until(
                lambda: "Metadata Coverage" in browser.source(), "coverage page"
            )
            correction_link = browser.find("a[href^='/metadata/corrections/']")
            browser.scroll(correction_link)
            browser.click(correction_link)
            wait_until(
                lambda: "Review Track Metadata" in browser.source(),
                "correction page",
            )
            wait_until(
                lambda: browser.execute("return typeof htmx !== 'undefined'"),
                "HTMX initialization",
            )

            # A sentinel outside #content proves successful HTMX swaps do not
            # reload the player/document.
            browser.execute(
                "document.querySelector('#player-status').textContent = 'playback-sentinel';"
            )
            browser.execute("document.getElementById('core-correction').open = true;")
            core_key = browser.attribute(
                browser.find("#core-correction input[name='idempotency_key']"), "value"
            )
            submit_form(
                browser,
                data_dir,
                "core-correction",
                "textarea[name='raw_value']",
                "Browser Title",
                1,
                "Browser Title",
            )
            assert browser.execute("return document.querySelector('#player-status').textContent") == "playback-sentinel"
            submit_form(
                browser,
                data_dir,
                "genre-correction",
                "input[name='raw_value']",
                "Jazz",
                2,
                "jazz",
            )
            submit_form(
                browser,
                data_dir,
                "identifier-correction",
                "input[name='raw_value']",
                RECORDING,
                3,
                RECORDING,
            )
            submit_form(
                browser,
                data_dir,
                "enrichment-correction",
                "textarea[name='raw_value']",
                "Reviewed offline",
                4,
                "Reviewed offline",
            )

            # HTMX must visibly swap validation/conflict fragments rather than
            # leaving the User with no explanation for a non-2xx response.
            browser.execute("document.getElementById('core-correction').open = true;")
            conflict_raw = browser.find("#core-correction textarea[name='raw_value']")
            browser.type(conflict_raw, "Conflicting Browser Title")
            conflict_button = browser.find("#core-correction button[type='submit']")
            browser.scroll(conflict_button)
            browser.click(conflict_button)
            wait_until(
                lambda: "different current correction" in browser.source(),
                "visible HTMX conflict",
            )
            assert "id=\"correction-error\"" in browser.source()
            assert correction_count(data_dir) == 4

            # Retry the exact first browser payload through the same HTTP
            # contract. It must not add a row or invalidate ranking again.
            revision = input_revision(data_dir)
            body = urllib.parse.urlencode(
                {
                    "field": "title",
                    "operation": "set",
                    "source": "manual-review",
                    "raw_value": "Browser Title",
                    "idempotency_key": core_key,
                }
            ).encode()
            request = urllib.request.Request(
                f"{base}/metadata/corrections/{track_id}",
                data=body,
                method="POST",
                headers={
                    "Content-Type": "application/x-www-form-urlencoded",
                    "Origin": base,
                    "Host": f"127.0.0.1:{port}",
                    "Sec-Fetch-Site": "same-origin",
                    "HX-Request": "true",
                },
            )
            with OPENER.open(request, timeout=10) as response:
                retry_html = response.read().decode()
            assert "already stored" in retry_html
            assert correction_count(data_dir) == 4
            assert input_revision(data_dir) == revision

            browser.navigate(f"{base}/metadata?issue=all#details")
            wait_until(lambda: "Browser Title" in browser.source(), "corrected coverage")
            coverage = browser.source()
            assert metric_percentage(coverage, "genres") == "100.0%"
            assert metric_percentage(coverage, "identifiers") == "100.0%"
            # A review note must not fabricate sonic coverage.
            assert metric_percentage(coverage, "enrichment") == "0.0%"

            correction_url = f"{base}/metadata/corrections/{track_id}"
            browser.navigate(correction_url)
            wait_until(lambda: "Browser Title" in browser.source(), "correction history")
            html = browser.source()
            for expected in [
                "Original Title",
                "Browser Title",
                "browser title",
                "jazz",
                RECORDING,
                "Reviewed offline",
                "manual-review",
                "Host",
            ]:
                assert expected in html, expected

            # Restart the same app/DB and verify effective values and history
            # survive, then compare all protected rows and Media File bytes.
            app.stop()
            app.start()
            browser.navigate(correction_url)
            wait_until(lambda: "Browser Title" in browser.source(), "restart persistence")
            assert "Reviewed offline" in browser.source()
            assert correction_count(data_dir) == 4
            assert protected_snapshot(data_dir) == before_protected
            assert (media_path.read_bytes(), media_path.stat().st_mtime_ns) == before_media
            with sqlite3.connect(data_dir / "app.db") as connection:
                rows = connection.execute(
                    "SELECT source, raw_value, normalized_value, user_id, created_at \
                     FROM metadata_corrections ORDER BY id"
                ).fetchall()
            assert len(rows) == 4
            assert all(all(value is not None and value != "" for value in row) for row in rows)
            assert all(row[3] == host_id for row in rows)
            print(
                json.dumps(
                    {
                        "result": "ok",
                        "browser": "firefox",
                        "corrections": 4,
                        "idempotent_retry": True,
                        "restart": True,
                        "htmx_player_preserved": True,
                        "htmx_conflict_visible": True,
                        "protected_tables_unchanged": True,
                        "media_file_unchanged": True,
                        "genre_coverage": "100.0%",
                        "identifier_coverage": "100.0%",
                        "enrichment_coverage_neutral": "0.0%",
                    },
                    sort_keys=True,
                )
            )
        finally:
            if browser is not None:
                try:
                    browser.close()
                except Exception:
                    pass
            app.stop()
            music_dir.chmod(0o755)
            driver.terminate()
            try:
                driver.wait(timeout=10)
            except subprocess.TimeoutExpired:
                driver.kill()
            driver_log.close()


if __name__ == "__main__":
    main()
