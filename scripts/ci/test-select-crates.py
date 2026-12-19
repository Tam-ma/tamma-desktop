#!/usr/bin/env python3
"""Tests for select-crates.py: python3 -I scripts/ci/test-select-crates.py"""

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
spec = importlib.util.spec_from_file_location("select_crates", HERE / "select-crates.py")
sc = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = sc  # @dataclass looks its module up there
spec.loader.exec_module(sc)

TOPS = {"crates", "apps", "packages", "docs"}


def write(root: Path, rel: str, text: str = "") -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


class Repo:
    """A small workspace: core <- providers <- daemon (providers is a dev-dependency of
    daemon), leaf, which nothing uses, and scanner, whose tests read every crate's source.
    providers compiles in a fixture of core's and reads a file in packages/ when its tests
    run; daemon walks up to the repository root."""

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
        write(
            self.root,
            "crates/scanner/tests/scan.rs",
            'fn repo_root() -> PathBuf { manifest.join("../..") }\n'
            'const ROOTS: &[&str] = &["crates", "apps/web/src"];',
        )
        write(self.root, "packages/proto/fixtures/v.json", "{}")
        write(self.root, "apps/web/src/App.tsx", "")
        write(self.root, "apps/mobile/App.swift", "")

        def pkg(name, deps):
            return {
                "id": f"{name} 0.1.0",
                "name": name,
                "manifest_path": str(self.root / "crates" / name / "Cargo.toml"),
                "dependencies": [{"name": d, "kind": k, "path": "x"} for d, k in deps],
            }

        names = ("core", "providers", "daemon", "leaf", "scanner")
        self.metadata = {
            "workspace_members": [f"{n} 0.1.0" for n in names],
            "packages": [
                pkg("core", [("serde", None)]),
                pkg("providers", [("core", None)]),
                pkg("daemon", [("providers", "dev")]),
                pkg("leaf", []),
                pkg("scanner", [("leaf", None)]),
            ],
        }

    def select(self, *changed: str) -> sc.Selection:
        members, dependents = sc.workspace(self.metadata, str(self.root))
        refs = sc.references(str(self.root), members)
        return sc.select(list(changed), members, dependents, refs)

    def main(self, event: str, changed, metadata=None, extra=()) -> str:
        args = ["--event", event, "--root", str(self.root)]
        if changed is not None:
            files = self.root / "changed.txt"
            files.write_text("\n".join(changed))
            args += ["--changed-files", str(files)]
        meta = self.root / "meta.json"
        meta.write_text(json.dumps(self.metadata if metadata is None else metadata))
        out = self.root / "out.txt"
        out.write_text("")
        os.environ["GITHUB_OUTPUT"] = str(out)
        os.environ.pop("GITHUB_STEP_SUMMARY", None)
        try:
            sc.main(args + ["--metadata", str(meta), *extra])
        finally:
            del os.environ["GITHUB_OUTPUT"]
        return out.read_text()


