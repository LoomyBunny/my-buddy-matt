"""Tests for the disposable issue #24 planning/harness helpers."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location(
    "issue24_acceptance", ROOT / "scripts/issue24_acceptance.py"
)
issue24 = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(issue24)


class Issue24AcceptanceTest(unittest.TestCase):
    def setUp(self):
        issue24.DISPOSABLE_ROOT.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(
            prefix="issue24-test-", dir=issue24.DISPOSABLE_ROOT
        )
        self.workspace = Path(self.temporary.name)

    def tearDown(self):
        for path in sorted(self.workspace.rglob("*"), reverse=True):
            try:
                path.chmod(0o755 if path.is_dir() else 0o644)
            except OSError:
                pass
        self.workspace.chmod(0o755)
        self.temporary.cleanup()

    def run_cli(self, *arguments):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with redirect_stdout(stdout), redirect_stderr(stderr):
            result = issue24.main(list(arguments))
        return result, stdout.getvalue(), stderr.getvalue()

    def path(self, name):
        return str(self.workspace / name)

    def capture(self, name, rows, http_status=200, document_status="PASS"):
        directory = self.workspace / name
        directory.mkdir()
        captures = []
        for index, (path, body) in enumerate(rows):
            body = body.encode() if isinstance(body, str) else body
            filename = f"{index:02d}.body"
            (directory / filename).write_bytes(body)
            captures.append({
                "path": path,
                "http_status": http_status,
                "content_type": "application/json",
                "duration_ms": index + 1,
                "body": filename,
                "body_sha256": hashlib.sha256(body).hexdigest(),
                "body_bytes": len(body),
            })
        document = {
            "kind": "issue24.http-capture.v1",
            "captured_at": issue24.utc_now(),
            "base_url": "http://127.0.0.1:18080",
            "captures": captures,
            "status": document_status,
        }
        (directory / "capture.json").write_text(json.dumps(document))
        return directory

    def test_evidence_template_is_explicitly_pending(self):
        result, _, _ = self.run_cli("init", "--output-dir", self.path("evidence"))
        self.assertEqual(result, 0)
        document = json.loads((self.workspace / "evidence/evidence.json").read_text())
        self.assertEqual(document["overall_status"], "PENDING")
        self.assertFalse(document["final_acceptance_run"])
        self.assertFalse(document["deployment_authorized"])
        self.assertEqual(document["dependency_gates"]["G_exhaustion_refill"]["status"], "PENDING")
        self.assertEqual(document["dependency_gates"]["B_persistence_deployment"]["status"], "PENDING")
        self.assertTrue(all(
            gate["status"] == "PENDING" for gate in document["acceptance_gates"].values()
        ))
        markdown = (self.workspace / "evidence/evidence.md").read_text()
        self.assertIn("NOT RUN", markdown)
        self.assertIn("no latency threshold is invented", markdown.lower())

    def test_markdown_render_uses_recorded_results(self):
        evidence_dir = self.workspace / "render-evidence"
        result, _, _ = self.run_cli("init", "--output-dir", str(evidence_dir))
        self.assertEqual(result, 0)
        source = evidence_dir / "evidence.json"
        document = json.loads(source.read_text())
        document["candidate_commit"] = "synthetic-commit"
        document["acceptance_gates"]["large_library_shape_and_prepared_lists"] = {
            "status": "PASS_SYNTHETIC_TEST", "evidence": ["synthetic-ready.json"],
        }
        document["measurements"] = [{
            "scenario": "Synthetic valid Track", "library_shape": "4 Tracks",
            "samples": 1, "click_playing_ms": {"median": 10},
            "click_audio_ms": {"median": 20}, "threshold": "synthetic-threshold",
            "evidence": ["synthetic-browser.json"],
        }]
        document["reviews"] = [{
            "review": "Standards", "reviewer": "synthetic-independent",
            "commit": "synthetic-commit", "findings": "none-synthetic",
            "resolution": "not-needed-synthetic", "result": "CLEAN_SYNTHETIC_TEST",
        }]
        document["backup_deployment"]["consistent_backup_restore"] = {
            "status": "PASS_SYNTHETIC_TEST", "evidence": ["synthetic-backup.json"],
        }
        source.write_text(json.dumps(document))
        output = self.workspace / "rendered.md"
        result, _, errors = self.run_cli(
            "render", "--evidence", str(source), "--output", str(output)
        )
        self.assertEqual(result, 0, errors)
        markdown = output.read_text()
        self.assertIn("synthetic-commit", markdown)
        self.assertIn("PASS_SYNTHETIC_TEST", markdown)
        self.assertIn("Synthetic valid Track", markdown)
        self.assertIn("CLEAN_SYNTHETIC_TEST", markdown)
        self.assertIn("synthetic-backup.json", markdown)

    def test_disposable_path_and_loopback_guards(self):
        with self.assertRaises(ValueError):
            issue24.disposable_path("/tmp/not-opencode")
        with self.assertRaises(ValueError):
            issue24.disposable_path("/tmp/opencode")
        with self.assertRaises(ValueError):
            issue24.loopback_base_url("http://127.0.0.1:8888")
        with self.assertRaises(ValueError):
            issue24.loopback_base_url("http://192.0.2.1:18080")
        with self.assertRaises(ValueError):
            issue24.loopback_base_url("http://localhost:18080")
        with self.assertRaises(ValueError):
            issue24.loopback_base_url("https://127.0.0.1:18080")
        self.assertEqual(
            issue24.loopback_base_url("http://127.0.0.1:18080"),
            ("127.0.0.1", 18080, ""),
        )
        result, _, _ = self.run_cli(
            "capture", "--base-url", "http://127.0.0.1:8888",
            "--output-dir", self.path("forbidden"), "--path", "/healthz",
        )
        self.assertEqual(result, 2)
        self.assertFalse((self.workspace / "forbidden").exists())

    def test_large_media_counts_accept_actual_and_grouped_numbers(self):
        actual = b"58566 Tracks; 118478 Media Files indexed; 118478 Media Files discovered"
        grouped = b"118,478 Media Files indexed; 118,478 Media Files discovered"
        for body in (actual, grouped):
            self.assertIn(118478, issue24.media_file_counts(body, "indexed"))
            self.assertIn(118478, issue24.media_file_counts(body, "discovered"))
        self.assertNotIn(118478, issue24.media_file_counts(b"118479 Media Files indexed", "indexed"))

    def create_database(self):
        database = self.workspace / "app.db"
        with sqlite3.connect(database) as connection:
            connection.executescript(
                """
                CREATE TABLE tracks (id INTEGER PRIMARY KEY, title TEXT NOT NULL);
                CREATE TABLE up_next_candidates (
                    user_id INTEGER NOT NULL,
                    anchor_track_id INTEGER NOT NULL,
                    position INTEGER NOT NULL,
                    candidate_track_id INTEGER NOT NULL,
                    score REAL NOT NULL,
                    PRIMARY KEY (user_id, anchor_track_id, position)
                );
                """
            )
            connection.executemany(
                "INSERT INTO tracks (id, title) VALUES (?, ?)",
                [(2, "Second"), (1, "First")],
            )
            connection.executemany(
                "INSERT INTO up_next_candidates VALUES (?, ?, ?, ?, ?)",
                [(1, 1, 1, 2, 0.5), (1, 1, 0, 2, 0.75)],
            )
        return database

    def snapshot(self, database, name, *extra):
        output = self.workspace / name
        result, _, errors = self.run_cli(
            "snapshot", "--database", str(database), "--output", str(output), *extra
        )
        self.assertEqual(result, 0, errors)
        return output, json.loads(output.read_text())

    def test_snapshot_is_deterministic_and_compare_detects_changes(self):
        database = self.create_database()
        database.chmod(0o444)
        first_path, first = self.snapshot(database, "before.json")
        second_path, second = self.snapshot(database, "second.json")
        self.assertEqual(first["database_sha256"], second["database_sha256"])
        self.assertEqual(first["schema_sha256"], second["schema_sha256"])
        self.assertEqual(first["tables"], second["tables"])
        self.assertEqual(first["integrity_check"], ["ok"])
        self.assertEqual(first["tables"]["tracks"]["row_count"], 2)
        self.assertEqual(first["tables"]["up_next_candidates"]["row_count"], 2)
        self.assertEqual(
            first["tables"]["up_next_candidates"]["order_by"],
            ["user_id", "anchor_track_id", "position"],
        )
        comparison = self.workspace / "comparison.json"
        result, _, errors = self.run_cli(
            "compare", "--before", str(first_path), "--after", str(second_path),
            "--output", str(comparison), "--require-unchanged", "up_next_candidates",
        )
        self.assertEqual(result, 0, errors)
        self.assertEqual(json.loads(comparison.read_text())["status"], "PASS")

        database.chmod(0o644)
        with sqlite3.connect(database) as connection:
            connection.execute("INSERT INTO up_next_candidates VALUES (1, 1, 2, 1, 0.25)")
        database.chmod(0o444)
        _, changed = self.snapshot(database, "changed.json")
        self.assertNotEqual(
            first["tables"]["up_next_candidates"]["content_sha256"],
            changed["tables"]["up_next_candidates"]["content_sha256"],
        )
        failed_comparison = self.workspace / "failed-comparison.json"
        result, _, _ = self.run_cli(
            "compare", "--before", str(first_path), "--after", str(self.workspace / "changed.json"),
            "--output", str(failed_comparison), "--require-unchanged", "up_next_candidates",
        )
        self.assertEqual(result, 2)
        self.assertEqual(json.loads(failed_comparison.read_text())["status"], "FAIL")

    def test_projection_hashes_only_protected_columns(self):
        database = self.create_database()
        projection = "--columns"
        columns = "up_next_candidates=user_id,anchor_track_id,position,candidate_track_id"
        first_path, first = self.snapshot(database, "projected-before.json", projection, columns)
        self.assertTrue(first["tables"]["up_next_candidates"]["projected"])
        self.assertEqual(
            first["tables"]["up_next_candidates"]["order_by"],
            ["user_id", "anchor_track_id", "position", "candidate_track_id"],
        )
        with sqlite3.connect(database) as connection:
            connection.execute("UPDATE up_next_candidates SET score = 0.125")
        second_path, second = self.snapshot(database, "projected-after.json", projection, columns)
        self.assertEqual(first["tables"], second["tables"])
        comparison = self.workspace / "projected-comparison.json"
        result, _, errors = self.run_cli(
            "compare", "--before", str(first_path), "--after", str(second_path),
            "--output", str(comparison), "--require-unchanged", "up_next_candidates",
        )
        self.assertEqual(result, 0, errors)
        self.assertEqual(json.loads(comparison.read_text())["status"], "PASS")

    def test_comparison_requires_explicit_policy_and_rejects_unexpected_changes(self):
        database = self.create_database()
        before_path, _ = self.snapshot(database, "policy-before.json")
        with sqlite3.connect(database) as connection:
            connection.execute("INSERT INTO tracks (id, title) VALUES (3, 'Third')")
        after_path, _ = self.snapshot(database, "policy-after.json")

        no_policy = self.workspace / "no_policy.json"
        result, _, _ = self.run_cli(
            "compare", "--before", str(before_path), "--after", str(after_path),
            "--output", str(no_policy),
        )
        self.assertEqual(result, 0)
        self.assertEqual(json.loads(no_policy.read_text())["status"], "COMPARED")

        rejected = self.workspace / "rejected.json"
        result, _, _ = self.run_cli(
            "compare", "--before", str(before_path), "--after", str(after_path),
            "--output", str(rejected), "--require-unchanged", "up_next_candidates",
        )
        self.assertEqual(result, 2)
        self.assertEqual(json.loads(rejected.read_text())["status"], "FAIL")

        allowed = self.workspace / "allowed.json"
        result, _, errors = self.run_cli(
            "compare", "--before", str(before_path), "--after", str(after_path),
            "--output", str(allowed), "--allow-changed", "tracks",
        )
        self.assertEqual(result, 0, errors)
        self.assertEqual(json.loads(allowed.read_text())["status"], "PASS")

    def test_capture_disconnect_writes_failed_manifest_with_partial_results(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/disconnect":
                    self.connection.close()
                    return
                body = b"ok"
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "capture-disconnect"
            result, _, _ = self.run_cli(
                "capture", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--path", "/ok", "--path", "/disconnect",
            )
            self.assertEqual(result, 2)
            document = json.loads((output / "capture.json").read_text())
            self.assertEqual(document["status"], "FAIL")
            self.assertEqual(document["failed_path"], "/disconnect")
            self.assertEqual(len(document["captures"]), 1)
            self.assertEqual(document["captures"][0]["path"], "/ok")
            self.assertTrue((output / "00.body").is_file())
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_http_comparison_proves_prepared_body_and_allowlists_status(self):
        prepared = "/api/tracks/1/up-next"
        status = "/api/up-next/status"
        before = self.capture("http-before", [(prepared, '{"prepared_at":"same"}'), (status, '{"reused":0}')])
        after = self.capture("http-after", [(prepared, '{"prepared_at":"same"}'), (status, '{"reused":2}')])
        output = self.workspace / "http-comparison.json"
        result, _, errors = self.run_cli(
            "compare-captures", "--before", str(before), "--after", str(after),
            "--output", str(output), "--require-unchanged", prepared,
            "--allow-changed", status,
        )
        self.assertEqual(result, 0, errors)
        self.assertEqual(json.loads(output.read_text())["status"], "PASS")

        rejected_output = self.workspace / "http-rejected.json"
        result, _, _ = self.run_cli(
            "compare-captures", "--before", str(before), "--after", str(after),
            "--output", str(rejected_output), "--require-unchanged", prepared,
        )
        self.assertEqual(result, 2)
        self.assertEqual(json.loads(rejected_output.read_text())["status"], "FAIL")

    def test_http_comparison_rejects_identical_failed_captures(self):
        path = "/api/tracks/1/up-next"
        before = self.capture("failed-http-before", [(path, "error")], 500, "FAIL")
        after = self.capture("failed-http-after", [(path, "error")], 500, "FAIL")
        for name, policy in (("required", "--require-unchanged"), ("allowed", "--allow-changed")):
            with self.subTest(policy=policy):
                output = self.workspace / f"failed-http-{name}.json"
                result, _, _ = self.run_cli(
                    "compare-captures", "--before", str(before), "--after", str(after),
                    "--output", str(output), policy, path,
                )
                self.assertEqual(result, 2)
                document = json.loads(output.read_text())
                self.assertEqual(document["status"], "FAIL")
                self.assertTrue(any("HTTP 500" in failure for failure in document["failures"]))

    def test_comparison_rejects_integrity_failure_even_without_policy(self):
        database = self.create_database()
        path, document = self.snapshot(database, "integrity.json")
        document["integrity_check"] = ["simulated corruption"]
        document["status"] = "FAIL"
        path.write_text(json.dumps(document))
        output = self.workspace / "integrity-comparison.json"
        result, _, _ = self.run_cli(
            "compare", "--before", str(path), "--after", str(path), "--output", str(output)
        )
        self.assertEqual(result, 2)
        self.assertEqual(json.loads(output.read_text())["status"], "FAIL")

    def test_consistent_copy_rejects_output_evidence_alias(self):
        database = self.create_database()
        alias = self.workspace / "alias.db"
        result, _, errors = self.run_cli(
            "consistent-copy", "--database", str(database),
            "--output", str(alias), "--evidence", str(alias),
        )
        self.assertEqual(result, 2)
        self.assertIn("must be distinct", errors)
        self.assertFalse(alias.exists())

    def test_consistent_copy_includes_wal_without_modifying_source(self):
        database = self.create_database()
        connection = sqlite3.connect(database, isolation_level=None)
        try:
            self.assertEqual(connection.execute("PRAGMA journal_mode = WAL").fetchone()[0], "wal")
            connection.execute("BEGIN")
            connection.execute("INSERT INTO tracks (id, title) VALUES (3, 'From WAL')")
            connection.commit()
            self.assertTrue(Path(str(database) + "-wal").exists())
            before = issue24.sha256_file(database)
            copy = self.workspace / "consistent.db"
            evidence = self.workspace / "consistent-copy.json"
            result, _, errors = self.run_cli(
                "consistent-copy", "--database", str(database), "--output", str(copy),
                "--evidence", str(evidence),
            )
            self.assertEqual(result, 0, errors)
            self.assertEqual(issue24.sha256_file(database), before)
            self.assertFalse(json.loads(evidence.read_text())["deployment_backup"])
            _, snapshot = self.snapshot(copy, "consistent-snapshot.json")
            self.assertEqual(snapshot["tables"]["tracks"]["row_count"], 3)
            self.assertEqual(snapshot["integrity_check"], ["ok"])
        finally:
            connection.close()

    def test_snapshot_rejects_active_sidecars(self):
        database = self.create_database()
        Path(str(database) + "-wal").write_bytes(b"not a consistent offline copy")
        result, _, errors = self.run_cli(
            "snapshot", "--database", str(database), "--output", self.path("snapshot.json")
        )
        self.assertEqual(result, 2)
        self.assertIn("sidecars exist", errors)
        self.assertFalse((self.workspace / "snapshot.json").exists())

    def test_wait_ready_uses_only_synthetic_loopback_http(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                bodies = {
                    "/healthz": b'{"status":"ok"}',
                    "/library/fragment": b'<div data-scan-state="completed"></div>',
                    "/api/up-next/status": json.dumps({
                        "state": "completed", "total_tracks": 2,
                        "scored_tracks": 2, "completed_tracks": 2,
                    }).encode(),
                    "/library": b"2 Tracks indexed; 3 Media Files indexed; 3 Media Files discovered",
                }
                body = bodies.get(self.path)
                if body is None:
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self):
                if self.path != "/rescan":
                    self.send_response(404)
                    self.end_headers()
                    return
                self.send_response(303)
                self.send_header("Location", "/library")
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "ready"
            result, _, errors = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
                "--expected-tracks", "2", "--expected-media-files", "3",
            )
            self.assertEqual(result, 0, errors)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(document["status"], "PASS")
            self.assertEqual(document["up_next_status"]["completed_tracks"], 2)
            self.assertTrue((output / "library.html").is_file())
            rescan_output = self.workspace / "rescan"
            result, _, errors = self.run_cli(
                "rescan", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(rescan_output), "--timeout", "2", "--poll-interval", "0.01",
                "--expected-tracks", "2", "--expected-media-files", "3",
            )
            self.assertEqual(result, 0, errors)
            rescan = json.loads((rescan_output / "rescan.json").read_text())
            self.assertEqual(rescan["http_status"], 303)
            self.assertEqual(rescan["status"], "PASS")
            self.assertTrue((rescan_output / "ready/wait-ready.json").is_file())
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_wait_ready_preserves_failed_state_evidence(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                bodies = {
                    "/healthz": b"ok",
                    "/library/fragment": b'<div data-scan-state="completed"></div>',
                    "/api/up-next/status": b'{"state":"failed","failure_message":"synthetic"}',
                }
                body = bodies.get(self.path, b"missing")
                self.send_response(200 if self.path in bodies else 404)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "failed-ready"
            result, _, _ = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
            )
            self.assertEqual(result, 2)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(document["status"], "FAIL")
            self.assertIn("prepared Up Next failed", document["error"])
            self.assertTrue(document["poll_observations"])
            self.assertEqual(document["poll_observations"][0]["health_http_status"], 200)
            self.assertFalse((output / ".issue24-active").exists())
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_wait_ready_preserves_polls_when_final_library_disconnects(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/library":
                    self.connection.close()
                    return
                bodies = {
                    "/healthz": b"ok",
                    "/library/fragment": b'<div data-scan-state="completed"></div>',
                    "/api/up-next/status": b'{"state":"completed"}',
                }
                body = bodies.get(self.path, b"missing")
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "library-disconnect"
            result, _, _ = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
            )
            self.assertEqual(result, 2)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(document["status"], "FAIL")
            self.assertTrue(document["poll_observations"])
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_scanning_health_can_be_required_and_is_retained(self):
        class Handler(BaseHTTPRequestHandler):
            allow_scanning = True
            served_scanning = False

            def do_GET(self):
                if self.path == "/healthz":
                    body = b"ok"
                elif self.path == "/library/fragment":
                    if self.allow_scanning and not self.served_scanning:
                        type(self).served_scanning = True
                        body = b'<div data-scan-state="scanning"></div>'
                    else:
                        body = b'<div data-scan-state="completed"></div>'
                elif self.path == "/api/up-next/status":
                    body = json.dumps({
                        "state": "completed", "total_tracks": 2,
                        "scored_tracks": 2, "completed_tracks": 2,
                    }).encode()
                elif self.path == "/library":
                    body = b"2 Tracks; 3 Media Files indexed; 3 Media Files discovered"
                else:
                    body = b"missing"
                self.send_response(200 if self.path != "/missing" else 404)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        def start_server():
            server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            return server, thread

        server, thread = start_server()
        try:
            output = self.workspace / "scanning-ready"
            result, _, errors = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
                "--expected-tracks", "2", "--expected-media-files", "3",
                "--require-scanning-health",
            )
            self.assertEqual(result, 0, errors)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(
                [row["scan_state"] for row in document["scan_observations"]],
                ["scanning", "completed"],
            )
            self.assertTrue(all(
                row["health_http_status"] == 200 for row in document["scan_observations"]
            ))
            self.assertTrue((output / document["scan_observations"][0]["body"]).is_file())
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

        Handler.allow_scanning = False
        Handler.served_scanning = False
        server, thread = start_server()
        try:
            output = self.workspace / "unproven-scanning-ready"
            result, _, _ = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
                "--require-scanning-health",
            )
            self.assertEqual(result, 2)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(document["status"], "FAIL")
            self.assertIn("no scanning state was observed", document["error"])
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_scanning_health_rejects_failures_within_unchanged_state(self):
        class Handler(BaseHTTPRequestHandler):
            mode = "http500"
            health_requests = 0

            def do_GET(self):
                if self.path == "/healthz":
                    type(self).health_requests += 1
                    if type(self).health_requests == 2:
                        if self.mode == "disconnect":
                            self.connection.close()
                            return
                        body = b"unhealthy"
                        self.send_response(500)
                        self.send_header("Content-Length", str(len(body)))
                        self.end_headers()
                        self.wfile.write(body)
                        return
                    body = b"ok"
                    self.send_response(200)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if self.path == "/library/fragment":
                    state = "scanning" if type(self).health_requests < 3 else "completed"
                    body = f'<div data-scan-state="{state}"></div>'.encode()
                elif self.path == "/api/up-next/status":
                    body = b'{"state":"completed","total_tracks":2,"scored_tracks":2,"completed_tracks":2}'
                elif self.path == "/library":
                    body = b"2 Tracks; 3 Media Files indexed; 3 Media Files discovered"
                else:
                    body = b"missing"
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        for mode in ("http500", "disconnect"):
            with self.subTest(mode=mode):
                Handler.mode = mode
                Handler.health_requests = 0
                server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    output = self.workspace / f"scan-failure-{mode}"
                    result, _, _ = self.run_cli(
                        "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                        "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
                        "--expected-tracks", "2", "--expected-media-files", "3",
                        "--require-scanning-health",
                    )
                    self.assertEqual(result, 2)
                    document = json.loads((output / "wait-ready.json").read_text())
                    self.assertEqual(document["status"], "FAIL")
                    self.assertIn("throughout scanning", document["error"])
                    self.assertTrue(any(
                        row["health_http_status"] == 500 or row["health_error"]
                        for row in document["poll_observations"]
                    ))

                    Handler.health_requests = 0
                    unflagged_output = self.workspace / f"scan-failure-unflagged-{mode}"
                    result, _, _ = self.run_cli(
                        "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                        "--output-dir", str(unflagged_output), "--timeout", "2", "--poll-interval", "0.01",
                        "--expected-tracks", "2", "--expected-media-files", "3",
                    )
                    self.assertEqual(result, 2)
                    unflagged = json.loads((unflagged_output / "wait-ready.json").read_text())
                    self.assertEqual(unflagged["status"], "FAIL")
                    self.assertIn("throughout scanning", unflagged["error"])
                finally:
                    server.shutdown()
                    server.server_close()
                    thread.join(timeout=2)

    def test_scanning_interval_rejects_interim_up_next_failure(self):
        class Handler(BaseHTTPRequestHandler):
            up_next_requests = 0

            def do_GET(self):
                if self.path == "/healthz":
                    body = b"ok"
                    status = 200
                elif self.path == "/library/fragment":
                    state = "scanning" if type(self).up_next_requests < 3 else "completed"
                    body = f'<div data-scan-state="{state}"></div>'.encode()
                    status = 200
                elif self.path == "/api/up-next/status":
                    type(self).up_next_requests += 1
                    if type(self).up_next_requests == 2:
                        body = b"temporary failure"
                        status = 500
                    else:
                        body = b'{"state":"completed","total_tracks":2,"scored_tracks":2,"completed_tracks":2}'
                        status = 200
                elif self.path == "/library":
                    body = b"2 Tracks; 3 Media Files indexed; 3 Media Files discovered"
                    status = 200
                else:
                    body = b"missing"
                    status = 404
                self.send_response(status)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "up-next-interval-failure"
            result, _, _ = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "2", "--poll-interval", "0.01",
                "--expected-tracks", "2", "--expected-media-files", "3",
                "--require-scanning-health",
            )
            self.assertEqual(result, 2)
            document = json.loads((output / "wait-ready.json").read_text())
            self.assertEqual(document["status"], "FAIL")
            self.assertIn("throughout scanning", document["error"])
            self.assertTrue(any(
                row["up_next_http_status"] == 500 for row in document["poll_observations"]
            ))
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_wait_ready_rejects_final_health_failure(self):
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                bodies = {
                    "/healthz": b"unhealthy",
                    "/library/fragment": b'<div data-scan-state="completed"></div>',
                    "/api/up-next/status": b'{"state":"completed"}',
                }
                body = bodies.get(self.path, b"missing")
                self.send_response(500 if self.path == "/healthz" else 200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            output = self.workspace / "final-health-failure"
            result, _, _ = self.run_cli(
                "wait-ready", "--base-url", f"http://127.0.0.1:{server.server_port}",
                "--output-dir", str(output), "--timeout", "0.1", "--poll-interval", "0.01",
            )
            self.assertEqual(result, 2)
            self.assertEqual(json.loads((output / "wait-ready.json").read_text())["status"], "FAIL")
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)

    def test_fixture_rejects_invalid_shape_before_creating_workspace(self):
        workspace = self.workspace / "invalid-fixture"
        result, _, _ = self.run_cli(
            "fixture", "--workspace", str(workspace), "--tracks", "0", "--media-files", "0"
        )
        self.assertEqual(result, 2)
        self.assertFalse(workspace.exists())

    @unittest.skipUnless(
        shutil.which("ffmpeg") and shutil.which("ffprobe"),
        "ffmpeg and ffprobe are required for the tiny fixture smoke",
    )
    def test_tiny_tagged_fixture_is_synthetic_unique_and_read_only(self):
        workspace = self.workspace / "tiny-fixture"
        result, _, errors = self.run_cli(
            "fixture", "--workspace", str(workspace), "--tracks", "2",
            "--media-files", "3", "--relations", "1", "--workers", "1",
        )
        self.assertEqual(result, 0, errors)
        document = json.loads((workspace / "fixture.json").read_text())
        self.assertFalse(document["scanner_verified"])
        self.assertFalse(document["production_shape"])
        self.assertTrue(document["music_read_only"])
        manifest = json.loads((workspace / "music-manifest.json").read_text())
        self.assertEqual(len(manifest), 3)
        self.assertEqual(len({row["path"] for row in manifest}), 3)
        self.assertTrue(all(len(row["content_sha256"]) == 64 for row in manifest))
        for row in manifest:
            media_path = workspace / "music" / row["path"]
            probed = subprocess.run(
                [
                    "ffprobe", "-v", "error", "-show_entries",
                    "format=duration:format_tags", "-of", "json", str(media_path),
                ],
                capture_output=True,
                text=True,
            )
            self.assertEqual(probed.returncode, 0, probed.stderr)
            self.assertNotIn("CRC mismatch", probed.stderr)
            self.assertAlmostEqual(float(json.loads(probed.stdout)["format"]["duration"]), 8.0, places=2)
        primary = workspace / "music/bulk/000/track00000.flac"
        decoded = subprocess.run(
            ["ffmpeg", "-v", "error", "-i", str(primary), "-f", "null", "-"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(decoded.returncode, 0, decoded.stderr)
        verification = workspace / "evidence/music-after-generation.json"
        result, _, errors = self.run_cli(
            "verify-music", "--workspace", str(workspace), "--output", str(verification)
        )
        self.assertEqual(result, 0, errors)
        self.assertEqual(json.loads(verification.read_text())["status"], "PASS")
        self.assertIn(b"Issue24 Track 00000", primary.read_bytes())
        self.assertNotIn(b"Issue24 Track 00000\x00", primary.read_bytes())
        self.assertEqual(primary.stat().st_mode & 0o222, 0)
        self.assertEqual(
            json.loads((workspace / "evidence/evidence.json").read_text())["overall_status"],
            "PENDING",
        )

        manifest_path = workspace / "music-manifest.json"
        manifest_path.chmod(0o644)
        manifest_path.write_bytes(manifest_path.read_bytes() + b"\n")
        manifest_path.chmod(0o444)
        tampered = workspace / "evidence/music-tampered.json"
        result, _, _ = self.run_cli(
            "verify-music", "--workspace", str(workspace), "--output", str(tampered)
        )
        self.assertEqual(result, 2)
        self.assertFalse(json.loads(tampered.read_text())["manifest_unchanged"])


if __name__ == "__main__":
    unittest.main()
