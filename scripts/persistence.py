#!/usr/bin/env python3
"""Safe, self-contained SQLite persistence backups and verification.

The backup command uses SQLite's online backup API, so a consistent backup can
be taken while the app is running. Verification always opens backed-up files
with SQLite's immutable=1 flag and checks both file hashes and logical rows.
Restore overwrites an existing database through SQLite; it never removes or
recreates the database file. Restore is inert without --execute and requires a
marked, explicitly stopped target plus matching immutable binary references.
"""

from __future__ import annotations

import argparse
from collections import Counter
import datetime as dt
import hashlib
import json
import os
from pathlib import Path
import secrets
import sqlite3
import sys
import tempfile
from typing import Any, Iterable

FORMAT = "my-buddy-matt-persistence-v1"
BACKUP_FILES = {"app.db", "manifest.json", "SHA256SUMS"}
MARKER = ".my-buddy-matt-persistence-target.json"
MIGRATION_LEDGER = "_sqlx_migrations"
LEGACY_DROP_TABLES = {"play_events"}
SCAN_TABLES = {"scan_status"}
PREPARED_ATTEMPT_TABLES = {"up_next_runs", "up_next_state"}
PREPARED_WORK_TABLES = {
    "up_next_base_order",
    "up_next_base_scores",
    "up_next_candidates",
    "up_next_genre_profile",
    "up_next_lists",
}
LIBRARY_ADDITION_TABLES = {
    "albums",
    "artists",
    "media_file_genres",
    "media_file_identifier_observations",
    "media_files",
    "track_artists",
    "track_genres",
    "tracks",
}
RUN_STABLE_COLUMNS = {
    "id",
    "user_id",
    "scanner_generation",
    "ranker_version",
    "input_fingerprint",
    "input_revision",
    "ranking_date",
    "weights_fingerprint",
    "candidate_limit",
    "total_tracks",
    "created_at",
}
RUN_ATTEMPT_COLUMNS = {
    "batch_size",
    "status",
    "completed_tracks",
    "reused_tracks",
    "last_track_id",
    "failure_message",
    "updated_at",
    "finished_at",
    "scored_tracks",
    "score_cursor",
    "order_ready",
    "worker_token",
    "ordered_tracks",
    "order_cursor_score",
    "order_cursor_track_id",
}
RUN_PROVENANCE_COLUMNS = (
    "scanner_generation",
    "ranker_version",
    "input_fingerprint",
    "input_revision",
    "ranking_date",
    "weights_fingerprint",
    "candidate_limit",
    "status",
    "total_tracks",
    "completed_tracks",
    "scored_tracks",
    "ordered_tracks",
    "order_ready",
)


class PersistenceError(RuntimeError):
    pass


def utc_now() -> str:
    return dt.datetime.now(dt.timezone.utc).isoformat().replace("+00:00", "Z")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def quote_identifier(value: str) -> str:
    return '"' + value.replace('"', '""') + '"'


def readonly_uri(path: Path, immutable: bool = False) -> str:
    uri = path.resolve().as_uri() + "?mode=ro"
    if immutable:
        uri += "&immutable=1"
    return uri


def connect_readonly(path: Path, immutable: bool = False) -> sqlite3.Connection:
    if not path.is_file() or path.is_symlink():
        raise PersistenceError(f"database is not a regular file: {path}")
    connection = sqlite3.connect(readonly_uri(path, immutable), uri=True)
    connection.execute("PRAGMA query_only=ON")
    connection.execute("PRAGMA foreign_keys=ON")
    return connection


def canonical_value(value: Any) -> list[Any]:
    if value is None:
        return ["null", None]
    if isinstance(value, bytes):
        return ["blob", value.hex()]
    if isinstance(value, int):
        return ["integer", str(value)]
    if isinstance(value, float):
        return ["float", value.hex()]
    if isinstance(value, str):
        return ["text", value]
    raise PersistenceError(f"unsupported SQLite value type: {type(value).__name__}")


