"""Tests for scripts/ci/prune-profraw.py, with a stand-in for llvm-profdata.

The stand-in fails the two ways the real tool does: a file that says BAD gets the truncated
profile's message and exit 1 ("no profile can be merged"), and a file it cannot read ends it
with SIGTRAP, as an unreadable profile ended the real one.
"""

import contextlib
import io
import os
import runpy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

prune = runpy.run_path(str(Path(__file__).with_name("prune-profraw.py")))

STAND_IN = """#!/bin/sh
# argv: merge -sparse FILE -o /dev/null
content=$(cat "$3") || kill -TRAP $$
case "$content" in
  *BAD*)
    echo "warning: $3: invalid instrumentation profile data (file header is corrupt)" >&2
    echo "error: no profile can be merged" >&2
    exit 1;;
esac
"""


class PruneProfraw(unittest.TestCase):
    def setUp(self):
        self.tmp = TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.profraw = root / "profraw"
        self.dropped = root / "dropped"
        self.profraw.mkdir()
        tool = root / "llvm-profdata"
        tool.write_text(STAND_IN)
        tool.chmod(0o755)
        patch = mock.patch.dict(os.environ, {"LLVM_PROFDATA": str(tool)})
        patch.start()
        self.addCleanup(patch.stop)

    def profiles(self, good, bad=()):
        for i in range(good):
            (self.profraw / f"tamma-desktop-{i}-1_0.profraw").write_text("ok")
        for name in bad:
            (self.profraw / name).write_text("BAD half a header")

    def run_prune(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = prune["main"](self.profraw, self.dropped)
        return code, out.getvalue()

    def kept(self):
        return sorted(p.name for p in self.profraw.glob("*.profraw"))

    def test_good_profiles_are_left_alone(self):
        self.profiles(good=50)
        code, out = self.run_prune()
        self.assertEqual(code, 0)
        self.assertEqual(len(self.kept()), 50)
        self.assertFalse(self.dropped.exists())
        self.assertIn("50 of 50 profiles are usable", out)

    def test_no_profiles_is_not_this_scripts_failure(self):
        self.assertEqual(self.run_prune()[0], 0)

    def test_one_truncated_profile_in_many_is_named_and_set_aside(self):
        self.profiles(good=150, bad=["tamma-desktop-65455-9_0.profraw"])
        code, out = self.run_prune()
        self.assertEqual(code, 0)
        self.assertNotIn("tamma-desktop-65455-9_0.profraw", self.kept())
        self.assertTrue((self.dropped / "tamma-desktop-65455-9_0.profraw").exists())
        self.assertEqual(len(self.kept()), 150)
        self.assertIn("dropped tamma-desktop-65455-9_0.profraw", out)
        self.assertIn("file header is corrupt", out)
        self.assertIn("17 bytes, mode -rw", out)
        self.assertIn("starts 42 41 44", out)  # "BAD"

    def test_two_in_three_hundred_are_tolerated(self):
        self.profiles(good=298, bad=[f"tamma-desktop-{n}-9_0.profraw" for n in range(2)])
        code, out = self.run_prune()
        self.assertEqual(code, 0)
        self.assertIn("Dropped 2 (at most 2 are tolerated)", out)
        self.assertEqual(len(self.kept()), 298)

    def test_three_in_three_hundred_fail_the_run_and_every_one_is_named(self):
        names = [f"tamma-desktop-{n}-9_0.profraw" for n in range(3)]
        self.profiles(good=297, bad=names)
        code, out = self.run_prune()
        self.assertEqual(code, 1)
        self.assertIn("::error::3 of 300 profiles were unusable (at most 2", out)
        for name in names:
            self.assertIn(f"dropped {name}", out)
        # Set aside, not deleted, for a look.
        self.assertEqual(len(list(self.dropped.glob("*.profraw"))), 3)
        self.assertEqual(len(self.kept()), 297)

    def test_a_small_run_tolerates_none(self):
        self.profiles(good=20, bad=["tamma-desktop-1-9_0.profraw"])
        code, out = self.run_prune()
        self.assertEqual(code, 1)
        self.assertIn("at most 0 are tolerated", out)

    @unittest.skipIf(os.geteuid() == 0, "root can read a file with no permissions")
    def test_a_profile_with_no_permissions_is_found_by_its_crash(self):
        self.profiles(good=150)
        locked = self.profraw / "tamma-desktop-777-9_0.profraw"
        locked.write_text("ok")
        locked.chmod(0)
        code, out = self.run_prune()
        self.assertEqual(code, 0)
        self.assertTrue((self.dropped / locked.name).exists())
        self.assertIn("killed by signal 5", out)
        self.assertIn("mode ----------", out)
        self.assertIn("unreadable", out)


if __name__ == "__main__":
    unittest.main()
