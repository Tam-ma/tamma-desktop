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

STRING_LITERAL = re.compile(r'"((?:[^"\\\n]|\\.)*)"')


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
    """Repo-relative paths a source file names: `../` paths resolved from its folder and from
    its crate's folder (`CARGO_MANIFEST_DIR`), and paths that start with a top-level folder."""
    found = set()
    for match in STRING_LITERAL.finditer(text):
        lit = match.group(1).replace("\\\\", "/")
        if "../" in lit:
            rel = lit.lstrip("/")
            for base in (file_dir, crate_dir):
                p = os.path.normpath(os.path.join(base, rel)).replace(os.sep, "/")
                if p != "." and not p.startswith("../"):
                    found.add(p)
        else:
            head = lit.split("/", 1)[0]
            if head in tops and "/" in lit.strip("/"):
                found.add(os.path.normpath(lit).replace(os.sep, "/"))
    return found


def references(root: str, members: dict[str, str]) -> dict[str, set[str]]:
    """member -> paths outside its own folder that its Rust source names."""
    tops = {e for e in os.listdir(root) if os.path.isdir(os.path.join(root, e))} - {
        ".git",
        "target",
    }
    refs: dict[str, set[str]] = {}
    for name, crate_dir in members.items():
        names: set[str] = set()
        for dirpath, dirnames, filenames in os.walk(os.path.join(root, crate_dir)):
            dirnames[:] = [d for d in dirnames if d != "target"]
            rel_dir = os.path.relpath(dirpath, root).replace(os.sep, "/")
            for f in filenames:
                if f.endswith(".rs"):
                    with open(os.path.join(dirpath, f), encoding="utf-8", errors="replace") as fh:
                        names |= literal_paths(fh.read(), rel_dir, crate_dir, tops)
        # A bare top-level folder or one of the crate's own parents is a walk up to the
        # repository root (`join("../..")`), not a file the tests read.
        refs[name] = {
            p
            for p in names
            if "/" in p and not covers(crate_dir, p) and not covers(p, crate_dir)
        }
    return refs


def select(
    changed: list[str],
    members: dict[str, str],
    dependents: dict[str, set[str]],
    refs: dict[str, set[str]],
) -> Selection:
    seeds: set[str] = set()
    reasons: list[str] = []
    for path in changed:
        if full_trigger(path):
            return Selection("all", reasons=[f"{path}: shared Rust input, whole workspace"])
        owner = [m for m, d in members.items() if covers(d, path)]
        readers = sorted(m for m, names in refs.items() if any(covers(n, path) for n in names))
        if owner or readers:
            seeds.update(owner, readers)
            parts = [f"in {owner[0]}"] if owner else []
            if readers:
                parts.append("named by " + ", ".join(readers))
            reasons.append(f"{path}: " + "; ".join(parts))
        elif no_rust_area(path):
            reasons.append(f"{path}: no crate reads it")
        else:
            return Selection("all", reasons=[f"{path}: not attributed to a crate, whole workspace"])
    if not seeds:
        return Selection("none", reasons=reasons)
    chosen = reverse_closure(seeds, dependents)
    if chosen >= set(members):
        return Selection("all", sorted(chosen), reasons + ["every crate is affected"])
    added = sorted(chosen - seeds)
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
    if out := os.environ.get("GITHUB_OUTPUT"):
        with open(out, "a", encoding="utf-8") as fh:
            fh.write(f"scope={sel.scope}\npackages={' '.join(sel.packages)}\n")
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(f"### Rust tests: {sel.scope}\n\n")
            if sel.scope == "some":
                fh.write("Crates: " + ", ".join(f"`{p}`" for p in sel.packages) + "\n\n")
            fh.write("".join(f"- {r}\n" for r in sel.reasons) + "\n")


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
        sel = Selection("all", reasons=[f"selection failed ({err!r}), whole workspace"])
    report(sel)
    return 0


if __name__ == "__main__":
    sys.exit(main())
