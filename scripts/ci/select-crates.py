#!/usr/bin/env python3
"""Choose which workspace crates a pull request's Rust tests run for.

    python3 -I scripts/ci/select-crates.py --event pull_request --base <sha> --head <sha>

Prints the choice and why, writes `scope` (all | some | none) and `packages` (space separated)
to $GITHUB_OUTPUT and a table to $GITHUB_STEP_SUMMARY. The rules:

* Anything but a pull request (a push to main, a manual run) tests the whole workspace.
* A change to a shared Rust input (any Cargo.toml or Cargo.lock, .cargo/, rust-toolchain*,
  .config/nextest.toml, the CI workflow, docs/spec/, build-support/, .gitattributes, this
  script) tests the whole workspace.
* A file inside a workspace crate selects that crate.
* A file a crate's source names by path (`include_str!("../../packages/...")`,
  `join("../tamma-decide/tests/fixtures")`, `repo_root.join("apps/desktop/...")`) selects that
  crate, wherever the file is: tests read fixtures in other crates, packages/, docs/ and apps/.
* Every workspace crate that depends on a selected crate, directly or not, in any dependency
  kind (dev-dependencies too: tests use them), is selected as well.
* A file in an area with no Rust tests (apps/, packages/, docs/, other workflows and scripts, the
  JavaScript workspace files, Markdown) that no crate names selects nothing.
* Anything else, and any error, tests the whole workspace: unknown means all.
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
FULL_DIRS = (".cargo/", "docs/spec/", "build-support/")
FULL_BASENAMES = {"Cargo.toml", "Cargo.lock"}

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
# Signs that a file can reach the repository root (besides a `../` walk out of its crate).
REACHES_ROOT = re.compile(
    r'\.join\(\s*"\.\."\s*\)|\brepo_root\s*\(|CARGO_MANIFEST_DIR[\s\S]*\b(?:parent|ancestors)\b'
    r'|\b(?:parent|ancestors)\b[\s\S]*CARGO_MANIFEST_DIR'
)
# A crate's folders that only its tests build.
TEST_ONLY_DIRS = {"tests", "benches", "examples"}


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

    Top-level names count only in a file that can reach the repository root: one with a `../`
    walk out of its crate, a `.join("..")` chain, `CARGO_MANIFEST_DIR` with `parent` or
    `ancestors`, or a `repo_root()` call. Elsewhere they name a test's temporary project.

    Not seen: paths built from `parent()` calls or from names held in variables, and a
    top-level name in a file that gets the repository root from another file's helper by
    any name but `repo_root`.
    """
    text = text.replace("\\\\", "/").replace("\\", "/")
    relative = [m.group(0) for m in UP_PATH.finditer(text)]
    for m in JOIN_UP.finditer(text):
        ups = m.group(1).count('".."')
        names = re.findall(r'"([^"]*)"', m.group(2))
        if names:
            relative.append("/".join([".."] * ups + names))
    found = set()
    reaches_root = bool(REACHES_ROOT.search(text))
    for rel in relative:
        for base in (file_dir, crate_dir):
            p = os.path.normpath(os.path.join(base, rel)).replace(os.sep, "/")
            if p == "." or p.startswith("../") or covers(p, crate_dir):
                reaches_root = reaches_root or not p.startswith("../")
                continue
            found.add(p)
    # A top-level name with no walk to the repository root in its file is a path in a test's
    # own temporary project ("package.json", "docs/epics", "apps/web"), not this repository.
    if tops and reaches_root:
        names = "|".join(re.escape(t) for t in sorted(tops))
        for m in re.finditer(rf'(?<=["/])(?:{names})(?=["/]){PATH_TAIL}', text):
            found.add(os.path.normpath(m.group(0)).replace(os.sep, "/"))
    return found


def compiled_in(rel_file: str, crate_dir: str) -> bool:
    """Whether a path named in this file can be part of the crate's own code: anything but
    its tests/, benches/ and examples/ (src/ and build.rs, whatever the macro or attribute:
    include_str!, a fixture macro, #[path]). A path named in tests/ only reaches the crate's
    test binaries, so the crates that depend on it are unchanged."""
    inside = rel_file[len(crate_dir) + 1 :]
    return inside.split("/", 1)[0] not in TEST_ONLY_DIRS


