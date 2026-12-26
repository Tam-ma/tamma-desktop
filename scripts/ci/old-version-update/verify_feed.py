"""Release checksum verifier and live Tauri updater feed check.

Verifies:
1. Downloaded release files match their exact entries in SHA256SUMS.txt.
2. The live updater feed URL embedded in the `from` release's `tauri.conf.json`
   (`plugins.updater.endpoints[0]`) offers the target `to` version for `darwin-aarch64`,
   its bundle matches `to`'s SHA256SUMS.txt, and its minisign signature verifies using
   the `pubkey` inside `from`'s `tauri.conf.json` via `scripts/verify-update-signature.py`.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path
from typing import Iterable

TAG_RE = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$")
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
PLATFORM_KEY = "darwin-aarch64"
BUNDLE_ASSET = "TammaDesktop-macos-arm64.app.tar.gz"


def validate_tag(tag: str) -> str:
    if not TAG_RE.match(tag):
        raise ValueError(f"invalid release tag: {tag!r}")
    return tag


def parse_sha256sums(text: str) -> dict[str, str]:
    """Parse standard `sha256sum` output into `{filename: lowercase_hex_digest}`."""
    entries: dict[str, str] = {}
    for lineno, raw_line in enumerate(text.splitlines(), start=1):
        line = raw_line.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"malformed SHA256SUMS line {lineno}: {raw_line!r}")
        digest, name = parts[0], parts[1].lstrip("*").strip()
        if not HEX64_RE.match(digest):
            raise ValueError(f"invalid sha256 digest on line {lineno}: {digest!r}")
        if not name:
            raise ValueError(f"missing filename on line {lineno}")
        if name in entries:
            raise ValueError(f"duplicate filename in SHA256SUMS: {name!r}")
        entries[name] = digest.lower()
    if not entries:
        raise ValueError("SHA256SUMS.txt is empty")
    return entries


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def verify_sha256sums(sums_path: Path, files: Iterable[Path]) -> dict[str, str]:
    """Verify every path in `files` matches its exact entry in `sums_path`."""
    expected = parse_sha256sums(sums_path.read_text(encoding="utf-8"))
    verified: dict[str, str] = {}
    file_list = list(files)
    if not file_list:
        raise ValueError("no files provided for SHA256SUMS verification")
    for path in file_list:
        if not path.is_file():
            raise FileNotFoundError(f"file to verify does not exist: {path}")
        want = expected.get(path.name)
        if want is None:
            raise ValueError(f"{path.name} is missing from {sums_path.name}")
        got = sha256_file(path)
        if got != want:
            raise ValueError(
                f"SHA-256 mismatch for {path.name}: expected {want}, got {got}"
            )
        verified[path.name] = got
    return verified


def extract_updater_config(tauri_conf: dict) -> tuple[str, str]:
    updater = tauri_conf.get("plugins", {}).get("updater", {})
    endpoints = updater.get("endpoints")
    pubkey = updater.get("pubkey")
    if not isinstance(endpoints, list) or not endpoints or not isinstance(endpoints[0], str):
        raise ValueError("tauri.conf.json missing plugins.updater.endpoints[0]")
    if not isinstance(pubkey, str) or not pubkey.strip():
        raise ValueError("tauri.conf.json missing plugins.updater.pubkey")
    return endpoints[0], pubkey.strip()


def validate_feed_payload(
    feed: dict,
    *,
    expected_to_tag: str,
    platform_key: str = PLATFORM_KEY,
    expected_asset: str = BUNDLE_ASSET,
) -> tuple[str, str]:
    """Validate `latest.json` offers `expected_to_tag` for `platform_key`; return `(url, signature)`."""
    want_version = expected_to_tag.removeprefix("v")
    got_version = feed.get("version")
    if got_version != want_version:
        raise ValueError(
            f"live updater feed offers version {got_version!r}, expected {want_version!r} ({expected_to_tag})"
        )
    platforms = feed.get("platforms")
    if not isinstance(platforms, dict) or platform_key not in platforms:
        raise ValueError(f"live updater feed missing platform {platform_key!r}")
    entry = platforms[platform_key]
    if not isinstance(entry, dict):
        raise ValueError(f"live updater feed platform entry for {platform_key!r} is not an object")
    url = entry.get("url")
    sig = entry.get("signature")
    if not isinstance(url, str) or not url.startswith("https://"):
        raise ValueError(f"live updater feed has invalid url for {platform_key!r}: {url!r}")
    if not url.endswith(f"/{expected_to_tag}/{expected_asset}"):
        raise ValueError(
            f"live updater feed url {url!r} does not target {expected_to_tag}/{expected_asset}"
        )
    if not isinstance(sig, str) or not sig.strip():
        raise ValueError(f"live updater feed missing signature for {platform_key!r}")
    return url, sig.strip()


def _download_url(url: str, dest: Path, timeout: float = 120.0) -> None:
    req = urllib.request.Request(
        url,
        headers={"User-Agent": "tamma-old-version-update-ci/1.0"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        if resp.status != 200:
            raise RuntimeError(f"GET {url} returned HTTP {resp.status}")
        with dest.open("wb") as out:
            while True:
                chunk = resp.read(1024 * 1024)
                if not chunk:
                    break
                out.write(chunk)


def verify_live_feed(
    *,
    from_conf_path: Path,
    to_tag: str,
    repo_root: Path,
    to_sha256sums_url: str | None = None,
    feed_url_override: str | None = None,
) -> dict[str, str]:
    """Fetch the live updater feed named in `from`'s tauri.conf.json and verify `to`."""
    validate_tag(to_tag)
    conf = json.loads(from_conf_path.read_text(encoding="utf-8"))
    endpoint_url, _pubkey = extract_updater_config(conf)
    feed_url = feed_url_override or endpoint_url

    with tempfile.TemporaryDirectory(prefix="tamma-feed-check-") as tmp:
        tmp_dir = Path(tmp)
        feed_path = tmp_dir / "latest.json"
        print(f"Fetching live updater feed: {feed_url}")
        _download_url(feed_url, feed_path)
        feed = json.loads(feed_path.read_text(encoding="utf-8"))

        bundle_url, signature = validate_feed_payload(feed, expected_to_tag=to_tag)
        bundle_path = tmp_dir / BUNDLE_ASSET
        sig_path = tmp_dir / f"{BUNDLE_ASSET}.sig"
        sig_path.write_text(signature + "\n", encoding="utf-8")

        print(f"Downloading bundle advertised by feed: {bundle_url}")
        _download_url(bundle_url, bundle_path)

        if to_sha256sums_url:
            sums_path = tmp_dir / "SHA256SUMS.txt"
            print(f"Checking bundle digest against {to_sha256sums_url}")
            _download_url(to_sha256sums_url, sums_path)
            verify_sha256sums(sums_path, [bundle_path])

        verifier = repo_root / "scripts" / "verify-update-signature.py"
        cmd = [
            sys.executable,
            "-I",
            str(verifier),
            "--conf",
            str(from_conf_path),
            "--expect-version",
            to_tag,
            str(bundle_path),
            str(sig_path),
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.stdout.strip():
            print(proc.stdout.strip())
        if proc.returncode != 0:
            if proc.stderr.strip():
                print(proc.stderr.strip(), file=sys.stderr)
            raise RuntimeError(
                f"updater signature verification failed for {to_tag} using {from_conf_path}"
            )

        return {
            "feed_url": feed_url,
            "version": str(feed["version"]),
            "platform": PLATFORM_KEY,
            "bundle_url": bundle_url,
            "bundle_sha256": sha256_file(bundle_path),
        }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify live updater feed offers `to` and validates against `from`'s pubkey."
    )
    parser.add_argument("--from-conf", type=Path, required=True)
    parser.add_argument("--to-tag", required=True)
    parser.add_argument("--repo-root", type=Path, default=Path("."))
    parser.add_argument("--release-repo", default="Tam-ma/tamma-desktop")
    parser.add_argument("--feed-url", default=None)
    args = parser.parse_args(argv)

    to_tag = validate_tag(args.to_tag)
    sums_url = f"https://github.com/{args.release_repo}/releases/download/{to_tag}/SHA256SUMS.txt"
    result = verify_live_feed(
        from_conf_path=args.from_conf,
        to_tag=to_tag,
        repo_root=args.repo_root.resolve(),
        to_sha256sums_url=sums_url,
        feed_url_override=args.feed_url,
    )
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
