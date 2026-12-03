"""Tests for scripts/sync-saas-prompts.py (offline: a local folder stands in for Tam-ma/tamma)."""

import contextlib
import io
import runpy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

sync = runpy.run_path(str(Path(__file__).with_name("sync-saas-prompts.py")))

COMMIT_A = "a" * 40
COMMIT_B = "b" * 40
ACTION = "---\nvariables: role, workItemJson\nenableTools: true\nmaxTokens: 4096\nversion: 1\n---\nYou are a {{role}}.\n"
SYSTEM = "---\nversion: 1\n---\nYou are an expert.\n"


def upstream(root: Path, extra: dict[str, str] | None = None) -> Path:
    files = {
        "developer/_system.md": SYSTEM,
        "developer/implement-feature.md": ACTION,
        "tester/_system.md": SYSTEM,
        "tester/write-tests.md": ACTION,
        **(extra or {}),
    }
    for rel, body in files.items():
        (root / rel).parent.mkdir(parents=True, exist_ok=True)
        (root / rel).write_text(body)
    return root


def quiet(fn, *args):
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        return fn(*args)


class SyncTest(unittest.TestCase):
    def setUp(self):
        self.tmp = TemporaryDirectory()
        base = Path(self.tmp.name)
        self.src = upstream(base / "src")
        self.vendor = base / "vendor"
        self.vendor.mkdir()

    def tearDown(self):
        self.tmp.cleanup()

    def run_main(self, *args):
        return quiet(sync["main"], [*args, "--vendor-dir", str(self.vendor)])

    def test_sync_writes_files_lock_and_manifest(self):
        self.assertEqual(self.run_main("sync", COMMIT_A, "--source", str(self.src)), 0)
        self.assertEqual((self.vendor / "roles/developer/implement-feature.md").read_text(), ACTION)
        lock = sync["read_lock"](self.vendor)
        self.assertEqual(lock["commit"], COMMIT_A)
        self.assertEqual(lock["files"], "4")
        self.assertEqual(sync["check"](self.vendor, False, self.src), [])
        self.assertEqual(self.run_main("check", "--source", str(self.src)), 0)

    def test_repin_is_one_command(self):
        self.run_main("sync", COMMIT_A, "--source", str(self.src))
        (self.src / "developer/implement-feature.md").write_text(ACTION + "Smallest change.\n")
        (self.src / "tester/write-tests.md").unlink()
        self.assertEqual(self.run_main("sync", COMMIT_B, "--source", str(self.src)), 0)
        self.assertEqual(sync["read_lock"](self.vendor)["commit"], COMMIT_B)
        self.assertFalse((self.vendor / "roles/tester/write-tests.md").exists())
        self.assertEqual(self.run_main("check", "--source", str(self.src)), 0)

    def test_changed_file_fails_the_check(self):
        self.run_main("sync", COMMIT_A, "--source", str(self.src))
        (self.vendor / "roles/developer/implement-feature.md").write_text(ACTION + "local edit\n")
        problems = sync["check"](self.vendor, False, None)
        self.assertIn("changed: roles/developer/implement-feature.md (vs saas-prompts.sha256)", problems)
        self.assertEqual(self.run_main("check"), 1)

    def test_changed_file_fails_even_with_a_regenerated_manifest(self):
        self.run_main("sync", COMMIT_A, "--source", str(self.src))
        edited = self.vendor / "roles/tester/write-tests.md"
        edited.write_text(ACTION + "local edit\n")
        files = sync["vendored"](self.vendor)
        (self.vendor / "saas-prompts.sha256").write_text(sync["manifest_text"](files))
        (self.vendor / "saas-prompts.lock").write_text(sync["lock_text"](COMMIT_A, files))
        # The manifest now agrees, but the pinned commit does not.
        problems = sync["check"](self.vendor, False, self.src)
        self.assertIn("changed: roles/tester/write-tests.md (vs pinned source)", problems)

    def test_added_and_removed_files_fail_the_check(self):
        self.run_main("sync", COMMIT_A, "--source", str(self.src))
        (self.vendor / "roles/developer/extra.md").write_text(ACTION)
        (self.vendor / "roles/tester/_system.md").unlink()
        problems = sync["check"](self.vendor, False, None)
        self.assertIn("extra: roles/developer/extra.md (vs saas-prompts.sha256)", problems)
        self.assertIn("missing: roles/tester/_system.md (vs saas-prompts.sha256)", problems)

    def test_secret_like_content_is_refused(self):
        upstream(self.src, {"developer/leak.md": ACTION + "see /" + "Users/someone/notes and ghp_" + "x" * 30 + "\n"})
        self.assertEqual(self.run_main("sync", COMMIT_A, "--source", str(self.src)), 2)
        self.assertFalse((self.vendor / "roles").exists())
        hits = sync["scan"](sync["collect"](self.src))
        self.assertTrue(any("personal macOS path" in h for h in hits))
        self.assertTrue(any("GitHub token" in h for h in hits))

    def test_layout_is_checked(self):
        (self.src / "developer/_system.md").unlink()
        with self.assertRaises(sync["SyncError"]):
            sync["collect"](self.src)

    def test_repository_copy_matches_its_manifest(self):
        vendor = Path(__file__).resolve().parent.parent / "crates/tamma-threads/prompts"
        self.assertEqual(sync["check"](vendor, False, None), [])


if __name__ == "__main__":
    unittest.main()
