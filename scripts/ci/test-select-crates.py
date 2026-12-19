#!/usr/bin/env python3
"""Tests for select-crates.py: python3 -I scripts/ci/test-select-crates.py"""

import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("select_crates", HERE / "select-crates.py")
sc = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = sc  # @dataclass looks its module up there
spec.loader.exec_module(sc)


def write(root: Path, rel: str, text: str = "") -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


class Repo:
    """A small workspace: core <- providers <- daemon (providers is a dev-dependency of
    daemon), and leaf, which nothing uses. providers' tests read a fixture in core and a
    file in packages/; daemon walks up to the repository root."""

    def __init__(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        write(self.root, "crates/core/src/lib.rs", "pub fn f() {}")
        write(self.root, "crates/core/tests/fixtures/data.json", "{}")
        write(
            self.root,
            "crates/providers/src/lib.rs",
            'const A: &str = include_str!("../../core/tests/fixtures/data.json");',
        )
        write(
            self.root,
            "crates/providers/tests/t.rs",
            'fn p() { manifest.join("../../packages/proto/fixtures"); }',
        )
        write(self.root, "crates/daemon/src/lib.rs", 'fn r() { manifest.join("../.."); }')
        write(self.root, "crates/leaf/src/lib.rs", "")
        write(self.root, "packages/proto/fixtures/v.json", "{}")
        write(self.root, "apps/web/src/App.tsx", "")

        def pkg(name, deps):
            return {
                "id": f"{name} 0.1.0",
                "name": name,
                "manifest_path": str(self.root / "crates" / name / "Cargo.toml"),
                "dependencies": [{"name": d, "kind": k, "path": "x"} for d, k in deps],
            }

        self.metadata = {
            "workspace_members": [f"{n} 0.1.0" for n in ("core", "providers", "daemon", "leaf")],
            "packages": [
                pkg("core", [("serde", None)]),
                pkg("providers", [("core", None)]),
                pkg("daemon", [("providers", "dev")]),
                pkg("leaf", []),
            ],
        }

    def select(self, *changed: str) -> sc.Selection:
        members, dependents = sc.workspace(self.metadata, str(self.root))
        refs = sc.references(str(self.root), members)
        return sc.select(list(changed), members, dependents, refs)

    def main(self, event: str, changed: list[str], metadata=None) -> str:
        files = self.root / "changed.txt"
        files.write_text("\n".join(changed))
        meta = self.root / "meta.json"
        meta.write_text(json.dumps(self.metadata if metadata is None else metadata))
        out = self.root / "out.txt"
        out.write_text("")
        os.environ["GITHUB_OUTPUT"] = str(out)
        os.environ.pop("GITHUB_STEP_SUMMARY", None)
        try:
            sc.main(
                ["--event", event, "--root", str(self.root), "--changed-files", str(files),
                 "--metadata", str(meta)]
            )
        finally:
            del os.environ["GITHUB_OUTPUT"]
        return out.read_text()


class SelectTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)

    def test_a_leaf_crate_selects_only_itself(self):
        sel = self.repo.select("crates/leaf/src/lib.rs")
        self.assertEqual((sel.scope, sel.packages), ("some", ["leaf"]))

    def test_reverse_dependencies_close_over_dev_dependencies(self):
        sel = self.repo.select("crates/providers/src/lib.rs")
        self.assertEqual((sel.scope, sel.packages), ("some", ["daemon", "providers"]))

    def test_every_crate_affected_is_the_whole_workspace(self):
        sel = self.repo.select("crates/core/src/lib.rs", "crates/leaf/src/lib.rs")
        self.assertEqual(sel.scope, "all")

    def test_a_file_another_crate_reads_selects_that_crate(self):
        sel = self.repo.select("crates/core/tests/fixtures/data.json", "crates/leaf/src/lib.rs")
        # core owns it, providers reads it, daemon depends on providers: with leaf that is all.
        self.assertEqual(sel.scope, "all")
        sel = self.repo.select("packages/proto/fixtures/v.json")
        self.assertEqual((sel.scope, sel.packages), ("some", ["daemon", "providers"]))
        self.assertIn("named by providers", sel.reasons[0])

    def test_a_walk_up_to_the_root_is_not_a_read_of_everything(self):
        sel = self.repo.select("crates/leaf/src/lib.rs")
        self.assertNotIn("daemon", sel.packages)

    def test_a_file_without_rust_tests_selects_nothing(self):
        sel = self.repo.select("apps/web/src/App.tsx", "README.md", "docs/guide/x.md")
        self.assertEqual((sel.scope, sel.packages), ("none", []))

    def test_shared_rust_inputs_test_the_whole_workspace(self):
        for path in [
            "Cargo.toml",
            "Cargo.lock",
            "crates/leaf/Cargo.toml",
            ".cargo/config.toml",
            "rust-toolchain.toml",
            ".config/nextest.toml",
            ".github/workflows/ci-and-security.yml",
            "docs/spec/secret-paths.v1.json",
            "build-support/windows_resources.rs",
            "scripts/ci/select-crates.py",
        ]:
            with self.subTest(path=path):
                self.assertEqual(self.repo.select("crates/leaf/src/lib.rs", path).scope, "all")

    def test_an_unattributed_file_tests_the_whole_workspace(self):
        for path in ["Makefile", "crates/README.txt", "tools/gen.rs"]:
            with self.subTest(path=path):
                sel = self.repo.select(path)
                self.assertEqual(sel.scope, "all")
                self.assertIn("not attributed", sel.reasons[0])

    def test_main_writes_the_outputs(self):
        out = self.repo.main("pull_request", ["crates/providers/src/lib.rs"])
        self.assertEqual(out, "scope=some\npackages=daemon providers\n")

    def test_pushes_and_manual_runs_test_the_whole_workspace(self):
        for event in ["push", "workflow_dispatch"]:
            with self.subTest(event=event):
                out = self.repo.main(event, ["crates/leaf/src/lib.rs"])
                self.assertEqual(out, "scope=all\npackages=\n")

    def test_an_error_fails_closed(self):
        out = self.repo.main("pull_request", ["crates/leaf/src/lib.rs"], metadata={"nope": 1})
        self.assertEqual(out, "scope=all\npackages=\n")
        empty = {"workspace_members": [], "packages": []}
        out = self.repo.main("pull_request", ["crates/leaf/src/lib.rs"], metadata=empty)
        self.assertEqual(out, "scope=all\npackages=\n")


if __name__ == "__main__":
    unittest.main()
