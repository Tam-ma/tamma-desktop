#!/usr/bin/env python3
"""Choose which workspace crates a pull request's Rust tests run for.

    python3 -I scripts/ci/select-crates.py --event pull_request --merge-commit HEAD \
        --units target/cargo-units.json

Runs in each Rust test job after the job's own `cargo clippy`/`cargo check --all-targets`
(run with `--message-format=json-render-diagnostics`, its stdout saved to the --units file), so
it reads that OS's dep-info at no extra build cost. Prints the choice and why, writes `scope`
(all | some | none) and `packages` (space separated) to $GITHUB_OUTPUT and a table to
$GITHUB_STEP_SUMMARY. The rules:

* Anything but a pull request (a push to main, a manual run) tests the whole workspace.
* A change to a shared Rust input (any Cargo.toml or Cargo.lock, .cargo/, rust-toolchain*,
  .config/nextest.toml, the CI workflow, build-support/, .gitattributes, this script) tests the
  whole workspace.
* What a crate compiles in comes from Cargo's dep-info: the `.d` file rustc writes beside each
  build unit lists every file the unit read (its modules, `#[path]` files, `include_str!`,
  `include_bytes!` and `include!` targets). A changed file that a crate's lib, bins or build
  script compiles in changes that crate's code: it selects the crate and every crate that
  depends on it. A file that only the crate's test targets compile in (a `tests/` helper pulled
  in with `#[path]`, a fixture in a `#[cfg(test)]` module) selects that crate alone.
* A file inside a workspace crate selects that crate and its dependents, except a file under its
  tests/, benches/ or examples/ folder, which selects the crate alone (dep-info adds any other
  crate that compiles it in).
* A file a crate's Rust source names by path is read when that crate's tests run (a fixture in
  another crate, packages/, apps/, docs/): it selects that crate alone. This text scan stays only
  for these runtime reads, which dep-info can't see; compile-time inputs come from dep-info. The
  one exception is a path named in build.rs, which the build script reads while the crate
  compiles. Production code doesn't read the repository at run time (it ships without it).
* A change under docs/spec/ selects the crates whose tests read it (DOCS_SPEC_READERS; a guard
  test keeps the list complete).
* Every workspace crate that depends on a crate whose code changed, directly or not, in any
  dependency kind (dev-dependencies too: tests use them), is selected as well.
* A file in an area with no Rust tests (apps/, packages/, docs/, other workflows and scripts, the
  JavaScript workspace files, Markdown) that no crate compiles in or names selects nothing.
* Anything else, and any error, tests the whole workspace: unknown means all. That includes
  dep-info that is missing, unreadable, or silent about a workspace crate.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import PurePosixPath

# Changes to these test every crate.
FULL_FILES = {
    ".config/nextest.toml",
    ".github/workflows/ci-and-security.yml",
    ".gitattributes",  # line endings of every checked-out fixture
    "clippy.toml",
    "rustfmt.toml",
    "scripts/ci/select-crates.py",
}
FULL_DIRS = (".cargo/", "build-support/")
FULL_BASENAMES = {"Cargo.toml", "Cargo.lock"}

# The crates whose tests read docs/spec/. A change there selects them alone (with, as for any
# file, a crate whose dep-info lists it). test-select-crates.py's guard fails when a crate's
# source names docs/spec and isn't listed here.
DOCS_SPEC = "docs/spec"
DOCS_SPEC_READERS = {
    "tamma-sensitive-paths": "tests/paths.rs: secret-paths.v1.json matches the shared table",
    "tamma-store": "tests/act_sites.rs: act-sites.v1.json and ACT-EVENTS-COVERAGE.md",
}
# Rust files whose string literals mention docs/spec as test data, not as files read from disk.
DOCS_SPEC_NOT_READS = {
    "crates/tamma-workflows/tests/orch_tools_contract.rs",
}
# A string literal naming docs/spec (or joining "docs" then "spec"), outside a comment.
DOCS_SPEC_NAMED = re.compile(
    r'^(?!\s*//).*(?:"[^"\n]*docs[/\\]+spec|"docs"\s*\)\s*\.join\(\s*"spec"|"docs"\s*,\s*"spec")',
    re.MULTILINE,
)

# Areas without workspace Rust tests. A file here selects nothing unless a crate names it.
# apps/desktop/src-tauri is its own Cargo project, tested by the Desktop Host jobs.
NO_RUST_DIRS = (
    "apps/",
    "packages/",
    "packaging/",
    "docs/",
    ".github/",
    "scripts/",
    ".agents/",
    ".claude/",
    ".codex/",
    ".cursor/",
    ".gemini/",
)
NO_RUST_FILES = {
    "package.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "tsconfig.base.json",
    "vitest.coverage.config.mts",
    ".gitignore",
    ".gitleaksignore",
    ".trail.toml",
}

# Names in these files that look like repository paths but aren't reads of the repository:
# folders made in a temporary test repo, and a list of project markers. Keyed by file, so the
# same name in any other file still counts; an entry that no longer matches excludes nothing.
NOT_REPO_READS = {
    # Makes `crates/` in a temporary repository.
    "crates/tamma-decide/tests/command_map_entries.rs": {"crates"},
    "crates/tamma-decide/tests/review_pr155_round9.rs": {"crates"},
    "crates/tamma-decide/tests/review_pr155_round10.rs": {"crates"},
    "crates/tamma-decide/tests/review_pr155_round15.rs": {"crates"},
    # Reads every crate's Cargo.toml, and any Cargo.toml change tests the whole workspace.
    "crates/tamma-decide/tests/command_map_signing.rs": {"crates"},
    # Names of folders that mark a project's backend, matched in the person's project.
    "crates/tamma-workflows/src/ux_design.rs": {"crates"},
    # Path prefixes that mark a check as touching code, matched in a check's text.
    "crates/tamma-workflows/src/completion.rs": {"crates", "apps"},
}

# What may follow a path's start: anything but quotes, whitespace, brackets, separators and
# format placeholders.
PATH_TAIL = r"""[^"'\s(){}\[\],;`<>|*?]*"""
UP_PATH = re.compile(r"(?:\.\./)+" + PATH_TAIL)
# `.join("..")` calls and the `.join("name")` calls after them.
JOIN_UP = re.compile(r'((?:\.join\(\s*"\.\."\s*\)\s*)+)((?:\.join\(\s*"[^"]*"\s*\)\s*)*)')
# A walk up (`.join("..")`, `.parent()`, `Path::parent`, `.ancestors()`, a `../` string) reaches
# the repository root only when it starts from the crate's folder: within WALK_LINES lines after
# `CARGO_MANIFEST_DIR`. A `repo_root()` call reaches it anywhere.
MANIFEST_DIR = re.compile(r"CARGO_MANIFEST_DIR")
WALKS_UP = re.compile(r'\.join\(\s*"\.\."\s*\)|\.parent\(\s*\)|\bPath::parent\b|\.ancestors\(\s*\)')
WALK_LINES = 6
REPO_ROOT_CALL = re.compile(r'\brepo_root\s*\(')
# A crate's folders that only its tests build.
TEST_ONLY_DIRS = {"tests", "benches", "examples"}
# Cargo target kinds that only tests build (a lib or bin built with the test profile is one too).
TEST_KINDS = {"test", "bench", "example"}


@dataclass
class Selection:
    scope: str  # all | some | none
    packages: list[str] = field(default_factory=list)
    reasons: list[str] = field(default_factory=list)


def full_trigger(path: str) -> bool:
    return (
        path in FULL_FILES
        or path.startswith(FULL_DIRS)
        or PurePosixPath(path).name in FULL_BASENAMES
        or ("/" not in path and path.startswith("rust-toolchain"))
    )


def no_rust_area(path: str) -> bool:
    return path in NO_RUST_FILES or path.startswith(NO_RUST_DIRS) or path.endswith(".md")


def covers(prefix: str, path: str) -> bool:
    return path == prefix or path.startswith(prefix.rstrip("/") + "/")


def workspace(metadata: dict, root: str) -> tuple[dict[str, str], dict[str, set[str]]]:
    """Members by name -> repo-relative folder, and member -> members that depend on it."""
    root = os.path.realpath(root)
    ids = set(metadata["workspace_members"])
    packages = [p for p in metadata["packages"] if p["id"] in ids]
    members = {
        p["name"]: os.path.relpath(
            os.path.dirname(os.path.realpath(p["manifest_path"])), root
        ).replace(os.sep, "/")
        for p in packages
    }
    dependents: dict[str, set[str]] = {name: set() for name in members}
    for p in packages:
        for dep in p["dependencies"]:
            if dep["name"] in members and dep["name"] != p["name"]:
                dependents[dep["name"]].add(p["name"])
    return members, dependents


def reverse_closure(seeds: set[str], dependents: dict[str, set[str]]) -> set[str]:
    found, todo = set(seeds), list(seeds)
    while todo:
        for user in dependents.get(todo.pop(), ()):
            if user not in found:
                found.add(user)
                todo.append(user)
    return found


def literal_paths(text: str, file_dir: str, crate_dir: str, tops: set[str]) -> set[str]:
    """Repo-relative paths a source file names, read from its raw text (not parsed strings, so
    char literals, raw strings, `concat!` pieces and `format!` templates can't hide one):

    * every run of `../` (or `..\\`) and what follows it, and every chain of `.join("..")`
      followed by `.join("name")` calls, resolved from the file's folder and from its crate's
      folder (`CARGO_MANIFEST_DIR`); a result that is only one of the crate's own parents is a
      walk up to the repository root (`join("../..")`) and is dropped;
    * every top-level file or folder name right after a quote or a slash and before a quote or
      a slash, with what follows it: `"crates"`, `join("packages")`, `"{root}/docs/stories/x"`,
      `join("package.json")`. A bare folder name (a whole-tree scan like
      `ROOTS = ["crates", ...]`) is kept: it names everything under it.

    Top-level names count only in a file that reaches the repository root: a `repo_root()`
    call, or a file that names `CARGO_MANIFEST_DIR` and walks up from it (a `../` walk from the
    crate's folder to exactly the root, a `.join("..")` chain, `.parent()`, `Path::parent`,
    `.ancestors()`). Elsewhere they name a test's temporary project: `"../.."` and `"../"`
    alone are also a test's path-escape cases (tamma-workflows' completion.rs, tamma-providers'
    env_access.rs), which prove nothing about the root.

    Not seen: paths built from `parent()` calls or from names held in variables, a top-level
    name in a file that gets the repository root from another file's helper by any name but
    `repo_root`, and one whose walk up starts more than WALK_LINES lines after
    `CARGO_MANIFEST_DIR`.
    """
    text = text.replace("\\\\", "/").replace("\\", "/")
    relative = [m.group(0) for m in UP_PATH.finditer(text)]
    for m in JOIN_UP.finditer(text):
        ups = m.group(1).count('".."')
        names = re.findall(r'"([^"]*)"', m.group(2))
        if names:
            relative.append("/".join([".."] * ups + names))
    found = set()
    starts = [text.count("\n", 0, m.start()) for m in MANIFEST_DIR.finditer(text)]

    def from_the_crate(pos: int) -> bool:
        line = text.count("\n", 0, pos)
        return any(0 <= line - s <= WALK_LINES for s in starts)

    reaches_root = bool(REPO_ROOT_CALL.search(text)) or any(
        from_the_crate(m.start()) for m in WALKS_UP.finditer(text)
    )
    reaches_root = reaches_root or any(
        os.path.normpath(os.path.join(crate_dir, m.group(0))) == "."
        for m in UP_PATH.finditer(text)
        if from_the_crate(m.start())
    )
    for rel in relative:
        for base in (file_dir, crate_dir):
            p = os.path.normpath(os.path.join(base, rel)).replace(os.sep, "/")
            if not (p == "." or p.startswith("../") or covers(p, crate_dir)):
                found.add(p)
    # A top-level name with no walk to the repository root in its file is a path in a test's
    # own temporary project ("package.json", "docs/epics", "apps/web"), not this repository.
    if tops and reaches_root:
        names = "|".join(re.escape(t) for t in sorted(tops))
        for m in re.finditer(rf'(?<=["/])(?:{names})(?=["/]){PATH_TAIL}', text):
            found.add(os.path.normpath(m.group(0)).replace(os.sep, "/"))
    return found


def build_script(rel_file: str, crate_dir: str) -> bool:
    """Whether a path named in this file is read while the crate compiles: only build.rs, which
    runs then. A path named anywhere else in the crate is read when its tests run."""
    return rel_file == f"{crate_dir}/build.rs"


def references(root: str, members: dict[str, str]) -> dict[str, dict[str, bool]]:
    """member -> paths outside its own folder that its Rust source names (read at run time,
    when the crate's tests run), each mapped to whether its build script names it (see
    build_script)."""
    tops = set(os.listdir(root)) - {".git", "target"}
    refs: dict[str, dict[str, bool]] = {}
    for name, crate_dir in members.items():
        names: dict[str, bool] = {}
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, crate_dir)):
            dirnames[:] = [d for d in dirnames if d != "target"]
            rel_dir = os.path.relpath(dirpath, root).replace(os.sep, "/")
            for f in filenames:
                if not f.endswith(".rs"):
                    continue
                rel_file = f"{rel_dir}/{f}"
                with open(os.path.join(dirpath, f), encoding="utf-8", errors="replace") as fh:
                    found = literal_paths(fh.read(), rel_dir, crate_dir, tops)
                compiled = build_script(rel_file, crate_dir)
                for p in found - NOT_REPO_READS.get(rel_file, set()):
                    if not covers(crate_dir, p):
                        names[p] = names.get(p, False) or compiled
        refs[name] = names
    return refs