def canonical_row(row: Iterable[Any]) -> bytes:
    value = [canonical_value(item) for item in row]
    return (json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n").encode()


def table_columns(connection: sqlite3.Connection, table: str, schema: str = "main") -> list[dict[str, Any]]:
    escaped = table.replace("'", "''")
    return [
        {
            "name": row[1],
            "type": row[2],
            "notnull": bool(row[3]),
            "default": row[4],
            "pk": row[5],
        }
        for row in connection.execute(f"PRAGMA {schema}.table_info('{escaped}')")
    ]


def table_names(connection: sqlite3.Connection, schema: str = "main") -> list[str]:
    return [
        row[0]
        for row in connection.execute(
            f"SELECT name FROM {schema}.sqlite_master "
            "WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
        )
    ]


def digest_table(connection: sqlite3.Connection, table: str, schema: str = "main") -> dict[str, Any]:
    columns = table_columns(connection, table, schema)
    if not columns:
        raise PersistenceError(f"table has no columns or does not exist: {schema}.{table}")
    names = [column["name"] for column in columns]
    primary_key = [
        column["name"] for column in sorted(columns, key=lambda item: item["pk"]) if column["pk"]
    ]
    selected = ", ".join(quote_identifier(name) for name in names)
    relation = f"{schema}.{quote_identifier(table)}"
    order = primary_key or ["rowid"]
    order_sql = ", ".join(quote_identifier(name) for name in order)
    digest = hashlib.sha256()
    count = 0
    cursor = connection.execute(f"SELECT {selected} FROM {relation} ORDER BY {order_sql}")
    for row in cursor:
        digest.update(canonical_row(row))
        count += 1
    return {
        "columns": names,
        "primary_key": primary_key,
        "count": count,
        "rows_sha256": digest.hexdigest(),
    }


def schema_digest(connection: sqlite3.Connection) -> str:
    digest = hashlib.sha256()
    rows = connection.execute(
        "SELECT type, name, tbl_name, sql FROM sqlite_master "
        "WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name, tbl_name"
    )
    for row in rows:
        digest.update(canonical_row(row))
    return digest.hexdigest()


def migration_rows(connection: sqlite3.Connection) -> list[dict[str, Any]]:
    if "_sqlx_migrations" not in table_names(connection):
        return []
    columns = {column["name"] for column in table_columns(connection, "_sqlx_migrations")}
    selected = ["version", "checksum", "success"]
    if not set(selected).issubset(columns):
        raise PersistenceError("_sqlx_migrations does not have the expected SQLx columns")
    result = []
    for version, checksum, success in connection.execute(
        "SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version"
    ):
        result.append(
            {
                "version": version,
                "checksum": checksum.hex() if isinstance(checksum, bytes) else str(checksum),
                "success": bool(success),
            }
        )
    return result


def integrity_rows(connection: sqlite3.Connection) -> list[str]:
    return [row[0] for row in connection.execute("PRAGMA integrity_check")]


def foreign_key_rows(connection: sqlite3.Connection) -> list[list[Any]]:
    return [[canonical_value(value) for value in row] for row in connection.execute("PRAGMA foreign_key_check")]


def snapshot_database(path: Path, binary_ref: str | None, immutable: bool = False) -> dict[str, Any]:
    connection = connect_readonly(path, immutable)
    try:
        integrity = integrity_rows(connection)
        foreign_keys = foreign_key_rows(connection)
        tables = {table: digest_table(connection, table) for table in table_names(connection)}
        return {
            "format": FORMAT,
            "created_at": utc_now(),
            "binary_ref": binary_ref,
            "database": {
                "sha256": sha256_file(path) if immutable else None,
                "size": path.stat().st_size,
            },
            "integrity_check": integrity,
            "foreign_key_violations": foreign_keys,
            "migrations": migration_rows(connection),
            "schema_sha256": schema_digest(connection),
            "tables": tables,
            "verification": {
                "sqlite": sqlite3.sqlite_version,
                "immutable": immutable,
                "row_hash": "typed-canonical-json-sha256-v1",
            },
        }
    finally:
        connection.close()


def assert_healthy_manifest(manifest: dict[str, Any]) -> None:
    if not isinstance(manifest, dict):
        raise PersistenceError("persistence manifest must be a JSON object")
    if manifest.get("format") != FORMAT:
        raise PersistenceError("unsupported persistence manifest format")
    if manifest.get("integrity_check") != ["ok"]:
        raise PersistenceError(f"SQLite integrity_check failed: {manifest.get('integrity_check')}")
    if manifest.get("foreign_key_violations"):
        raise PersistenceError("SQLite foreign_key_check reported violations")
    failed = [row for row in manifest.get("migrations", []) if not row.get("success")]
    if failed:
        raise PersistenceError(f"backup contains failed migrations: {failed}")


def write_json(path: Path, value: Any) -> None:
    temporary = path.with_name(path.name + f".tmp-{secrets.token_hex(4)}")
    with temporary.open("x", encoding="utf-8") as output:
        json.dump(value, output, indent=2, sort_keys=True)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())
    os.replace(temporary, path)


def write_checksums(directory: Path) -> None:
    lines = [f"{sha256_file(directory / name)}  {name}\n" for name in ("app.db", "manifest.json")]
    temporary = directory / f"SHA256SUMS.tmp-{secrets.token_hex(4)}"
    with temporary.open("x", encoding="utf-8") as output:
        output.writelines(lines)
        output.flush()
        os.fsync(output.fileno())
    os.replace(temporary, directory / "SHA256SUMS")


