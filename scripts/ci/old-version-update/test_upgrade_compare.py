"""Self-test for the old-version upgrade snapshot, comparison, RPC framing, and feed checks.

Uses only invented small SQLite databases and an in-process Python AF_UNIX mock socket.
Never starts tammad, tamma, or the desktop app, and never touches any keychain or ~/.tamma.
"""

from __future__ import annotations

import base64
import copy
import hashlib
import json
import socket
import sqlite3
import struct
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from compare import compare_live_states, compare_snapshots
from rpc_client import FRAME_KIND_JSON, DaemonClient, RpcError
from run_upgrade_test import _assert_from_populated
from snapshot import snapshot_state_dir
from verify_feed import (
    BUNDLE_ASSET,
    extract_updater_config,
    validate_feed_payload,
    verify_sha256sums,
)


def _create_invented_from_state(root: Path) -> None:
    """Create small invented SQLite DBs resembling a populated v0.1.26 Tamma state dir."""
    root.mkdir(parents=True, exist_ok=True)
    (root / "workflows").mkdir(exist_ok=True)
    (root / "threads").mkdir(exist_ok=True)
    (root / "connectors").mkdir(exist_ok=True)
    (root / "providers").mkdir(exist_ok=True)

    # 1. tamma.db
    c = sqlite3.connect(root / "tamma.db")
    c.executescript(
        """
        PRAGMA foreign_keys = ON;
        CREATE TABLE schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL) WITHOUT ROWID;
        INSERT INTO schema_migrations VALUES ('0001_dcb_events', '2026-01-01T00:00:00Z');
        INSERT INTO schema_migrations VALUES ('0004_blobs', '2026-01-01T00:00:00Z');
        CREATE TABLE dcb_events (seq INTEGER PRIMARY KEY, event_id TEXT NOT NULL, event_type TEXT NOT NULL, payload TEXT NOT NULL);
        INSERT INTO dcb_events VALUES (1, 'ev-1', 'PROJECT.REGISTRATION.RECORDED', '{"project_id":"default","name":"sample-repo"}');
        CREATE TABLE projection_cursors (name TEXT PRIMARY KEY, reducer_version INTEGER NOT NULL, last_seq INTEGER NOT NULL) WITHOUT ROWID;
        INSERT INTO projection_cursors VALUES ('projects', 1, 1);
        INSERT INTO projection_cursors VALUES ('provider_instances', 1, 1);
        CREATE TABLE provider_instances (
            provider_instance_id TEXT PRIMARY KEY,
            status TEXT NOT NULL,
            state TEXT NOT NULL,
            created_seq INTEGER NOT NULL,
            last_seq INTEGER NOT NULL,
            updated_at TEXT NOT NULL
        );
        INSERT INTO provider_instances VALUES (
            'dummy-provider',
            'standby',
            '{"provider_instance_id":"dummy-provider","driver":"claudeAgent","display_name":"Dummy Provider"}',
            1,
            1,
            '2026-01-01T00:00:00Z'
        );
        """
    )
    c.commit()
    c.close()

    # 2. workflows/workflows.sqlite
    c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
    c.executescript(
        """
        PRAGMA foreign_keys = ON;
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES ('schema_version', '12');
        INSERT INTO meta VALUES ('boot_seq', '1');
        CREATE TABLE orc_state (
            project_id TEXT PRIMARY KEY,
            orc_id TEXT NOT NULL,
            created_at TEXT NOT NULL,
            boots INTEGER NOT NULL,
            turns INTEGER NOT NULL,
            tokens INTEGER NOT NULL,
            boot_seq INTEGER NOT NULL,
            updated_at TEXT NOT NULL
        );
        INSERT INTO orc_state VALUES ('default', 'orc-invented-111', '2026-01-01T00:00:00Z', 1, 0, 0, 1, '2026-01-01T00:00:00Z');
        CREATE TABLE governance_policy (id INTEGER PRIMARY KEY, global_dial INTEGER NOT NULL);
        INSERT INTO governance_policy VALUES (1, 42);
        CREATE TABLE workflows (
            workflow_id TEXT PRIMARY KEY,
            definition_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            status TEXT NOT NULL
        );
        INSERT INTO workflows VALUES ('wf-wait-1', 'repo-hygiene', 'default', 'waiting');
        INSERT INTO workflows VALUES ('wf-cancel-2', 'repo-hygiene', 'default', 'cancelled');
        CREATE TABLE tasks (
            task_id TEXT PRIMARY KEY,
            workflow_id TEXT NOT NULL REFERENCES workflows(workflow_id),
            state TEXT NOT NULL
        );
        INSERT INTO tasks VALUES ('task-1', 'wf-wait-1', 'pending');
        """
    )
    c.commit()
    c.close()

    # 3. threads/threads.sqlite
    c = sqlite3.connect(root / "threads" / "threads.sqlite")
    c.executescript(
        """
        PRAGMA foreign_keys = ON;
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES ('schema_version', '3');
        CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL);
        INSERT INTO projects VALUES ('default', 'sample-repo', '/tmp/sample-repo');
        CREATE TABLE config_runtime (project_key TEXT NOT NULL, path TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (project_key, path));
        INSERT INTO config_runtime VALUES ('global', 'agents.messaging.enabled', 'false');
        INSERT INTO config_runtime VALUES ('global', 'decisions.context_mode', '"abstract"');
        CREATE TABLE threads (
            thread_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            title TEXT NOT NULL,
            panel_id TEXT,
            model_id TEXT
        );
        INSERT INTO threads VALUES ('th-1', 'default', 'Upgrade verification thread', NULL, 'claude-sonnet-4-6');
        CREATE TABLE thread_messages (
            message_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL REFERENCES threads(thread_id),
            body TEXT NOT NULL,
            state TEXT NOT NULL
        );
        INSERT INTO thread_messages VALUES ('msg-1', 'th-1', 'First neutral message.', 'queued');
        INSERT INTO thread_messages VALUES ('msg-2', 'th-1', 'Second neutral message.', 'queued');
        CREATE TABLE thread_attempts (
            attempt_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL REFERENCES threads(thread_id),
            state TEXT NOT NULL,
            model_id TEXT
        );
        INSERT INTO thread_attempts VALUES ('att-1', 'th-1', 'suspended', 'claude-sonnet-4-6');
        """
    )
    c.commit()
    c.close()

    # 4. connectors/connectors.sqlite
    c = sqlite3.connect(root / "connectors" / "connectors.sqlite")
    c.executescript(
        """
        CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        INSERT INTO meta VALUES ('schema_version', '1');
        CREATE TABLE outbox_mutations (scope TEXT NOT NULL, command_id TEXT NOT NULL, detail TEXT, PRIMARY KEY (scope, command_id));
        """
    )
    c.commit()
    c.close()

    (root / "providers" / "state.json").write_text('{"revision": 2}\n', encoding="utf-8")