def docs_spec_readers(root: str, members: dict[str, str]) -> dict[str, list[str]]:
    """member -> its Rust files with a string literal that names docs/spec: the crates
    DOCS_SPEC_READERS must list (test-select-crates.py's guard compares the two)."""
    found: dict[str, list[str]] = {}
    for name, crate_dir in members.items():
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, crate_dir)):
            dirnames[:] = [d for d in dirnames if d != "target"]
            for f in filenames:
                if not f.endswith(".rs"):
                    continue
                rel = os.path.relpath(os.path.join(dirpath, f), root).replace(os.sep, "/")
                if rel in DOCS_SPEC_NOT_READS:
                    continue
                with open(os.path.join(dirpath, f), encoding="utf-8", errors="replace") as fh:
                    if DOCS_SPEC_NAMED.search(fh.read()):
                        found.setdefault(name, []).append(rel)
    return found


def dep_info_paths(dep_file: str, root: str) -> set[str]:
    """Repo-relative files a rustc dep-info (.d) file lists. rustc writes every input as its own
    empty rule (`path:`), relative to the workspace root or absolute, with spaces escaped.
    Files outside the repository (the registry, the toolchain) and generated files under
    target/ are dropped."""
    found = set()
    with open(dep_file, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            line = line.rstrip("\r\n")
            if line.startswith("#") or not line.endswith(":"):
                continue
            path = line[:-1].replace("\\ ", " ").replace("\\", "/")
            try:
                rel = os.path.relpath(os.path.normpath(os.path.join(root, path)), root)
            except ValueError:  # another drive (Windows)
                continue
            rel = rel.replace(os.sep, "/")
            if rel == ".." or rel.startswith("../") or covers("target", rel):
                continue
            found.add(rel)
    return found


def dep_info_file(filenames: list[str]) -> str:
    """The .d file rustc wrote beside a unit's outputs: `deps/libx-HASH.rmeta` (or a
    proc-macro's `.so`/`.dylib`) has `deps/x-HASH.d`, and `deps/x-HASH.exe` (or `.dll`) has
    `deps/x-HASH.d`; a build script, named
    `build/p-HASH/build-script-build` in the message, has `build_script_build-HASH.d` in
    that folder, its own."""
    for out in filenames:
        folder, base = os.path.split(out)
        stem, ext = os.path.splitext(base)
        # A check build's outputs: an .rmeta, a build script (an .exe on Windows, with a .pdb
        # beside it), and a proc-macro, which is built for real as a shared library.
        if ext not in {".rmeta", ".exe", "", ".so", ".dylib", ".dll"}:
            continue
        if stem == "build-script-build":
            found = [f for f in os.listdir(folder) if re.fullmatch(r"build_script_build-\w+\.d", f)]
            if len(found) == 1:
                return os.path.join(folder, found[0])
            continue
        candidates = [stem, stem[3:]] if stem.startswith("lib") else [stem]
        for c in candidates:
            if os.path.isfile(d := os.path.join(folder, c + ".d")):
                return d
    raise ValueError(f"no dep-info beside {filenames}")


def dep_info(units: str, root: str, members: dict[str, str]) -> dict[str, dict[str, bool]]:
    """member -> repo-relative files its build units compile in, each mapped to whether a unit
    that isn't test-only compiles it (the lib, a bin, the build script): those change the crate's
    code, and so its dependents. `units` holds cargo's JSON messages from a build of every
    target (`cargo check --workspace --all-targets --message-format=json-render-diagnostics`):
    each compiler-artifact message names a unit's package, kinds, profile and outputs, and the
    dep-info file beside the outputs lists what it compiled. A workspace crate with no unit in
    the messages is an error: the build didn't cover it."""
    root = os.path.realpath(root)
    by_dir = {
        os.path.normcase(os.path.realpath(os.path.join(root, d))): m for m, d in members.items()
    }
    inputs: dict[str, dict[str, bool]] = {m: {} for m in members}
    seen: set[str] = set()
    with open(units, encoding="utf-8") as fh:
        for line in fh:
            if not line.startswith("{"):
                continue
            msg = json.loads(line)
            if msg.get("reason") != "compiler-artifact":
                continue
            folder = os.path.dirname(os.path.realpath(msg["manifest_path"]))
            member = by_dir.get(os.path.normcase(folder))
            if member is None:
                continue
            code = not msg["profile"]["test"] and not TEST_KINDS & set(msg["target"]["kind"])
            files = inputs[member]
            for p in dep_info_paths(dep_info_file(msg["filenames"]), root):
                files[p] = files.get(p, False) or code
            seen.add(member)
    if missing := sorted(set(members) - seen):
        raise ValueError("no dep-info for " + ", ".join(missing))
    return inputs


def select(
    changed: list[str],
    members: dict[str, str],
    dependents: dict[str, set[str]],
    refs: dict[str, dict[str, bool]],
    inputs: dict[str, dict[str, bool]],
) -> Selection:
    """A crate whose code changed (a file of its lib, bins or build script, or a file one of
    those compiles in, per dep-info) selects itself and every crate that depends on it. A crate
    whose test code alone changed (its tests/ folder, a file only its test targets compile in)
    or that reads a changed file when its tests run selects itself: its code, and so its
    dependents, did not change."""
    if not changed:
        return Selection("all", reasons=["no changed files listed, whole workspace"])
    changed_code: set[str] = set()
    tests_only: set[str] = set()
    reasons: list[str] = []
    for path in changed:
        if full_trigger(path):
            return Selection("all", reasons=[f"{path}: shared Rust input, whole workspace"])
        owner = [m for m, d in members.items() if covers(d, path)]
        owner_tests = [m for m in owner if test_only_path(path, members[m])]
        compiled = sorted(
            {m for m, files in inputs.items() if files.get(path)}
            | {m for m, names in refs.items() if any(c and covers(n, path) for n, c in names.items())}
        )
        test_code = sorted(
            m for m, files in inputs.items() if path in files and m not in compiled
        )
        readers = sorted(
            m
            for m, names in refs.items()
            if m not in compiled and any(covers(n, path) for n in names)
        )
        spec = sorted(DOCS_SPEC_READERS) if covers(DOCS_SPEC, path) else []
        if owner or compiled or test_code or readers or spec:
            changed_code.update(set(owner) - set(owner_tests), compiled)
            tests_only.update(owner_tests, test_code, readers, spec)
            parts = []
            if owner:
                parts.append(f"in the tests of {owner[0]}" if owner_tests else f"in {owner[0]}")
            if compiled:
                parts.append("compiled into " + ", ".join(compiled))
            if test_code:
                parts.append("compiled into the tests of " + ", ".join(test_code))
            if readers:
                parts.append("read by the tests of " + ", ".join(readers))
            if spec:
                parts.append("docs/spec, read by the tests of " + ", ".join(spec))
            reasons.append(f"{path}: " + "; ".join(parts))
        elif no_rust_area(path):
            reasons.append(f"{path}: no crate reads it")
        else:
            return Selection("all", reasons=[f"{path}: not attributed to a crate, whole workspace"])
    unknown = sorted((tests_only | changed_code) - set(members))
    if unknown:
        raise ValueError("not workspace crates: " + ", ".join(unknown))
    closure = reverse_closure(changed_code, dependents)
    chosen = closure | tests_only
    if not chosen:
        return Selection("none", reasons=reasons)
    if chosen >= set(members):
        return Selection("all", sorted(chosen), reasons + ["every crate is affected"])
    added = sorted(closure - changed_code)
    if added:
        reasons.append("depend on those: " + ", ".join(added))
    return Selection("some", sorted(chosen), reasons)


def test_only_path(path: str, crate_dir: str) -> bool:
    """A file under the crate's tests/, benches/ or examples/ folder: only its test targets
    build from there (dep-info finds any other unit that compiles such a file in)."""
    return path[len(crate_dir) + 1 :].split("/", 1)[0] in TEST_ONLY_DIRS


def run(cmd: list[str], root: str) -> str:
    return subprocess.run(cmd, cwd=root, check=True, capture_output=True, text=True).stdout


def changed_files(args: argparse.Namespace) -> list[str]:
    if args.changed_files:
        with open(args.changed_files, encoding="utf-8") as fh:
            return [line.strip() for line in fh if line.strip()]
    # The commit a PR's jobs check out merges the PR into its base: its first parent is the
    # base, so the diff from there is the PR's change to the tree under test. A commit without
    # a second parent isn't that merge. --no-renames lists a moved file at both paths: the
    # crates that used the old one must run too.
    merge = args.merge_commit
    run(["git", "rev-parse", "--verify", "--quiet", f"{merge}^2"], args.root)
    return run(
        ["git", "diff", "--name-only", "--no-renames", f"{merge}^1...{merge}"], args.root
    ).splitlines()


def decide(args: argparse.Namespace) -> Selection:
    if args.event != "pull_request":
        return Selection("all", reasons=[f"{args.event}: whole workspace"])
    if not args.units:
        return Selection("all", reasons=["no dep-info (--units) from the build, whole workspace"])
    if not (args.merge_commit or args.changed_files):
        return Selection(
            "all", reasons=["no --merge-commit or --changed-files: the changes are unknown, whole workspace"]
        )
    changed = changed_files(args)
    if args.metadata:
        with open(args.metadata, encoding="utf-8") as fh:
            metadata = json.load(fh)
    else:
        metadata = json.loads(
            run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"], args.root)
        )
    members, dependents = workspace(metadata, args.root)
    if not members:
        raise ValueError("cargo metadata listed no workspace members")
    inputs = dep_info(args.units, args.root, members)
    return select(changed, members, dependents, references(args.root, members), inputs)


def report(sel: Selection) -> None:
    print(f"scope: {sel.scope}")
    print("packages: " + (" ".join(sel.packages) or "(none)"))
    for r in sel.reasons:
        # Avoid GitHub Actions workflow command injection if a path contains `::`.
        safe = r.replace("::", ": :")
        print(f"  {safe}")
    # The summary first: the outputs, written last, are the answer, and nothing after them
    # can fail the step.
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(f"### Rust tests: {sel.scope}\n\n")
            if sel.scope == "some":
                fh.write("Crates: " + ", ".join(f"`{p}`" for p in sel.packages) + "\n\n")
            fh.write("".join(f"- {r}\n" for r in sel.reasons) + "\n")
    if out := os.environ.get("GITHUB_OUTPUT"):
        with open(out, "a", encoding="utf-8") as fh:
            fh.write(f"scope={sel.scope}\npackages={' '.join(sel.packages)}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--event", required=True)
    parser.add_argument("--root", default=".")
    parser.add_argument("--changed-files", help="file with one changed path per line")
    parser.add_argument("--merge-commit", help="a PR's merge commit: diff it from its first parent")
    parser.add_argument("--metadata", help="cargo metadata JSON file")
    parser.add_argument(
        "--units", help="cargo's JSON messages from a build of every target (for dep-info)"
    )
    args = parser.parse_args(argv)
    try:
        sel = decide(args)
    except Exception as err:  # fail closed: any error tests everything
        print(f"::warning::The crate selection failed ({err!r}); every crate's tests run.")
        sel = Selection("all", reasons=[f"selection failed ({err!r}), whole workspace"])
    report(sel)
    return 0


if __name__ == "__main__":
    sys.exit(main())