def references(root: str, members: dict[str, str]) -> dict[str, dict[str, bool]]:
    """member -> paths outside its own folder that its Rust source names, each mapped to
    whether it may be compiled into the crate (see compiled_in)."""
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
                compiled = compiled_in(rel_file, crate_dir)
                for p in found - NOT_REPO_READS.get(rel_file, set()):
                    if not covers(crate_dir, p):
                        names[p] = names.get(p, False) or compiled
        refs[name] = names
    return refs


def select(
    changed: list[str],
    members: dict[str, str],
    dependents: dict[str, set[str]],
    refs: dict[str, dict[str, bool]],
) -> Selection:
    """A crate whose code changed (a file in it, or a file it compiles in) selects itself and
    every crate that depends on it. A crate that only reads a changed file when its tests run
    selects itself: its code, and so its dependents, did not change."""
    if not changed:
        return Selection("all", reasons=["no changed files listed, whole workspace"])
    changed_code: set[str] = set()
    readers_only: set[str] = set()
    reasons: list[str] = []
    for path in changed:
        if full_trigger(path):
            return Selection("all", reasons=[f"{path}: shared Rust input, whole workspace"])
        owner = [m for m, d in members.items() if covers(d, path)]
        compiled = sorted(
            m for m, names in refs.items() if any(c and covers(n, path) for n, c in names.items())
        )
        readers = sorted(
            m
            for m, names in refs.items()
            if m not in compiled and any(covers(n, path) for n in names)
        )
        if owner or compiled or readers:
            changed_code.update(owner, compiled)
            readers_only.update(readers)
            parts = [f"in {owner[0]}"] if owner else []
            if compiled:
                parts.append("compiled into " + ", ".join(compiled))
            if readers:
                parts.append("read by the tests of " + ", ".join(readers))
            reasons.append(f"{path}: " + "; ".join(parts))
        elif no_rust_area(path):
            reasons.append(f"{path}: no crate reads it")
        else:
            return Selection("all", reasons=[f"{path}: not attributed to a crate, whole workspace"])
    closure = reverse_closure(changed_code, dependents)
    chosen = closure | readers_only
    if not chosen:
        return Selection("none", reasons=reasons)
    if chosen >= set(members):
        return Selection("all", sorted(chosen), reasons + ["every crate is affected"])
    added = sorted(closure - changed_code)
    if added:
        reasons.append("depend on those: " + ", ".join(added))
    return Selection("some", sorted(chosen), reasons)


def run(cmd: list[str], root: str) -> str:
    return subprocess.run(cmd, cwd=root, check=True, capture_output=True, text=True).stdout


def decide(args: argparse.Namespace) -> Selection:
    if args.event != "pull_request":
        return Selection("all", reasons=[f"{args.event}: whole workspace"])
    if args.changed_files:
        with open(args.changed_files, encoding="utf-8") as fh:
            changed = [line.strip() for line in fh if line.strip()]
    else:
        changed = run(
            ["git", "diff", "--name-only", "--no-renames", f"{args.base}...{args.head}"], args.root
        ).splitlines()
    # MEASUREMENT ONLY (draft PR, never merged): ignore the CI files the stacked PRs change,
    # so this PR's selection is that of its leaf-crate change alone.
    skip = {".github/workflows/ci-and-security.yml", ".config/nextest.toml",
            "scripts/ci/select-crates.py", "scripts/ci/test-select-crates.py"}
    changed = [c for c in changed if c not in skip]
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
    return select(changed, members, dependents, references(args.root, members))


def report(sel: Selection) -> None:
    print(f"scope: {sel.scope}")
    print("packages: " + (" ".join(sel.packages) or "(none)"))
    for r in sel.reasons:
        print(f"  {r}")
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
    parser.add_argument("--base")
    parser.add_argument("--head")
    parser.add_argument("--root", default=".")
    parser.add_argument("--changed-files", help="file with one changed path per line")
    parser.add_argument("--metadata", help="cargo metadata JSON file")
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
