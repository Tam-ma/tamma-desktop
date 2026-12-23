"""Tests for verify-update-signature.py against a real signed release bundle.

The vector is v0.1.70's TammaDesktop-windows-x64-setup.exe as published: its .sig unchanged and
the BLAKE2b-512 digest of its bytes (the file itself is 50 MB and not kept here). The key is the
updater's, read from tauri.conf.json, so a rotated key fails this test until the vector is
renewed from a release signed with the new key.
"""
import base64
import importlib.util
import sys
from pathlib import Path

import nacl.signing

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("verify", HERE / "verify-update-signature.py")
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)

PUBKEY = verify.updater_pubkey(HERE.parent / "apps/desktop/src-tauri/tauri.conf.json")
SIG = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUeFZYVXErUTF5d01YR3FPQU51akZCMjdFTDhSVE5xWTVpRUx3bklBRTlUME1rb0I5TjVOdUpGbDhrNjVlb2dLdVJFZHd4RUI4R2VhbWJXVDVBVm9PaUxEbkZUeldCaWd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MDMyMTE4CWZpbGU6VGFtbWFEZXNrdG9wXzAuMS43MF94NjQtc2V0dXAuZXhlCXZlcnNpb246MC4xLjcwCmFob2xEcEU1UzM1ZUU4N015dENaSjQwRG9xSjJ4cVQyNkpOZWR4L0RMYkF1VjJCeEcyOGVYYWRvVTh0THpuZXdHTDF2bnhvNXBnOEtKQUNUdjlnZ0JBPT0K"
PREHASH = bytes.fromhex(
    "a96ca3d6f55b99e646d12bcb562f92218f5fbdb36512f784b27ea0a3bfe70eae"
    "57f433da7b9ca01d8ed7bc57a36bbde726f12592cd0fc4b21ff0e0f5f5288ec2"
)


def refused(**kwargs):
    try:
        verify.verify(**kwargs)
    except ValueError as e:
        return str(e)
    return None


def resign(lines):
    return base64.b64encode("\n".join(lines).encode()).decode()


def minisign_b64(*lines):
    """A minisign file as Tauri stores it: its text base64-encoded once more."""
    return base64.b64encode(("\n".join(lines) + "\n").encode()).decode()


def legacy_vector(data):
    """A key of this test's own, and its legacy `Ed` signature of `data` (the file itself, not
    a digest), for the path no Tauri release uses now but the updater still takes."""
    key = nacl.signing.SigningKey(bytes(range(32)))
    key_id = b"\x01\x02\x03\x04\x05\x06\x07\x08"
    public = key.verify_key.encode()
    pubkey = minisign_b64(
        "untrusted comment: test key",
        base64.b64encode(b"Ed" + key_id + public).decode(),
    )
    signature = key.sign(data).signature
    trusted = "timestamp:1\tfile:legacy.bin\tversion:0.1.71"
    global_sig = key.sign(signature + trusted.encode()).signature
    sig = minisign_b64(
        "untrusted comment: signature",
        base64.b64encode(b"Ed" + key_id + signature).decode(),
        "trusted comment: " + trusted,
        base64.b64encode(global_sig).decode(),
    )
    return pubkey, sig


def main():
    trusted = verify.verify(PUBKEY, SIG, prehash=PREHASH)
    assert trusted.endswith("file:TammaDesktop_0.1.70_x64-setup.exe\tversion:0.1.70"), trusted

    other = bytes([PREHASH[0] ^ 1]) + PREHASH[1:]
    assert refused(pubkey_b64=PUBKEY, sig_b64=SIG, prehash=other) == (
        "the signature does not match the file"
    )

    lines = base64.b64decode(SIG).decode().splitlines()
    moved = lines[:2] + [lines[2].replace("0.1.70", "0.1.99")] + lines[3:]
    assert refused(pubkey_b64=PUBKEY, sig_b64=resign(moved), prehash=PREHASH) == (
        "the trusted comment is not signed"
    )

    raw = bytearray(base64.b64decode(lines[1]))
    raw[2] ^= 1
    other_key = lines[:1] + [base64.b64encode(bytes(raw)).decode()] + lines[2:]
    assert refused(pubkey_b64=PUBKEY, sig_b64=resign(other_key), prehash=PREHASH) == (
        "signed by another key"
    )

    assert refused(pubkey_b64=PUBKEY, sig_b64=resign(["x"]), prehash=PREHASH) == (
        "not a minisign signature"
    )
    # The legacy `Ed` form signs the file itself.
    data = b"a legacy bundle\n"
    pubkey, sig = legacy_vector(data)
    assert verify.verify(pubkey, sig, data=data).endswith("version:0.1.71")
    assert refused(pubkey_b64=pubkey, sig_b64=sig, data=data + b"x") == (
        "the signature does not match the file"
    )
    assert refused(pubkey_b64=pubkey, sig_b64=sig, prehash=PREHASH) == (
        "a legacy signature needs the file itself"
    )

    # The signed version must be the release's tag.
    assert verify.is_version(trusted, "v0.1.70")
    assert verify.is_version(trusted, "0.1.70")
    assert not verify.is_version(trusted, "v0.1.71")
    assert not verify.is_version("timestamp:1\tfile:x", "v0.1.70")

    print("verify-update-signature: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
