"""Verify a release bundle's updater signature, as Tamma Desktop's updater does.

The updater (tauri-plugin-updater, minisign-verify) trusts a bundle only when its `.sig` is a
minisign signature by the key in `tauri.conf.json` (`plugins.updater.pubkey`). This checks the
same: the key id, the signature over the file (BLAKE2b-512 prehashed, minisign's `ED`, or the
file itself for `Ed`), and the global signature over the signature and its trusted comment.

Ed25519 is libsodium's, through PyNaCl, installed pinned by hash:

    python -m pip install --require-hashes --only-binary :all: \
        -r scripts/requirements/verify-update-signature.txt

    python3 scripts/verify-update-signature.py FILE FILE.sig [--conf tauri.conf.json] \
        [--expect-version v0.1.71]

With --expect-version, the version the signature's trusted comment names must be that one (a
leading `v` is ignored): a bundle of another release, signed as it was, is refused too.

Exits 0 when the signature is good and 1 when it is not, and prints only which, with the file's
name: never a key, a signature or its comments.
"""
import argparse
import base64
import hashlib
import json
import sys
from pathlib import Path

import nacl.exceptions
import nacl.signing

def ed25519_verify(public, msg, signature):
    """Whether `signature` is `public`'s Ed25519 signature of `msg` (libsodium, via PyNaCl)."""
    try:
        nacl.signing.VerifyKey(public).verify(msg, signature)
    except (nacl.exceptions.BadSignatureError, nacl.exceptions.ValueError, ValueError, TypeError):
        return False
    return True


# minisign, as Tauri stores it: each file's text base64-encoded once more.
def _lines(b64_text):
    return base64.b64decode(b64_text.strip()).decode("utf-8").splitlines()


def parse_pubkey(b64_text):
    """`(key_id, public key)` from the updater's `pubkey`."""
    raw = base64.b64decode(_lines(b64_text)[1])
    if len(raw) != 42 or raw[:2] != b"Ed":
        raise ValueError("not a minisign Ed25519 public key")
    return raw[2:10], raw[10:]


def parse_signature(b64_text):
    """`(algorithm, key_id, signature, trusted comment, global signature)` from a `.sig`."""
    lines = _lines(b64_text)
    if len(lines) < 4 or not lines[2].startswith("trusted comment: "):
        raise ValueError("not a minisign signature")
    raw = base64.b64decode(lines[1])
    if len(raw) != 74 or raw[:2] not in (b"ED", b"Ed"):
        raise ValueError("not a minisign Ed25519 signature")
    trusted = lines[2][len("trusted comment: "):]
    return raw[:2], raw[2:10], raw[10:], trusted, base64.b64decode(lines[3])


def verify(pubkey_b64, sig_b64, data=None, prehash=None):
    """The trusted comment when the signature is good; `ValueError` when it is not. `prehash`
    is the file's BLAKE2b-512 digest, for an `ED` signature without reading the file."""
    key_id, public = parse_pubkey(pubkey_b64)
    alg, sig_key_id, signature, trusted, global_sig = parse_signature(sig_b64)
    if sig_key_id != key_id:
        raise ValueError("signed by another key")
    if alg == b"ED":
        msg = prehash if prehash is not None else hashlib.blake2b(data).digest()
    elif data is not None:
        msg = data
    else:
        raise ValueError("a legacy signature needs the file itself")
    if not ed25519_verify(public, msg, signature):
        raise ValueError("the signature does not match the file")
    if not ed25519_verify(public, signature + trusted.encode("utf-8"), global_sig):
        raise ValueError("the trusted comment is not signed")
    return trusted


def signed_version(trusted):
    """The `version:` field of a trusted comment (Tauri writes `timestamp:… file:… version:…`,
    tab-separated), or None."""
    for field in trusted.split("\t"):
        if field.startswith("version:"):
            return field[len("version:"):]
    return None


def is_version(trusted, expected):
    """Whether the trusted comment names `expected` (a leading `v` on it is ignored)."""
    return signed_version(trusted) == expected.removeprefix("v")


def updater_pubkey(conf):
    return json.loads(Path(conf).read_text())["plugins"]["updater"]["pubkey"]


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("file", type=Path)
    parser.add_argument("sig", type=Path)
    parser.add_argument("--conf", default="apps/desktop/src-tauri/tauri.conf.json")
    parser.add_argument("--expect-version")
    args = parser.parse_args(argv)
    try:
        trusted = verify(updater_pubkey(args.conf), args.sig.read_text(), data=args.file.read_bytes())
    except ValueError:
        print(f"signature refused: {args.file.name}", file=sys.stderr)
        return 1
    if args.expect_version is not None and not is_version(trusted, args.expect_version):
        print(f"signed for another version: {args.file.name}", file=sys.stderr)
        return 1
    print(f"signature good: {args.file.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