def _apply_clean_simulated_upgrade(root: Path) -> None:
    """Apply only the legitimate migrations & boot updates that `to` performs."""
    c = sqlite3.connect(root / "tamma.db")
    c.executescript(
        """
        INSERT INTO schema_migrations VALUES ('0005_dcb_events_no_replace', '2026-01-02T00:00:00Z');
        INSERT INTO schema_migrations VALUES ('0006_shred_keys', '2026-01-02T00:00:00Z');
        CREATE TABLE shred_keys (scope TEXT PRIMARY KEY, key_id TEXT NOT NULL);
        INSERT INTO dcb_events VALUES (2, 'ev-2', 'PROVIDER.STATUS.UPDATED', '{"provider_instance_id":"dummy-provider"}');
        UPDATE projection_cursors SET last_seq = 2 WHERE name = 'provider_instances';
        UPDATE provider_instances
           SET status = 'standby',
               state = '{"provider_instance_id":"dummy-provider","driver":"claudeAgent","display_name":"Dummy Provider","migrated":true}',
               last_seq = 2,
               updated_at = '2026-01-02T00:00:00Z'
         WHERE provider_instance_id = 'dummy-provider';
        """
    )
    c.commit()
    c.close()

    c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
    c.executescript(
        """
        UPDATE meta SET value = '24' WHERE key = 'schema_version';
        UPDATE meta SET value = '2' WHERE key = 'boot_seq';
        UPDATE orc_state SET boots = 2, boot_seq = 2, updated_at = '2026-01-02T00:00:00Z' WHERE project_id = 'default';
        CREATE TABLE held_flow_starts (held_id TEXT PRIMARY KEY);
        """
    )
    c.commit()
    c.close()

    c = sqlite3.connect(root / "threads" / "threads.sqlite")
    c.executescript(
        """
        UPDATE meta SET value = '7' WHERE key = 'schema_version';
        ALTER TABLE threads ADD COLUMN last_error_code TEXT DEFAULT NULL;
        ALTER TABLE thread_attempts ADD COLUMN requested_model TEXT DEFAULT NULL;
        UPDATE thread_attempts SET requested_model = COALESCE(requested_model, model_id), model_id = NULL WHERE model_id IS NOT NULL;
        UPDATE threads SET model_id = NULL WHERE panel_id IS NULL AND model_id IS NOT NULL;
        CREATE TABLE project_repos (project_id TEXT NOT NULL, path TEXT NOT NULL, PRIMARY KEY (project_id, path));
        """
    )
    c.commit()
    c.close()

    c = sqlite3.connect(root / "connectors" / "connectors.sqlite")
    c.executescript(
        """
        UPDATE meta SET value = '2' WHERE key = 'schema_version';
        ALTER TABLE outbox_mutations ADD COLUMN metadata TEXT;
        """
    )
    c.commit()
    c.close()