class SelectTests(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)

    def test_a_crate_selects_itself_and_whole_tree_readers(self):
        sel = self.repo.select("crates/daemon/src/lib.rs")
        self.assertEqual((sel.scope, sel.packages), ("some", ["daemon", "scanner"]))

    def test_reverse_dependencies_close_over_dev_dependencies(self):
        sel = self.repo.select("crates/providers/src/lib.rs")
        self.assertEqual(sel.packages, ["daemon", "providers", "scanner"])

    def test_every_crate_affected_is_the_whole_workspace(self):
        sel = self.repo.select("crates/core/src/lib.rs", "crates/leaf/src/lib.rs")
        self.assertEqual(sel.scope, "all")

    def test_a_compiled_in_file_changes_the_compiling_crate_and_its_dependents(self):
        sel = self.repo.select("crates/core/tests/fixtures/data.json")
        self.assertEqual(sel.packages, ["core", "daemon", "providers", "scanner"])
        self.assertIn("compiled into providers", sel.reasons[0])

    def test_a_file_read_at_test_time_selects_the_reader_but_not_its_dependents(self):
        sel = self.repo.select("packages/proto/fixtures/v.json")
        self.assertEqual((sel.scope, sel.packages), ("some", ["providers"]))
        self.assertIn("read by the tests of providers", sel.reasons[0])

    def test_a_whole_tree_reader_is_selected_for_any_change_under_it(self):
        # Like tamma-store's source scans (ROOTS = ["crates", ...]): a change in any crate
        # selects the scanner, and its dependents only if its own code changed.
        sel = self.repo.select("crates/leaf/src/lib.rs")
        self.assertEqual(sel.packages, ["leaf", "scanner"])
        sel = self.repo.select("apps/web/src/App.tsx")
        self.assertEqual(sel.packages, ["scanner"])

    def test_a_walk_up_to_the_root_is_not_a_read_of_everything(self):
        self.assertNotIn("daemon", self.repo.select("crates/leaf/src/lib.rs").packages)

    def test_a_file_without_rust_tests_selects_nothing(self):
        sel = self.repo.select("apps/mobile/App.swift", "README.md", "docs/guide/x.md")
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
            ".gitattributes",
            "docs/spec/secret-paths.v1.json",
            "build-support/windows_resources.rs",
            "scripts/ci/select-crates.py",
        ]:
            with self.subTest(path=path):
                self.assertEqual(self.repo.select("crates/leaf/src/lib.rs", path).scope, "all")

    def test_an_unattributed_file_tests_the_whole_workspace(self):
        for path in ["Makefile", "tools/gen.rs", "bin/run"]:
            with self.subTest(path=path):
                sel = self.repo.select(path)
                self.assertEqual(sel.scope, "all")
                self.assertIn("not attributed", sel.reasons[0])

    def test_no_changed_files_tests_the_whole_workspace(self):
        self.assertEqual(self.repo.select().scope, "all")
        self.assertEqual(self.repo.main("pull_request", []), "scope=all\npackages=\n")

    def test_main_writes_the_outputs(self):
        out = self.repo.main("pull_request", ["crates/providers/src/lib.rs"])
        self.assertEqual(out, "scope=some\npackages=daemon providers scanner\n")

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
        # A diff git can't make (here: no repository, as with a shallow checkout).
        out = self.repo.main("pull_request", None, extra=["--base", "a", "--head", "b"])
        self.assertEqual(out, "scope=all\npackages=\n")


class LiteralPathTests(unittest.TestCase):
    """Paths are read from raw text, so string parsing can't lose them."""

    # A walk to the repository root, so top-level names in the same file count.
    ROOT = 'let root = manifest.join("../..");\n'

    def paths(self, text: str, file_dir="crates/x/src") -> set:
        return set(sc.literal_paths(text, file_dir, "crates/x", TOPS))

    def test_a_quote_char_literal_earlier_on_the_line(self):
        self.assertIn(
            "packages/p/f.json", self.paths("""let q = '"'; read("../../packages/p/f.json");""")
        )

    def test_a_multi_line_string_ending_earlier_on_the_line(self):
        text = 'let s = "a\nb"; read("../../packages/p/f.json");'
        self.assertIn("packages/p/f.json", self.paths(text))

    def test_a_format_template(self):
        self.assertIn("packages/p", self.paths(self.ROOT + 'format!("{}/packages/p/{name}.json", root)'))

    def test_joined_pieces(self):
        self.assertIn("packages", self.paths(self.ROOT + 'root.join("packages").join("p")'))

    def test_a_raw_string_with_backslashes(self):
        self.assertIn("packages/p/f.json", self.paths(r'read(r"..\..\packages\p\f.json")'))

    def test_escaped_backslashes(self):
        self.assertIn("packages/p/f.json", self.paths(r'read("..\\..\\packages\\p\\f.json")'))

    def test_split_concat(self):
        text = 'concat!(env!("CARGO_MANIFEST_DIR"), "/../../", "docs/stories/a.md")'
        self.assertIn("docs/stories/a.md", self.paths(text))

    def test_a_walk_up_alone_names_nothing(self):
        self.assertEqual(self.paths('manifest.join("../..")'), set())

    def test_a_join_chain_up_to_a_sibling_crate(self):
        text = 'manifest.join("..").join("tamma-y").join("src/lib.rs")'
        self.assertIn("crates/tamma-y/src/lib.rs", self.paths(text))

    def test_a_root_file(self):
        found = sc.literal_paths(
            'repo_root().join("package.json")', "crates/x/tests", "crates/x", {"package.json"}
        )
        self.assertEqual(found, {"package.json"})

    def test_top_level_names_without_a_walk_to_the_root_are_a_temporary_project(self):
        # `repo.join("package.json")` in a test's own repository, as in tammad's sec816_gap.
        text = 'let repo = tempdir(); write(repo.join("package.json"), "{}"); repo.join("docs/epics");'
        self.assertEqual(self.paths(text), set())

    def test_each_walk_to_the_root_makes_top_level_names_count(self):
        for walk in [
            'manifest.join("../..");',
            'manifest.join("..").join("..");',
            'Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent();',
            'source_scan::repo_root();',
        ]:
            with self.subTest(walk=walk):
                self.assertIn("docs/epics", self.paths(walk + ' x.join("docs/epics");'))

    def test_paths_built_from_parent_calls_are_not_seen(self):
        # The documented limit: no string names the folder.
        self.assertEqual(self.paths("manifest.parent().unwrap().join(name)"), set())


