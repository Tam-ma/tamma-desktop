#!/usr/bin/env python3
"""Tests for select-crates.py: python3 -I scripts/ci/test-select-crates.py"""

import contextlib
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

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
    daemon), leaf <- scanner, and scanner, whose tests read every crate's source. providers
    compiles in a fixture of core's and reads a file in packages/ when its tests run; daemon
    walks up to the repository root. The build's dep-info (cargo's JSON messages and a .d file
    per unit) is written beside it, as `cargo check --all-targets` leaves it."""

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

        self.out = tempfile.TemporaryDirectory()
        self.unit_files = Path(self.out.name) / "units.json"
        # (crate, target kind, test profile, files as rustc lists them)
        self.units = [
            ("core", "lib", False, ["crates/core/src/lib.rs"]),
            ("core", "lib", True, ["crates/core/src/lib.rs"]),
            (
                "providers",
                "lib",
                False,
                ["crates/providers/src/lib.rs", "crates/providers/src/../../core/tests/fixtures/data.json"],
            ),
            ("providers", "test", True, ["crates/providers/tests/t.rs"]),
            ("daemon", "lib", False, ["crates/daemon/src/lib.rs"]),
            ("leaf", "lib", False, ["crates/leaf/src/lib.rs"]),
            ("scanner", "test", True, ["crates/scanner/tests/scan.rs"]),
        ]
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

    def write_units(self) -> str:
        """cargo's compiler-artifact messages for self.units, and each unit's .d file."""
        deps = Path(self.out.name) / "debug" / "deps"
        deps.mkdir(parents=True, exist_ok=True)
        lines = ["not JSON: a line cargo or a wrapper printed"]
        # A dependency from the registry: not a workspace crate, so not read.
        lines.append(json.dumps({
            "reason": "compiler-artifact",
            "package_id": "registry+https://github.com/rust-lang/crates.io-index#serde@1.0.0",
            "manifest_path": "/registry/src/serde-1.0.0/Cargo.toml",
            "target": {"kind": ["lib"], "name": "serde"},
            "profile": {"test": False},
            "filenames": [str(deps / "libserde-none.rmeta")],
            "fresh": True,
        }))
        for i, (crate, kind, test, files) in enumerate(self.units):
            stem = f"{crate}_{kind}-{i:04x}"
            rule = " ".join(f.replace(" ", "\\ ") for f in files)
            body = "".join(f"{f.replace(' ', chr(92) + ' ')}:\n" for f in files)
            (deps / f"{stem}.d").write_text(f"{deps / stem}.d: {rule}\n\n{body}")
            message = {
                "reason": "compiler-artifact",
                "package_id": f"{crate} 0.1.0",
                "manifest_path": str(self.root / "crates" / crate / "Cargo.toml"),
                "target": {"kind": [kind], "name": crate},
                "profile": {"test": test},
                "filenames": [str(deps / f"lib{stem}.rmeta")],
                "fresh": False,
            }
            lines.append(json.dumps(message))
        lines.append(json.dumps({"reason": "build-finished", "success": True}))
        self.unit_files.write_text("\n".join(lines) + "\n")
        return str(self.unit_files)

    def select(self, *changed: str) -> sc.Selection:
        members, dependents = sc.workspace(self.metadata, str(self.root))
        refs = sc.references(str(self.root), members)
        inputs = sc.dep_info(self.write_units(), str(self.root), members)
        return sc.select(list(changed), members, dependents, refs, inputs)

    def main(self, event: str, changed, metadata=None, extra=(), units=True) -> str:
        args = ["--event", event, "--root", str(self.root)]
        if units:
            args += ["--units", self.write_units()]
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
        self.addCleanup(self.repo.out.cleanup)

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
    ROOT = 'let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");\n'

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
            'Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");',
            'Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");',
            'Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent();',
            'source_scan::repo_root();',
        ]:
            with self.subTest(walk=walk):
                self.assertIn("docs/epics", self.paths(walk + ' x.join("docs/epics");'))

    def test_paths_built_from_parent_calls_are_not_seen(self):
        # The documented limit: no string names the folder.
        self.assertEqual(self.paths("manifest.parent().unwrap().join(name)"), set())


class DepInfoTests(unittest.TestCase):
    """What a crate compiles in comes from dep-info; the text scan finds only what its tests
    read at run time, which selects that crate alone."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def unit(self, crate, kind, test, *files):
        self.repo.units.append((crate, kind, test, [f"crates/{crate}/src/lib.rs", *files]))

    def test_a_lib_input_the_scan_cannot_read_changes_the_crate_and_its_dependents(self):
        # The path is split across concat! pieces in a macro: only the compiler knows it.
        write(
            self.repo.root,
            "crates/leaf/src/lib.rs",
            'macro_rules! fx { ($n:literal) => { include_str!(concat!("../../../pack", "ages/", $n)) } }\n'
            'const V: &str = fx!("proto/fixtures/v.json");',
        )
        self.unit("leaf", "lib", False, "crates/leaf/src/../../../packages/proto/fixtures/v.json")
        sel = self.repo.select("packages/proto/fixtures/v.json")
        # leaf compiles it in (and scanner depends on leaf); providers' tests read it.
        self.assertEqual(sel.packages, ["leaf", "providers", "scanner"])
        self.assertIn("compiled into leaf", sel.reasons[0])

    def test_a_file_only_test_targets_compile_in_selects_that_crate_alone(self):
        # A fixture in a #[cfg(test)] module: in the lib's test build, not in the lib.
        self.unit("leaf", "lib", True, "crates/leaf/src/../../../docs/fixtures/x.md")
        sel = self.repo.select("docs/fixtures/x.md")
        self.assertEqual((sel.scope, sel.packages), ("some", ["leaf"]))
        self.assertIn("compiled into the tests of leaf", sel.reasons[0])

    def test_a_path_named_in_src_is_read_at_run_time_not_compiled_in(self):
        write(self.repo.root, "docs/guide/x.md")
        write(
            self.repo.root,
            "crates/leaf/src/lib.rs",
            '#[cfg(test)]\nmod t {\n    fn f() { let root = Path::new(env!("CARGO_MANIFEST_DIR"))'
            '.join("../.."); read(root.join("docs/guide/x.md")); }\n}\n',
        )
        sel = self.repo.select("docs/guide/x.md")
        self.assertEqual((sel.scope, sel.packages), ("some", ["leaf"]))
        self.assertIn("read by the tests of leaf", sel.reasons[0])

    def test_a_tests_own_project_paths_are_not_repository_reads(self):
        # As in tamma-workflows' completion.rs, spec_docs.rs and visual_verify.rs (#913, #893):
        # "../" path-escape cases stay inside the crate, so they don't reach the root, and the
        # top-level names next to them belong to the test's temporary project. "../.." alone
        # is a path-escape case too, unless the file starts from CARGO_MANIFEST_DIR.
        write(self.repo.root, "docs/trail/a.md")
        write(
            self.repo.root,
            "crates/leaf/src/lib.rs",
            '#[cfg(test)]\nmod t {\n    fn f() { escape(project, "../"); escape(project, "../src/app.js");\n'
            '        escape(project, "../.."); escape(project, "../../etc"); let p = parent(&x);\n'
            '        write(project.join("docs/trail/a.md")); write(project.join("apps/web/x.ts")); '
            'let k = ["docs", "apps"]; }\n}\n',
        )
        sel = self.repo.select("docs/trail/a.md", "apps/mobile/App.swift")
        self.assertEqual((sel.scope, sel.packages), ("none", []))

    def test_a_build_script_read_changes_the_crate(self):
        write(self.repo.root, "crates/leaf/build.rs", 'fn main() { read("../../packages/gen/x.json"); }')
        self.assertEqual(self.repo.select("packages/gen/x.json").packages, ["leaf", "scanner"])

    def test_dep_info_lists_files_in_the_repository(self):
        d = Path(self.repo.out.name) / "x.d"
        root = os.path.realpath(self.repo.root)
        d.write_text(
            f"{root}/target/debug/deps/x.d: crates/a/src/lib.rs\n\n"
            "# env-dep:CARGO_MANIFEST_DIR=/x\n"
            "crates/a/src/lib.rs:\n"
            "crates/a/src/../../../docs/with\\ space.md:\n"
            f"{root}/packages/abs.json:\n"
            f"{root}/target/debug/build/a-1/out/gen.rs:\n"
            "/registry/src/serde-1.0/src/lib.rs:\n"
            "crates\\a\\src\\win.rs:\n"
        )
        self.assertEqual(
            sc.dep_info_paths(str(d), root),
            {"crates/a/src/lib.rs", "docs/with space.md", "packages/abs.json", "crates/a/src/win.rs"},
        )

    def test_the_dep_info_file_beside_each_kind_of_output(self):
        out = Path(self.repo.out.name)
        (out / "p-3").mkdir()
        for name in ["x-1.d", "y-2.d", "p-3/build_script_build-3.d", "p-3/build_script_build-3"]:
            (out / name).write_text("")
        for outputs, expected in [
            ([str(out / "libx-1.rmeta")], "x-1.d"),
            ([str(out / "y-2.exe"), str(out / "y-2.pdb")], "y-2.d"),
            ([str(out / "p-3" / "build-script-build")], "p-3/build_script_build-3.d"),
        ]:
            with self.subTest(outputs=outputs):
                self.assertEqual(sc.dep_info_file(outputs), str(out / expected))
        with self.assertRaises(ValueError):
            sc.dep_info_file([str(out / "libz-4.rmeta")])

    def test_no_dep_info_tests_the_whole_workspace(self):
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            out = self.repo.main("pull_request", ["crates/leaf/src/lib.rs"], units=False)
        self.assertEqual(out, "scope=all\npackages=\n")
        # Said as such, not as a failed selection.
        self.assertIn("no dep-info (--units) from the build", printed.getvalue())
        self.assertNotIn("selection failed", printed.getvalue())

    def test_dep_info_silent_about_a_crate_tests_the_whole_workspace(self):
        self.repo.units = [u for u in self.repo.units if u[0] != "scanner"]
        out = self.repo.main("pull_request", ["crates/leaf/src/lib.rs"])
        self.assertEqual(out, "scope=all\npackages=\n")

    def test_a_missing_dep_info_file_tests_the_whole_workspace(self):
        self.repo.write_units()
        orig = self.repo.write_units
        self.repo.write_units = lambda: (
            [p.unlink() for p in (Path(self.repo.out.name) / "debug" / "deps").glob("leaf*.d")],
            str(self.repo.unit_files),
        )[1]
        self.addCleanup(setattr, self.repo, "write_units", orig)
        out = self.repo.main("pull_request", ["crates/leaf/src/lib.rs"])
        self.assertEqual(out, "scope=all\npackages=\n")