def backup_database(source: Path, output: Path, binary_ref: str, label: str | None = None) -> dict[str, Any]:
    if not binary_ref or not binary_ref.strip():
        raise PersistenceError("an immutable --binary-ref is required")
    if output.exists():
        raise PersistenceError(f"backup output already exists; refusing to overwrite: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    temporary = Path(tempfile.mkdtemp(prefix=f".{output.name}.tmp-", dir=output.parent))
    committed = False
    try:
        destination_path = temporary / "app.db"
        source_connection = connect_readonly(source)
        try:
            destination = sqlite3.connect(destination_path)
            try:
                source_connection.backup(destination)
                destination.execute("PRAGMA journal_mode=DELETE")
            finally:
                destination.close()
        finally:
            source_connection.close()
        manifest = snapshot_database(destination_path, binary_ref, immutable=True)
        assert_healthy_manifest(manifest)
        if label:
            manifest["label"] = label
        manifest["backup"] = {"self_contained": True, "source": str(source.resolve())}
        write_json(temporary / "manifest.json", manifest)
        write_checksums(temporary)
        verify_backup(temporary)
        for name in BACKUP_FILES:
            (temporary / name).chmod(0o444)
        os.replace(temporary, output)
        committed = True
        return manifest
    finally:
        if not committed and temporary.exists():
            for path in temporary.iterdir():
                path.chmod(0o644)
            for path in temporary.iterdir():
                path.unlink()
            temporary.rmdir()


def read_checksums(directory: Path) -> dict[str, str]:
    result: dict[str, str] = {}
    for line in (directory / "SHA256SUMS").read_text(encoding="utf-8").splitlines():
        parts = line.split("  ", 1)
        if len(parts) != 2 or len(parts[0]) != 64 or parts[1] in result:
            raise PersistenceError("malformed SHA256SUMS")
        digest, name = parts
        if name not in {"app.db", "manifest.json"} or Path(name).name != name:
            raise PersistenceError(f"unexpected checksum entry: {name}")
        try:
            int(digest, 16)
        except ValueError as error:
            raise PersistenceError("malformed SHA-256 digest") from error
        result[name] = digest.lower()
    if set(result) != {"app.db", "manifest.json"}:
        raise PersistenceError("SHA256SUMS must cover exactly app.db and manifest.json")
    return result


def verify_backup(directory: Path) -> dict[str, Any]:
    if not directory.is_dir() or directory.is_symlink():
        raise PersistenceError(f"backup is not a regular directory: {directory}")
    entries = {path.name for path in directory.iterdir()}
    if entries != BACKUP_FILES:
        raise PersistenceError(f"backup must contain exactly {sorted(BACKUP_FILES)}; found {sorted(entries)}")
    for name in BACKUP_FILES:
        path = directory / name
        if not path.is_file() or path.is_symlink():
            raise PersistenceError(f"backup entry is not a regular file: {name}")
    checksums = read_checksums(directory)
    for name, expected in checksums.items():
        actual = sha256_file(directory / name)
        if actual != expected:
            raise PersistenceError(f"checksum mismatch for {name}: expected {expected}, got {actual}")
    manifest = json.loads((directory / "manifest.json").read_text(encoding="utf-8"))
    assert_healthy_manifest(manifest)
    if manifest.get("database", {}).get("sha256") != checksums["app.db"]:
        raise PersistenceError("manifest and SHA256SUMS disagree about app.db")
    actual = snapshot_database(directory / "app.db", manifest.get("binary_ref"), immutable=True)
    for key in (
        "format",
        "binary_ref",
        "database",
        "integrity_check",
        "foreign_key_violations",
        "migrations",
        "schema_sha256",
        "tables",
    ):
        if actual.get(key) != manifest.get(key):
            raise PersistenceError(f"immutable logical verification disagrees for {key}")
    return manifest


def load_backup(path: Path) -> tuple[Path, dict[str, Any]]:
    if path.is_dir():
        return path / "app.db", verify_backup(path)
    if path.is_file() and path.name == "manifest.json":
        directory = path.parent
        return directory / "app.db", verify_backup(directory)
    raise PersistenceError("baseline must be a self-contained backup directory or its manifest.json")


def candidate_database(path: Path) -> tuple[Path, bool]:
    if path.is_dir():
        verify_backup(path)
        return path / "app.db", True
    if not path.is_file():
        raise PersistenceError(f"candidate database does not exist: {path}")
    return path, False


def attach_readonly(connection: sqlite3.Connection, path: Path, schema: str, immutable: bool) -> None:
    connection.execute(f"ATTACH DATABASE ? AS {schema}", (readonly_uri(path, immutable),))


def scalar(connection: sqlite3.Connection, sql: str) -> int:
    return int(connection.execute(sql).fetchone()[0])


def multiplicity_difference(
    connection: sqlite3.Connection, table: str, columns: list[str], reverse: bool = False
) -> int:
    """Return the exact multiset difference, including storage classes."""
    selected = []
    grouped = []
    joins = []
    for index, name in enumerate(columns):
        quoted = quote_identifier(name)
        type_alias = quote_identifier(f"__type_{index}")
        value_alias = quote_identifier(f"__value_{index}")
        selected.extend(
            [
                f"typeof({quoted}) AS {type_alias}",
                f"{quoted} AS {value_alias}",
            ]
        )
        grouped.extend([f"typeof({quoted})", quoted])
        joins.extend(
            [
                f"left_row.{type_alias} IS right_row.{type_alias}",
                f"left_row.{value_alias} IS right_row.{value_alias}",
            ]
        )
    select_sql = ", ".join(selected)
    group_sql = ", ".join(grouped)
    join_sql = " AND ".join(joins)
    quoted_table = quote_identifier(table)
    left_schema, right_schema = ("main", "baseline") if reverse else ("baseline", "main")
    sql = f"""
        WITH left_groups AS (
            SELECT {select_sql}, COUNT(*) AS n
            FROM {left_schema}.{quoted_table} GROUP BY {group_sql}
        ), right_groups AS (
            SELECT {select_sql}, COUNT(*) AS n
            FROM {right_schema}.{quoted_table} GROUP BY {group_sql}
        )
        SELECT COALESCE(SUM(
            CASE WHEN left_row.n > COALESCE(right_row.n, 0)
                THEN left_row.n - COALESCE(right_row.n, 0) ELSE 0 END
        ), 0)
        FROM left_groups left_row
        LEFT JOIN right_groups right_row ON {join_sql}
    """
    return scalar(connection, sql)


def indexed_rows(
    connection: sqlite3.Connection, schema: str, table: str, key: str
) -> tuple[list[str], dict[Any, dict[str, Any]]]:
    columns = [column["name"] for column in table_columns(connection, table, schema)]
    relation = f"{schema}.{quote_identifier(table)}"
    rows = {}
    for row in connection.execute(f"SELECT * FROM {relation}"):
        value = dict(zip(columns, row))
        if value[key] in rows:
            raise PersistenceError(f"duplicate {key} in {schema}.{table}: {value[key]!r}")
        rows[value[key]] = value
    return columns, rows


def canonical_difference(before: Any, after: Any) -> bool:
    return canonical_value(before) != canonical_value(after)


def delta_report(before: dict[str, Any], after: dict[str, Any], columns: Iterable[str]) -> dict:
    return {
        column: {
            "baseline": canonical_value(before[column]),
            "candidate": canonical_value(after[column]),
        }
        for column in sorted(columns)
        if column in before and column in after and canonical_difference(before[column], after[column])
    }


def compare_migration_ledger(
    connection: sqlite3.Connection, baseline_tables: set[str], candidate_tables: set[str]
) -> dict[str, Any]:
    report: dict[str, Any] = {"failures": [], "added_versions": []}
    if MIGRATION_LEDGER not in baseline_tables:
        return report
    if MIGRATION_LEDGER not in candidate_tables:
        report["failures"].append("missing table: _sqlx_migrations")
        return report
    baseline_columns, baseline = indexed_rows(connection, "baseline", MIGRATION_LEDGER, "version")
    candidate_columns, candidate = indexed_rows(connection, "main", MIGRATION_LEDGER, "version")
    removed = sorted(set(baseline_columns) - set(candidate_columns))
    report["removed_columns"] = removed
    report["added_columns"] = sorted(set(candidate_columns) - set(baseline_columns))
    if removed:
        report["failures"].append(f"_sqlx_migrations: removed columns {removed}")
    common = set(baseline_columns) & set(candidate_columns)
    for version, before in baseline.items():
        after = candidate.get(version)
        if after is None:
            report["failures"].append(f"_sqlx_migrations: version {version} was dropped")
            continue
        changed = delta_report(before, after, common)
        if changed:
            report["failures"].append(f"_sqlx_migrations: version {version} changed {changed}")
    for version, row in candidate.items():
        if version not in baseline:
            report["added_versions"].append(version)
        if "success" in row and canonical_value(row["success"]) != ["integer", "1"]:
            report["failures"].append(f"_sqlx_migrations: candidate version {version} failed")
    report["added_versions"].sort()
    return report


def compare_prepared_attempts(
    connection: sqlite3.Connection,
    baseline_tables: set[str],
    candidate_tables: set[str],
    allow_changes: bool,
    require_reuse: bool,
) -> dict[str, Any]:
    report: dict[str, Any] = {"runs": {}, "state": {}, "failures": [], "accepted_deltas": []}
    if not baseline_tables & PREPARED_ATTEMPT_TABLES:
        return report
    if not PREPARED_ATTEMPT_TABLES.issubset(candidate_tables):
        report["failures"].append("prepared attempt tables are missing from the candidate")
        return report

    baseline_run_columns, baseline_runs = indexed_rows(connection, "baseline", "up_next_runs", "id")
    candidate_run_columns, candidate_runs = indexed_rows(connection, "main", "up_next_runs", "id")
    baseline_state_columns, baseline_state = indexed_rows(connection, "baseline", "up_next_state", "id")
    candidate_state_columns, candidate_state = indexed_rows(connection, "main", "up_next_state", "id")
    for table, before_columns, after_columns in (
        ("up_next_runs", baseline_run_columns, candidate_run_columns),
        ("up_next_state", baseline_state_columns, candidate_state_columns),
    ):
        removed = sorted(set(before_columns) - set(after_columns))
        report[f"{table}_removed_columns"] = removed
        if removed:
            report["failures"].append(f"{table}: removed columns {removed}")

    baseline_current = baseline_state.get(1, {}).get("current_run_id")
    candidate_current = candidate_state.get(1, {}).get("current_run_id")
    common_run_columns = set(baseline_run_columns) & set(candidate_run_columns)
    for run_id, before in baseline_runs.items():
        after = candidate_runs.get(run_id)
        run_report: dict[str, Any] = {}
        report["runs"][str(run_id)] = run_report
        if after is None:
            report["failures"].append(f"up_next_runs: prior run {run_id} was dropped")
            continue
        stable = RUN_STABLE_COLUMNS & common_run_columns
        changed_stable = delta_report(before, after, stable)
        if changed_stable:
            run_report["changed_stable_fields"] = changed_stable
            report["failures"].append(f"up_next_runs: run {run_id} changed stable identity/provenance")
        if run_id == candidate_current and run_id == baseline_current and require_reuse:
            allowed = {"reused_tracks"}
        elif run_id == candidate_current and run_id == baseline_current and allow_changes:
            allowed = RUN_ATTEMPT_COLUMNS
        else:
            allowed = set()
        changed = delta_report(before, after, common_run_columns - stable)
        accepted = {key: value for key, value in changed.items() if key in allowed}
        rejected = {key: value for key, value in changed.items() if key not in allowed}
        if accepted:
            run_report["accepted_attempt_delta"] = accepted
            report["accepted_deltas"].append({"run_id": run_id, "fields": accepted})
        if rejected:
            run_report["rejected_delta"] = rejected
            report["failures"].append(f"up_next_runs: run {run_id} changed protected fields {sorted(rejected)}")
    for run_id in sorted(set(candidate_runs) - set(baseline_runs)):
        if allow_changes and not require_reuse:
            report["accepted_deltas"].append({"new_run_id": run_id})
        else:
            report["failures"].append(f"up_next_runs: unexpected new run {run_id}")

    if set(candidate_state) != {1} or set(baseline_state) != {1}:
        report["failures"].append("up_next_state must contain exactly the singleton row id=1")
    if 1 in candidate_state and 1 in baseline_state:
        before = baseline_state[1]
        after = candidate_state[1]
        common_state_columns = set(baseline_state_columns) & set(candidate_state_columns)
        if baseline_current == candidate_current and require_reuse:
            allowed_state = {"scan_token"}
        elif allow_changes:
            allowed_state = {"current_run_id", "scan_state", "input_revision", "failure_message", "scan_token"}
        else:
            allowed_state = set()
        changed = delta_report(before, after, common_state_columns)
        accepted = {key: value for key, value in changed.items() if key in allowed_state}
        rejected = {key: value for key, value in changed.items() if key not in allowed_state}
        report["state"] = {"accepted_attempt_delta": accepted, "rejected_delta": rejected}
        if accepted:
            report["accepted_deltas"].append({"state": accepted})
        if rejected:
            report["failures"].append(f"up_next_state: protected fields changed {sorted(rejected)}")

    if candidate_current is not None and candidate_current not in candidate_runs:
        report["failures"].append("up_next_state.current_run_id does not reference a candidate run")
    current = candidate_runs.get(candidate_current)
    state = candidate_state.get(1)
    if current and state:
        if "input_revision" in current and "input_revision" in state and canonical_difference(
            current["input_revision"], state["input_revision"]
        ):
            report["failures"].append("up_next_state.input_revision does not match its current run")
        if state.get("scan_state") not in {"idle", "scanning", "failed"}:
            report["failures"].append("up_next_state has an invalid scan_state")
    return report


def scan_semantics(connection: sqlite3.Connection, candidate_tables: set[str]) -> dict[str, Any]:
    report: dict[str, Any] = {"failures": []}
    if "scan_status" in candidate_tables:
        columns = {column["name"] for column in table_columns(connection, "scan_status", "main")}
        if {"id", "state"}.issubset(columns):
            rows = connection.execute("SELECT id, state FROM main.scan_status ORDER BY id").fetchall()
            report["status_rows"] = rows
            if len(rows) != 1 or rows[0][0] != 1 or rows[0][1] not in {"scanning", "completed", "failed"}:
                report["failures"].append("scan_status must contain one valid singleton row")
    return report


def library_paths(connection: sqlite3.Connection, schema: str, tables: set[str]) -> set[str]:
    if "media_files" in tables:
        relation = f"{schema}.media_files"
    elif "tracks" in tables:
        relation = f"{schema}.tracks"
    else:
        return set()
    return {row[0] for row in connection.execute(f"SELECT path FROM {relation}")}


def compare_scan_diagnostics(
    connection: sqlite3.Connection,
    baseline_tables: set[str],
    candidate_tables: set[str],
    allow_additions: bool,
) -> dict[str, Any]:
    report: dict[str, Any] = {
        "identity": "path+message multiset; numeric id is attempt-scoped",
        "resolved": [],
        "new_file_diagnostics": [],
        "failures": [],
    }
    if "scan_errors" not in baseline_tables:
        return report
    if "scan_errors" not in candidate_tables:
        report["failures"].append("missing table: scan_errors")
        return report
    baseline_columns = [column["name"] for column in table_columns(connection, "scan_errors", "baseline")]
    candidate_columns = [column["name"] for column in table_columns(connection, "scan_errors", "main")]
    removed = sorted(set(baseline_columns) - set(candidate_columns))
    report["removed_columns"] = removed
    report["added_columns"] = sorted(set(candidate_columns) - set(baseline_columns))
    if removed or not {"path", "message"}.issubset(candidate_columns):
        report["failures"].append("scan_errors lost required path/message columns")
        return report
    baseline_rows = Counter(
        connection.execute("SELECT path, message FROM baseline.scan_errors").fetchall()
    )
    candidate_rows = Counter(
        connection.execute("SELECT path, message FROM main.scan_errors").fetchall()
    )
    baseline_paths = library_paths(connection, "baseline", baseline_tables)
    candidate_paths = library_paths(connection, "main", candidate_tables)
    candidate_error_paths = {path for path, _ in candidate_rows}
    report["baseline_count"] = sum(baseline_rows.values())
    report["candidate_count"] = sum(candidate_rows.values())
    for (path, message), count in sorted((baseline_rows - candidate_rows).items()):
        if path in candidate_paths and path not in candidate_error_paths:
            report["resolved"].append({"path": path, "message": message, "count": count})
        else:
            report["failures"].append(
                f"scan_errors: {count} diagnostic(s) lost without a resolved Library path: {path!r}"
            )
    for (path, message), count in sorted((candidate_rows - baseline_rows).items()):
        if allow_additions and path in candidate_paths and path not in baseline_paths:
            report["new_file_diagnostics"].append(
                {"path": path, "message": message, "count": count}
            )
        else:
            report["failures"].append(
                f"scan_errors: {count} new/unreviewed diagnostic(s) for existing Library path: {path!r}"
            )
    return report


def compare_databases(
    baseline: Path,
    candidate: Path,
    allow_additions: bool,
    require_reuse: bool,
    allow_scan_changes: bool = False,
    allow_prepared_changes: bool = False,
) -> dict[str, Any]:
    baseline_path, baseline_manifest = load_backup(baseline)
    candidate_path, candidate_immutable = candidate_database(candidate)
    connection = connect_readonly(candidate_path, candidate_immutable)
    report: dict[str, Any] = {
        "baseline_binary_ref": baseline_manifest.get("binary_ref"),
        "baseline_migrations": [row["version"] for row in baseline_manifest.get("migrations", [])],
        "allow_additions": allow_additions,
        "allow_scan_changes": allow_scan_changes,
        "allow_prepared_changes": allow_prepared_changes,
        "require_prepared_reuse": require_reuse,
        "tables": {},
        "failures": [],
    }
    try:
        integrity = integrity_rows(connection)
        foreign_keys = foreign_key_rows(connection)
        report["candidate_integrity"] = integrity
        report["candidate_foreign_key_violations"] = foreign_keys
        if integrity != ["ok"]:
            report["failures"].append(f"candidate integrity_check failed: {integrity}")
        if foreign_keys:
            report["failures"].append("candidate foreign_key_check reported violations")
        attach_readonly(connection, baseline_path, "baseline", True)
        candidate_tables = set(table_names(connection, "main"))
        baseline_tables = set(table_names(connection, "baseline"))
        report["candidate_migrations"] = [row["version"] for row in migration_rows(connection)]
        migration_ledger = compare_migration_ledger(connection, baseline_tables, candidate_tables)
        report["migration_ledger"] = migration_ledger
        report["failures"].extend(migration_ledger["failures"])
        for table in sorted(baseline_tables):
            if table in {MIGRATION_LEDGER, *LEGACY_DROP_TABLES} or table in PREPARED_ATTEMPT_TABLES:
                continue
            if table not in candidate_tables:
                report["failures"].append(f"missing table: {table}")
                continue
            if table == "scan_errors" and allow_scan_changes:
                continue
            baseline_columns = [column["name"] for column in table_columns(connection, table, "baseline")]
            candidate_columns = {column["name"] for column in table_columns(connection, table, "main")}
            removed = sorted(set(baseline_columns) - candidate_columns)
            common = [name for name in baseline_columns if name in candidate_columns]
            if not common:
                report["failures"].append(f"no common columns for table: {table}")
                continue
            comparison_columns = common
            prepared_run_replacement = False
            if table == "up_next_lists" and allow_prepared_changes and not require_reuse:
                # A reviewed new run updates run_id/status/prepared_at in place.
                # Preserve every logical Track while allowing that attempt-scoped
                # replacement; exact reuse mode still compares every column.
                stable = [name for name in ("user_id", "track_id") if name in common]
                if len(stable) == 2:
                    comparison_columns = stable
                    prepared_run_replacement = True
            missing = multiplicity_difference(connection, table, comparison_columns)
            added = multiplicity_difference(connection, table, comparison_columns, reverse=True)
            relation_baseline = f"baseline.{quote_identifier(table)}"
            relation_candidate = f"main.{quote_identifier(table)}"
            baseline_count = scalar(connection, f"SELECT COUNT(*) FROM {relation_baseline}")
            candidate_count = scalar(connection, f"SELECT COUNT(*) FROM {relation_candidate}")
            accepted = []
            table_report = {
                "baseline_count": baseline_count,
                "candidate_count": candidate_count,
                "missing_or_changed_baseline_rows": missing,
                "added_rows_on_common_columns": added,
                "removed_columns": removed,
                "added_columns": sorted(candidate_columns - set(baseline_columns)),
                "compared_columns": comparison_columns,
                "prepared_run_replacement_allowed": prepared_run_replacement,
                "accepted_deltas": accepted,
            }
            report["tables"][table] = table_report
            if removed:
                report["failures"].append(f"{table}: removed columns {removed}")
            if candidate_count != baseline_count - missing + added:
                report["failures"].append(f"{table}: multiset comparison accounting mismatch")
            if missing:
                if table in SCAN_TABLES and allow_scan_changes:
                    accepted.append("reviewed scan-attempt replacement")
                else:
                    report["failures"].append(f"{table}: {missing} baseline rows missing or changed")
            if added:
                if table in SCAN_TABLES and allow_scan_changes:
                    accepted.append("reviewed scan-attempt replacement")
                elif table in PREPARED_WORK_TABLES and allow_prepared_changes and not require_reuse:
                    accepted.append("reviewed additive prepared checkpoint")
                elif table in LIBRARY_ADDITION_TABLES and allow_additions:
                    accepted.append("reviewed additive Library scan")
                else:
                    report["failures"].append(f"{table}: {added} unexpected added/changed rows")
        report["new_tables"] = sorted(candidate_tables - baseline_tables)
        report["legacy_tables_not_compared"] = sorted(baseline_tables & LEGACY_DROP_TABLES)
        report["scan_semantics"] = scan_semantics(connection, candidate_tables)
        report["failures"].extend(report["scan_semantics"]["failures"])
        if allow_scan_changes:
            scan_diagnostics = compare_scan_diagnostics(
                connection, baseline_tables, candidate_tables, allow_additions
            )
            report["scan_diagnostics"] = scan_diagnostics
            report["failures"].extend(scan_diagnostics["failures"])
        prepared_attempts = compare_prepared_attempts(
            connection,
            baseline_tables,
            candidate_tables,
            allow_prepared_changes,
            require_reuse,
        )
        report["prepared_attempts"] = prepared_attempts
        report["failures"].extend(prepared_attempts["failures"])
        report["prepared"] = compare_prepared(connection, require_reuse)
        if require_reuse and not report["prepared"].get("reused", False):
            report["failures"].append("valid prepared Up Next work was not reused")
        report["ok"] = not report["failures"]
        return report
    finally:
        connection.close()


def current_run(connection: sqlite3.Connection, schema: str) -> dict[str, Any] | None:
    tables = set(table_names(connection, schema))
    if not {"up_next_runs", "up_next_state"}.issubset(tables):
        return None
    columns = {column["name"] for column in table_columns(connection, "up_next_runs", schema)}
    selected = ["id", "reused_tracks"] + [name for name in RUN_PROVENANCE_COLUMNS if name in columns]
    selected_sql = ", ".join(f"r.{quote_identifier(name)}" for name in selected)
    row = connection.execute(
        f"SELECT {selected_sql} FROM {schema}.up_next_state s "
        f"JOIN {schema}.up_next_runs r ON r.id=s.current_run_id WHERE s.id=1"
    ).fetchone()
    if row is None:
        return None
    return dict(zip(selected, row))


def compare_prepared(connection: sqlite3.Connection, require_reuse: bool) -> dict[str, Any]:
    baseline = current_run(connection, "baseline")
    candidate = current_run(connection, "main")
    result: dict[str, Any] = {"baseline_run": baseline, "candidate_run": candidate}
    if baseline is None or candidate is None:
        result["reused"] = False
        result["reason"] = "both databases need a current prepared run"
        return result
    common = set(baseline) & set(candidate)
    changed = {
        key: {"baseline": baseline[key], "candidate": candidate[key]}
        for key in sorted(common)
        if key not in {"reused_tracks"} and baseline[key] != candidate[key]
    }
    same_identity = baseline.get("id") == candidate.get("id")
    provenance_same = not changed
    candidate_total = candidate.get("total_tracks")
    candidate_reused = candidate.get("reused_tracks")
    fully_reused = (
        candidate.get("status") == "completed"
        and isinstance(candidate_total, int)
        and candidate_reused == candidate_total
    )
    result.update(
        {
            "same_run_id": same_identity,
            "changed_provenance": changed,
            "candidate_fully_reused": fully_reused,
            "reused": same_identity and provenance_same and fully_reused,
        }
    )
    if require_reuse and not result["reused"]:
        result["reason"] = "run identity/provenance changed or candidate did not report full reuse"
    return result


def mark_target(target: Path, execute: bool, app_stopped: bool, purpose: str) -> dict[str, Any]:
    if not execute:
        raise PersistenceError("mark-target is inert without --execute")
    if not app_stopped:
        raise PersistenceError("mark-target requires the explicit --app-stopped assertion")
    if not target.is_dir() or target.is_symlink():
        raise PersistenceError(f"target is not a regular directory: {target}")
    marker = target / MARKER
    if marker.exists():
        raise PersistenceError(f"target is already marked: {marker}")
    value = {
        "format": FORMAT,
        "path": str(target.resolve()),
        "purpose": purpose,
        "app_stopped_asserted": True,
        "created_at": utc_now(),
    }
    write_json(marker, value)
    return value


def check_target(target: Path) -> dict[str, Any]:
    marker = target / MARKER
    if not target.is_dir() or target.is_symlink() or not marker.is_file() or marker.is_symlink():
        raise PersistenceError("restore target must be a marked regular directory")
    value = json.loads(marker.read_text(encoding="utf-8"))
    if value.get("format") != FORMAT or value.get("path") != str(target.resolve()):
        raise PersistenceError("restore target marker does not match this directory")
    if value.get("app_stopped_asserted") is not True:
        raise PersistenceError("restore target has no explicit stopped-app assertion")
    database = target / "app.db"
    if not database.is_file() or database.is_symlink():
        raise PersistenceError("restore requires an existing app.db; it will not create a database")
    return value


def logical_manifest_equal(expected: dict[str, Any], actual: dict[str, Any]) -> list[str]:
    failures = []
    for key in (
        "format",
        "binary_ref",
        "integrity_check",
        "foreign_key_violations",
        "migrations",
        "schema_sha256",
        "tables",
    ):
        if expected.get(key) != actual.get(key):
            failures.append(key)
    return failures


def checked_wal_checkpoint(connection: sqlite3.Connection) -> dict[str, int]:
    row = connection.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
    if row is None:
        raise PersistenceError("SQLite returned no WAL checkpoint result")
    result = {"busy": int(row[0]), "log_frames": int(row[1]), "checkpointed_frames": int(row[2])}
    if result["busy"]:
        raise PersistenceError(f"WAL checkpoint was busy: {result}")
    return result


def restore_backup(
    backup: Path,
    target: Path,
    execute: bool,
    binary_ref: str,
    current_binary_ref: str,
) -> dict[str, Any]:
    manifest = verify_backup(backup)
    baseline_path = backup / "app.db"
    if not execute:
        raise PersistenceError("restore is inert without --execute; no files were changed")
    if manifest.get("binary_ref") != binary_ref:
        raise PersistenceError("restored --binary-ref does not match the backup's compatibility floor")
    check_target(target)
    database = target / "app.db"
    recovery = target / f"recovery-{dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S')}-{secrets.token_hex(3)}"
    backup_database(database, recovery, current_binary_ref, "pre-restore recovery checkpoint")

    phase = "before_restore_checkpoint"
    restore_started = False
    logical_verified = False
    checkpoints = []
    source = None
    destination = None
    try:
        source = connect_readonly(baseline_path, immutable=True)
        destination = sqlite3.connect(database)
        destination.execute("PRAGMA busy_timeout=5000")
        checkpoints.append({"phase": "before_restore", **checked_wal_checkpoint(destination)})
        phase = "sqlite_backup"
        restore_started = True
        source.backup(destination)
        phase = "after_restore_checkpoint"
        checkpoints.append({"phase": "after_restore", **checked_wal_checkpoint(destination)})
        source.close()
        source = None
        destination.close()
        destination = None
        phase = "logical_verification"
        restored = snapshot_database(database, binary_ref, immutable=False)
        assert_healthy_manifest(restored)
        differences = logical_manifest_equal(manifest, restored)
        if differences:
            raise PersistenceError(f"restored database failed logical verification: {differences}")
        logical_verified = True
        phase = "success_report"
        report = {
            "format": FORMAT,
            "restored_at": utc_now(),
            "backup": str(backup.resolve()),
            "target": str(target.resolve()),
            "binary_ref": binary_ref,
            "recovery_backup": str(recovery.resolve()),
            "migrations": [row["version"] for row in manifest.get("migrations", [])],
            "method": "SQLite online backup into the existing app.db; no unlink or file replacement",
            "wal_checkpoints": checkpoints,
            "ok": True,
        }
        write_json(target / f"restore-report-{secrets.token_hex(4)}.json", report)
        return report
    except Exception as error:
        target_state = (
            "modified_verified"
            if logical_verified
            else "modified_unverified"
            if restore_started
            else "not_restored"
        )
        failure_path = target / f"restore-failure-{secrets.token_hex(4)}.json"
        failure = {
            "format": FORMAT,
            "failed_at": utc_now(),
            "backup": str(backup.resolve()),
            "target": str(target.resolve()),
            "phase": phase,
            "target_state": target_state,
            "recovery_backup": str(recovery.resolve()),
            "wal_checkpoints": checkpoints,
            "error": str(error),
            "ok": False,
        }
        report_error = None
        try:
            write_json(failure_path, failure)
        except Exception as write_error:
            report_error = str(write_error)
        message = (
            f"restore failed during {phase}; target {target_state}; "
            f"recovery checkpoint: {recovery.resolve()}; error: {error}"
        )
        if report_error:
            message += f"; failure report could not be written: {report_error}"
        else:
            message += f"; failure report: {failure_path}"
        raise PersistenceError(message) from error
    finally:
        if source is not None:
            source.close()
        if destination is not None:
            destination.close()


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    backup = subparsers.add_parser("backup", help="create a new self-contained checkpointed backup")
    backup.add_argument("--source", type=Path, required=True)
    backup.add_argument("--output", type=Path, required=True)
    backup.add_argument("--binary-ref", required=True, help="immutable image digest or binary SHA-256")
    backup.add_argument("--label")

    verify = subparsers.add_parser("verify", help="verify hashes and immutable logical contents")
    verify.add_argument("backup", type=Path)

    snapshot = subparsers.add_parser("snapshot", help="write a logical manifest for a database")
    snapshot.add_argument("--database", type=Path, required=True)
    snapshot.add_argument("--output", type=Path, required=True)
    snapshot.add_argument("--binary-ref")
    snapshot.add_argument("--immutable", action="store_true")

    compare = subparsers.add_parser("compare", help="compare all stable rows against a backup")
    compare.add_argument("--baseline", type=Path, required=True)
    compare.add_argument("--candidate", type=Path, required=True)
    compare.add_argument("--allow-additions", action="store_true", help="allow additions only in reviewed Library scan tables")
    compare.add_argument("--require-prepared-reuse", action="store_true")
    compare.add_argument("--allow-scan-changes", action="store_true", help="allow reviewed scan_status replacement and scan_errors resolution/new-file equivalence")
    compare.add_argument("--allow-prepared-changes", action="store_true", help="allow reviewed new runs and additive checkpoints")
    compare.add_argument("--output", type=Path)

    mark = subparsers.add_parser("mark-target", help="mark an explicitly stopped restore target")
    mark.add_argument("--target-dir", type=Path, required=True)
    mark.add_argument("--purpose", required=True)
    mark.add_argument("--app-stopped", action="store_true")
    mark.add_argument("--execute", action="store_true")

    restore = subparsers.add_parser("restore", help="restore over an existing marked app.db")
    restore.add_argument("--backup", type=Path, required=True)
    restore.add_argument("--target-dir", type=Path, required=True)
    restore.add_argument("--binary-ref", required=True, help="binary compatible with the backup")
    restore.add_argument("--current-binary-ref", required=True, help="binary that wrote the current target")
    restore.add_argument("--execute", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        if args.command == "backup":
            manifest = backup_database(args.source, args.output, args.binary_ref, args.label)
            result = {
                "ok": True,
                "backup": str(args.output.resolve()),
                "binary_ref": manifest["binary_ref"],
                "migrations": [row["version"] for row in manifest["migrations"]],
                "tables": len(manifest["tables"]),
            }
        elif args.command == "verify":
            manifest = verify_backup(args.backup)
            result = {
                "ok": True,
                "backup": str(args.backup.resolve()),
                "binary_ref": manifest.get("binary_ref"),
                "migrations": [row["version"] for row in manifest.get("migrations", [])],
                "tables": len(manifest.get("tables", {})),
                "immutable": True,
            }
        elif args.command == "snapshot":
            if args.output.exists():
                raise PersistenceError(f"snapshot output already exists: {args.output}")
            manifest = snapshot_database(args.database, args.binary_ref, args.immutable)
            assert_healthy_manifest(manifest)
            write_json(args.output, manifest)
            result = {"ok": True, "output": str(args.output.resolve()), "tables": len(manifest["tables"])}
        elif args.command == "compare":
            report = compare_databases(
                args.baseline,
                args.candidate,
                args.allow_additions,
                args.require_prepared_reuse,
                args.allow_scan_changes,
                args.allow_prepared_changes,
            )
            if args.output:
                if args.output.exists():
                    raise PersistenceError(f"comparison output already exists: {args.output}")
                write_json(args.output, report)
            result = report
        elif args.command == "mark-target":
            result = mark_target(args.target_dir, args.execute, args.app_stopped, args.purpose)
        elif args.command == "restore":
            result = restore_backup(
                args.backup,
                args.target_dir,
                args.execute,
                args.binary_ref,
                args.current_binary_ref,
            )
        else:
            raise PersistenceError(f"unknown command: {args.command}")
        print(json.dumps(result, indent=2, sort_keys=True))
        return 0 if result.get("ok", True) else 1
    except (PersistenceError, sqlite3.Error, OSError, json.JSONDecodeError) as error:
        print(f"persistence: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