class CompiledInTests(unittest.TestCase):
    """Whether a path a crate names can change its own code is decided by where the naming
    file is, not by the macro around the path."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)

    def refs(self):
        members, _ = sc.workspace(self.repo.metadata, str(self.repo.root))
        return sc.references(str(self.repo.root), members)["leaf"]

    def test_src_and_build_scripts_compile_in_and_tests_do_not(self):
        for rel, expected in [
            ("src/a.rs", True),
            ("src/deep/mod.rs", True),
            ("build.rs", True),
            ("tests/a.rs", False),
            ("tests/common/mod.rs", False),
            ("benches/b.rs", False),
            ("examples/e.rs", False),
        ]:
            with self.subTest(rel=rel):
                self.assertIs(sc.compiled_in(f"crates/leaf/{rel}", "crates/leaf"), expected)

    def test_any_form_in_src_counts_as_compiled_in(self):
        root = self.repo.root
        write(
            root,
            "crates/leaf/src/lib.rs",
            "fn a() {\n"
            "                let s = include_str!(\n"
            "                    // the recorded corpus\n"
            '                    "../../../packages/proto/fixtures/v.json"\n'
            "                );\n"
            '    fixture!("../../../docs/stories/s.md");\n'
            "}\n"
            '#[path = "../../core/src/lib.rs"]\nmod shared;\n',
        )
        refs = self.refs()
        for path in ["packages/proto/fixtures/v.json", "docs/stories/s.md", "crates/core/src/lib.rs"]:
            with self.subTest(path=path):
                self.assertTrue(refs[path])

    def test_a_read_in_tests_is_not_compiled_in(self):
        write(self.repo.root, "crates/leaf/tests/t.rs", 'include_str!("../../../docs/a.md");')
        self.assertFalse(self.refs()["docs/a.md"])


class ThisRepoTests(unittest.TestCase):
    """The rules against this repository's own crates."""

    @classmethod
    def setUpClass(cls):
        metadata = json.loads(
            subprocess.run(
                ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
                cwd=REPO,
                check=True,
                capture_output=True,
                text=True,
            ).stdout
        )
        cls.members, cls.dependents = sc.workspace(metadata, str(REPO))
        cls.refs = sc.references(str(REPO), cls.members)

    def select(self, *changed):
        return sc.select(list(changed), self.members, self.dependents, self.refs)

    def test_tamma_store_scans_every_crate(self):
        # tamma-store/tests/source_scan: act_sites and event_store_forever read every crate's
        # production source, so an emit site added anywhere must run them.
        for path in ["crates/tamma-providers/src/hub.rs", "crates/tamma-cli/src/main.rs"]:
            with self.subTest(path=path):
                self.assertIn("tamma-store", self.select(path).packages)



if __name__ == "__main__":
    unittest.main()