def _sample_live_state(version: str = "0.1.26", boots: int = 1, role_id: str = "chat") -> dict[str, Any]:
    return {
        "daemon": {"version": version, "store_id": "store-abc", "head": 10},
        "project": {
            "project_id": "default",
            "name": "sample-repo",
            "path": "/tmp/sample-repo",
            "jev_reasoning_enabled": True,
        },
        "orc": {"orc_id": "orc-invented-111", "boots": boots, "channels": {"steer": 1}},
        "thread": {
            "thread_id": "th-1",
            "project_id": "default",
            "title": "Upgrade verification thread",
            "task": "Verify thread and messages survive direct upgrade",
            "role_id": "orchestrator",
        },
        "threads_list": [{"thread_id": "th-1"}],
        "thread_messages": [
            {"kind": "message", "message_id": "msg-1", "body": "First neutral message."},
            {"kind": "message", "message_id": "msg-2", "body": "Second neutral message."},
        ],
        "workflows": {
            "waiting": {
                "workflow_id": "wf-wait-1",
                "definition_id": "repo-hygiene",
                "status": "waiting",
                "project_id": "default",
            },
            "cancelled": {
                "workflow_id": "wf-cancel-2",
                "definition_id": "repo-hygiene",
                "status": "cancelled",
                "project_id": "default",
            },
        },
        "workflows_list": [{"workflow_id": "wf-wait-1"}, {"workflow_id": "wf-cancel-2"}],
        "inbox_tasks": [{"task_id": "task-1"}],
        "dial": {"value": 42, "effective_value": 0},
        "cli_dial": {"value": 42},
        "config_global": {
            "agents": {"messaging": {"enabled": False, "cross_project": True}},
            "decisions": {"context_mode": "abstract"},
        },
        "config_project": {"project": {"test_command": ["true"]}},
        "roles": {
            "roles": [
                {
                    "id": role_id,
                    "entries": [{"instance_id": "dummy-provider", "model": "claude-sonnet-4-6"}],
                },
                {
                    "id": "developer",
                    "entries": [{"instance_id": "dummy-provider", "model": "claude-sonnet-4-6"}],
                },
                {
                    "id": "reviewer",
                    "entries": [{"instance_id": "dummy-provider", "model": "claude-sonnet-4-6"}],
                },
            ]
        },
        "switching_policy": {
            "mode": "ask_before_switch",
            "preemptive_threshold_pct": 80.0,
            "auto_return_on_recovery": False,
        },
        "dummy_account": {
            "instance_id": "dummy-provider",
            "driver": "claudeAgent",
            "model": "claude-sonnet-4-6",
        },
        "accounts": [
            {
                "instance_id": "dummy-provider",
                "enabled": False,
                "environment": [
                    {"name": "DUMMY_PROVIDER_API_KEY", "secret": True, "set": True}
                ],
            }
        ],
        "dummy_secret": {
            "env_var": "DUMMY_PROVIDER_API_KEY",
            "provider_secret_present": True,
            "provider_secret_status": "cdat=20261226080000Z mdat=20261226080000Z",
            "decision_key_status": "cdat=20261226080000Z mdat=20261226080000Z",
            "decision_key_present": True,
        },
        "cli": {
            "status_ok": True,
            "threads_ok": True,
            "accounts_ok": True,
            "inbox_ok": True,
            "config_ok": True,
        },
    }


