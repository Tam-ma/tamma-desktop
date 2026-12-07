"""Tests for scripts/unread-shell.py, over a small event store built here."""

import contextlib
import io
import json
import runpy
import sqlite3
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

watch = runpy.run_path(str(Path(__file__).with_name("unread-shell.py")))

SCHEMA = """
CREATE TABLE dcb_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    type TEXT NOT NULL,
    payload TEXT NOT NULL
);
"""


def audit(action, parts=None, decider="rules", run="wf-1"):
    d = {
        "actionId": action,
        "decider": decider,
        "decisionKind": "tool_approval",
        "runId": run,
    }
    if parts is not None:
        d["shape"] = {"app": "shell", "parts": parts}
    return ("DECISION.AUDIT.MADE", d)


def asked(tool, run="wf-1"):
    return (
        "PROVIDER_RUN.TURN.STREAMED",
        {"workflowId": run, "event": {"type": "approval_requested", "tool_name": tool}},
    )


def part(command, action, reason="map", sub=None):
    p = {"command": command, "action_id": action, "level": 1, "reason": reason}
    if sub:
        p["subcommand"] = sub
    return p


def store(root: Path, events) -> Path:
    path = root / "tamma.db"
    con = sqlite3.connect(path)
    con.executescript(SCHEMA)
    con.executemany(
        "INSERT INTO dcb_events (type, payload) VALUES (?, ?)",
        [(t, json.dumps(p)) for t, p in events],
    )
    con.commit()
    con.close()
    return path


def run(*args):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        code = watch["main"](list(args))
    return code, out.getvalue()


class UnreadShellTest(unittest.TestCase):
    def test_counts_watched_decisions_by_shape(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            store(
                root,
                [
                    # Read and decided by a rule: not watched.
                    audit("fs.read", [part("ls", "fs.read"), part("git", "git.read", sub="log")]),
                    # Watched by the whole decision, twice with one shape.
                    audit("shell.run", [part("perl", "shell.run", "map.unlisted_option")]),
                    audit("shell.run", [part("perl", "shell.run", "map.unlisted_option")]),
                    audit("shell.invalid", [part("<invalid>", "shell.invalid", "syntax: x")]),
                    # Watched by one part only.
                    audit("fs.write", [part("cat", "fs.write"), part("<size>", "shell.oversize")]),
                    # A person's answer to the same request is not counted again.
                    audit("shell.run", [part("perl", "shell.run")], decider="user"),
                    # No shape: named by the request that follows, and kept only for a shell.
                    audit("unknown"),
                    asked("Bash"),
                    audit("unknown", run="wf-2"),
                    asked("Read", run="wf-2"),
                ],
            )
            code, out = run("--json", tmp)
            self.assertEqual(code, 0)
            d = json.loads(out)
            self.assertEqual(d["shell_decisions"], 6)
            self.assertEqual(
                d["watched"],
                {"shell.run": 2, "shell.invalid": 1, "fs.write": 1, "unknown": 1},
            )
            shapes = {(s["action"], s["shape"]): s["count"] for s in d["shapes"]}
            self.assertEqual(shapes[("shell.run", "perl=shell.run(map.unlisted_option)")], 2)
            self.assertEqual(shapes[("fs.write", "cat ; <size>=shell.oversize(map)")], 1)
            self.assertEqual(shapes[("unknown", "(no shape recorded; tool Bash)")], 1)

    def test_fail_on_holds_a_release_back(self):
        with TemporaryDirectory() as tmp:
            store(Path(tmp), [audit("unknown"), asked("Bash")])
            self.assertEqual(run("--fail-on", "unknown,shell.invalid", tmp)[0], 1)
            self.assertEqual(run("--fail-on", "shell.invalid", tmp)[0], 0)
            self.assertEqual(run(tmp)[0], 0)

    def test_a_missing_store_is_an_error(self):
        with TemporaryDirectory() as tmp:
            self.assertEqual(run(str(Path(tmp) / "nope.db"))[0], 2)

    def test_the_store_is_opened_read_only(self):
        with TemporaryDirectory() as tmp:
            path = store(Path(tmp), [])
            con = watch["open_read_only"](path)
            with self.assertRaises(sqlite3.OperationalError):
                con.execute("INSERT INTO dcb_events (type, payload) VALUES ('x', '{}')")
            con.close()


if __name__ == "__main__":
    unittest.main()