class DocsSpecTests(unittest.TestCase):
    """docs/spec selects the crates whose tests read it, not the whole workspace."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def test_a_docs_spec_change_selects_its_readers_alone(self):
        with mock.patch.object(sc, "DOCS_SPEC_READERS", {"leaf": "tests/spec.rs"}):
            sel = self.repo.select("docs/spec/secret-paths.v1.json", "docs/spec/NEW.md")
        # leaf's tests read it; scanner only depends on leaf.
        self.assertEqual((sel.scope, sel.packages), ("some", ["leaf"]))
        self.assertIn("docs/spec, read by the tests of leaf", sel.reasons[0])

    def test_a_listed_reader_that_is_not_a_crate_fails_open(self):
        with mock.patch.object(sc, "DOCS_SPEC_READERS", {"gone": "tests/spec.rs"}):
            out = self.repo.main("pull_request", ["docs/spec/a.json"])
        self.assertEqual(out, "scope=all\npackages=\n")

    def test_the_guard_finds_each_way_of_naming_docs_spec(self):
        members, _ = sc.workspace(self.repo.metadata, str(self.repo.root))
        root = self.repo.root
        write(root, "crates/core/tests/a.rs", "// docs/spec/ACT-EVENTS.md describes it\n//! docs/spec too")
        write(root, "crates/leaf/src/lib.rs", "/// The contract (`docs/spec/X.md`).\nfn f() {}")
        self.assertEqual(sc.docs_spec_readers(str(root), members), {})
        for crate, text in [
            ("core", 'const B: &str = "docs/spec/act-sites.v1.json";'),
            ("leaf", 'read(manifest.join("../../docs/spec/secret-paths.v1.json"));'),
            ("daemon", 'repo_root().join("docs").join("spec").join("a.md");'),
            ("scanner", r'read(r"..\..\docs\spec\a.md");'),
        ]:
            with self.subTest(crate=crate):
                write(root, f"crates/{crate}/tests/spec.rs", text)
                self.assertIn(crate, sc.docs_spec_readers(str(root), members))


class TestsFolderTests(unittest.TestCase):
    """A change in a crate's tests/ (benches/, examples/) folder selects that crate alone, plus
    any crate whose dep-info shows it compiles the file in."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def test_a_test_file_selects_its_crate_alone(self):
        for path in [
            "crates/providers/tests/t.rs",
            "crates/providers/tests/fixtures/new.json",
            "crates/providers/benches/b.rs",
            "crates/providers/examples/e.rs",
        ]:
            with self.subTest(path=path):
                sel = self.repo.select(path)
                # Not daemon, which depends on providers; scanner reads every crate's files.
                self.assertEqual((sel.scope, sel.packages), ("some", ["providers", "scanner"]))
                self.assertIn("in the tests of providers", sel.reasons[0])

    def test_a_tests_helper_another_crates_tests_include(self):
        # Like tamma-workflows' visual_verify including tamma-computer-use's
        # tests/chrome_test_group/mod.rs with #[path] (#919).
        self.repo.units.append(
            ("leaf", "test", True, ["crates/leaf/tests/v.rs", "crates/leaf/tests/../../core/tests/group/mod.rs"])
        )
        sel = self.repo.select("crates/core/tests/group/mod.rs")
        self.assertEqual(sel.packages, ["core", "leaf", "scanner"])
        self.assertNotIn("providers", sel.packages)
        self.assertIn("compiled into the tests of leaf", sel.reasons[0])

    def test_a_tests_file_another_crates_lib_compiles_in(self):
        self.repo.units.append(
            ("leaf", "lib", False, ["crates/leaf/src/lib.rs", "crates/leaf/src/../../core/tests/group/mod.rs"])
        )
        self.assertEqual(
            self.repo.select("crates/core/tests/group/mod.rs").packages, ["core", "leaf", "scanner"]
        )
        # scanner is selected here because leaf's code changed, not only as a reader.
        self.assertIn("depend on those: scanner", self.repo.select("crates/core/tests/group/mod.rs").reasons)

    def test_a_tests_fixture_its_own_lib_compiles_in_changes_the_crate(self):
        self.repo.units.append(
            ("core", "lib", False, ["crates/core/src/lib.rs", "crates/core/src/../tests/fixtures/x.json"])
        )
        sel = self.repo.select("crates/core/tests/fixtures/x.json")
        self.assertEqual(sel.packages, ["core", "daemon", "providers", "scanner"])


