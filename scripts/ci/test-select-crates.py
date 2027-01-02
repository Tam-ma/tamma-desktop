#!/usr/bin/env python3
"""Tests for select-crates.py: python3 -I scripts/ci/test-select-crates.py"""

import contextlib
import importlib.util
import io
import json
import os
import re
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


def git(root, *args):
    return subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
        cwd=root,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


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
        for i, (crate, kind, test, files, *ext) in enumerate(self.units):
            stem = f"{crate}_{kind}-{i:04x}"
            # A check build's output is an .rmeta; a proc-macro's is a shared library, which
            # Windows names without the lib prefix.
            ext = ext[0] if ext else ".rmeta"
            output = f"{stem}{ext}" if ext == ".dll" else f"lib{stem}{ext}"
            rule = " ".join(f.replace(" ", "\\ ") for f in files)
            body = "".join(f"{f.replace(' ', chr(92) + ' ')}:\n" for f in files)
            (deps / f"{stem}.d").write_text(f"{deps / stem}.d: {rule}\n\n{body}")
            message = {
                "reason": "compiler-artifact",
                "package_id": f"{crate} 0.1.0",
                "manifest_path": str(self.root / "crates" / crate / "Cargo.toml"),
                "target": {"kind": [kind], "name": crate},
                "profile": {"test": test},
                "filenames": [str(deps / output)],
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
        # Not Markdown: these are left to their folders.
        for path in ["docs/guide/diagram.svg", "packages/proto/src/index.ts", "apps/web/x.ts"]:
            with self.subTest(path=path):
                sel = self.repo.select(path)
                self.assertEqual((sel.scope, sel.reasons), ("none", [f"{path}: no crate reads it"]))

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
                sel = self.repo.select("crates/leaf/src/lib.rs", path)
                # Said as a shared input, not left to the "not attributed" catch-all.
                self.assertEqual(sel.scope, "all")
                self.assertEqual(sel.reasons, [f"{path}: shared Rust input, whole workspace"])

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
        # A diff git can't make (here: no repository, as with a checkout too shallow).
        out = self.repo.main("pull_request", None, extra=["--merge-commit", "HEAD"])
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
        return git(self.repo.root, *args)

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


class ChangedFilesTests(unittest.TestCase):
    """The PR's changed files: a rename lists both paths, a deletion its path, and with no
    source for them the answer is the whole workspace, said as such."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def git(self, *args):
        return git(self.repo.root, *args)

    def merge(self, change):
        """A base commit, a PR that makes `change`, and the merge commit a PR's job checks out."""
        self.git("init", "-q", "-b", "main")
        self.git("add", "-A")
        self.git("commit", "-qm", "base")
        self.git("checkout", "-qb", "pr")
        change()
        self.git("add", "-A")
        self.git("commit", "-qm", "pr")
        self.git("checkout", "-q", "main")
        self.git("merge", "-q", "--no-ff", "-m", "merge", "pr")

    def test_a_move_out_of_a_crate_selects_the_crate_it_left(self):
        # Moving core's fixture (which providers compiles in) to docs/: with renames detected,
        # git lists only docs/x.json and neither core nor providers would run.
        (self.repo.root / "docs").mkdir()
        self.merge(lambda: self.git("mv", "crates/core/tests/fixtures/data.json", "docs/x.json"))
        out = self.repo.main("pull_request", None, extra=["--merge-commit", "HEAD"])
        self.assertEqual(out, "scope=some\npackages=core daemon providers scanner\n")

    def test_a_deleted_file_selects_what_used_it(self):
        self.merge(lambda: self.git("rm", "-q", "packages/proto/fixtures/v.json"))
        out = self.repo.main("pull_request", None, extra=["--merge-commit", "HEAD"])
        self.assertEqual(out, "scope=some\npackages=providers\n")

    def test_no_source_of_changed_files_tests_the_whole_workspace(self):
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            out = self.repo.main("pull_request", None)
        self.assertEqual(out, "scope=all\npackages=\n")
        self.assertIn("no --merge-commit or --changed-files", printed.getvalue())
        self.assertNotIn("selection failed", printed.getvalue())

    def test_base_and_head_are_not_options(self):
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            sc.main(["--event", "pull_request", "--base", "a", "--head", "b"])


class ProcMacroTests(unittest.TestCase):
    """A proc-macro crate's check-build output is a shared library, not an .rmeta. It is code:
    its crate and the crates that depend on it."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def test_each_platforms_proc_macro_output(self):
        for ext in [".so", ".dylib", ".dll"]:
            with self.subTest(ext=ext):
                self.repo.units = [u for u in self.repo.units if u[0] != "leaf"] + [
                    ("leaf", "proc-macro", False, ["crates/leaf/src/lib.rs", "crates/leaf/src/../../../packages/gen/m.txt"], ext)
                ]
                self.assertEqual(self.repo.select("crates/leaf/src/lib.rs").packages, ["leaf", "scanner"])
                sel = self.repo.select("packages/gen/m.txt")
                self.assertEqual(sel.packages, ["leaf", "scanner"])
                self.assertIn("compiled into leaf", sel.reasons[0])


class SiblingCrateTests(unittest.TestCase):
    """A crate folder that starts with another's name (tamma-saqr, tamma-saqr-ffi) is not
    inside it."""

    def test_a_sibling_with_a_longer_name_is_not_covered(self):
        self.assertTrue(sc.covers("crates/tamma-saqr", "crates/tamma-saqr/src/lib.rs"))
        self.assertTrue(sc.covers("crates/tamma-saqr/", "crates/tamma-saqr/src/lib.rs"))
        self.assertTrue(sc.covers("crates/tamma-saqr", "crates/tamma-saqr"))
        self.assertFalse(sc.covers("crates/tamma-saqr", "crates/tamma-saqr-ffi/src/lib.rs"))

    def test_a_change_in_the_longer_named_crate_selects_it_alone(self):
        repo = Repo()
        self.addCleanup(repo.tmp.cleanup)
        self.addCleanup(repo.out.cleanup)
        write(repo.root, "crates/core-ffi/src/lib.rs")
        repo.metadata["workspace_members"].append("core-ffi 0.1.0")
        repo.metadata["packages"].append(
            {
                "id": "core-ffi 0.1.0",
                "name": "core-ffi",
                "manifest_path": str(repo.root / "crates" / "core-ffi" / "Cargo.toml"),
                "dependencies": [],
            }
        )
        repo.units.append(("core-ffi", "lib", False, ["crates/core-ffi/src/lib.rs"]))
        sel = repo.select("crates/core-ffi/src/lib.rs")
        self.assertEqual(sel.packages, ["core-ffi", "scanner"])
        self.assertTrue(sel.reasons[0].startswith("crates/core-ffi/src/lib.rs: in core-ffi;"))


class ExampleTargetTests(unittest.TestCase):
    """An example is a test-only target even when built with the dev profile."""

    def test_a_file_an_example_compiles_in_selects_its_crate_alone(self):
        repo = Repo()
        self.addCleanup(repo.tmp.cleanup)
        self.addCleanup(repo.out.cleanup)
        repo.units.append(
            ("leaf", "example", False, ["crates/leaf/examples/e.rs", "crates/leaf/examples/../../../packages/demo/d.txt"])
        )
        sel = repo.select("packages/demo/d.txt")
        self.assertEqual((sel.scope, sel.packages), ("some", ["leaf"]))
        self.assertIn("compiled into the tests of leaf", sel.reasons[0])


class WindowsPathTests(unittest.TestCase):
    """The Windows runner keeps the repository on D: and the registry on C:, and its paths
    don't keep their case. These run everywhere with the platform's behaviour mocked, and for
    real in the windows-latest job."""

    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.tmp.cleanup)
        self.addCleanup(self.repo.out.cleanup)

    def test_a_path_on_another_drive_is_outside_the_repository(self):
        root = os.path.realpath(self.repo.root)
        d = Path(self.repo.out.name) / "x.d"
        d.write_text("crates/a/src/lib.rs:\nC:/rust/.cargo/registry/serde/src/lib.rs:\n")
        relpath = os.path.relpath

        def other_drive(path, start):
            if "/.cargo/registry/" in path.replace("\\", "/"):
                raise ValueError("path is on mount 'C:', start on mount 'D:'")
            return relpath(path, start)

        with mock.patch.object(sc.os.path, "relpath", side_effect=other_drive):
            self.assertEqual(sc.dep_info_paths(str(d), root), {"crates/a/src/lib.rs"})

    def test_a_manifest_path_in_another_case_is_the_same_crate(self):
        # Cargo may spell the checkout's folder in another case than the root does.
        units = Path(self.repo.write_units())
        lines = []
        for line in units.read_text().splitlines():
            if line.startswith("{") and '"leaf 0.1.0"' in line:
                msg = json.loads(line)
                msg["manifest_path"] = msg["manifest_path"].upper()
                line = json.dumps(msg)
            lines.append(line)
        units.write_text("\n".join(lines) + "\n")
        members, _ = sc.workspace(self.repo.metadata, str(self.repo.root))
        with mock.patch.object(sc.os.path, "normcase", side_effect=str.lower):
            inputs = sc.dep_info(str(units), str(self.repo.root), members)
        self.assertIn("crates/leaf/src/lib.rs", inputs["leaf"])
        # Without the case folding the crate would look unbuilt (Windows itself resolves the
        # case in realpath, so this half holds elsewhere).
        if os.name != "nt":
            with mock.patch.object(sc.os.path, "normcase", side_effect=lambda p: p):
                with self.assertRaises(ValueError):
                    sc.dep_info(str(units), str(self.repo.root), members)


# A string naming a path: the text between quotes, escapes kept.
STRING = re.compile(r'"((?:[^"\\\n]|\\.)*)"')


def unscanned_paths(root: Path, members: dict, refs: dict) -> dict:
    """The oracle behind the runtime-read guard: "file: path" for each string literal in a
    crate's Rust source that names an existing repository path outside the crate (from the
    root, or `../` from the file's or crate's folder) that the scan doesn't count for that
    crate. Paths that test the whole workspace anyway (Cargo.toml, .config/nextest.toml) and
    the root's own ancestors are left out."""
    root = Path(os.path.realpath(root))
    tops = set(os.listdir(root)) - {".git", "target"}
    found = {}
    for name, crate_dir in members.items():
        for dirpath, dirnames, filenames in os.walk(root / crate_dir):
            dirnames[:] = [d for d in dirnames if d != "target"]
            rel_dir = os.path.relpath(dirpath, root).replace(os.sep, "/")
            for f in filenames:
                if not f.endswith(".rs"):
                    continue
                text = (Path(dirpath) / f).read_text(encoding="utf-8", errors="replace")
                for s in STRING.findall(text):
                    s = s.replace("\\\\", "/").replace("\\", "/")
                    candidates = set()
                    if s.split("/", 1)[0] in tops and "/" in s.strip("/"):
                        candidates.add(s)
                    if s.startswith("../") or "/../" in s:
                        candidates |= {f"{base}/{s.lstrip('/')}" for base in (rel_dir, crate_dir)}
                    for c in candidates:
                        p = os.path.normpath(c).replace(os.sep, "/")
                        if (
                            p == "."
                            or p.startswith("../")
                            or sc.covers(p, crate_dir)
                            or sc.covers(crate_dir, p)
                            or sc.full_trigger(p)
                            or not (root / p).exists()
                            or any(sc.covers(n, p) or sc.covers(p, n) for n in refs[name])
                        ):
                            continue
                        found[f"{rel_dir}/{f}: {p}"] = name
    return found


