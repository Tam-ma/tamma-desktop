#!/usr/bin/env python3
"""Vendor the SaaS role+action prompt store into Desktop's built-in config layer.

The SaaS (Tam-ma/tamma) keeps one prompt per role and action at
`apps/tamma-elsa/src/Tamma.Api/Prompts/<role>/<action>.md`, plus `<role>/_system.md`.
Desktop ships a byte-for-byte copy under `crates/tamma-threads/prompts/roles/`, pinned to one
SaaS commit. Nothing is fetched at runtime: `tamma-threads` embeds the files at build time.

Usage:
  sync-saas-prompts.py sync <commit-sha | branch>   re-pin: copy the files, rewrite lock + manifest
  sync-saas-prompts.py sync <sha> --source DIR      same, from a local copy of the Prompts folder
  sync-saas-prompts.py check                        vendored files match the committed manifest
  sync-saas-prompts.py check --upstream             ...and match the pinned SaaS commit (network)

Re-pinning is one command: `sync <sha>` rewrites the files, `saas-prompts.lock` and
`saas-prompts.sha256`. No Rust or TypeScript needs editing; the build picks the files up.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPOSITORY = "Tam-ma/tamma"
UPSTREAM_PATH = "apps/tamma-elsa/src/Tamma.Api/Prompts"
ROOT = Path(__file__).resolve().parent.parent
VENDOR_DIR = ROOT / "crates" / "tamma-threads" / "prompts"
LOCK_NAME = "saas-prompts.lock"
MANIFEST_NAME = "saas-prompts.sha256"

ROLE_RE = re.compile(r"^[a-z][a-z0-9_]*$")
ACTION_RE = re.compile(r"^(_system|[a-z][a-z0-9-]*)\.md$")
SHA_RE = re.compile(r"^[0-9a-f]{40}$")

# Secret-looking or instance-specific content. Mirrors the CI "No-Secret & No-Instance Guard"
# and adds the token prefixes Tamma's own scanners know.
FORBIDDEN = [
    (re.compile(r"/Users/[A-Za-z0-9._-]+/"), "personal macOS path"),
    (re.compile(r"/home/[A-Za-z0-9._-]+/"), "personal Linux path"),
    # One or two backslashes: a real path (`C:\Users\name`) or an escaped one in code or JSON.
    (re.compile(r"C:\\{1,2}Users\\{1,2}[A-Za-z0-9._-]+", re.I), "personal Windows path"),
    (re.compile(r"sk" r"-ant-|sk" r"-proj-|sk_live_"), "API key prefix"),
    (re.compile(r"gh[pousr]_[A-Za-z0-9]{20,}|github_pat_"), "GitHub token"),
    (re.compile(r"lin" r"_api_"), "Linear API key"),
    (re.compile(r"xox[abpr]-"), "Slack token"),
    (re.compile(r"AKIA[0-9A-Z]{16}"), "AWS access key"),
    (re.compile(r"AIza[0-9A-Za-z_-]{30,}"), "Google API key"),
    (re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"), "private key"),
    (re.compile(r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}"), "JWT"),
    (re.compile(r"https?://(?!\.\.\.)[^\s\"')]+"), "concrete URL (prompts ship generic)"),
]


class SyncError(Exception):
    pass


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def collect(prompts_dir: Path) -> dict[str, bytes]:
    """`roles/<role>/<file>.md` -> bytes, validating the layout."""
    if not prompts_dir.is_dir():
        raise SyncError(f"no prompts folder at {prompts_dir}")
    files: dict[str, bytes] = {}
    problems: list[str] = []
    for role_dir in sorted(p for p in prompts_dir.iterdir() if not p.name.startswith(".")):
        if not role_dir.is_dir() or role_dir.is_symlink():
            problems.append(f"unexpected entry {role_dir.name}")
            continue
        if not ROLE_RE.match(role_dir.name):
            problems.append(f"bad role folder name {role_dir.name}")
            continue
        names = sorted(p.name for p in role_dir.iterdir())
        if "_system.md" not in names:
            problems.append(f"{role_dir.name} has no _system.md")
        for name in names:
            path = role_dir / name
            if path.is_symlink() or not path.is_file() or not ACTION_RE.match(name):
                problems.append(f"unexpected file {role_dir.name}/{name}")
                continue
            files[f"roles/{role_dir.name}/{name}"] = path.read_bytes()
    if problems:
        raise SyncError("upstream layout check failed:\n  " + "\n  ".join(problems))
    if not files:
        raise SyncError("no prompt files found")
    return files


def scan(files: dict[str, bytes]) -> list[str]:
    """Secret-like or instance-specific findings, as `file:line: reason`."""
    hits = []
    for rel, data in sorted(files.items()):
        try:
            text = data.decode("utf-8")
        except UnicodeDecodeError:
            hits.append(f"{rel}: not UTF-8")
            continue
        if not text.startswith("---\n") or "\n---" not in text[3:]:
            hits.append(f"{rel}: missing front matter")
        for lineno, line in enumerate(text.splitlines(), 1):
            for pattern, reason in FORBIDDEN:
                if pattern.search(line):
                    hits.append(f"{rel}:{lineno}: {reason}")
    return hits


def manifest_text(files: dict[str, bytes]) -> str:
    return "".join(f"{sha256(data)}  {rel}\n" for rel, data in sorted(files.items()))


def tree_digest(files: dict[str, bytes]) -> str:
    return sha256(manifest_text(files).encode())


def lock_text(commit: str, files: dict[str, bytes]) -> str:
    return (
        "# Pinned SaaS prompt store. Rewritten by scripts/sync-saas-prompts.py; do not edit by hand.\n"
        f'repository = "{REPOSITORY}"\n'
        f'path = "{UPSTREAM_PATH}"\n'
        f'commit = "{commit}"\n'
        f"files = {len(files)}\n"
        f'tree_sha256 = "{tree_digest(files)}"\n'
    )


def read_lock(vendor_dir: Path) -> dict[str, str]:
    lock = vendor_dir / LOCK_NAME
    if not lock.is_file():
        raise SyncError(f"missing {lock}")
    out = {}
    for line in lock.read_text().splitlines():
        m = re.match(r'^(\w+) = "?([^"]*)"?$', line.strip())
        if m:
            out[m.group(1)] = m.group(2)
    if not SHA_RE.match(out.get("commit", "")):
        raise SyncError(f"{LOCK_NAME} has no 40-character commit")
    return out


def vendored(vendor_dir: Path) -> dict[str, bytes]:
    roles = vendor_dir / "roles"
    if not roles.is_dir():
        return {}
    return {
        p.relative_to(vendor_dir).as_posix(): p.read_bytes()
        for p in sorted(roles.rglob("*"))
        if p.is_file()
    }


def git(*args: str, cwd: Path | None = None) -> str:
    return subprocess.run(
        ["git", *args], cwd=cwd, check=True, capture_output=True, text=True
    ).stdout.strip()


def pick_ref(ls_remote: str, ref: str) -> str:
    """The commit `git ls-remote` lists for exactly `refs/heads/<ref>` (else exactly `<ref>`)."""
    rows = []
    for line in ls_remote.splitlines():
        sha, sep, full_ref = line.partition("\t")
        if sep:
            rows.append((sha.strip(), full_ref.strip()))
    for wanted in (f"refs/heads/{ref}", ref):
        for sha, full_ref in rows:
            if full_ref == wanted:
                if not SHA_RE.match(sha):
                    raise SyncError(f"`{full_ref}` in {REPOSITORY} resolved to a malformed commit `{sha}`")
                return sha
    raise SyncError(f"cannot resolve `{ref}` in {REPOSITORY}")


def resolve_commit(ref: str) -> str:
    if SHA_RE.match(ref):
        return ref
    return pick_ref(git("ls-remote", f"https://github.com/{REPOSITORY}.git", ref), ref)


def fetch_upstream(commit: str, into: Path) -> Path:
    """Shallow, sparse fetch of the Prompts folder at `commit`; returns that folder."""
    git("init", "-q", cwd=into)
    git("remote", "add", "origin", f"https://github.com/{REPOSITORY}.git", cwd=into)
    git("sparse-checkout", "set", "--no-cone", f"/{UPSTREAM_PATH}/", cwd=into)
    git("fetch", "-q", "--depth", "1", "--filter=blob:none", "origin", commit, cwd=into)
    git("checkout", "-q", "FETCH_HEAD", cwd=into)
    return into / UPSTREAM_PATH


def write(vendor_dir: Path, commit: str, files: dict[str, bytes]) -> None:
    roles = vendor_dir / "roles"
    if roles.exists():
        shutil.rmtree(roles)
    for rel, data in files.items():
        dest = vendor_dir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    (vendor_dir / MANIFEST_NAME).write_text(manifest_text(files))
    (vendor_dir / LOCK_NAME).write_text(lock_text(commit, files))


def sync(ref: str, source: Path | None, vendor_dir: Path) -> str:
    if source is not None:
        if not SHA_RE.match(ref):
            raise SyncError("with --source, pass the 40-character commit the folder came from")
        commit, files = ref, collect(source)
    else:
        commit = resolve_commit(ref)
        with tempfile.TemporaryDirectory() as tmp:
            files = collect(fetch_upstream(commit, Path(tmp)))
    hits = scan(files)
    if hits:
        raise SyncError("refusing to vendor; secret-like or instance-specific content:\n  " + "\n  ".join(hits))
    write(vendor_dir, commit, files)
    return commit


def diff(expected: dict[str, bytes], actual: dict[str, bytes]) -> list[str]:
    out = []
    for rel in sorted(set(expected) | set(actual)):
        if rel not in actual:
            out.append(f"missing: {rel}")
        elif rel not in expected:
            out.append(f"extra: {rel}")
        elif expected[rel] != actual[rel]:
            out.append(f"changed: {rel}")
    return out


def check(vendor_dir: Path, upstream: bool, source: Path | None = None) -> list[str]:
    """Drift findings (empty when the vendored copy is exact)."""
    lock = read_lock(vendor_dir)
    files = vendored(vendor_dir)
    problems = []
    manifest = vendor_dir / MANIFEST_NAME
    if not manifest.is_file():
        problems.append(f"missing {MANIFEST_NAME}")
    elif manifest.read_text() != manifest_text(files):
        recorded = {}
        for line in manifest.read_text().splitlines():
            digest, _, rel = line.partition("  ")
            recorded[rel] = digest
        current = {rel: sha256(data) for rel, data in files.items()}
        for rel in sorted(set(recorded) | set(current)):
            if recorded.get(rel) != current.get(rel):
                state = "missing" if rel not in current else "extra" if rel not in recorded else "changed"
                problems.append(f"{state}: {rel} (vs {MANIFEST_NAME})")
    if lock.get("tree_sha256") != tree_digest(files):
        problems.append(f"{LOCK_NAME} tree_sha256 does not match the vendored files")
    if lock.get("files") != str(len(files)):
        problems.append(f"{LOCK_NAME} file count does not match the vendored files")
    problems.extend(f"{h}" for h in scan(files))
    if upstream or source is not None:
        if source is not None:
            pinned = collect(source)
            problems.extend(f"{d} (vs pinned source)" for d in diff(pinned, files))
        else:
            with tempfile.TemporaryDirectory() as tmp:
                pinned = collect(fetch_upstream(lock["commit"], Path(tmp)))
                problems.extend(f"{d} (vs {REPOSITORY}@{lock['commit'][:12]})" for d in diff(pinned, files))
    return problems


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("sync", help="re-pin to a SaaS commit")
    s.add_argument("ref", help="commit SHA (or a branch name, resolved to its current SHA)")
    s.add_argument("--source", type=Path, help="local copy of the Prompts folder at that commit")
    c = sub.add_parser("check", help="fail when the vendored files drift")
    c.add_argument("--upstream", action="store_true", help="also compare with the pinned SaaS commit")
    c.add_argument("--source", type=Path, help="compare with this local copy instead of fetching")
    for p in (s, c):
        p.add_argument("--vendor-dir", type=Path, default=VENDOR_DIR, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    try:
        if args.cmd == "sync":
            commit = sync(args.ref, args.source, args.vendor_dir)
            count = len(vendored(args.vendor_dir))
            print(f"Vendored {count} prompt files from {REPOSITORY}@{commit}.")
            return 0
        problems = check(args.vendor_dir, args.upstream, args.source)
        if problems:
            print("SaaS prompt store drift:", file=sys.stderr)
            for p in problems:
                print(f"  {p}", file=sys.stderr)
            print("Run `python3 scripts/sync-saas-prompts.py sync <commit>` to re-pin.", file=sys.stderr)
            return 1
        lock = read_lock(args.vendor_dir)
        where = f" and {REPOSITORY}@{lock['commit'][:12]}" if args.upstream else ""
        print(f"Vendored SaaS prompts match the manifest{where}.")
        return 0
    except (SyncError, subprocess.CalledProcessError) as e:
        detail = e.stderr if isinstance(e, subprocess.CalledProcessError) else str(e)
        print(f"error: {detail}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
