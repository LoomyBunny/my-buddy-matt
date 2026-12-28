#!/usr/bin/env python3
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile
import unittest
from unittest import mock


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "persistence.py"
SPEC = importlib.util.spec_from_file_location("persistence", SCRIPT)
persistence = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(persistence)


class PersistenceTest(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="my-buddy-matt-persistence-test-")
        self.root = Path(self.temporary.name)
        self.addCleanup(self.temporary.cleanup)
        self.source = self.root / "source.db"
        connection = sqlite3.connect(self.source)
        connection.execute("PRAGMA journal_mode=WAL")
        connection.execute(
            "CREATE TABLE _sqlx_migrations ("
            "version INTEGER PRIMARY KEY, description TEXT NOT NULL, "
            "installed_on TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP, "
            "success BOOLEAN NOT NULL, checksum BLOB NOT NULL, "
            "execution_time BIGINT NOT NULL)"
        )
        connection.execute(
            "INSERT INTO _sqlx_migrations "
            "(version, description, success, checksum, execution_time) "
            "VALUES (16, 'feedback', 1, x'0102', 1)"
        )
        connection.execute(
            "CREATE TABLE users ("
            "id INTEGER PRIMARY KEY, display_name TEXT NOT NULL, role TEXT NOT NULL)"
        )
        connection.execute("INSERT INTO users VALUES (1, 'Host', 'host')")
        connection.execute("CREATE TABLE flexible (id INTEGER PRIMARY KEY, value)")
        connection.execute("INSERT INTO flexible VALUES (1, 1.0)")
        connection.execute("CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
        connection.execute("INSERT INTO artists VALUES (1, 'Artist')")
        connection.execute("CREATE TABLE duplicates (value TEXT)")
        connection.execute("INSERT INTO duplicates VALUES ('same'), ('same')")
        connection.commit()
        # Keep the source connection open: backup must include committed WAL
        # content rather than relying on a main-file-only copy.
        self.source_connection = connection
        self.addCleanup(self.source_connection.close)
        self.backup = self.root / "backup"
        persistence.backup_database(self.source, self.backup, "sha256:old", "unit-test")

    def copy_backup(self, name):
        destination = self.root / name
        shutil.copytree(self.backup, destination)
        return destination

    def target_from_backup(self, name="target"):
        target = self.root / name
        target.mkdir()
        shutil.copyfile(self.backup / "app.db", target / "app.db")
        connection = sqlite3.connect(target / "app.db")
        self.assertEqual(connection.execute("PRAGMA journal_mode=WAL").fetchone()[0], "wal")
        connection.close()
        return target

    def test_backup_is_self_contained_and_verifies_immutably(self):
        self.source_connection.execute("INSERT INTO users VALUES (2, 'Later', 'member')")
        self.source_connection.commit()

        manifest = persistence.verify_backup(self.backup)

        self.assertEqual(manifest["tables"]["users"]["count"], 1)
        self.assertEqual(manifest["binary_ref"], "sha256:old")
        self.assertEqual([row["version"] for row in manifest["migrations"]], [16])
        self.assertEqual(
            {path.name for path in self.backup.iterdir()},
            {"app.db", "manifest.json", "SHA256SUMS"},
        )
        connection = persistence.connect_readonly(self.backup / "app.db", immutable=True)
        try:
            self.assertEqual(connection.execute("SELECT COUNT(*) FROM users").fetchone()[0], 1)
            self.assertEqual(connection.execute("PRAGMA integrity_check").fetchone()[0], "ok")
        finally:
            connection.close()
        with self.assertRaises(persistence.PersistenceError):
            persistence.backup_database(self.source, self.backup, "sha256:old")

    def test_verification_rejects_tampered_backup_files(self):
        tampered = self.copy_backup("tampered")
        database = tampered / "app.db"
        database.chmod(0o644)
        connection = sqlite3.connect(database)
        connection.execute("UPDATE users SET display_name='Tampered'")
        connection.commit()
        connection.close()

        with self.assertRaisesRegex(persistence.PersistenceError, "checksum mismatch"):
            persistence.verify_backup(tampered)

    def test_restore_requires_opt_in_marker_and_compatible_binary(self):
        target = self.target_from_backup()
        database = target / "app.db"
        connection = sqlite3.connect(database)
        connection.execute("UPDATE users SET display_name='Changed'")
        connection.commit()
        connection.close()
        before = database.read_bytes()

        with self.assertRaisesRegex(persistence.PersistenceError, "inert without --execute"):
            persistence.restore_backup(self.backup, target, False, "sha256:old", "sha256:new")
        self.assertEqual(database.read_bytes(), before)
        with self.assertRaisesRegex(persistence.PersistenceError, "marked regular directory"):
            persistence.restore_backup(self.backup, target, True, "sha256:old", "sha256:new")
        persistence.mark_target(target, True, True, "disposable-unit-test")
        with self.assertRaisesRegex(persistence.PersistenceError, "compatibility floor"):
            persistence.restore_backup(self.backup, target, True, "sha256:wrong", "sha256:new")
        self.assertEqual(database.read_bytes(), before)

        inode = database.stat().st_ino
        report = persistence.restore_backup(
            self.backup, target, True, "sha256:old", "sha256:new"
        )

        self.assertTrue(report["ok"])
        self.assertEqual(len(report["wal_checkpoints"]), 2)
        self.assertTrue(all(item["busy"] == 0 for item in report["wal_checkpoints"]))
        self.assertEqual(database.stat().st_ino, inode, "restore replaced rather than overwrote app.db")
        self.assertEqual(
            persistence.compare_databases(self.backup, database, False, False)["failures"], []
        )
        persistence.verify_backup(Path(report["recovery_backup"]))
        connection = persistence.connect_readonly(database)
        try:
            self.assertEqual(
                connection.execute("SELECT display_name FROM users").fetchone()[0], "Host"
            )
        finally:
            connection.close()

    def test_restore_refuses_a_busy_wal_checkpoint(self):
        target = self.target_from_backup()
        database = target / "app.db"
        persistence.mark_target(target, True, True, "disposable-unit-test")
        writer = sqlite3.connect(database)
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.execute("UPDATE users SET display_name='WAL change' WHERE id=1")
        writer.commit()
        reader = sqlite3.connect(database)
        reader.execute("BEGIN")
        reader.execute("SELECT * FROM users").fetchall()
        self.addCleanup(reader.close)
        self.addCleanup(writer.close)

        with self.assertRaisesRegex(persistence.PersistenceError, "WAL checkpoint was busy"):
            persistence.restore_backup(
                self.backup, target, True, "sha256:old", "sha256:new"
            )

        reader.close()
        writer.close()
        connection = sqlite3.connect(database)
        self.assertEqual(
            connection.execute("SELECT display_name FROM users WHERE id=1").fetchone()[0],
            "WAL change",
            "a refused checkpoint must not be followed by restore",
        )
        connection.close()

    def test_post_restore_checkpoint_failure_surfaces_modified_target_and_recovery(self):
        target = self.target_from_backup()
        database = target / "app.db"
        connection = sqlite3.connect(database)
        connection.execute("UPDATE users SET display_name='Before restore' WHERE id=1")
        connection.commit()
        connection.close()
        persistence.mark_target(target, True, True, "disposable-unit-test")
        real_checkpoint = persistence.checked_wal_checkpoint
        calls = 0

        def fail_second_checkpoint(connection):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise persistence.PersistenceError("WAL checkpoint was busy: simulated")
            return real_checkpoint(connection)

        with mock.patch.object(
            persistence, "checked_wal_checkpoint", side_effect=fail_second_checkpoint
        ):
            with self.assertRaises(persistence.PersistenceError) as caught:
                persistence.restore_backup(
                    self.backup, target, True, "sha256:old", "sha256:new"
                )

        message = str(caught.exception)
        self.assertIn("after_restore_checkpoint", message)
        self.assertIn("modified_unverified", message)
        self.assertIn("recovery checkpoint:", message)
        failure_paths = list(target.glob("restore-failure-*.json"))
        self.assertEqual(len(failure_paths), 1)
        failure = json.loads(failure_paths[0].read_text())
        self.assertEqual(failure["phase"], "after_restore_checkpoint")
        self.assertEqual(failure["target_state"], "modified_unverified")
        self.assertFalse(failure["ok"])
        persistence.verify_backup(Path(failure["recovery_backup"]))
        connection = sqlite3.connect(database)
        self.assertEqual(
            connection.execute("SELECT display_name FROM users WHERE id=1").fetchone()[0],
            "Host",
            "the test must exercise a target already modified by sqlite backup",
        )
        connection.close()

    def test_restore_refuses_to_create_a_missing_database(self):
        target = self.root / "empty-target"
        target.mkdir()
        persistence.mark_target(target, True, True, "disposable-unit-test")
        with self.assertRaisesRegex(persistence.PersistenceError, "existing app.db"):
            persistence.restore_backup(self.backup, target, True, "sha256:old", "sha256:new")
        self.assertFalse((target / "app.db").exists())

    def test_comparison_detects_changed_and_added_rows(self):
        candidate = self.root / "candidate.db"
        shutil.copyfile(self.backup / "app.db", candidate)
        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE users SET display_name='Changed' WHERE id=1")
        connection.commit()
        connection.close()
        changed = persistence.compare_databases(self.backup, candidate, False, False)
        self.assertFalse(changed["ok"])
        self.assertEqual(changed["tables"]["users"]["missing_or_changed_baseline_rows"], 1)

        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE users SET display_name='Host' WHERE id=1")
        connection.execute("INSERT INTO users VALUES (2, 'Member', 'member')")
        connection.commit()
        connection.close()
        added = persistence.compare_databases(self.backup, candidate, False, False)
        self.assertFalse(added["ok"])
        self.assertEqual(added["tables"]["users"]["missing_or_changed_baseline_rows"], 0)
        self.assertEqual(added["tables"]["users"]["added_rows_on_common_columns"], 1)
        allowed = persistence.compare_databases(self.backup, candidate, True, False)
        self.assertFalse(allowed["ok"], "User/history additions are not Library-scan additions")

        connection = sqlite3.connect(candidate)
        connection.execute("DELETE FROM users WHERE id=2")
        connection.execute("INSERT INTO artists VALUES (2, 'Additive Artist')")
        connection.commit()
        connection.close()
        library_allowed = persistence.compare_databases(self.backup, candidate, True, False)
        self.assertTrue(library_allowed["ok"], library_allowed["failures"])
        self.assertIn(
            "reviewed additive Library scan",
            library_allowed["tables"]["artists"]["accepted_deltas"],
        )

    def test_comparison_detects_sqlite_storage_class_changes(self):
        candidate = self.root / "typed-candidate.db"
        shutil.copyfile(self.backup / "app.db", candidate)
        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE flexible SET value=1 WHERE id=1")
        connection.commit()
        self.assertEqual(
            connection.execute("SELECT typeof(value) FROM flexible").fetchone()[0], "integer"
        )
        connection.close()

        report = persistence.compare_databases(self.backup, candidate, False, False)

        self.assertFalse(report["ok"])
        self.assertEqual(
            report["tables"]["flexible"]["missing_or_changed_baseline_rows"], 1
        )

    def test_comparison_rejects_dropped_columns(self):
        candidate = self.root / "dropped-column.db"
        shutil.copyfile(self.backup / "app.db", candidate)
        connection = sqlite3.connect(candidate)
        connection.execute("ALTER TABLE users DROP COLUMN role")
        connection.close()

        report = persistence.compare_databases(self.backup, candidate, False, False)

        self.assertFalse(report["ok"])
        self.assertEqual(report["tables"]["users"]["removed_columns"], ["role"])
        self.assertTrue(any("removed columns" in failure for failure in report["failures"]))

    def test_migration_ledger_preserves_history_and_allows_only_successful_additions(self):
        def candidate(name):
            path = self.root / name
            shutil.copyfile(self.backup / "app.db", path)
            return path

        changed_path = candidate("ledger-changed.db")
        connection = sqlite3.connect(changed_path)
        connection.execute("UPDATE _sqlx_migrations SET checksum=x'ffff' WHERE version=16")
        connection.commit()
        connection.close()
        changed = persistence.compare_databases(self.backup, changed_path, False, False)
        self.assertFalse(changed["ok"])
        self.assertTrue(any("version 16 changed" in failure for failure in changed["failures"]))

        dropped_path = candidate("ledger-dropped.db")
        connection = sqlite3.connect(dropped_path)
        connection.execute("DELETE FROM _sqlx_migrations WHERE version=16")
        connection.commit()
        connection.close()
        dropped = persistence.compare_databases(self.backup, dropped_path, False, False)
        self.assertFalse(dropped["ok"])
        self.assertIn("_sqlx_migrations: version 16 was dropped", dropped["failures"])

        for name, success, expected_ok in (("ledger-added.db", 1, True), ("ledger-failed.db", 0, False)):
            path = candidate(name)
            connection = sqlite3.connect(path)
            connection.execute(
                "INSERT INTO _sqlx_migrations "
                "(version, description, success, checksum, execution_time) VALUES (17, 'future', ?, x'03', 1)",
                (success,),
            )
            connection.commit()
            connection.close()
            report = persistence.compare_databases(self.backup, path, False, False)
            self.assertEqual(report["ok"], expected_ok, report["failures"])
            self.assertEqual(report["migration_ledger"]["added_versions"], [17])

    def test_comparison_detects_duplicate_multiplicity_loss(self):
        candidate = self.root / "duplicate-loss.db"
        shutil.copyfile(self.backup / "app.db", candidate)
        connection = sqlite3.connect(candidate)
        connection.execute("DELETE FROM duplicates WHERE rowid=(SELECT MIN(rowid) FROM duplicates)")
        connection.commit()
        connection.close()

        report = persistence.compare_databases(self.backup, candidate, False, False)

        self.assertFalse(report["ok"])
        self.assertEqual(report["tables"]["duplicates"]["baseline_count"], 2)
        self.assertEqual(report["tables"]["duplicates"]["candidate_count"], 1)
        self.assertEqual(
            report["tables"]["duplicates"]["missing_or_changed_baseline_rows"], 1
        )

    def test_correction_provenance_and_refill_continuations_are_dynamic_state(self):
        connection = self.source_connection
        connection.execute(
            "CREATE TABLE metadata_corrections ("
            "id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, track_id INTEGER NOT NULL, "
            "normalized_value TEXT NOT NULL, idempotency_key TEXT NOT NULL UNIQUE)"
        )
        connection.execute(
            "INSERT INTO metadata_corrections VALUES (1, 1, 100, 'corrected', 'correction-1')"
        )
        connection.execute(
            "CREATE TABLE up_next_candidates ("
            "user_id INTEGER NOT NULL, anchor_track_id INTEGER NOT NULL, "
            "position INTEGER NOT NULL, candidate_track_id INTEGER NOT NULL, score REAL NOT NULL, "
            "PRIMARY KEY (user_id, anchor_track_id, position))"
        )
        connection.execute("INSERT INTO up_next_candidates VALUES (1, 100, 0, 101, 0.9)")
        connection.commit()
        backup = self.root / "current-state-backup"
        persistence.backup_database(self.source, backup, "sha256:old")
        candidate = self.root / "current-state-candidate.db"
        shutil.copyfile(backup / "app.db", candidate)

        connection = sqlite3.connect(candidate)
        connection.execute(
            "UPDATE metadata_corrections SET normalized_value='changed' WHERE id=1"
        )
        connection.commit()
        connection.close()
        changed = persistence.compare_databases(backup, candidate, False, False)
        self.assertFalse(changed["ok"])
        self.assertEqual(
            changed["tables"]["metadata_corrections"]["missing_or_changed_baseline_rows"], 1
        )

        connection = sqlite3.connect(candidate)
        connection.execute(
            "UPDATE metadata_corrections SET normalized_value='corrected' WHERE id=1"
        )
        connection.execute("INSERT INTO up_next_candidates VALUES (1, 100, 1, 102, 0.8)")
        connection.commit()
        connection.close()
        appended = persistence.compare_databases(backup, candidate, False, False)
        self.assertFalse(appended["ok"])
        reviewed = persistence.compare_databases(
            backup, candidate, False, False, allow_prepared_changes=True
        )
        self.assertTrue(reviewed["ok"], reviewed["failures"])
        self.assertIn(
            "reviewed additive prepared checkpoint",
            reviewed["tables"]["up_next_candidates"]["accepted_deltas"],
        )

        continuation_backup = self.root / "continuation-backup"
        persistence.backup_database(candidate, continuation_backup, "sha256:new")
        restarted = self.root / "continuation-restarted.db"
        shutil.copyfile(continuation_backup / "app.db", restarted)
        preserved = persistence.compare_databases(continuation_backup, restarted, False, False)
        self.assertTrue(preserved["ok"], preserved["failures"])
        self.assertEqual(preserved["tables"]["up_next_candidates"]["candidate_count"], 2)
        self.assertEqual(preserved["tables"]["metadata_corrections"]["candidate_count"], 1)

    def test_prepared_run_replacement_preserves_track_coverage(self):
        connection = self.source_connection
        connection.execute(
            "CREATE TABLE up_next_lists ("
            "user_id INTEGER NOT NULL, track_id INTEGER NOT NULL, "
            "run_id INTEGER NOT NULL, status TEXT NOT NULL, prepared_at TEXT NOT NULL, "
            "PRIMARY KEY (user_id, track_id))"
        )
        connection.executemany(
            "INSERT INTO up_next_lists VALUES (?, ?, 1, 'completed', 'old')",
            [(1, 100), (1, 101)],
        )
        connection.commit()
        backup = self.root / "prepared-list-backup"
        persistence.backup_database(self.source, backup, "sha256:old")
        candidate = self.root / "prepared-list-candidate.db"
        shutil.copyfile(backup / "app.db", candidate)

        connection = sqlite3.connect(candidate)
        connection.execute(
            "UPDATE up_next_lists SET run_id=2, prepared_at='new' WHERE user_id=1"
        )
        connection.execute(
            "INSERT INTO up_next_lists VALUES (1, 102, 2, 'completed', 'new')"
        )
        connection.commit()
        connection.close()

        exact = persistence.compare_databases(backup, candidate, False, False)
        self.assertFalse(exact["ok"])
        reviewed = persistence.compare_databases(
            backup, candidate, False, False, allow_prepared_changes=True
        )
        self.assertTrue(reviewed["ok"], reviewed["failures"])
        self.assertEqual(
            reviewed["tables"]["up_next_lists"]["missing_or_changed_baseline_rows"],
            0,
        )
        self.assertEqual(reviewed["tables"]["up_next_lists"]["candidate_count"], 3)

        required = persistence.compare_databases(
            backup, candidate, False, True, allow_prepared_changes=True
        )
        self.assertFalse(required["ok"])

        connection = sqlite3.connect(candidate)
        connection.execute("DELETE FROM up_next_lists WHERE user_id=1 AND track_id=101")
        connection.commit()
        connection.close()
        lost = persistence.compare_databases(
            backup, candidate, False, False, allow_prepared_changes=True
        )
        self.assertFalse(lost["ok"])
        self.assertEqual(
            lost["tables"]["up_next_lists"]["missing_or_changed_baseline_rows"],
            1,
        )

    def test_prepared_reuse_checks_identity_provenance_and_progress(self):
        connection = self.source_connection
        connection.execute(
            "CREATE TABLE up_next_runs ("
            "id INTEGER PRIMARY KEY, scanner_generation TEXT NOT NULL, "
            "ranker_version TEXT NOT NULL, input_fingerprint TEXT NOT NULL, "
            "input_revision INTEGER NOT NULL, ranking_date TEXT NOT NULL, "
            "weights_fingerprint TEXT NOT NULL, candidate_limit INTEGER NOT NULL, "
            "status TEXT NOT NULL, total_tracks INTEGER NOT NULL, "
            "completed_tracks INTEGER NOT NULL, reused_tracks INTEGER NOT NULL, "
            "score_cursor INTEGER NOT NULL DEFAULT 0)"
        )
        connection.execute(
            "INSERT INTO up_next_runs ("
            "id, scanner_generation, ranker_version, input_fingerprint, input_revision, "
            "ranking_date, weights_fingerprint, candidate_limit, status, total_tracks, "
            "completed_tracks, reused_tracks) VALUES ("
            "1, 'scanner', 'local-up-next-v2', 'input', 3, '2026-01-01', "
            "'weights', 25, 'completed', 2, 2, 2)"
        )
        connection.execute(
            "INSERT INTO up_next_runs ("
            "id, scanner_generation, ranker_version, input_fingerprint, input_revision, "
            "ranking_date, weights_fingerprint, candidate_limit, status, total_tracks, "
            "completed_tracks, reused_tracks) VALUES ("
            "2, 'older-scanner', 'local-up-next-v2', 'older-input', 2, '2025-12-31', "
            "'weights', 25, 'completed', 2, 2, 2)"
        )
        connection.execute(
            "CREATE TABLE up_next_state ("
            "id INTEGER PRIMARY KEY, current_run_id INTEGER, "
            "scan_state TEXT NOT NULL, input_revision INTEGER NOT NULL)"
        )
        connection.execute("INSERT INTO up_next_state VALUES (1, 1, 'idle', 3)")
        connection.commit()
        prepared_backup = self.root / "prepared-backup"
        persistence.backup_database(self.source, prepared_backup, "sha256:old")

        candidate = self.root / "prepared-candidate.db"
        shutil.copyfile(prepared_backup / "app.db", candidate)
        reused = persistence.compare_databases(prepared_backup, candidate, False, True)
        self.assertTrue(reused["ok"], reused["failures"])
        self.assertTrue(reused["prepared"]["reused"])

        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE up_next_runs SET reused_tracks=0 WHERE id=1")
        connection.commit()
        connection.close()
        not_reused = persistence.compare_databases(prepared_backup, candidate, False, True)
        self.assertFalse(not_reused["ok"])
        self.assertFalse(not_reused["prepared"]["candidate_fully_reused"])

        connection = sqlite3.connect(candidate)
        connection.execute(
            "UPDATE up_next_runs SET reused_tracks=2, ranker_version='new-ranker' WHERE id=1"
        )
        connection.commit()
        connection.close()
        changed = persistence.compare_databases(prepared_backup, candidate, False, True)
        self.assertFalse(changed["ok"])
        self.assertIn("ranker_version", changed["prepared"]["changed_provenance"])

        connection = sqlite3.connect(candidate)
        connection.execute(
            "UPDATE up_next_runs SET ranker_version='local-up-next-v2', score_cursor=1 WHERE id=1"
        )
        connection.commit()
        connection.close()
        cursor_changed = persistence.compare_databases(prepared_backup, candidate, False, True)
        self.assertFalse(cursor_changed["ok"])
        self.assertTrue(
            any("score_cursor" in failure for failure in cursor_changed["failures"]),
            cursor_changed["failures"],
        )

        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE up_next_runs SET score_cursor=0 WHERE id=1")
        connection.execute("DELETE FROM up_next_runs WHERE id=2")
        connection.commit()
        connection.close()
        prior_dropped = persistence.compare_databases(prepared_backup, candidate, False, True)
        self.assertFalse(prior_dropped["ok"])
        self.assertTrue(
            any("prior run 2" in failure for failure in prior_dropped["failures"]),
            prior_dropped["failures"],
        )

    def test_scan_diagnostics_require_resolution_equivalence(self):
        connection = self.source_connection
        connection.execute("CREATE TABLE scan_status (id INTEGER PRIMARY KEY, state TEXT NOT NULL)")
        connection.execute("INSERT INTO scan_status VALUES (1, 'failed')")
        connection.execute("CREATE TABLE media_files (id INTEGER PRIMARY KEY, path TEXT NOT NULL)")
        connection.execute("INSERT INTO media_files VALUES (1, 'resolved.flac')")
        connection.execute(
            "CREATE TABLE scan_errors (id INTEGER PRIMARY KEY, path TEXT NOT NULL, message TEXT NOT NULL)"
        )
        connection.execute("INSERT INTO scan_errors VALUES (1, 'resolved.flac', 'old diagnostic')")
        connection.execute("INSERT INTO scan_errors VALUES (2, 'missing.flac', 'unresolved diagnostic')")
        connection.commit()
        scan_backup = self.root / "scan-backup"
        persistence.backup_database(self.source, scan_backup, "sha256:old")
        candidate = self.root / "scan-candidate.db"
        shutil.copyfile(scan_backup / "app.db", candidate)
        connection = sqlite3.connect(candidate)
        connection.execute("UPDATE scan_status SET state='completed' WHERE id=1")
        connection.commit()
        connection.close()

        exact = persistence.compare_databases(scan_backup, candidate, False, False)
        self.assertFalse(exact["ok"])
        reviewed = persistence.compare_databases(
            scan_backup, candidate, False, False, allow_scan_changes=True
        )
        self.assertTrue(reviewed["ok"], reviewed["failures"])
        self.assertIn(
            "reviewed scan-attempt replacement",
            reviewed["tables"]["scan_status"]["accepted_deltas"],
        )

        connection = sqlite3.connect(candidate)
        connection.execute("DELETE FROM scan_errors WHERE id=1")
        connection.commit()
        connection.close()
        resolved = persistence.compare_databases(
            scan_backup, candidate, False, False, allow_scan_changes=True
        )
        self.assertTrue(resolved["ok"], resolved["failures"])
        self.assertEqual(resolved["scan_diagnostics"]["resolved"][0]["path"], "resolved.flac")

        connection = sqlite3.connect(candidate)
        connection.execute("INSERT INTO scan_errors VALUES (3, 'resolved.flac', 'new diagnostic')")
        connection.commit()
        connection.close()
        new_diagnostic = persistence.compare_databases(
            scan_backup, candidate, False, False, allow_scan_changes=True
        )
        self.assertFalse(new_diagnostic["ok"])

        connection = sqlite3.connect(candidate)
        connection.execute("DELETE FROM scan_errors WHERE id=3")
        connection.execute("DELETE FROM scan_errors WHERE id=2")
        connection.commit()
        connection.close()
        diagnostic_loss = persistence.compare_databases(
            scan_backup, candidate, False, False, allow_scan_changes=True
        )
        self.assertFalse(diagnostic_loss["ok"])
        self.assertTrue(diagnostic_loss["scan_diagnostics"]["failures"])

        connection = sqlite3.connect(candidate)
        connection.execute("DROP TABLE scan_errors")
        connection.close()
        dropped = persistence.compare_databases(
            scan_backup, candidate, False, False, allow_scan_changes=True
        )
        self.assertFalse(dropped["ok"])
        self.assertIn("missing table: scan_errors", dropped["failures"])

    def test_compare_help_describes_diagnostic_equivalence(self):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            with self.assertRaises(SystemExit) as raised:
                persistence.build_parser().parse_args(["compare", "--help"])
        self.assertEqual(raised.exception.code, 0)
        self.assertIn("resolution/new-file equivalence", stdout.getvalue())

    def test_cli_restore_is_safe_by_default(self):
        target = self.target_from_backup()
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            status = persistence.main(
                [
                    "restore",
                    "--backup",
                    str(self.backup),
                    "--target-dir",
                    str(target),
                    "--binary-ref",
                    "sha256:old",
                    "--current-binary-ref",
                    "sha256:new",
                ]
            )
        self.assertEqual(status, 2)
        self.assertIn("inert without --execute", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