class RuntimeReadGuardTests(unittest.TestCase):
    """The guard catches a read the scan's rules miss."""

    def test_a_walk_up_far_from_the_manifest_dir_is_reported(self):
        repo = Repo()
        self.addCleanup(repo.tmp.cleanup)
        self.addCleanup(repo.out.cleanup)
        write(
            repo.root,
            "crates/leaf/tests/far.rs",
            'const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");\n'
            + "\n" * 8
            + 'fn f() { let root = Path::new(MANIFEST).ancestors().nth(2).unwrap();\n'
            '    read(root.join("packages/proto/fixtures/v.json")); }\n',
        )
        members, _ = sc.workspace(repo.metadata, str(repo.root))
        refs = sc.references(str(repo.root), members)
        self.assertEqual(
            unscanned_paths(repo.root, members, refs),
            {"crates/leaf/tests/far.rs: packages/proto/fixtures/v.json": "leaf"},
        )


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

    # Strings that name an existing repository path outside their crate but don't read it,
    # each with why. The guard below fails on any other: a reader the scan misses.
    NOT_READS = {
        "crates/tamma-decide/src/matrix/matcher.rs: .claude/settings.json": "a protected name the policy matches",
        "crates/tamma-decide/tests/gridcalc_v0154_classify.rs: .github/workflows": "folders made in a temporary project",
        "crates/tamma-decide/tests/review_pr625_escapes.rs: .claude/settings.json": "a command line under test",
        "crates/tamma-jev-eval/src/points.rs: crates/tamma-providers/src/approvals.rs": "`source:` metadata naming the text it mirrors",
        "crates/tamma-jev-eval/src/points.rs: crates/tamma-workflows/src/lifecycle/clarity.rs": "`source:` metadata",
        "crates/tamma-jev-eval/src/points.rs: crates/tamma-workflows/src/lifecycle/review_triage.rs": "`source:` metadata",
        "crates/tamma-jev-eval/src/points.rs: crates/tamma-workflows/src/orc/intent.rs": "`source:` metadata",
        "crates/tamma-jev-eval/src/points.rs: crates/tammad/src/ipc/router/notifications.rs": "`source:` metadata",
        "crates/tamma-providers/src/drivers/claude_tests.rs: .claude/settings.json": "path inside a temporary project",
        "crates/tamma-providers/src/handoff.rs: crates/tamma-context/src/projections.rs": "file names in a handoff under test",
        "crates/tamma-providers/src/handoff.rs: crates/tamma-context/src/search.rs": "file names in a handoff under test",
        "crates/tamma-providers/src/orchestrator_judge/tests.rs: .claude/settings.json": "a path in a judged command",
        "crates/tamma-providers/src/project_claude.rs: .claude/settings.json": "path inside a temporary project",
        "crates/tamma-providers/tests/codex_and_acp.rs: .codex/hooks.json": "path inside a temporary project",
        "crates/tamma-providers/tests/codex_and_acp.rs: .gemini/settings.json": "joined to a temporary home",
        "crates/tamma-threads/tests/tree.rs: .claude/settings.json": "settings file name reported in a thread notice under test",
        "crates/tamma-workflows/src/repo_files.rs: .github/workflows": "a folder name the classifier matches",
        "crates/tamma-workflows/src/status_fix_stale.rs: docs/stories/epic-D15/story-D15-26/D15-26-status-answer-and-right-pane-overview.md": "a document path in a recorded event",
        "crates/tamma-workflows/src/visual_verify.rs: apps/desktop/src-tauri/tauri.conf.json": "joined to a temporary monorepo",
        "crates/tamma-workflows/tests/orch_tools_contract.rs: crates/tamma-core/src/lib.rs": "code.owners request data, not a file read",
        "crates/tamma-workflows/tests/orch_tools_contract.rs: docs/spec/FLOW-CATALOG.md": "code.owners request data, not a file read",
        "crates/tammad/src/brain_exec/tests/full_cycle_tools.rs: .github/workflows": "folders made in a temporary project",
        "crates/tammad/src/brain_exec/tests/held_secret_write.rs: .claude/settings.json": "path inside a temporary project",
        "crates/tammad/tests/project_claude_extensions.rs: .claude/settings.json": "path inside a temporary project",
        "crates/tammad/tests/thread_turn_sandbox.rs: .claude/settings.json": "path inside a temporary project",
    }

    def test_every_path_a_crate_names_in_another_folder_is_scanned_or_explained(self):
        # The guard for runtime reads: a string naming an existing file outside its crate is
        # either a read the scan counts, or listed in NOT_READS. A read in a shape the scan
        # misses (a walk up far from CARGO_MANIFEST_DIR, a root helper by another name) fails
        # here instead of silently dropping its crate from the selection.
        found = unscanned_paths(REPO, self.members, self.refs)
        self.assertEqual(sorted(found), sorted(self.NOT_READS))

    def test_tamma_saqr_ffi_is_not_inside_tamma_saqr(self):
        sel = self.select("crates/tamma-saqr-ffi/src/lib.rs")
        self.assertIn("tamma-saqr-ffi", sel.packages)
        self.assertNotIn("tamma-saqr", sel.packages)

    def test_trail_docs_are_read_by_no_crate(self):
        # #913 and #908 changed only docs/trail; #916's scan took tamma-providers and
        # tamma-workflows test projects' paths for reads of the repository.
        sel = self.select("docs/trail/current.md", "docs/trail/events/0913-x.md")
        self.assertEqual(sel.scope, "none", sel.reasons)


if __name__ == "__main__":
    unittest.main()
