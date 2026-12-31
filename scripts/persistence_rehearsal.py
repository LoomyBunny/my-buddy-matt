#!/usr/bin/env python3
"""Explicit-opt-in disposable persistence, upgrade, and rollback rehearsals.

No command in this file is intended for a live Instance. Every invocation
requires --execute-disposable, creates a unique /tmp/opencode work directory,
uses unique container/volume names and ephemeral loopback ports, and mounts
Music read-only. Containers created by the drill are removed during cleanup;
named volumes and evidence are retained unless --cleanup-disposable is given.
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import html
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("persistence", ROOT / "scripts" / "persistence.py")
persistence = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(persistence)
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect)


class RehearsalError(RuntimeError):
    pass


def now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")


def run(command: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(command, text=True, capture_output=True, check=False)
    if check and result.returncode:
        raise RehearsalError(
            f"command failed ({result.returncode}): {' '.join(command)}\n"
            f"stdout: {result.stdout}\nstderr: {result.stderr}"
        )
    return result


def docker(*args: str, check: bool = True) -> str:
    return run(["docker", *args], check).stdout.strip()


def image_id(reference: str) -> str:
    return docker("image", "inspect", "--format", "{{.Id}}", reference)


def write_json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(temporary, path)


def request(
    base_url: str,
    path: str,
    method: str = "GET",
    body: object | None = None,
    timeout: float = 30,
) -> tuple[int, bytes]:
    data = None if body is None else json.dumps(body).encode()
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(base_url + path, data=data, method=method, headers=headers)
    try:
        with OPENER.open(req, timeout=timeout) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as error:
        return error.code, error.read()


def request_json(
    base_url: str,
    path: str,
    method: str = "GET",
    body: object | None = None,
    expected: int = 200,
    timeout: float = 30,
) -> dict:
    status, raw = request(base_url, path, method, body, timeout)
    try:
        payload = json.loads(raw)
    except (json.JSONDecodeError, UnicodeDecodeError) as error:
        raise RehearsalError(f"{method} {path} returned non-JSON HTTP {status}: {raw[:500]!r}") from error
    if status != expected:
        raise RehearsalError(f"{method} {path}: expected HTTP {expected}, got {status}: {payload}")
    return payload


def wait_for(base_url: str, path: str, predicate, description: str, timeout: float) -> dict:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            status, raw = request(base_url, path, timeout=5)
            last = (status, raw[:1000])
            if status == 200:
                payload = json.loads(raw)
                if predicate(payload):
                    return payload
        except Exception as error:  # readiness polling retains the last error
            last = repr(error)
        time.sleep(0.25)
    raise RehearsalError(f"timed out waiting for {description}: {last}")


def wait_ready(base_url: str, timeout: float, prepared: bool = True) -> dict:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            status, raw = request(base_url, "/healthz", timeout=5)
            if status == 200 and raw == b"ok":
                break
        except Exception:
            pass
        time.sleep(0.25)
    else:
        raise RehearsalError("health endpoint did not become ready")
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status, raw = request(base_url, "/library/fragment", timeout=10)
        if status == 200 and b'data-scan-state="completed"' in raw:
            break
        time.sleep(0.25)
    else:
        raise RehearsalError("Library scan did not complete")
    if not prepared:
        return {}
    status = wait_for(
        base_url,
        "/api/up-next/status",
        lambda payload: payload.get("state") == "completed",
        "prepared Up Next",
        timeout,
    )
    if status.get("completed_tracks") != status.get("total_tracks"):
        raise RehearsalError(f"prepared Up Next completed with incomplete counts: {status}")
    return status


def assert_full_reuse(status: dict) -> None:
    if status.get("state") != "completed":
        raise RehearsalError(f"prepared run is not completed: {status}")
    total = status.get("total_tracks")
    if status.get("reused_tracks") != total or status.get("completed_tracks") != total:
        raise RehearsalError(f"prepared run was not fully reused: {status}")
    if total and status.get("order_ready") is not True:
        raise RehearsalError(f"prepared base order is not ready: {status}")


def attributes(tag: str) -> dict[str, str]:
    return {
        match.group(1): html.unescape(match.group(2))
        for match in re.finditer(r"([a-zA-Z0-9_-]+)=\"([^\"]*)\"", tag)
    }


def play_buttons(page: str) -> list[dict[str, str]]:
    return [
        attributes(match.group(0))
        for match in re.finditer(r"<button\b[^>]*data-play-track[^>]*>", page)
    ]


def page(base_url: str, path: str) -> str:
    status, raw = request(base_url, path, timeout=60)
    if status != 200:
        raise RehearsalError(f"GET {path} returned HTTP {status}: {raw[:500]!r}")
    return raw.decode()


def full_listen(
    base_url: str,
    session_id: str,
    playback_id: str,
    selection_kind: str,
    selection_id: int,
    track_id: int,
    duration_ms: int,
    started_at: str,
) -> dict:
    listened = duration_ms // 2 + duration_ms % 2
    body = {
        "session": {
            "selection": {"kind": selection_kind, "id": selection_id},
            "starting_track_id": track_id,
            "starting_track_playback_id": playback_id,
            "started_at": started_at,
        },
        "track_id": track_id,
        "duration_ms": duration_ms,
        "listened_ms": listened,
        "position_ms": listened,
        "crossed_at": started_at,
    }
    path = f"/api/playback-sessions/{session_id}/track-playbacks/{playback_id}/full-listen"
    return request_json(base_url, path, "PUT", body, 201)


def valid_fixture_sidecar(source_sha256: str) -> dict:
    return {
        "schema_version": "my-buddy-matt/essentia-sidecar-v1",
        "status": "ok",
        "source": {"sha256": source_sha256},
        "analyzer": {"name": "essentia", "version": "2.1-beta6-test"},
        "models": {
            "embedding": {
                "name": "discogs-effnet-bs64-1",
                "version": "1",
                "sha256": "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1",
            },
            "classifier": {
                "name": "mtg_jamendo_genre-discogs-effnet-1",
                "version": "1",
                "sha256": "a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e",
            },
        },
        "genres": {
            "scores": [
                {"index": index, "label": f"genre_{index:02}", "score": 0.5}
                for index in range(87)
            ]
        },
        "low_level": {
            "bpm": 120.0,
            "key": "C",
            "scale": "major",
            "energy": {"rms": 0.25},
            "loudness": {
                "integrated_lufs": -14.0,
                "loudness_range_lu": 4.0,
                "true_peak_dbfs": -1.0,
            },
        },
        "runtime": {},
        "warnings": [],
        "errors": [],
    }


def seed_cached_provider_metadata(database: Path, track_id: int) -> dict:
    """Populate provider-cache tables locally; never calls a provider."""
    connection = sqlite3.connect(database)
    try:
        connection.execute("PRAGMA foreign_keys=ON")
        album_id, host_user_id = connection.execute(
            "SELECT t.album_id, u.id FROM tracks t, users u "
            "WHERE t.id=? AND u.role='host'",
            (track_id,),
        ).fetchone()
        mbid = "22222222-2222-2222-2222-222222222222"
        recording_mbid = "11111111-1111-1111-1111-111111111111"
        release_track_mbid = "33333333-3333-3333-3333-333333333333"
        connection.execute(
            "INSERT INTO musicbrainz_raw_responses ("
            "provider, entity_type, mbid, request_variant, version, response_kind, "
            "http_status, raw_body, source_url, final_url, fetched_at, expires_at, "
            "retry_after_seconds, license_class, license_url, redirected, modification, "
            "provenance_json) VALUES ("
            "'musicbrainz', 'release', ?, 'release-plus-recordings', 1, 'success', "
            "200, ?, 'https://example.invalid/source', 'https://example.invalid/final', "
            "'2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z', NULL, "
            "'CC0', 'https://example.invalid/license', 0, 'none', '{\"fixture\":true}')",
            (mbid, sqlite3.Binary(b'{"fixture":true}')),
        )
        connection.execute(
            "INSERT INTO musicbrainz_album_raw_responses ("
            "album_id, provider, entity_type, mbid, request_variant, version) "
            "VALUES (?, 'musicbrainz', 'release', ?, 'release-plus-recordings', 1)",
            (album_id, mbid),
        )
        connection.execute(
            "INSERT INTO musicbrainz_album_verifications ("
            "album_id, user_id, release_mbid, state, evidence_json, source_url, "
            "fetched_at, license_class, license_url, modification, redirected, "
            "created_at, updated_at) VALUES ("
            "?, ?, ?, 'confirmed', '{\"exact\":true}', 'https://example.invalid/source', "
            "'2026-01-01T00:00:00.000Z', 'CC0', 'https://example.invalid/license', "
            "'none', 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            (album_id, host_user_id, mbid),
        )
        connection.execute(
            "INSERT INTO musicbrainz_track_verifications ("
            "album_id, track_id, release_track_mbid, recording_mbid, state, "
            "evidence_json, updated_at) VALUES ("
            "?, ?, ?, ?, 'confirmed', '{\"exact\":true}', '2026-01-01T00:00:00.000Z')",
            (album_id, track_id, release_track_mbid, recording_mbid),
        )
        connection.execute(
            "INSERT INTO musicbrainz_release_candidates ("
            "album_id, release_mbid, position, state, title, artist_names, "
            "evidence_json, source_url, fetched_at, updated_at) VALUES ("
            "?, ?, 0, 'confirmed', 'Persistence Album', 'Persistence Artist', "
            "'{\"score\":1}', 'https://example.invalid/source', "
            "'2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
            (album_id, mbid),
        )
        connection.execute(
            "INSERT INTO musicbrainz_verification_runs ("
            "id, album_id, user_id, request_kind, release_mbid, state, "
            "started_at, finished_at, error, retry_after_seconds) VALUES ("
            "900001, ?, ?, 'verify', ?, 'succeeded', "
            "'2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z', NULL, NULL)",
            (album_id, host_user_id, mbid),
        )
        connection.execute(
            "INSERT INTO musicbrainz_provider_retry_state (provider, retry_after_at, updated_at) "
            "VALUES ('musicbrainz', '2026-01-01T01:00:00.000Z', '2026-01-01T00:00:00.000Z')"
        )
        connection.commit()
        return {
            "album_id": album_id,
            "track_id": track_id,
            "raw_responses": 1,
            "album_verifications": 1,
            "track_verifications": 1,
            "release_candidates": 1,
            "verification_runs": 1,
            "provider_retry_state": 1,
            "outbound_requests": 0,
        }
    finally:
        connection.close()


def music_snapshot(root: Path, hash_content: bool) -> list[list]:
    result = []
    for path in sorted(item for item in root.rglob("*") if item.is_file()):
        stat = path.stat()
        digest = None
        if hash_content:
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
        result.append([str(path.relative_to(root)), stat.st_size, stat.st_mtime_ns, digest])
    return result


def copy_container_database(container: str, destination: Path) -> Path:
    destination.mkdir(parents=True, exist_ok=False)
    database = destination / "app.db"
    docker("cp", f"{container}:/data/app.db", str(database))
    for suffix in ("-wal", "-shm"):
        result = run(["docker", "cp", f"{container}:/data/app.db{suffix}", str(destination / f"app.db{suffix}")], False)
        if result.returncode and not (destination / f"app.db{suffix}").exists():
            # A checkpointed stopped database legitimately has no WAL/SHM file.
            message = result.stderr.lower()
            if "no such file" not in message and "could not find" not in message:
                raise RehearsalError(f"failed to copy app.db{suffix}: {result.stderr}")
            continue
    return database


def copy_backup_database(backup: Path, destination: Path) -> Path:
    destination.mkdir(parents=True, exist_ok=False)
    database = destination / "app.db"
    shutil.copyfile(backup / "app.db", database)
    return database


class Drill:
    def __init__(self, work: Path, cleanup: bool, environment: dict[str, str] | None = None):
        self.work = work
        self.cleanup = cleanup
        # Persistence drills do not authorize Essentia inference or require its
        # runtime mount. Callers can explicitly override this for a reviewed drill.
        self.environment = {"ENRICHMENT_ENABLED": "0"}
        self.environment.update(environment or {})
        self.token = uuid.uuid4().hex[:12]
        self.containers: set[str] = set()
        self.volumes: set[str] = set()
        self.report: dict = {
            "format": "my-buddy-matt-persistence-rehearsal-v1",
            "started_at": now(),
            "workdir": str(work),
            "disposable": True,
            "checks": {},
        }

    def name(self, role: str) -> str:
        name = f"matt-persistence-{self.token}-{role}"
        if not name.startswith("matt-persistence-"):
            raise RehearsalError("unsafe disposable container name")
        return name

    def volume(self) -> str:
        volume = f"matt-persistence-{self.token}-data"
        self.volumes.add(volume)
        return volume

    def start(
        self,
        role: str,
        image: str,
        music: Path,
        data: Path | None = None,
        volume: str | None = None,
    ) -> tuple[str, str]:
        if (data is None) == (volume is None):
            raise RehearsalError("start requires exactly one data directory or named volume")
        name = self.name(role)
        mount = f"{volume}:/data" if volume else f"{data.resolve()}:/data"
        command = [
            "run",
            "--pull=never",
            "-d",
            "--name",
            name,
            "-p",
            "127.0.0.1::8080",
            "-v",
            f"{music.resolve()}:/music:ro",
            "-v",
            mount,
        ]
        for key, value in sorted(self.environment.items()):
            command.extend(["-e", f"{key}={value}"])
        command.append(image)
        docker(*command)
        self.containers.add(name)
        endpoint = docker("port", name, "8080/tcp").splitlines()[0]
        port = endpoint.rsplit(":", 1)[1]
        return name, f"http://127.0.0.1:{port}"

    def stop(self, container: str) -> None:
        if container in self.containers:
            docker("stop", "--time", "10", container)

    def remove(self, container: str) -> None:
        if container in self.containers:
            docker("rm", "-f", container)
            self.containers.remove(container)

    def preflight_volume_database(self, volume: str, image: str) -> None:
        if volume not in self.volumes or not volume.startswith("matt-persistence-"):
            raise RehearsalError("refusing to preflight a non-disposable volume")
        docker(
            "run",
            "--pull=never",
            "--rm",
            "--entrypoint",
            "/bin/sh",
            "-v",
            f"{volume}:/data:ro",
            image,
            "-c",
            "test -s /data/app.db",
        )

    def seed_volume_from_backup(self, volume: str, image: str, backup: Path) -> None:
        """Initialize only a stopped disposable fixture volume from a checkpoint.

        This is fixture setup, not the general restore path. The main DB file is
        overwritten in place and stale sidecars are truncated, never unlinked.
        Real restores use persistence.py's checked SQLite backup API.
        """
        if volume not in self.volumes or not volume.startswith("matt-persistence-"):
            raise RehearsalError("refusing to seed a non-disposable volume")
        persistence.verify_backup(backup)
        docker(
            "run",
            "--pull=never",
            "--rm",
            "--entrypoint",
            "/bin/sh",
            "-v",
            f"{volume}:/data",
            "-v",
            f"{backup.resolve()}:/backup:ro",
            image,
            "-c",
            "set -eu; test -s /data/app.db; cp /backup/app.db /data/app.db; "
            "for sidecar in /data/app.db-wal /data/app.db-shm; do "
            "if [ -f \"$sidecar\" ]; then : > \"$sidecar\"; fi; done",
        )

    def close(self) -> None:
        errors = []
        self.report.pop("cleanup_errors", None)
        for container in sorted(self.containers):
            result = run(["docker", "rm", "-f", container], False)
            if result.returncode:
                errors.append(f"container {container}: {result.stderr}")
            else:
                self.containers.remove(container)
        if self.cleanup:
            for volume in sorted(self.volumes):
                result = run(["docker", "volume", "rm", volume], False)
                if result.returncode:
                    errors.append(f"volume {volume}: {result.stderr}")
                else:
                    self.volumes.remove(volume)
            self.report["checks"]["disposable_volume_cleanup"] = "requested"
        else:
            self.report["checks"]["disposable_volume_cleanup"] = "retained (no cleanup opt-in)"
        if errors:
            self.report["cleanup_errors"] = errors
        self.report["finished_at"] = now()
        write_json(self.work / "report.json", self.report)
        if errors:
            raise RehearsalError("cleanup failures: " + "\n".join(errors))


def seed_metadata_correction(database: Path, track_id: int) -> dict:
    """Seed one valid Host correction and its ranking revision without HTTP."""
    connection = sqlite3.connect(database)
    try:
        connection.execute("PRAGMA foreign_keys=ON")
        host_id = connection.execute("SELECT id FROM users WHERE role='host'").fetchone()[0]
        before = connection.execute(
            "SELECT input_revision FROM up_next_state WHERE id=1"
        ).fetchone()[0]
        cursor = connection.execute(
            "INSERT INTO metadata_corrections ("
            "track_id, user_id, field, value_key, operation, source, raw_value, "
            "normalized_value, display_value, idempotency_key, supersedes_id, created_at"
            ") VALUES (?, ?, 'title', '', 'set', ?, ?, ?, ?, ?, NULL, ?)",
            (
                track_id,
                host_id,
                "disposable-persistence-fixture",
                "  Persistence Corrected Title  ",
                "persistence corrected title",
                "Persistence Corrected Title",
                "fixture-correction-0001",
                "2026-01-02T00:00:00.000Z",
            ),
        )
        connection.execute(
            "UPDATE up_next_state SET input_revision=input_revision+1 WHERE id=1"
        )
        after = connection.execute(
            "SELECT input_revision FROM up_next_state WHERE id=1"
        ).fetchone()[0]
        connection.commit()
        return {
            "correction_id": cursor.lastrowid,
            "track_id": track_id,
            "user_id": host_id,
            "field": "title",
            "raw_value": "  Persistence Corrected Title  ",
            "normalized_value": "persistence corrected title",
            "display_value": "Persistence Corrected Title",
            "idempotency_key": "fixture-correction-0001",
            "input_revision_before": before,
            "input_revision_after": after,
            "http_route_used": False,
        }
    finally:
        connection.close()


def refill_storage_view(response: dict) -> dict:
    return {key: value for key, value in response.items() if key != "current_provenance"}


def validate_refill_retry(first: dict, retry: dict) -> None:
    expected = refill_storage_view(first)
    expected["prepared_count"] = 0
    expected["reused_count"] = first.get("reused_count", 0) + first.get("prepared_count", 0)
    if refill_storage_view(retry) != expected:
        raise RehearsalError(
            "identical refill retry changed stored response fields: "
            f"expected {expected}, got {refill_storage_view(retry)}"
        )


def exercise_refill(base_url: str, session_id: str, anchor_track_id: int) -> dict:
    prepared = request_json(base_url, f"/api/tracks/{anchor_track_id}/up-next")
    if prepared.get("status") != "ready":
        raise RehearsalError(f"refill anchor is not ready: {prepared}")
    initial_ids = [track["id"] for track in prepared["candidates"]]
    if len(initial_ids) != 2:
        raise RehearsalError(f"expected two initial candidates with the fixture limit: {prepared}")
    if prepared.get("refill_run_id") is None or prepared.get("refill_after_position") is None:
        raise RehearsalError(f"prepared read omitted refill credentials: {prepared}")
    session_tracks = [anchor_track_id, *initial_ids]
    body = {
        "anchor_track_id": anchor_track_id,
        "run_id": prepared["refill_run_id"],
        "after_position": prepared["refill_after_position"],
        "exclude_track_ids": session_tracks,
        "queue_index": len(session_tracks) - 1,
        "final_track_playback_id": "fixture-refill-final-playback",
    }
    path = f"/api/playback-sessions/{session_id}/up-next/refill"
    first = request_json(base_url, path, "POST", body)
    continuation_ids = [track["id"] for track in first["candidates"]]
    if not continuation_ids:
        raise RehearsalError(f"fixture refill continuation was empty: {first}")
    if set(continuation_ids) & set(session_tracks):
        raise RehearsalError(f"refill repeated Session Tracks: {first}")
    if first.get("prepared_count") != len(continuation_ids) or first.get("reused_count") != 0:
        raise RehearsalError(f"unexpected first refill write counts: {first}")
    if first.get("next_position") <= body["after_position"]:
        raise RehearsalError(f"refill cursor did not advance: {first}")

    retry = request_json(base_url, path, "POST", body)
    validate_refill_retry(first, retry)

    appended = request_json(base_url, f"/api/tracks/{anchor_track_id}/up-next")
    appended_ids = [track["id"] for track in appended["candidates"]]
    if appended_ids != [*initial_ids, *continuation_ids]:
        raise RehearsalError(f"appended prepared read differs: {appended}")
    if appended.get("refill_run_id") != first.get("run_id"):
        raise RehearsalError("appended prepared read changed the pinned run")
    if appended.get("refill_after_position") != first.get("next_position"):
        raise RehearsalError("appended prepared read has the wrong refill cursor")
    if appended.get("provenance", {}).get("prepared_at") != retry.get("provenance", {}).get("prepared_at"):
        raise RehearsalError("appended prepared read has the wrong prepared timestamp")
    return {
        "request": body,
        "first": first,
        "retry": retry,
        "initial_candidate_ids": initial_ids,
        "continuation_ids": continuation_ids,
        "session_tracks": session_tracks,
    }


def retry_refill(base_url: str, session_id: str, exercise: dict) -> dict:
    path = f"/api/playback-sessions/{session_id}/up-next/refill"
    response = request_json(base_url, path, "POST", exercise["request"])
    validate_refill_retry(exercise["first"], response)
    return response


def generate_music(work: Path) -> Path:
    music = work / "music"
    music.mkdir()
    fixture = ROOT / "tests" / "fixtures" / "track.flac"
    for index, genre in enumerate(("Rock", "Jazz", "Electronic", "Rock", "Jazz", "Electronic", "Rock"), 1):
        destination = music / f"track-{index}.flac"
        run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-i",
                str(fixture),
                "-map",
                "0:a",
                "-c",
                "copy",
                "-metadata",
                f"title=Persistence Track {index}",
                "-metadata",
                "artist=Persistence Artist",
                "-metadata",
                "album=Persistence Album",
                "-metadata",
                f"genre={genre}",
                str(destination),
            ]
        )
    for path in music.iterdir():
        path.chmod(0o444)
    music.chmod(0o555)
    return music


def api_state(base_url: str, track_ids: list[int], mix_id: int | None, prepared: bool) -> dict:
    state = {
        "full_listens": request_json(base_url, "/api/full-listens?limit=100"),
        "sessions": request_json(base_url, "/api/playback-sessions?limit=100"),
        "metadata": page(base_url, "/metadata?issue=all"),
    }
    if mix_id is not None:
        state["mix_play_stats"] = request_json(base_url, f"/api/mixes/{mix_id}/play-stats")
        state["mix_page"] = page(base_url, f"/mixes/{mix_id}")
    if prepared:
        state["up_next"] = {
            str(track_id): request_json(base_url, f"/api/tracks/{track_id}/up-next")
            for track_id in track_ids
        }
    return state


def history_api_state(base_url: str, allow_missing_metadata: bool = False) -> dict:
    metadata_status, metadata_body = request(base_url, "/metadata?issue=all", timeout=120)
    if metadata_status != 200 and not (allow_missing_metadata and metadata_status == 404):
        raise RehearsalError(f"GET /metadata returned HTTP {metadata_status}: {metadata_body[:500]!r}")
    return {
        "full_listens": request_json(base_url, "/api/full-listens?limit=100"),
        "sessions": request_json(base_url, "/api/playback-sessions?limit=100"),
        "metadata_status": metadata_status,
        "metadata": metadata_body.decode() if metadata_status == 200 else None,
    }


def fixture_drill(args: argparse.Namespace, drill: Drill) -> None:
    drill.environment.update(
        {
            "MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE": "2",
            "MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT": "2",
        }
    )
    old_image = image_id(args.old_image)
    new_image = image_id(args.new_image)
    music = generate_music(drill.work)
    music_before = music_snapshot(music, hash_content=True)
    volume = drill.volume()
    drill.report["images"] = {"old": old_image, "new": new_image}
    drill.report["volume"] = volume
    drill.report["music_read_only"] = True

    first, base = drill.start("fixture-old", args.old_image, music, volume=volume)
    wait_ready(base, args.timeout)
    buttons = play_buttons(page(base, "/mixes"))
    if len(buttons) < 7:
        raise RehearsalError(f"expected seven playable fixture Tracks: {buttons}")
    track_ids = sorted({int(button["data-track-id"]) for button in buttons})
    # Save the Candidate before revision-changing Full Listen/Enrichment writes,
    # matching confirmed playback.
    mix_button = next(button for button in buttons if button.get("data-mix-generation-key"))
    mix_track_id = int(mix_button["data-track-id"])
    mix_duration = int(mix_button["data-track-duration-ms"])
    generation_key = mix_button["data-mix-generation-key"]
    saved = request_json(
        base,
        "/api/mix-candidates/save",
        "POST",
        {"generation_key": generation_key, "track_id": mix_track_id},
        201,
    )
    mix_id = saved["mix_id"]
    retry = request_json(
        base,
        "/api/mix-candidates/save",
        "POST",
        {"generation_key": generation_key, "track_id": mix_track_id},
        200,
    )
    if retry["mix_id"] != mix_id or retry.get("created") is not False:
        raise RehearsalError(f"saved Mix retry was not idempotent: {retry}")

    first_button = next(button for button in buttons if int(button["data-track-id"]) == track_ids[0])
    track_id = int(first_button["data-track-id"])
    duration = int(first_button["data-track-duration-ms"])
    started = now()
    listen = full_listen(base, "fixture-track-session", "fixture-track-playback", "track", track_id, track_id, duration, started)
    retry_status, _ = request(
        base,
        "/api/playback-sessions/fixture-track-session/track-playbacks/fixture-track-playback/full-listen",
        "PUT",
        {
            "session": {
                "selection": {"kind": "track", "id": track_id},
                "starting_track_id": track_id,
                "starting_track_playback_id": "fixture-track-playback",
                "started_at": started,
            },
            "track_id": track_id,
            "duration_ms": duration,
            "listened_ms": duration // 2 + duration % 2,
            "position_ms": duration // 2 + duration % 2,
            "crossed_at": started,
        },
    )
    if retry_status != 200:
        raise RehearsalError(f"identical Full Listen retry returned {retry_status}, expected 200")

    media_file_id = listen["track"]["media_file_id"]
    relative_path = Path(listen["track"]["media_file_path"])
    source_file = (music / relative_path).resolve()
    if music.resolve() not in source_file.parents or not source_file.is_file():
        raise RehearsalError("Full Listen returned an unsafe Media File path")
    source_sha256 = hashlib.sha256(source_file.read_bytes()).hexdigest()
    request_json(
        base,
        "/api/enrichment/import",
        "POST",
        {"media_file_id": media_file_id, "sidecar": valid_fixture_sidecar(source_sha256)},
        201,
    )

    mix_listen = full_listen(
        base,
        "fixture-mix-session",
        "fixture-mix-playback",
        "mix",
        mix_id,
        mix_track_id,
        mix_duration,
        now(),
    )
    if mix_listen.get("counts_toward_mix") is not True:
        raise RehearsalError(f"fixture Full Listen did not produce a Mix Play: {mix_listen}")
    stats = request_json(base, f"/api/mixes/{mix_id}/play-stats")
    if stats.get("mix_play_count") != 1:
        raise RehearsalError(f"expected one Mix Play: {stats}")

    feedback_body = {
        "track_id": track_id,
        "anchor_track_id": track_id,
        "context": "persistence-fixture",
        "signal": "like",
    }
    feedback = request_json(base, "/api/feedback", "POST", feedback_body)
    feedback_retry = request_json(base, "/api/feedback", "POST", feedback_body)
    if feedback.get("changed") is not True or feedback_retry.get("changed") is not False:
        raise RehearsalError("recommendation feedback was not idempotent")

    status, _ = request(base, "/rescan", "POST")
    if status != 303:
        raise RehearsalError(f"rescan returned HTTP {status}, expected 303")
    wait_ready(base, args.timeout)
    drill.stop(first)
    baseline_copy = copy_container_database(first, drill.work / "copies" / "baseline")
    correction_fixture = seed_metadata_correction(baseline_copy, track_id)
    cache_fixture = seed_cached_provider_metadata(baseline_copy, track_id)

    # The direct correction advances the ranking revision. The real source app
    # prepares a corrected run before we create the baseline and refill it.
    source_container, source_base = drill.start(
        "fixture-source", args.old_image, music, data=baseline_copy.parent
    )
    source_status = wait_ready(source_base, args.timeout)
    refill_anchor = track_ids[len(track_ids) // 2]
    refill_session = "fixture-refill-session"
    refill = exercise_refill(source_base, refill_session, refill_anchor)
    source_retry = retry_refill(source_base, refill_session, refill)
    source_api = api_state(source_base, track_ids, mix_id, prepared=True)
    drill.stop(source_container)
    prepared_copy = copy_container_database(source_container, drill.work / "copies" / "prepared")
    baseline_backup = drill.work / "backups" / "pre-recreate"
    persistence.backup_database(
        prepared_copy,
        baseline_backup,
        old_image,
        "fixture baseline with correction, provider cache, and refill continuation",
    )
    persistence.verify_backup(baseline_backup)
    drill.remove(source_container)
    drill.seed_volume_from_backup(volume, args.old_image, baseline_backup)
    drill.remove(first)

    drill.preflight_volume_database(volume, args.new_image)
    second, base = drill.start("fixture-new", args.new_image, music, volume=volume)
    upgrade_status = wait_ready(base, args.timeout)
    assert_full_reuse(upgrade_status)
    candidate_api = api_state(base, track_ids, mix_id, prepared=True)
    upgrade_retry = retry_refill(base, refill_session, refill)
    drill.stop(second)
    upgrade_copy = copy_container_database(second, drill.work / "copies" / "upgrade")
    upgrade_comparison = persistence.compare_databases(
        baseline_backup, upgrade_copy, False, True, allow_scan_changes=True
    )
    write_json(drill.work / "comparison-upgrade.json", upgrade_comparison)
    if not upgrade_comparison["ok"]:
        raise RehearsalError(f"fixture upgrade comparison failed: {upgrade_comparison['failures']}")
    seeded_backup = drill.work / "backups" / "seeded-candidate"
    persistence.backup_database(upgrade_copy, seeded_backup, new_image, "seeded candidate baseline")
    drill.remove(second)

    drill.preflight_volume_database(volume, args.new_image)
    third, base = drill.start("fixture-recreated", args.new_image, music, volume=volume)
    recreated_status = wait_ready(base, args.timeout)
    assert_full_reuse(recreated_status)
    recreated_api = api_state(base, track_ids, mix_id, prepared=True)
    if recreated_api != candidate_api:
        raise RehearsalError("API-visible application/processing state changed across named-volume recreation")
    recreated_retry = retry_refill(base, refill_session, refill)
    drill.stop(third)
    recreated_copy = copy_container_database(third, drill.work / "copies" / "recreated")
    comparison = persistence.compare_databases(
        seeded_backup, recreated_copy, False, True, allow_scan_changes=True
    )
    write_json(drill.work / "comparison-recreate.json", comparison)
    if not comparison["ok"]:
        raise RehearsalError(f"named-volume row comparison failed: {comparison['failures']}")
    drill.remove(third)

    rollback_data = drill.work / "rollback-data"
    rollback_data.mkdir()
    for source in recreated_copy.parent.iterdir():
        shutil.copyfile(source, rollback_data / source.name)
    persistence.mark_target(rollback_data, True, True, "disposable-fixture-rollback")
    restore = persistence.restore_backup(
        baseline_backup,
        rollback_data,
        True,
        old_image,
        new_image,
    )
    rollback = drill.start("fixture-rollback", args.old_image, music, data=rollback_data)
    rollback_status = wait_ready(rollback[1], args.timeout)
    assert_full_reuse(rollback_status)
    rollback_api = api_state(rollback[1], track_ids, mix_id, prepared=True)
    if rollback_api != source_api:
        raise RehearsalError("old binary did not recover the source API state after restore")
    rollback_retry = retry_refill(rollback[1], refill_session, refill)
    drill.stop(rollback[0])
    drill.report["checks"].update(
        {
            "fixture_tracks": len(track_ids),
            "metadata_correction": correction_fixture,
            "correction_prepared_revision": {
                "source": source_status["input_revision"],
                "upgrade": upgrade_status["input_revision"],
                "recreated": recreated_status["input_revision"],
                "rollback": rollback_status["input_revision"],
            },
            "refill": {
                "route": f"/api/playback-sessions/{refill_session}/up-next/refill",
                "anchor_track_id": refill_anchor,
                "run_id": refill["first"]["run_id"],
                "initial_candidate_ids": refill["initial_candidate_ids"],
                "continuation_ids": refill["continuation_ids"],
                "after_position": refill["request"]["after_position"],
                "next_position": refill["first"]["next_position"],
                "prepared_at": refill["first"]["provenance"]["prepared_at"],
                "first_prepared_count": refill["first"]["prepared_count"],
                "retry_counts": {
                    "immediate": [refill["retry"]["prepared_count"], refill["retry"]["reused_count"]],
                    "source": [source_retry["prepared_count"], source_retry["reused_count"]],
                    "upgrade": [upgrade_retry["prepared_count"], upgrade_retry["reused_count"]],
                    "recreated": [recreated_retry["prepared_count"], recreated_retry["reused_count"]],
                    "rollback": [rollback_retry["prepared_count"], rollback_retry["reused_count"]],
                },
                "stored_response_identical_across_restarts": True,
            },
            "full_listen_retry": "HTTP 200 without a duplicate",
            "mix_save_retry": "HTTP 200 with the same Mix ID",
            "mix_play_count": stats["mix_play_count"],
            "enrichment_import": "synthetic valid sidecar; no Essentia inference claimed",
            "feedback_retry": "changed=false",
            "cached_provider_metadata": cache_fixture,
            "cache_seed_checkpoint_copy": "verified checkpoint overwrote existing disposable app.db; sidecars truncated",
            "upgrade_comparison": upgrade_comparison["ok"],
            "upgrade_prepared_reuse": {
                "reused_tracks": upgrade_status["reused_tracks"],
                "total_tracks": upgrade_status["total_tracks"],
            },
            "named_volume_recreate": "API state exact; prepared work fully reused",
            "row_comparison": comparison["ok"],
            "restore": restore["ok"],
            "rollback_old_binary": old_image,
            "rollback_migrations": restore["migrations"],
            "rollback_api_oracle": "old/source container before upgrade",
        }
    )
    drill.report["compatibility_floor"] = (
        f"Empirical floor for this drill: {old_image} with restored migrations "
        f"{restore['migrations']}. Never start an older binary directly against the newer DB."
    )
    if music_snapshot(music, hash_content=True) != music_before:
        raise RehearsalError("read-only Music fixture changed during the drill")
    drill.report["checks"]["music_unchanged"] = True
    drill.report["ok"] = True


def upgrade_drill(args: argparse.Namespace, drill: Drill) -> None:
    source_backup = args.source_backup.resolve()
    source_manifest = persistence.verify_backup(source_backup)
    old_image = image_id(args.old_image)
    new_image = image_id(args.new_image)
    if source_manifest.get("binary_ref") != old_image:
        raise RehearsalError(
            "source backup binary_ref must equal the old image ID so the rollback floor is explicit"
        )
    tracks = source_manifest["tables"].get("tracks", {}).get("count", 0)
    if tracks < args.minimum_tracks:
        raise RehearsalError(f"source has {tracks} Tracks, below --minimum-tracks {args.minimum_tracks}")
    music = args.music_dir.resolve()
    if not music.is_dir():
        raise RehearsalError(f"Music directory does not exist: {music}")
    music_before = music_snapshot(music, hash_content=False)
    drill.report["images"] = {"old": old_image, "new": new_image}
    drill.report["source_backup"] = str(source_backup)
    drill.report["source_binary_ref"] = old_image
    drill.report["source_migrations"] = [row["version"] for row in source_manifest["migrations"]]
    drill.report["source_counts"] = {
        table: source_manifest["tables"].get(table, {}).get("count", 0)
        for table in (
            "tracks",
            "media_files",
            "track_full_listens",
            "playback_sessions",
            "mixes",
            "mix_tracks",
            "track_enrichment",
            "up_next_lists",
            "up_next_candidates",
        )
    }

    source_data = drill.work / "source-data"
    copy_backup_database(source_backup, source_data)
    source_container, source_base = drill.start(
        "upgrade-source", args.old_image, music, data=source_data
    )
    source_has_prepared = "up_next_runs" in source_manifest["tables"]
    source_status = wait_ready(source_base, args.timeout, prepared=source_has_prepared)
    if source_has_prepared and args.require_prepared_reuse:
        assert_full_reuse(source_status)
    source_api = history_api_state(source_base, allow_missing_metadata=True)
    drill.stop(source_container)
    drill.remove(source_container)
    drill.report["checks"]["source_api_oracle"] = {
        "metadata_status": source_api["metadata_status"],
        "full_listens": len(source_api["full_listens"]["full_listens"]),
        "sessions": len(source_api["sessions"]["sessions"]),
        "prepared": source_has_prepared,
    }

    candidate_data = drill.work / "candidate-data"
    copy_backup_database(source_backup, candidate_data)
    candidate, base = drill.start("upgrade-candidate", args.new_image, music, data=candidate_data)
    candidate_status = wait_ready(base, args.timeout)
    if args.anchor_track_id is not None:
        anchor = args.anchor_track_id
    else:
        buttons = play_buttons(page(base, "/mixes"))
        if not buttons:
            raise RehearsalError("no playable anchor Track; pass --anchor-track-id explicitly")
        anchor = int(buttons[0]["data-track-id"])
    candidate_prepared = request_json(base, f"/api/tracks/{anchor}/up-next")
    candidate_api = api_state(base, [anchor], None, prepared=True)
    drill.stop(candidate)
    first_copy = copy_container_database(candidate, drill.work / "copies" / "upgrade-first")
    first_backup = drill.work / "backups" / "upgrade-first"
    persistence.backup_database(first_copy, first_backup, new_image, "large upgrade first start")
    first_comparison = persistence.compare_databases(
        source_backup,
        first_copy,
        args.allow_additions,
        args.require_prepared_reuse,
        allow_scan_changes=True,
        allow_prepared_changes=args.allow_prepared_changes,
    )
    write_json(drill.work / "comparison-upgrade.json", first_comparison)
    if not first_comparison["ok"]:
        raise RehearsalError(f"upgrade preservation failed: {first_comparison['failures']}")
    drill.report["checks"].update(
        {
            "upgrade_preservation": first_comparison["ok"],
            "upgrade_allow_additions": args.allow_additions,
            "prepared_anchor_track_id": anchor,
            "prepared_status_first": candidate_status,
        }
    )
    drill.remove(candidate)

    restarted, base = drill.start("upgrade-restarted", args.new_image, music, data=candidate_data)
    restarted_status = wait_ready(base, args.timeout)
    assert_full_reuse(restarted_status)
    restarted_prepared = request_json(base, f"/api/tracks/{anchor}/up-next")
    restarted_api = api_state(base, [anchor], None, prepared=True)
    if restarted_prepared != candidate_prepared or restarted_api != candidate_api:
        raise RehearsalError("valid prepared/API state changed on the second large-DB recreation")
    drill.stop(restarted)
    restarted_copy = copy_container_database(restarted, drill.work / "copies" / "upgrade-restarted")
    reuse_comparison = persistence.compare_databases(
        first_backup, restarted_copy, False, True, allow_scan_changes=True
    )
    write_json(drill.work / "comparison-reuse.json", reuse_comparison)
    if not reuse_comparison["ok"]:
        raise RehearsalError(f"large-DB valid-work reuse failed: {reuse_comparison['failures']}")
    drill.report["checks"].update(
        {
            "second_recreation_full_prepared_reuse": True,
            "prepared_status_restarted": restarted_status,
            "reuse_comparison": reuse_comparison["ok"],
        }
    )
    drill.remove(restarted)

    persistence.mark_target(candidate_data, True, True, "disposable-large-db-rollback")
    restore = persistence.restore_backup(
        source_backup,
        candidate_data,
        True,
        old_image,
        new_image,
    )
    restored_comparison = persistence.compare_databases(
        source_backup, candidate_data / "app.db", False, False
    )
    write_json(drill.work / "comparison-rollback.json", restored_comparison)
    if not restored_comparison["ok"]:
        raise RehearsalError(f"restored rollback DB differs: {restored_comparison['failures']}")
    drill.report["checks"].update(
        {
            "restore": restore["ok"],
            "restored_comparison": restored_comparison["ok"],
            "rollback_old_binary": old_image,
            "rollback_migrations": restore["migrations"],
        }
    )
    rollback, base = drill.start("upgrade-rollback", args.old_image, music, data=candidate_data)
    rollback_status = wait_ready(base, args.timeout, prepared=source_has_prepared)
    if source_has_prepared and args.require_prepared_reuse:
        assert_full_reuse(rollback_status)
    actual_rollback_api = history_api_state(base, allow_missing_metadata=True)
    if actual_rollback_api != source_api:
        raise RehearsalError("old binary rollback did not recover the source API state")
    metadata_status = actual_rollback_api["metadata_status"]
    drill.stop(rollback)
    drill.report["checks"].update(
        {
            "upgrade_preservation": first_comparison["ok"],
            "upgrade_allow_additions": args.allow_additions,
            "second_recreation_full_prepared_reuse": True,
            "prepared_anchor_track_id": anchor,
            "prepared_status_first": candidate_status,
            "prepared_status_restarted": restarted_status,
            "reuse_comparison": reuse_comparison["ok"],
            "restore": restore["ok"],
            "rollback_old_binary": old_image,
            "rollback_migrations": restore["migrations"],
            "rollback_metadata_http_status": metadata_status,
        }
    )
    drill.report["compatibility_floor"] = (
        f"Empirical floor for this drill: {old_image} with restored migrations "
        f"{restore['migrations']}. A binary may only be paired with a backup whose SQLx ledger "
        "it supports; never point an old binary directly at the upgraded DB."
    )
    if music_snapshot(music, hash_content=False) != music_before:
        raise RehearsalError("Music metadata changed during the read-only drill")
    drill.report["checks"]["music_unchanged"] = True
    drill.report["ok"] = True


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    for command in ("fixture", "upgrade"):
        subparser = subparsers.add_parser(command)
        subparser.add_argument("--execute-disposable", action="store_true", required=True)
        subparser.add_argument("--cleanup-disposable", action="store_true")
        subparser.add_argument("--old-image", required=True)
        subparser.add_argument("--new-image", required=True)
        subparser.add_argument("--timeout", type=float, default=1800)
        if command == "upgrade":
            subparser.add_argument("--source-backup", type=Path, required=True)
            subparser.add_argument("--music-dir", type=Path, required=True)
            subparser.add_argument("--anchor-track-id", type=int)
            subparser.add_argument("--minimum-tracks", type=int, default=0)
            subparser.add_argument("--allow-additions", action="store_true")
            subparser.add_argument("--require-prepared-reuse", action="store_true")
            subparser.add_argument("--allow-prepared-changes", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    work_root = Path("/tmp/opencode")
    work_root.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="my-buddy-matt-persistence-rehearsal-", dir=work_root))
    drill = Drill(work, args.cleanup_disposable)
    try:
        if args.command == "fixture":
            fixture_drill(args, drill)
        else:
            upgrade_drill(args, drill)
        drill.close()
        print(json.dumps({"ok": True, "report": str(work / "report.json"), "workdir": str(work)}, indent=2))
        return 0
    except Exception as error:
        drill.report["ok"] = False
        drill.report["error"] = str(error)
        try:
            drill.close()
        except Exception as cleanup_error:
            drill.report["cleanup_error"] = str(cleanup_error)
            write_json(work / "report.json", drill.report)
        print(f"rehearsal failed; evidence retained at {work}/report.json: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