class MergeCommitTests(unittest.TestCase):
    """In a PR's jobs the checkout is the merge commit; the PR's change is its diff from its
    first parent."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def git(self, *args):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
            cwd=self.repo.root,
            check=True,
            capture_output=True,
            text=True,
        ).stdout.strip()

    def test_the_merge_commits_first_parent_is_the_base(self):
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("commit", "-qm", "base")
        self.git("checkout", "-qb", "pr")
        write(self.repo.root, "crates/leaf/src/lib.rs", "pub fn g() {}")
        self.git("commit", "-qam", "pr")
        self.git("checkout", "-q", "main")
        write(self.repo.root, "crates/core/src/lib.rs", "pub fn h() {}")
        self.git("commit", "-qam", "main moved on")
        self.git("merge", "-q", "--no-ff", "-m", "merge", "pr")
        out = self.repo.main("pull_request", None, extra=["--merge-commit", "HEAD"])
        self.assertEqual(out, "scope=some\npackages=leaf scanner\n")
        # A commit that isn't a merge has no PR diff to take.
        out = self.repo.main("pull_request", None, extra=["--merge-commit", "HEAD^1"])
        self.assertEqual(out, "scope=all\npackages=\n")


class ThisRepoTests(unittest.TestCase):
    """The rules against this repository's own crates. No build runs here, so these use the
    text scan and the lists alone (no dep-info)."""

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
        inputs = {m: {} for m in self.members}
        return sc.select(list(changed), self.members, self.dependents, self.refs, inputs)

    def test_tamma_store_scans_every_crate(self):
        # tamma-store/tests/source_scan: act_sites and event_store_forever read every crate's
        # production source, so an emit site added anywhere must run them.
        for path in ["crates/tamma-providers/src/hub.rs", "crates/tamma-cli/src/main.rs"]:
            with self.subTest(path=path):
                self.assertIn("tamma-store", self.select(path).packages)

    def test_every_crate_that_names_docs_spec_is_a_listed_reader(self):
        # The guard: a new test that reads docs/spec must be added to DOCS_SPEC_READERS, or a
        # docs/spec change would skip it.
        found = sc.docs_spec_readers(str(REPO), self.members)
        self.assertEqual(
            set(found), set(sc.DOCS_SPEC_READERS), f"crates naming docs/spec: {found}"
        )

    def test_a_docs_spec_change_runs_its_readers(self):
        sel = self.select("docs/spec/ACT-EVENTS.md")
        self.assertEqual((sel.scope, sel.packages), ("some", sorted(sc.DOCS_SPEC_READERS)))

    def test_the_known_readers_of_other_folders_are_found(self):
        # The guard tests the test audit (its section 12) found reading files outside their
        # crate: a change to the file each reads must select the reader.
        for path, reader in [
            ("crates/tamma-threads/prompts/roles/architect/_system.md", "tamma-workflows"),
            ("packages/saqr-protocol/fixtures/saqr-vectors.v1.json", "tamma-saqr-ffi"),
            ("packages/saqr-protocol/fixtures/saqr-vectors.v1.json", "tamma-saqr"),
            ("crates/tamma-decide/src/matrix/action-matrix-v2.toml", "tamma-core"),
            ("crates/tamma-decide/tests/fixtures/shell-corpus/claude-code-s0.json", "tamma-providers"),
            ("docs/spec/act-sites.v1.json", "tamma-store"),
            ("crates/tamma-workflows/src/engine.rs", "tammad"),
            ("packages/document-contracts/fixtures/findings/valid/ranked-with-evidence.json", "tamma-workflows"),
            ("packages/document-contracts/fixtures/findings/valid/ranked-with-evidence.json", "tamma-mcp"),
            ("apps/ios/Bindings/tamma_saqr_ffi.swift", "tamma-saqr-ffi"),
            ("apps/android/core/domain/src/main/kotlin/uniffi/tamma_saqr_ffi/tamma_saqr_ffi.kt", "tamma-saqr-ffi"),
            ("crates/tamma-providers/tests/fixtures/fake_cli.py", "tamma-cli"),
            ("docs/spec/secret-paths.v1.json", "tamma-sensitive-paths"),
            ("apps/android/core/domain/src/test/resources/fixtures/saqr/thread_read_reply.json", "tammad"),
            ("apps/desktop/src/test/fixtures/tutorial-levels.json", "tamma-workflows"),
            ("apps/ios/Sources/TammaCore/Model/CompanionIssue.swift", "tamma-threads"),
            ("docs/stories/epic-D12/eval/v1/cases.json", "tamma-jev-eval"),
        ]:
            with self.subTest(path=path, reader=reader):
                self.assertTrue((REPO / path).exists())
                sel = self.select(path)
                self.assertTrue(sel.scope == "all" or reader in sel.packages, sel.reasons)

    def test_trail_docs_are_read_by_no_crate(self):
        # #913 and #908 changed only docs/trail; #916's scan took tamma-providers and
        # tamma-workflows test projects' paths for reads of the repository.
        sel = self.select("docs/trail/current.md", "docs/trail/events/0913-x.md")
        self.assertEqual(sel.scope, "none", sel.reasons)


if __name__ == "__main__":
    unittest.main()