class UpgradeComparisonSelfTest(unittest.TestCase):
    def test_clean_simulated_upgrade_and_second_start_pass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)

            _apply_clean_simulated_upgrade(root)
            snap_after = snapshot_state_dir(root)

            res = compare_snapshots(snap_before, snap_after, phase="upgrade")
            self.assertTrue(res["ok"], f"unexpected errors: {res['errors']}")
            self.assertGreaterEqual(len(res["allowed_changes"]), 5)

            # Second start: bump only boot_seq / orc_state.boots; schema_version stays fixed.
            c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
            c.execute("UPDATE meta SET value = '3' WHERE key = 'boot_seq'")
            c.execute("UPDATE orc_state SET boots = 3, boot_seq = 3, updated_at = '2026-01-03T00:00:00Z'")
            c.commit()
            c.close()
            snap_second = snapshot_state_dir(root)

            res2 = compare_snapshots(snap_after, snap_second, phase="second_start")
            self.assertTrue(res2["ok"], f"unexpected second_start errors: {res2['errors']}")

            # A schema_version change during second_start MUST fail.
            c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
            c.execute("UPDATE meta SET value = '25' WHERE key = 'schema_version'")
            c.commit()
            c.close()
            snap_bad_second = snapshot_state_dir(root)
            res_bad = compare_snapshots(snap_after, snap_bad_second, phase="second_start")
            self.assertFalse(res_bad["ok"])

    def test_start_times_may_only_move_forward_and_alone(self) -> None:
        good = (
            "UPDATE schedules SET cursor_ms = 200, updated_at = '2026-01-02'",
            "UPDATE workflows SET updated_at = '2026-01-02' WHERE status = 'waiting'",
        )
        bad = (
            ("cursor_ms", "UPDATE schedules SET cursor_ms = 50"),
            ("enabled", "UPDATE schedules SET cursor_ms = 200, enabled = 0"),
            ("updated_at", "UPDATE workflows SET updated_at = '2025-01-01' WHERE status = 'waiting'"),
            ("updated_at", "UPDATE workflows SET updated_at = '2026-01-02' WHERE status = 'cancelled'"),
            ("status", "UPDATE workflows SET updated_at = '2026-01-02', status = 'failed' WHERE status = 'waiting'"),
        )
        for column, sql in [(None, "; ".join(good)), *bad]:
            for phase in ("upgrade", "second_start"):
                with self.subTest(sql=sql, phase=phase), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp) / "state"
                    _create_invented_from_state(root)
                    c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
                    c.executescript(
                        """
                        ALTER TABLE workflows ADD COLUMN updated_at TEXT;
                        UPDATE workflows SET updated_at = '2026-01-01';
                        CREATE TABLE schedules (schedule_id TEXT PRIMARY KEY, enabled INTEGER, cursor_ms INTEGER, updated_at TEXT);
                        INSERT INTO schedules VALUES ('s-1', 1, 100, '2026-01-01');
                        """
                    )
                    c.commit()
                    before = snapshot_state_dir(root)
                    c.executescript(sql)
                    c.commit()
                    c.close()
                    res = compare_snapshots(before, snapshot_state_dir(root), phase=phase)
                    self.assertEqual(res["ok"], column is None, res["errors"])
                    if column:
                        self.assertTrue(any(f"column={column}" in e for e in res["errors"]), res["errors"])

    def test_deleting_one_row_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)
            _apply_clean_simulated_upgrade(root)

            # Delete one thread message row.
            c = sqlite3.connect(root / "threads" / "threads.sqlite")
            c.execute("DELETE FROM thread_messages WHERE message_id = 'msg-2'")
            c.commit()
            c.close()
            snap_after = snapshot_state_dir(root)

            res = compare_snapshots(snap_before, snap_after, phase="upgrade")
            self.assertFalse(res["ok"])
            self.assertTrue(
                any("ROW LOST" in e and "msg-2" in e for e in res["errors"]),
                f"expected ROW LOST for msg-2, got: {res['errors']}",
            )

    def test_changing_one_setting_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)
            _apply_clean_simulated_upgrade(root)

            # Mutate one persisted setting in config_runtime.
            c = sqlite3.connect(root / "threads" / "threads.sqlite")
            c.execute(
                "UPDATE config_runtime SET value = 'true' "
                "WHERE project_key = 'global' AND path = 'agents.messaging.enabled'"
            )
            c.commit()
            c.close()
            snap_after = snapshot_state_dir(root)

            res = compare_snapshots(snap_before, snap_after, phase="upgrade")
            self.assertFalse(res["ok"])
            self.assertTrue(
                any("config_runtime" in e and "UNEXPECTED CELL CHANGE" in e for e in res["errors"]),
                f"expected config_runtime change error, got: {res['errors']}",
            )

        # Also prove live-state comparison catches a changed dial or config setting.
        b_live = _sample_live_state(version="0.1.26", boots=1, role_id="chat")
        a_live = _sample_live_state(version="0.1.79", boots=2, role_id="orchestrator")
        self.assertEqual(
            compare_live_states(b_live, a_live, expected_to_version="v0.1.79"), []
        )

        a_changed_dial = copy.deepcopy(a_live)
        a_changed_dial["dial"]["value"] = 75
        errs = compare_live_states(b_live, a_changed_dial, expected_to_version="v0.1.79")
        self.assertTrue(any("automation dial changed" in e for e in errs), errs)

        a_changed_cfg = copy.deepcopy(a_live)
        a_changed_cfg["config_global"]["decisions"]["context_mode"] = "full"
        errs2 = compare_live_states(b_live, a_changed_cfg, expected_to_version="v0.1.79")
        self.assertTrue(any("decisions.context_mode" in e for e in errs2), errs2)

    def test_clearing_or_dropping_column_with_content_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)
            _apply_clean_simulated_upgrade(root)

            # Clear content of thread_messages.body.
            c = sqlite3.connect(root / "threads" / "threads.sqlite")
            c.execute("UPDATE thread_messages SET body = '' WHERE message_id = 'msg-1'")
            c.commit()
            c.close()
            snap_cleared = snapshot_state_dir(root)
            res = compare_snapshots(snap_before, snap_cleared, phase="upgrade")
            self.assertFalse(res["ok"])
            self.assertTrue(any("CONTENT LOST" in e for e in res["errors"]), res["errors"])

            # Drop a column with content by rebuilding `projects` without `name`.
            c = sqlite3.connect(root / "threads" / "threads.sqlite")
            c.executescript(
                """
                CREATE TABLE projects_new (id TEXT PRIMARY KEY, path TEXT NOT NULL);
                INSERT INTO projects_new SELECT id, path FROM projects;
                DROP TABLE projects;
                ALTER TABLE projects_new RENAME TO projects;
                """
            )
            c.commit()
            c.close()
            snap_dropped = snapshot_state_dir(root)
            res2 = compare_snapshots(snap_before, snap_dropped, phase="upgrade")
            self.assertFalse(res2["ok"])
            self.assertTrue(
                any("COLUMN WITH CONTENT LOST" in e and "projects.name" in e for e in res2["errors"]),
                res2["errors"],
            )

    def test_changing_orchestrator_id_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)
            _apply_clean_simulated_upgrade(root)

            c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
            c.execute("UPDATE orc_state SET orc_id = 'orc-replaced-999' WHERE project_id = 'default'")
            c.commit()
            c.close()
            snap_after = snapshot_state_dir(root)

            res = compare_snapshots(snap_before, snap_after, phase="upgrade")
            self.assertFalse(res["ok"])
            self.assertTrue(any("orc_id" in e for e in res["errors"]), res["errors"])

        b_live = _sample_live_state(version="0.1.26", boots=1, role_id="chat")
        a_live = _sample_live_state(version="0.1.79", boots=2, role_id="orchestrator")
        a_live["orc"]["orc_id"] = "orc-replaced-999"
        errs = compare_live_states(b_live, a_live, expected_to_version="v0.1.79")
        self.assertTrue(any("orc_id changed" in e for e in errs), errs)

    def test_foreign_key_violation_and_corruption_fail(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap_before = snapshot_state_dir(root)
            _apply_clean_simulated_upgrade(root)

            # Insert a dangling FK row (with foreign_keys OFF) to verify PRAGMA foreign_key_check catches it.
            c = sqlite3.connect(root / "workflows" / "workflows.sqlite")
            c.execute("PRAGMA foreign_keys = OFF")
            c.execute("INSERT INTO tasks VALUES ('task-orphan', 'wf-does-not-exist', 'pending')")
            c.commit()
            c.close()

            snap_fk = snapshot_state_dir(root)
            res = compare_snapshots(snap_before, snap_fk, phase="upgrade")
            self.assertFalse(res["ok"])
            self.assertTrue(any("foreign_key_check" in e for e in res["errors"]), res["errors"])

            # Corrupt the B-tree page header and cell area on page 1 and verify integrity_check fails loudly.
            corrupt_root = Path(tmp) / "state-corrupt"
            _create_invented_from_state(corrupt_root)
            db_file = corrupt_root / "connectors" / "connectors.sqlite"
            raw = bytearray(db_file.read_bytes())
            for i in range(100, min(len(raw), 116)):
                raw[i] ^= 0xFF
            for i in range(max(116, len(raw) - 64), len(raw)):
                raw[i] ^= 0xFF
            db_file.write_bytes(bytes(raw))
            try:
                snap_corrupt = snapshot_state_dir(corrupt_root)
            except sqlite3.DatabaseError:
                pass
            else:
                res_corrupt = compare_snapshots(snap_before, snap_corrupt, phase="upgrade")
                self.assertFalse(res_corrupt["ok"])
                self.assertTrue(
                    any("integrity_check" in e for e in res_corrupt["errors"]),
                    res_corrupt["errors"],
                )

    def test_loud_failure_when_step_did_not_happen_or_secret_leaked(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "state"
            _create_invented_from_state(root)
            snap = snapshot_state_dir(root)
            live = _sample_live_state()

            # Valid setup passes.
            _assert_from_populated(live, snap, ("dummy_secret_xyz",))

            # Missing thread fails loudly.
            no_thread = copy.deepcopy(live)
            no_thread["thread"] = {}
            with self.assertRaises(RuntimeError):
                _assert_from_populated(no_thread, snap, ("dummy_secret_xyz",))

            # Missing dummy key in `to` fails loudly.
            a_missing_key = _sample_live_state(version="0.1.79", boots=2, role_id="orchestrator")
            a_missing_key["dummy_secret"]["provider_secret_present"] = False
            errs = compare_live_states(live, a_missing_key, expected_to_version="v0.1.79")
            self.assertTrue(any("dummy provider secret" in e for e in errs), errs)

            # A rewritten keychain item fails loudly.
            a_changed = _sample_live_state(version="0.1.79", boots=2, role_id="orchestrator")
            a_changed["dummy_secret"]["decision_key_status"] = "cdat=x mdat=y"
            errs = compare_live_states(live, a_changed, expected_to_version="v0.1.79")
            self.assertTrue(any("keychain item changed" in e for e in errs), errs)

            # Secret value leaked into state JSON fails loudly.
            a_leak = _sample_live_state(version="0.1.79", boots=2, role_id="orchestrator")
            a_leak["dummy_secret"]["provider_secret_status"] = "leaked dummy_secret_xyz"
            errs_leak = compare_live_states(
                live,
                a_leak,
                expected_to_version="v0.1.79",
                forbidden_substrings=("dummy_secret_xyz",),
            )
            self.assertTrue(any("SECRET LEAK" in e for e in errs_leak), errs_leak)

    def test_sha256sums_and_feed_validation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            f = d / BUNDLE_ASSET
            f.write_bytes(b"invented-bundle-bytes")
            digest = hashlib.sha256(b"invented-bundle-bytes").hexdigest()
            sums = d / "SHA256SUMS.txt"
            sums.write_text(f"{digest}  {BUNDLE_ASSET}\n", encoding="utf-8")

            verified = verify_sha256sums(sums, [f])
            self.assertEqual(verified[BUNDLE_ASSET], digest)

            # Tamper with file -> fails.
            f.write_bytes(b"tampered")
            with self.assertRaises(ValueError):
                verify_sha256sums(sums, [f])

            # Missing file entry -> fails.
            other = d / "other.tar.gz"
            other.write_bytes(b"x")
            with self.assertRaises(ValueError):
                verify_sha256sums(sums, [other])

        # Updater config + feed validation.
        conf = {
            "plugins": {
                "updater": {
                    "endpoints": ["https://github.com/Tam-ma/tamma-desktop/releases/latest/download/latest.json"],
                    "pubkey": base64.b64encode(b"untrusted comment: example").decode(),
                }
            }
        }
        ep, pk = extract_updater_config(conf)
        self.assertTrue(ep.endswith("/latest.json"))
        self.assertTrue(pk)

        good_feed = {
            "version": "0.1.79",
            "platforms": {
                "darwin-aarch64": {
                    "url": f"https://github.com/Tam-ma/tamma-desktop/releases/download/v0.1.79/{BUNDLE_ASSET}",
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZw==",
                }
            },
        }
        url, sig = validate_feed_payload(good_feed, expected_to_tag="v0.1.79")
        self.assertTrue(url.endswith(BUNDLE_ASSET))
        self.assertTrue(sig)

        wrong_ver = copy.deepcopy(good_feed)
        wrong_ver["version"] = "0.1.78"
        with self.assertRaises(ValueError):
            validate_feed_payload(wrong_ver, expected_to_tag="v0.1.79")

    def test_framed_unix_rpc_client_roundtrip(self) -> None:
        with tempfile.TemporaryDirectory(prefix="tu-rpc-", dir="/tmp") as tmp:
            sock_path = Path(tmp) / "mock.sock"
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(str(sock_path))
            srv.listen(1)

            def _serve() -> None:
                conn, _ = srv.accept()
                try:
                    for _ in range(3):
                        hdr = conn.recv(4)
                        if not hdr:
                            break
                        (length,) = struct.unpack(">I", hdr)
                        body = conn.recv(length)
                        assert body[0] == FRAME_KIND_JSON
                        req = json.loads(body[1:].decode("utf-8"))
                        if req["method"] == "daemon.hello":
                            assert req["params"]["user_session"]["secret"] == "abc123"
                            resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"ok": True}}
                        elif req["method"] == "test.ok":
                            # Send a notification before the real response to prove skipping works.
                            note = json.dumps({"jsonrpc": "2.0", "method": "events.delta", "params": {}}).encode()
                            conn.sendall(struct.pack(">IB", len(note) + 1, FRAME_KIND_JSON) + note)
                            resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"answer": 42}}
                        else:
                            resp = {
                                "jsonrpc": "2.0",
                                "id": req["id"],
                                "error": {"code": -32601, "message": "not found"},
                            }
                        raw = json.dumps(resp).encode()
                        conn.sendall(struct.pack(">IB", len(raw) + 1, FRAME_KIND_JSON) + raw)
                finally:
                    conn.close()
                    srv.close()

            t = threading.Thread(target=_serve, daemon=True)
            t.start()
            with DaemonClient(sock_path, user_session_secret="abc123", timeout=5.0) as client:
                self.assertEqual(client.hello_ack, {"ok": True})
                self.assertEqual(client.call("test.ok", {}), {"answer": 42})
                with self.assertRaises(RpcError):
                    client.call("test.missing", {})
            t.join(timeout=5.0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
