#!/usr/bin/env python3
"""Disposable fixtures and evidence helpers for the issue #24 acceptance gate.

This is deliberately not a deployment tool. Every workspace, database snapshot,
and HTTP target is restricted to a unique /tmp/opencode location and a loopback
port other than the live review port 8888. No command runs the production-scale
acceptance test, accesses a live volume, or authorizes deployment.
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import time
from typing import Any, Iterable
from urllib.parse import quote, urlsplit

ROOT = Path(__file__).resolve().parent.parent
DISPOSABLE_ROOT = Path("/tmp/opencode")
LIVE_REVIEW_PORT = 8888
PRODUCTION_TRACKS = 58_566
PRODUCTION_MEDIA_FILES = 118_478
EVIDENCE_KIND = "issue24.acceptance-evidence.v1"
SNAPSHOT_KIND = "issue24.database-snapshot.v1"

DEPENDENCY_GATES = {
    "A_prepared_player": {
        "status": "INTEGRATED_AT_PLANNING_BASE",
        "planning_base": "3ccf52b",
        "player_commit": "c4944e1",
        "note": "The merged contract is available; final integrated acceptance is still PENDING.",
    },
    "G_exhaustion_refill": {
        "status": "PENDING",
        "note": "Do not assume refill routes, DOM state, persistence, or cancellation interfaces.",
    },
    "B_persistence_deployment": {
        "status": "PENDING",
        "note": "Backup, restore, rollback, volume, migration, and deployment interfaces are not final.",
    },
}

ACCEPTANCE_GATES = [
    "large_library_shape_and_prepared_lists",
    "valid_click_to_audio_and_zero_ranking_work",
    "immediate_fallback_measured_separately",
    "scan_restart_resume",
    "exhaustion_refill",
    "container_recreation_and_same_database",
    "complete_rust_fmt_clippy_python_and_firefox_suites",
    "independent_standards_review",
    "independent_spec_review",
    "consistent_backup_restore_and_rollback",
    "image_binary_health_scan_persistence_and_review_page_evidence",
    "no_background_musicbrainz_worker_or_automatic_outbound_requests",
    "maintainer_deployment_authorization",
]


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


def disposable_path(value: str | os.PathLike[str], *, must_exist: bool = False) -> Path:
    """Resolve a path and confine it to a non-root /tmp/opencode workspace."""
    path = Path(value).expanduser().resolve(strict=must_exist)
    if path == DISPOSABLE_ROOT or not path.is_relative_to(DISPOSABLE_ROOT):
        raise ValueError(f"path must be a unique child of {DISPOSABLE_ROOT}: {path}")
    if must_exist and not path.exists():
        raise ValueError(f"path does not exist: {path}")
    return path


def new_output_dir(value: str | os.PathLike[str]) -> Path:
    path = disposable_path(value)
    if path.exists():
        raise ValueError(f"output directory must not already exist: {path}")
    path.mkdir(parents=True, exist_ok=False)
    return path


def new_output_file(value: str | os.PathLike[str]) -> Path:
    path = disposable_path(value)
    if path.exists():
        raise ValueError(f"output file must not already exist: {path}")
    if not path.parent.is_dir():
        raise ValueError(f"output parent must already exist: {path.parent}")
    return path


def loopback_base_url(value: str) -> tuple[str, int, str]:
    """Return connection details, rejecting proxies, remote targets, and live :8888."""
    parsed = urlsplit(value)
    if parsed.scheme != "http" or parsed.username or parsed.password:
        raise ValueError("only credential-free http loopback URLs are allowed")
    if parsed.hostname != "127.0.0.1":
        raise ValueError(f"HTTP target must be loopback: {value}")
    try:
        port = parsed.port or 80
    except ValueError as error:
        raise ValueError(f"invalid HTTP port: {value}") from error
    if port == LIVE_REVIEW_PORT:
        raise ValueError("port 8888 is the live review Instance and is forbidden here")
    if parsed.query or parsed.fragment:
        raise ValueError("base URL cannot contain a query or fragment")
    prefix = parsed.path.rstrip("/")
    return parsed.hostname, port, prefix


def local_request(
    base_url: str, path: str, *, method: str = "GET", timeout: float = 10
) -> tuple[int, dict[str, str], bytes]:
    host, port, prefix = loopback_base_url(base_url)
    if not path.startswith("/") or path.startswith("//"):
        raise ValueError(f"HTTP capture path must be local and absolute: {path}")
    if method not in {"GET", "POST"}:
        raise ValueError(f"unsupported local evidence method: {method}")
    connection = http.client.HTTPConnection(host, port, timeout=timeout)
    headers = {"Host": f"{host}:{port}", "Connection": "close"}
    if method == "POST":
        headers["Content-Length"] = "0"
    try:
        connection.request(
            method,
            prefix + path,
            body=b"" if method == "POST" else None,
            headers=headers,
        )
        response = connection.getresponse()
        body = response.read()
        headers = {key.lower(): value for key, value in response.getheaders()}
        return response.status, headers, body
    finally:
        connection.close()


def local_get(base_url: str, path: str, timeout: float = 10) -> tuple[int, dict[str, str], bytes]:
    return local_request(base_url, path, method="GET", timeout=timeout)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_json(path: Path, value: Any) -> None:
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def evidence_document() -> dict[str, Any]:
    return {
        "kind": EVIDENCE_KIND,
        "issue": 24,
        "overall_status": "PENDING",
        "final_acceptance_run": False,
        "deployment_authorized": False,
        "created_at": utc_now(),
        "candidate_commit": "PENDING",
        "dependency_gates": DEPENDENCY_GATES,
        "acceptance_gates": {gate: {"status": "PENDING", "evidence": []} for gate in ACCEPTANCE_GATES},
        "environment": {},
        "measurement_scenarios": [
            "Valid prepared Track",
            "Immediate fallback Track",
            "Valid prepared Album/Mix context",
            "Immediate fallback Album/Mix context",
        ],
        "measurements": [],
        "commands": [],
        "reviews": [],
        "backup_deployment": {
            "consistent_backup_restore": {"status": "PENDING (B)", "evidence": []},
            "rollback_compatibility": {"status": "PENDING (B)", "evidence": []},
            "same_volume_database_and_prepared_lists": {"status": "PENDING (B)", "evidence": []},
            "image_binary_health_scan_and_review_pages": {"status": "PENDING", "evidence": []},
            "maintainer_deployment_authorization": {"status": "PENDING", "evidence": []},
            "offline_network_and_worker_evidence": {"status": "PENDING", "evidence": []},
        },
        "artifacts": {},
        "notes": [
            "Blank and PENDING fields are intentional; no result is implied by this template.",
            "Record exact commits, commands, raw logs, and artifact hashes before changing a status.",
            "Deployment requires separate explicit maintainer authorization after A+G+B and clean pre-deployment-scoped reviews; post-deployment Spec verification is required before issue closure.",
        ],
    }


def evidence_text(value: Any, empty: str = "PENDING") -> str:
    if value is None or value == [] or value == "":
        return empty
    if isinstance(value, (dict, list)):
        return json.dumps(value, sort_keys=True, separators=(",", ":"))
    return str(value)


def evidence_markdown(document: dict[str, Any]) -> str:
    lines = [
        "# Issue #24 integrated acceptance evidence",
        "",
        f"**Overall: {document['overall_status']}. Final acceptance run: {document['final_acceptance_run']}. "
        f"Deployment authorized: {document['deployment_authorized']}.**",
        "",
        f"Created: `{document['created_at']}`  ",
        "Planning base: `3ccf52b`  ",
        f"Candidate commit: `{document.get('candidate_commit', 'PENDING')}`",
        "",
        "## Dependency gates",
        "",
        "| Gate | Status | Evidence / unresolved input |",
        "|---|---|---|",
    ]
    for name, gate in document["dependency_gates"].items():
        lines.append(f"| {name} | {gate['status']} | {gate['note']} |")
    lines.extend(["", "## Acceptance gates", "", "| Gate | Status | Evidence paths / actual result |", "|---|---|---|"])
    for name, gate in document["acceptance_gates"].items():
        lines.append(f"| {name} | {gate['status']} | {evidence_text(gate.get('evidence'), 'NOT RUN')} |")
    lines.extend([
        "",
        "## Measurements",
        "",
        "| Scenario | Library shape | Samples | Click→playing ms | Click→audio ms | Threshold set before run | Raw evidence |",
        "|---|---|---:|---|---|---|---|",
    ])
    measurements = document.get("measurements") or []
    if measurements:
        for row in measurements:
            lines.append(
                f"| {evidence_text(row.get('scenario'))} | {evidence_text(row.get('library_shape'))} | "
                f"{evidence_text(row.get('samples'), '0')} | {evidence_text(row.get('click_playing_ms'), 'NOT RUN')} | "
                f"{evidence_text(row.get('click_audio_ms'), 'NOT RUN')} | {evidence_text(row.get('threshold'))} | "
                f"{evidence_text(row.get('evidence'), 'NOT RUN')} |"
            )
    else:
        for scenario in document.get("measurement_scenarios", []):
            lines.append(f"| {scenario} | PENDING | 0 | NOT RUN | NOT RUN | PENDING | PENDING |")
    lines.extend([
        "",
        ("No latency threshold is invented by this blank template; the maintainer must record thresholds before the final run."
         if not measurements else
         "Measurements and thresholds above are rendered from evidence.json; verify they were fixed before the run."),
        "",
        "## Reviews",
        "",
        "| Review | Reviewer / independence | Commit | Findings | Resolution | Result |",
        "|---|---|---|---|---|---|",
    ])
    reviews = document.get("reviews") or []
    if reviews:
        for row in reviews:
            lines.append(
                f"| {evidence_text(row.get('review'))} | {evidence_text(row.get('reviewer'))} | "
                f"{evidence_text(row.get('commit'))} | {evidence_text(row.get('findings'))} | "
                f"{evidence_text(row.get('resolution'))} | {evidence_text(row.get('result'))} |"
            )
    else:
        lines.extend([
            "| Standards | PENDING | PENDING | PENDING | PENDING | PENDING |",
            "| Spec | PENDING | PENDING | PENDING | PENDING | PENDING |",
        ])
    lines.extend(["", "## Backup, deployment, and rollback", ""])
    for name, gate in document.get("backup_deployment", {}).items():
        lines.append(f"- {name}: **{gate['status']}** — {evidence_text(gate.get('evidence'), 'NOT RUN')}.")
    lines.append("")
    return "\n".join(lines)


def command_init(args: argparse.Namespace) -> int:
    output = new_output_dir(args.output_dir)
    document = evidence_document()
    write_json(output / "evidence.json", document)
    (output / "evidence.md").write_text(evidence_markdown(document), encoding="utf-8")
    print(output)
    return 0


def command_render(args: argparse.Namespace) -> int:
    source = disposable_path(args.evidence, must_exist=True)
    document = json.loads(source.read_text(encoding="utf-8"))
    if document.get("kind") != EVIDENCE_KIND:
        raise ValueError(f"not issue #24 acceptance evidence: {source}")
    output = new_output_file(args.output)
    output.write_text(evidence_markdown(document), encoding="utf-8")
    print(output)
    return 0


def canonical_value(value: Any) -> list[Any]:
    if value is None:
        return ["null", None]
    if isinstance(value, bytes):
        return ["blob", value.hex()]
    if isinstance(value, int):
        return ["integer", str(value)]
    if isinstance(value, float):
        return ["real", value.hex()]
    if isinstance(value, str):
        return ["text", value]
    raise TypeError(f"unsupported SQLite value: {type(value).__name__}")


def quote_identifier(value: str) -> str:
    return '"' + value.replace('"', '""') + '"'


def table_digest(
    connection: sqlite3.Connection, table: str, projection: list[str] | None = None
) -> dict[str, Any]:
    quoted = quote_identifier(table)
    info = connection.execute(f"PRAGMA table_info({quoted})").fetchall()
    all_columns = [row[1] for row in info]
    columns = projection or all_columns
    if not columns or len(set(columns)) != len(columns) or not set(columns).issubset(all_columns):
        raise ValueError(f"invalid or duplicate column projection for {table}: {columns}")
    primary_key = [row[1] for row in sorted((row for row in info if row[5]), key=lambda row: row[5])]
    # A projection is ordered only by its hashed columns. This makes allowed
    # changes to unprojected keys/tokens irrelevant instead of reordering rows.
    order_by = columns if projection else primary_key or columns
    order_sql = ", ".join(quote_identifier(column) for column in order_by)
    select_sql = ", ".join(quote_identifier(column) for column in columns)
    digest = hashlib.sha256()
    count = 0
    cursor = connection.execute(f"SELECT {select_sql} FROM {quoted} ORDER BY {order_sql}")
    for row in cursor:
        payload = json.dumps(
            [canonical_value(value) for value in row],
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
        digest.update(len(payload).to_bytes(8, "big"))
        digest.update(payload)
        count += 1
    return {
        "columns": columns,
        "order_by": order_by,
        "projected": projection is not None,
        "row_count": count,
        "content_sha256": digest.hexdigest(),
    }


def command_consistent_copy(args: argparse.Namespace) -> int:
    """Use SQLite's backup API for a disposable consistent evidence copy.

    This is not the B deployment backup, restore, or rollback mechanism.
    """
    source_path = disposable_path(args.database, must_exist=True)
    output = new_output_file(args.output)
    evidence_path = new_output_file(args.evidence)
    if output == evidence_path:
        raise ValueError("consistent-copy output and evidence paths must be distinct")
    started = time.monotonic()
    source_sidecars = [source_path] + [Path(str(source_path) + suffix) for suffix in ("-wal", "-shm", "-journal")]
    before = {str(path): sha256_file(path) for path in source_sidecars if path.exists()}
    source = sqlite3.connect(
        "file:" + quote(str(source_path), safe="/") + "?mode=ro",
        uri=True,
        isolation_level=None,
    )
    destination = None
    try:
        source.execute("PRAGMA query_only = ON")
        source.execute("PRAGMA busy_timeout = 5000")
        destination = sqlite3.connect(output)
        source.backup(destination)
        integrity = [row[0] for row in destination.execute("PRAGMA integrity_check")]
        if integrity != ["ok"]:
            raise ValueError(f"consistent copy failed SQLite integrity_check: {integrity}")
        destination.close()
        destination = None
        source.close()
    except Exception as error:
        if destination is not None:
            destination.close()
        source.close()
        output.unlink(missing_ok=True)
        write_json(evidence_path, {
            "kind": "issue24.disposable-consistent-copy.v1",
            "created_at": utc_now(),
            "source": str(source_path),
            "output": str(output),
            "status": "FAIL",
            "error": str(error),
            "deployment_backup": False,
        })
        raise
    after = {str(path): sha256_file(path) for path in source_sidecars if path.exists()}
    document = {
        "kind": "issue24.disposable-consistent-copy.v1",
        "created_at": utc_now(),
        "status": "PASS",
        "source": str(source_path),
        "output": str(output),
        "output_sha256": sha256_file(output),
        "integrity_check": integrity,
        "source_hashes_before": before,
        "source_hashes_after": after,
        "duration_ms": round((time.monotonic() - started) * 1000, 3),
        "method": "Python sqlite3.Connection.backup from a read-only source",
        "deployment_backup": False,
        "note": "Disposable evidence only; B's versioned backup/restore/rollback gate remains PENDING.",
    }
    write_json(evidence_path, document)
    print(output)
    return 0


def parse_projections(values: list[str] | None) -> dict[str, list[str]]:
    projections: dict[str, list[str]] = {}
    for value in values or []:
        table, separator, raw_columns = value.partition("=")
        columns = [column.strip() for column in raw_columns.split(",") if column.strip()]
        if not separator or not table or not columns or table in projections:
            raise ValueError(f"invalid --columns projection (expected TABLE=COL,COL): {value}")
        projections[table] = columns
    return projections


def command_snapshot(args: argparse.Namespace) -> int:
    database = disposable_path(args.database, must_exist=True)
    if not database.is_file():
        raise ValueError(f"database is not a regular file: {database}")
    output = new_output_file(args.output)
    # Snapshots are for stopped Instances or consistent B-created backup copies,
    # never a live database with active journal/WAL state.
    sidecars = [Path(str(database) + suffix) for suffix in ("-wal", "-shm", "-journal")]
    existing_sidecars = [str(path) for path in sidecars if path.exists()]
    if existing_sidecars:
        raise ValueError(
            "snapshot requires an offline/consistent copy; use consistent-copy first; sidecars exist: "
            + ", ".join(existing_sidecars)
        )

    started = time.monotonic()
    before_hash = sha256_file(database)
    uri = "file:" + quote(str(database), safe="/") + "?mode=ro"
    connection = sqlite3.connect(uri, uri=True, isolation_level=None)
    try:
        connection.execute("PRAGMA query_only = ON")
        connection.execute("PRAGMA busy_timeout = 5000")
        integrity = [row[0] for row in connection.execute("PRAGMA integrity_check")]
        connection.execute("BEGIN")
        schema_rows = connection.execute(
            "SELECT type, name, tbl_name, sql FROM sqlite_master "
            "WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name, tbl_name"
        ).fetchall()
        schema_payload = json.dumps(schema_rows, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        tables = [
            row[0]
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table' "
                "AND name NOT LIKE 'sqlite_%' ORDER BY name"
            )
        ]
        projections = parse_projections(getattr(args, "columns", None))
        selected = set(args.table) if args.table else set(projections or tables)
        unknown = selected.difference(tables)
        if unknown:
            raise ValueError("unknown tables: " + ", ".join(sorted(unknown)))
        if not set(projections).issubset(selected):
            raise ValueError("every --columns table must also be selected")
        table_rows = {
            table: table_digest(connection, table, projections.get(table))
            for table in tables if table in selected
        }
        connection.execute("COMMIT")
    finally:
        connection.close()
    after_hash = sha256_file(database)
    if before_hash != after_hash:
        raise ValueError("database bytes changed during snapshot; use a consistent offline copy")
    document = {
        "kind": SNAPSHOT_KIND,
        "status": "PASS" if integrity == ["ok"] else "FAIL",
        "captured_at": utc_now(),
        "database_path": str(database),
        "database_sha256": before_hash,
        "schema_sha256": hashlib.sha256(schema_payload).hexdigest(),
        "integrity_check": integrity,
        "tables": table_rows,
        "duration_ms": round((time.monotonic() - started) * 1000, 3),
        "scope": "offline/consistent copy; full rows ordered by primary key, projections ordered and hashed only by protected columns",
    }
    write_json(output, document)
    print(output)
    return 0 if integrity == ["ok"] else 2


def load_snapshot(value: str) -> tuple[Path, dict[str, Any]]:
    path = disposable_path(value, must_exist=True)
    document = json.loads(path.read_text(encoding="utf-8"))
    if document.get("kind") != SNAPSHOT_KIND:
        raise ValueError(f"not an issue #24 database snapshot: {path}")
    return path, document


def command_compare(args: argparse.Namespace) -> int:
    before_path, before = load_snapshot(args.before)
    after_path, after = load_snapshot(args.after)
    output = new_output_file(args.output)
    required = list(dict.fromkeys(args.require_unchanged or []))
    allowed = list(dict.fromkeys(args.allow_changed or []))
    if set(required) & set(allowed):
        raise ValueError("a table cannot be both required unchanged and allowed to change")
    if args.require_schema_unchanged and args.allow_schema_change:
        raise ValueError("schema change policy is ambiguous")
    table_names = sorted(set(before["tables"]) | set(after["tables"]))
    changed = []
    for table in table_names:
        old = before["tables"].get(table)
        new = after["tables"].get(table)
        if old != new:
            changed.append({"table": table, "before": old, "after": new})
    changed_names = {row["table"] for row in changed}
    unexpected = sorted(changed_names - set(allowed))
    schema_unchanged = before["schema_sha256"] == after["schema_sha256"]
    policy_explicit = bool(required or allowed or args.require_schema_unchanged or args.allow_schema_change)
    failures = []
    for label, snapshot in (("before", before), ("after", after)):
        if snapshot.get("integrity_check") != ["ok"] or snapshot.get("status") == "FAIL":
            failures.append(f"{label}: SQLite integrity_check failed: {snapshot.get('integrity_check')}")
    for table in required:
        if table not in before["tables"] or table not in after["tables"]:
            failures.append(f"{table}: missing from one snapshot")
        elif before["tables"][table] != after["tables"][table]:
            failures.append(f"{table}: required logical content changed")
    if policy_explicit:
        failures.extend(f"{table}: unexpected logical content change (not allowlisted)" for table in unexpected)
        if not schema_unchanged and not args.allow_schema_change:
            failures.append("schema changed without an explicit allow-schema-change policy")
    document = {
        "kind": "issue24.database-comparison.v1",
        "created_at": utc_now(),
        "before": str(before_path),
        "after": str(after_path),
        "before_database_sha256": before["database_sha256"],
        "after_database_sha256": after["database_sha256"],
        "byte_identical": before["database_sha256"] == after["database_sha256"],
        "schema_unchanged": schema_unchanged,
        "changed_tables": changed,
        "unexpected_changes": unexpected,
        "required_unchanged": required,
        "allowed_changed": allowed,
        "allow_schema_change": args.allow_schema_change,
        "require_schema_unchanged": args.require_schema_unchanged,
        "policy_explicit": policy_explicit,
        "failures": failures,
        "status": "FAIL" if failures else "PASS" if policy_explicit else "COMPARED",
        "scope": "PASS requires an explicit policy and no unexpected table/schema changes; COMPARED is not acceptance",
    }
    write_json(output, document)
    print(output)
    if failures:
        print("database comparison failed: " + "; ".join(failures), file=sys.stderr)
        return 2
    return 0


def run_ffmpeg(ffmpeg: str, fixture: Path, destination: Path, title: str, artist: str, album: str, genre: str) -> None:
    subprocess.run(
        [
            ffmpeg,
            "-v", "error",
            "-y",
            "-stream_loop", "15",
            "-i", str(fixture),
            "-t", "8",
            "-map", "0:a:0",
            "-c:a", "flac",
            "-map_metadata", "-1",
            "-metadata", f"title={title}",
            "-metadata", f"artist={artist}",
            "-metadata", f"album={album}",
            "-metadata", f"album_artist={artist}",
            "-metadata", "track=1",
            "-metadata", f"genre={genre}",
            str(destination),
        ],
        cwd=ROOT,
        check=True,
    )


def command_fixture(args: argparse.Namespace) -> int:
    if not 0 < args.tracks <= 99_999:
        raise ValueError("--tracks must be between 1 and 99,999 for fixed-width synthetic titles")
    if args.media_files < args.tracks:
        raise ValueError("--media-files must be at least --tracks")
    if not 0 < args.relations <= min(args.tracks, 1_000):
        raise ValueError("--relations must be positive and no greater than Tracks/1,000")
    if args.workers < 1:
        raise ValueError("--workers must be positive")
    ffmpeg = args.ffmpeg or shutil.which("ffmpeg")
    if not ffmpeg:
        raise ValueError("ffmpeg is required to create disposable tagged fixtures")
    fixture = ROOT / "tests/fixtures/track.flac"
    if not fixture.is_file():
        raise ValueError(f"missing fixture: {fixture}")

    workspace = new_output_dir(args.workspace)
    music = workspace / "music"
    data = workspace / "data"
    templates = workspace / "templates"
    music.mkdir()
    data.mkdir()
    templates.mkdir()
    started = time.monotonic()
    placeholder = "Issue24 Track 00000"
    template_rows: dict[tuple[int, str], tuple[Path, int, str]] = {}
    for relation in range(args.relations):
        for genre in ("Rock", "Jazz"):
            artist = f"Issue24 Artist {relation:03d}"
            album = f"Issue24 Album {relation:03d}"
            path = templates / f"{relation:03d}-{genre}.flac"
            run_ffmpeg(ffmpeg, fixture, path, placeholder, artist, album, genre)
            payload = path.read_bytes()
            if payload.count(placeholder.encode()) != 1:
                raise ValueError(f"template title is not unique and fixed-width patchable: {path}")
            offset = payload.index(placeholder.encode())
            template_rows[(relation, genre)] = (path, offset, sha256_file(path))

    def make_primary(index: int) -> dict[str, Any]:
        relation = index % args.relations
        genre = "Rock" if index % 2 == 0 else "Jazz"
        template, offset, template_hash = template_rows[(relation, genre)]
        relative = Path(f"bulk/{relation:03d}/track{index:05d}.flac")
        destination = music / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(template, destination)
        title = f"Issue24 Track {index:05d}"
        if len(title.encode()) != len(placeholder.encode()):
            raise ValueError("synthetic title width changed")
        with destination.open("r+b") as output:
            output.seek(offset)
            output.write(title.encode())
        stat = destination.stat()
        return {
            "path": str(relative),
            "size": stat.st_size,
            "mtime_ns": stat.st_mtime_ns,
            "track_index": index,
            "title": title,
            "artist": f"Issue24 Artist {relation:03d}",
            "album": f"Issue24 Album {relation:03d}",
            "genre": genre,
            "template_sha256": template_hash,
            "content_sha256": sha256_file(destination),
        }

    with ThreadPoolExecutor(max_workers=args.workers) as executor:
        primary_rows = list(executor.map(make_primary, range(args.tracks)))
    alternate_rows = []
    for index in range(args.media_files - args.tracks):
        source_index = index % args.tracks
        relation = source_index % args.relations
        alternate = index // args.tracks
        source = music / f"bulk/{relation:03d}/track{source_index:05d}.flac"
        relative = Path(f"bulk/{relation:03d}/track{source_index:05d}-alt{alternate}.flac")
        destination = music / relative
        try:
            os.link(source, destination)
        except OSError:
            shutil.copyfile(source, destination)
        stat = destination.stat()
        alternate_rows.append({
            "path": str(relative),
            "size": stat.st_size,
            "mtime_ns": stat.st_mtime_ns,
            "content_sha256": sha256_file(destination),
        })

    manifest = sorted(primary_rows + alternate_rows, key=lambda row: row["path"])
    manifest_bytes = (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    manifest_path = workspace / "music-manifest.json"
    manifest_path.write_bytes(manifest_bytes)
    for path in sorted(music.rglob("*"), reverse=True):
        if path.is_file():
            path.chmod(0o444)
        elif path.is_dir():
            path.chmod(0o555)
    music.chmod(0o555)

    document = {
        "kind": "issue24.synthetic-fixture.v1",
        "created_at": utc_now(),
        "workspace": str(workspace),
        "tracks_requested": args.tracks,
        "media_files_requested": args.media_files,
        "relations": args.relations,
        "production_shape": args.tracks == PRODUCTION_TRACKS and args.media_files == PRODUCTION_MEDIA_FILES,
        "audio": {"container": "flac", "codec": "flac", "duration_seconds": 8},
        "scanner_verified": False,
        "candidate_limit": 25,
        "batch_size": 256,
        "music_read_only": True,
        "music_manifest": str(manifest_path),
        "music_manifest_sha256": hashlib.sha256(manifest_bytes).hexdigest(),
        "templates": [
            {"relation": relation, "genre": genre, "sha256": row[2]}
            for (relation, genre), row in sorted(template_rows.items())
        ],
        "sample_tracks": [primary_rows[index] for index in sorted({0, args.tracks // 2, args.tracks - 1})],
        "generation_duration_ms": round((time.monotonic() - started) * 1000, 3),
        "notes": [
            "All Media Files are synthetic and were scanned by neither this command nor any live Instance.",
            "Run wait-ready against a disposable Instance to record actual scanner/preparation counts.",
            "Alternate Media Files may be hard links; the Music mount must remain read-only.",
        ],
    }
    fixture_path = workspace / "fixture.json"
    write_json(fixture_path, document)
    manifest_path.chmod(0o444)
    fixture_path.chmod(0o444)
    evidence_dir = workspace / "evidence"
    evidence_dir.mkdir()
    evidence = evidence_document()
    evidence["artifacts"]["fixture"] = str(workspace / "fixture.json")
    evidence["artifacts"]["music_manifest"] = str(manifest_path)
    write_json(evidence_dir / "evidence.json", evidence)
    (evidence_dir / "evidence.md").write_text(evidence_markdown(evidence), encoding="utf-8")
    print(workspace)
    return 0


def command_verify_music(args: argparse.Namespace) -> int:
    workspace = disposable_path(args.workspace, must_exist=True)
    output = new_output_file(args.output)
    fixture = json.loads((workspace / "fixture.json").read_text(encoding="utf-8"))
    if fixture.get("kind") != "issue24.synthetic-fixture.v1":
        raise ValueError(f"not an issue #24 synthetic fixture: {workspace}")
    manifest_path = disposable_path(fixture["music_manifest"], must_exist=True)
    if not manifest_path.is_relative_to(workspace):
        raise ValueError("fixture manifest must belong to the same workspace")
    expected_rows = json.loads(manifest_path.read_text(encoding="utf-8"))
    expected = {row["path"]: row for row in expected_rows}
    if len(expected) != len(expected_rows):
        raise ValueError("fixture manifest contains duplicate paths")
    music = disposable_path(workspace / "music", must_exist=True)
    if music.parent != workspace or not music.is_dir():
        raise ValueError("fixture Music directory must belong to the same workspace")
    if any(path.is_symlink() for path in music.rglob("*")):
        raise ValueError("fixture Music directory cannot contain symlinks")
    actual_paths = {
        str(path.relative_to(music)): path
        for path in music.rglob("*") if path.is_file()
    }
    changed = []
    for relative in sorted(set(expected) | set(actual_paths)):
        old = expected.get(relative)
        path = actual_paths.get(relative)
        if old is None or path is None:
            changed.append({"path": relative, "issue": "missing" if path is None else "extra"})
            continue
        stat = path.stat()
        actual = {
            "size": stat.st_size,
            "mtime_ns": stat.st_mtime_ns,
            "content_sha256": sha256_file(path),
        }
        differences = {
            field: {"before": old.get(field), "after": value}
            for field, value in actual.items() if old.get(field) != value
        }
        if differences:
            changed.append({"path": relative, "issue": "changed", "fields": differences})
    writable = [
        str(path.relative_to(workspace))
        for path in [music, *music.rglob("*")]
        if path.stat().st_mode & 0o222
    ]
    manifest_sha256 = sha256_file(manifest_path)
    manifest_unchanged = manifest_sha256 == fixture["music_manifest_sha256"]
    document = {
        "kind": "issue24.music-verification.v1",
        "captured_at": utc_now(),
        "workspace": str(workspace),
        "manifest": str(manifest_path),
        "manifest_sha256": manifest_sha256,
        "manifest_expected_sha256": fixture["music_manifest_sha256"],
        "manifest_unchanged": manifest_unchanged,
        "expected_files": len(expected),
        "actual_files": len(actual_paths),
        "changed": changed,
        "writable_paths": writable,
        "status": "PASS" if not changed and not writable and manifest_unchanged else "FAIL",
        "scope": "relative paths, sizes, mtimes, SHA-256 content, and host write bits; container :ro mount evidence is separate",
    }
    write_json(output, document)
    print(output)
    return 0 if document["status"] == "PASS" else 2


def media_file_counts(body: bytes, state: str) -> list[int]:
    if state not in {"indexed", "discovered"}:
        raise ValueError(f"unsupported Media File count state: {state}")
    pattern = rb"(\d[\d,]*) Media Files " + re.escape(state.encode("ascii")) + rb"\b"
    return [int(match.replace(b",", b"")) for match in re.findall(pattern, body)]


def command_wait_ready_impl(args: argparse.Namespace) -> int:
    loopback_base_url(args.base_url)
    output = new_output_dir(args.output_dir)
    marker = output / ".issue24-active"
    marker.write_text("active\n", encoding="utf-8")
    started = time.monotonic()
    deadline = started + args.timeout
    transitions: list[dict[str, Any]] = []
    scan_observations: list[dict[str, Any]] = []
    poll_observations: list[dict[str, Any]] = []
    # Share partial history with the outer failure writer even when an
    # exceptional exit bypasses the normal detailed document construction.
    args._transitions = transitions
    args._scan_observations = scan_observations
    args._poll_observations = poll_observations
    last_error = "no response"
    last_scan_state = None
    health = scan = status = None
    request_errors = (OSError, ValueError, json.JSONDecodeError, http.client.HTTPException)
    while time.monotonic() < deadline:
        poll = {
            "at_ms": round((time.monotonic() - started) * 1000, 3),
            "health_http_status": None,
            "health_error": None,
            "scan_http_status": None,
            "scan_state": None,
            "scan_error": None,
            "up_next_http_status": None,
            "up_next_error": None,
        }
        poll_observations.append(poll)
        scan_done = False
        current_status = None
        try:
            health_status, _, health_body = local_get(args.base_url, "/healthz", timeout=2)
            poll["health_http_status"] = health_status
            poll["health_body_sha256"] = hashlib.sha256(health_body).hexdigest()
            if health_status == 200:
                if health is None:
                    transitions.append({"at_ms": poll["at_ms"], "event": "health_ready"})
                health = health_body
        except request_errors as error:
            poll["health_error"] = str(error)
            last_error = str(error)
        if poll["health_error"] is None:
            try:
                scan_status, _, scan_body = local_get(args.base_url, "/library/fragment", timeout=5)
                poll["scan_http_status"] = scan_status
                poll["scan_body_sha256"] = hashlib.sha256(scan_body).hexdigest()
                poll["scan_body_bytes"] = len(scan_body)
                scan = scan_body
                match = re.search(rb'data-scan-state="([^"]+)"', scan_body)
                scan_state = match.group(1).decode("utf-8", errors="replace") if match else "unknown"
                poll["scan_state"] = scan_state
                if scan_state != last_scan_state:
                    safe_state = re.sub(r"[^a-zA-Z0-9_-]", "_", scan_state)
                    filename = f"scan-{len(scan_observations):02d}-{safe_state}.html"
                    (output / filename).write_bytes(scan_body)
                    scan_observations.append({
                        "at_ms": poll["at_ms"],
                        "scan_state": scan_state,
                        "scan_http_status": scan_status,
                        "health_http_status": health_status,
                        "body": filename,
                        "body_sha256": hashlib.sha256(scan_body).hexdigest(),
                        "body_bytes": len(scan_body),
                    })
                    last_scan_state = scan_state
                scan_done = scan_status == 200 and scan_state == "completed"
            except request_errors as error:
                poll["scan_error"] = str(error)
                last_error = str(error)
        if poll["scan_error"] is None and poll["scan_http_status"] is not None:
            try:
                status_code, _, status_body = local_get(args.base_url, "/api/up-next/status", timeout=5)
                poll["up_next_http_status"] = status_code
                current_status = json.loads(status_body)
                status = current_status
                if status_code == 200 and current_status.get("state") == "failed":
                    poll["up_next_error"] = f"prepared Up Next failed: {current_status}"
                    raise RuntimeError(poll["up_next_error"])
            except request_errors as error:
                poll["up_next_error"] = str(error)
                last_error = str(error)
        if (
            poll["health_http_status"] == 200
            and scan_done
            and poll["up_next_http_status"] == 200
            and current_status is not None
            and current_status.get("state") == "completed"
        ):
            break
        time.sleep(args.poll_interval)
    else:
        write_json(output / "wait-ready.json", {
            "kind": "issue24.wait-ready.v1",
            "captured_at": utc_now(),
            "base_url": args.base_url,
            "status": "FAIL",
            "error": last_error,
            "transitions": transitions,
            "scan_observations": scan_observations,
            "poll_observations": poll_observations,
        })
        raise TimeoutError(f"disposable Instance did not become ready; last error: {last_error}")

    if health is None or scan is None or status is None:
        raise RuntimeError("readiness ended without complete captures")
    transitions.append({"at_ms": round((time.monotonic() - started) * 1000, 3), "event": "scan_and_preparation_completed"})
    library_status, _, library_body = local_get(args.base_url, "/library", timeout=30)
    artifact_files = {
        "healthz": "healthz.txt",
        "library_fragment": "library-fragment.html",
        "library": "library.html",
        "up_next_status": "up-next-status.json",
        **{f"scan_observation_{index}": row["body"] for index, row in enumerate(scan_observations)},
    }
    (output / artifact_files["healthz"]).write_bytes(health)
    (output / artifact_files["library_fragment"]).write_bytes(scan)
    (output / artifact_files["library"]).write_bytes(library_body)
    write_json(output / artifact_files["up_next_status"], status)
    document = {
        "kind": "issue24.wait-ready.v1",
        "captured_at": utc_now(),
        "base_url": args.base_url,
        "status": "PASS",
        "duration_ms": round((time.monotonic() - started) * 1000, 3),
        "transitions": transitions,
        "scan_observations": scan_observations,
        "poll_observations": poll_observations,
        "require_scanning_health": getattr(args, "require_scanning_health", False),
        "expected_tracks": args.expected_tracks,
        "expected_media_files": args.expected_media_files,
        "library_http_status": library_status,
        "up_next_status": status,
        "artifacts": artifact_files,
        "artifact_sha256": {
            name: sha256_file(output / filename) for name, filename in artifact_files.items()
        },
    }
    try:
        if library_status != 200:
            raise RuntimeError(f"Library page returned HTTP {library_status}")
        scanning = [row for row in scan_observations if row["scan_state"] == "scanning"]
        if getattr(args, "require_scanning_health", False) and not scanning:
            raise ValueError("no scanning state was observed; scanning-time HTTP availability is unproven")
        if scanning:
            interval_start = scanning[0]["at_ms"]
            completed = next(
                (row for row in reversed(scan_observations)
                 if row["scan_state"] == "completed" and row["at_ms"] >= interval_start),
                None,
            )
            interval_end = completed["at_ms"] if completed else float("inf")
            interval = [
                row for row in poll_observations
                if interval_start <= row["at_ms"] <= interval_end
            ]
            unhealthy = [
                row for row in interval
                if row["health_http_status"] != 200
                or row["scan_http_status"] != 200
                or row["health_error"]
                or row["scan_error"]
                or row["up_next_http_status"] != 200
                or row["up_next_error"]
                or row["scan_state"] not in {"scanning", "completed"}
            ]
            if not interval or unhealthy:
                raise ValueError(f"HTTP was not healthy throughout scanning: {unhealthy or interval}")
        if args.expected_tracks is not None:
            for field in ("total_tracks", "scored_tracks", "completed_tracks"):
                if status.get(field) != args.expected_tracks:
                    raise ValueError(f"expected {field}={args.expected_tracks}, got {status.get(field)}")
        if args.expected_media_files is not None:
            for state in ("indexed", "discovered"):
                if args.expected_media_files not in media_file_counts(library_body, state):
                    raise ValueError(
                        f"Library page does not contain expected {state} Media File count: "
                        f"{args.expected_media_files}"
                    )
    except (ValueError, RuntimeError) as error:
        document["status"] = "FAIL"
        document["error"] = str(error)
        write_json(output / "wait-ready.json", document)
        raise
    write_json(output / "wait-ready.json", document)
    print(output)
    return 0


def command_wait_ready(args: argparse.Namespace) -> int:
    try:
        result = command_wait_ready_impl(args)
    except Exception as error:
        try:
            output = disposable_path(args.output_dir, must_exist=True)
        except (ValueError, OSError):
            pass
        else:
            marker = output / ".issue24-active"
            result_path = output / "wait-ready.json"
            if marker.exists():
                if not result_path.exists():
                    write_json(result_path, {
                        "kind": "issue24.wait-ready.v1",
                        "captured_at": utc_now(),
                        "base_url": args.base_url,
                        "status": "FAIL",
                        "error": str(error),
                        "error_type": type(error).__name__,
                        "transitions": getattr(args, "_transitions", []),
                        "scan_observations": getattr(args, "_scan_observations", []),
                        "poll_observations": getattr(args, "_poll_observations", []),
                    })
                marker.unlink(missing_ok=True)
        raise
    output = disposable_path(args.output_dir, must_exist=True)
    (output / ".issue24-active").unlink(missing_ok=True)
    return result


def command_rescan(args: argparse.Namespace) -> int:
    loopback_base_url(args.base_url)
    output = new_output_dir(args.output_dir)
    started = time.monotonic()
    status, headers, body = local_request(args.base_url, "/rescan", method="POST", timeout=10)
    (output / "rescan-response.body").write_bytes(body)
    document = {
        "kind": "issue24.rescan.v1",
        "captured_at": utc_now(),
        "base_url": args.base_url,
        "http_status": status,
        "location": headers.get("location"),
        "duration_ms": round((time.monotonic() - started) * 1000, 3),
        "response_sha256": hashlib.sha256(body).hexdigest(),
        "status": "PASS" if status == 303 else "FAIL",
    }
    write_json(output / "rescan.json", document)
    if status != 303:
        print(output)
        return 2
    ready_args = argparse.Namespace(
        base_url=args.base_url,
        output_dir=str(output / "ready"),
        timeout=args.timeout,
        poll_interval=args.poll_interval,
        expected_tracks=args.expected_tracks,
        expected_media_files=args.expected_media_files,
        require_scanning_health=getattr(args, "require_scanning_health", False),
    )
    try:
        result = command_wait_ready(ready_args)
    except Exception as error:
        document["status"] = "FAIL"
        document["error"] = str(error)
        write_json(output / "rescan.json", document)
        raise
    if result != 0:
        document["status"] = "FAIL"
        write_json(output / "rescan.json", document)
    print(output)
    return result


def command_capture(args: argparse.Namespace) -> int:
    loopback_base_url(args.base_url)
    output = new_output_dir(args.output_dir)
    captures = []
    current_path = None
    try:
        for index, path in enumerate(args.path):
            current_path = path
            started = time.monotonic()
            status, headers, body = local_get(args.base_url, path, timeout=args.timeout)
            filename = f"{index:02d}.body"
            (output / filename).write_bytes(body)
            captures.append({
                "path": path,
                "http_status": status,
                "duration_ms": round((time.monotonic() - started) * 1000, 3),
                "content_type": headers.get("content-type"),
                "body": filename,
                "body_sha256": hashlib.sha256(body).hexdigest(),
                "body_bytes": len(body),
            })
    except Exception as error:
        write_json(output / "capture.json", {
            "kind": "issue24.http-capture.v1",
            "captured_at": utc_now(),
            "base_url": args.base_url,
            "captures": captures,
            "status": "FAIL",
            "failed_path": current_path,
            "error": str(error),
            "error_type": type(error).__name__,
        })
        print(output)
        raise
    document = {
        "kind": "issue24.http-capture.v1",
        "captured_at": utc_now(),
        "base_url": args.base_url,
        "captures": captures,
        "status": "PASS" if all(row["http_status"] == 200 for row in captures) else "FAIL",
    }
    write_json(output / "capture.json", document)
    print(output)
    return 0 if document["status"] == "PASS" else 2


def load_capture(value: str) -> tuple[Path, dict[str, Any]]:
    directory = disposable_path(value, must_exist=True)
    document = json.loads((directory / "capture.json").read_text(encoding="utf-8"))
    if document.get("kind") != "issue24.http-capture.v1":
        raise ValueError(f"not an issue #24 HTTP capture: {directory}")
    return directory, document


def command_compare_captures(args: argparse.Namespace) -> int:
    before_dir, before = load_capture(args.before)
    after_dir, after = load_capture(args.after)
    output = new_output_file(args.output)
    required = list(dict.fromkeys(args.require_unchanged or []))
    allowed = list(dict.fromkeys(args.allow_changed or []))
    if set(required) & set(allowed):
        raise ValueError("a path cannot be both required unchanged and allowed to change")

    source_failures: list[str] = []

    def rows_by_path(directory: Path, document: dict[str, Any]) -> dict[str, dict[str, Any]]:
        rows = {}
        if document.get("status") != "PASS":
            source_failures.append(f"{directory}: source capture status is {document.get('status')}")
        for row in document["captures"]:
            path = row["path"]
            if row.get("http_status") != 200:
                source_failures.append(f"{directory}: {path} returned HTTP {row.get('http_status')}")
            if path in rows:
                raise ValueError(f"duplicate captured path in {directory}: {path}")
            body_path = (directory / row["body"]).resolve()
            if not body_path.is_relative_to(directory) or sha256_file(body_path) != row["body_sha256"]:
                raise ValueError(f"captured body hash mismatch in {directory}: {path}")
            rows[path] = row
        return rows

    before_rows = rows_by_path(before_dir, before)
    after_rows = rows_by_path(after_dir, after)
    paths = sorted(set(before_rows) | set(after_rows))
    changed = []
    for path in paths:
        old = before_rows.get(path)
        new = after_rows.get(path)
        old_content = None if old is None else {
            key: old.get(key) for key in ("http_status", "content_type", "body_sha256", "body_bytes")
        }
        new_content = None if new is None else {
            key: new.get(key) for key in ("http_status", "content_type", "body_sha256", "body_bytes")
        }
        if old_content != new_content:
            changed.append({"path": path, "before": old_content, "after": new_content})
    changed_paths = {row["path"] for row in changed}
    unexpected = sorted(changed_paths - set(allowed))
    policy_explicit = bool(required or allowed)
    failures = source_failures
    for path in required:
        if path not in before_rows or path not in after_rows:
            failures.append(f"{path}: missing from one capture")
        elif path in changed_paths:
            failures.append(f"{path}: required response changed")
    if policy_explicit:
        failures.extend(f"{path}: unexpected response change (not allowlisted)" for path in unexpected)
    document = {
        "kind": "issue24.http-comparison.v1",
        "created_at": utc_now(),
        "before": str(before_dir),
        "after": str(after_dir),
        "changed": changed,
        "unexpected_changes": unexpected,
        "required_unchanged": required,
        "allowed_changed": allowed,
        "policy_explicit": policy_explicit,
        "failures": failures,
        "status": "FAIL" if failures else "PASS" if policy_explicit else "COMPARED",
        "scope": "status/content type/body bytes and hashes; timing durations deliberately excluded; COMPARED is not acceptance",
    }
    write_json(output, document)
    print(output)
    if failures:
        print("HTTP comparison failed: " + "; ".join(failures), file=sys.stderr)
        return 2
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    init = subparsers.add_parser("init", help="create a PENDING evidence template")
    init.add_argument("--output-dir", required=True)
    init.set_defaults(function=command_init)

    render = subparsers.add_parser("render", help="render Markdown from actual evidence.json fields without changing them")
    render.add_argument("--evidence", required=True)
    render.add_argument("--output", required=True)
    render.set_defaults(function=command_render)

    copy = subparsers.add_parser("consistent-copy", help="make a disposable SQLite-online-backup evidence copy (not deployment backup)")
    copy.add_argument("--database", required=True)
    copy.add_argument("--output", required=True)
    copy.add_argument("--evidence", required=True)
    copy.set_defaults(function=command_consistent_copy)

    snapshot = subparsers.add_parser("snapshot", help="hash an offline/consistent disposable SQLite copy read-only")
    snapshot.add_argument("--database", required=True)
    snapshot.add_argument("--output", required=True)
    snapshot.add_argument("--table", action="append", help="limit logical hashing to this table; repeatable")
    snapshot.add_argument(
        "--columns", action="append", metavar="TABLE=COL,COL",
        help="hash only these protected columns for TABLE; repeatable",
    )
    snapshot.set_defaults(function=command_snapshot)

    compare = subparsers.add_parser("compare", help="compare two logical database snapshots")
    compare.add_argument("--before", required=True)
    compare.add_argument("--after", required=True)
    compare.add_argument("--output", required=True)
    compare.add_argument("--require-unchanged", action="append", metavar="TABLE")
    compare.add_argument("--allow-changed", action="append", metavar="TABLE")
    compare.add_argument("--require-schema-unchanged", action="store_true")
    compare.add_argument("--allow-schema-change", action="store_true")
    compare.set_defaults(function=command_compare)

    compare_http = subparsers.add_parser("compare-captures", help="compare exact HTTP response bodies with an explicit change policy")
    compare_http.add_argument("--before", required=True)
    compare_http.add_argument("--after", required=True)
    compare_http.add_argument("--output", required=True)
    compare_http.add_argument("--require-unchanged", action="append", metavar="PATH")
    compare_http.add_argument("--allow-changed", action="append", metavar="PATH")
    compare_http.set_defaults(function=command_compare_captures)

    fixture = subparsers.add_parser("fixture", help="create unique synthetic tagged Media Files under /tmp/opencode")
    fixture.add_argument("--workspace", required=True)
    fixture.add_argument("--tracks", required=True, type=int)
    fixture.add_argument("--media-files", required=True, type=int)
    fixture.add_argument("--relations", type=int, default=100)
    fixture.add_argument("--workers", type=int, default=min(8, os.cpu_count() or 1))
    fixture.add_argument("--ffmpeg")
    fixture.set_defaults(function=command_fixture)

    verify_music = subparsers.add_parser("verify-music", help="verify synthetic Music paths, metadata, content hashes, and write bits")
    verify_music.add_argument("--workspace", required=True)
    verify_music.add_argument("--output", required=True)
    verify_music.set_defaults(function=command_verify_music)

    wait = subparsers.add_parser("wait-ready", help="capture health, scan, and prepared-list readiness on a disposable port")
    wait.add_argument("--base-url", required=True)
    wait.add_argument("--output-dir", required=True)
    wait.add_argument("--timeout", type=float, default=600)
    wait.add_argument("--poll-interval", type=float, default=0.25)
    wait.add_argument("--expected-tracks", type=int)
    wait.add_argument("--expected-media-files", type=int)
    wait.add_argument("--require-scanning-health", action="store_true")
    wait.set_defaults(function=command_wait_ready)

    rescan = subparsers.add_parser("rescan", help="POST a disposable rescan and capture scan/preparation readiness")
    rescan.add_argument("--base-url", required=True)
    rescan.add_argument("--output-dir", required=True)
    rescan.add_argument("--timeout", type=float, default=600)
    rescan.add_argument("--poll-interval", type=float, default=0.25)
    rescan.add_argument("--expected-tracks", type=int)
    rescan.add_argument("--expected-media-files", type=int)
    rescan.add_argument("--require-scanning-health", action="store_true")
    rescan.set_defaults(function=command_rescan)

    capture = subparsers.add_parser("capture", help="capture local review-page responses without redirects or proxies")
    capture.add_argument("--base-url", required=True)
    capture.add_argument("--output-dir", required=True)
    capture.add_argument("--path", action="append", required=True)
    capture.add_argument("--timeout", type=float, default=30)
    capture.set_defaults(function=command_capture)
    return parser


def main(argv: Iterable[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        return args.function(args)
    except (ValueError, OSError, RuntimeError, TimeoutError, subprocess.CalledProcessError) as error:
        print(f"issue24 acceptance helper: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
