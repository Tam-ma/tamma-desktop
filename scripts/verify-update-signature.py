"""Verify a release bundle's updater signature, as Tamma Desktop's updater does.

The updater (tauri-plugin-updater, minisign-verify) trusts a bundle only when its `.sig` is a
minisign signature by the key in `tauri.conf.json` (`plugins.updater.pubkey`). This checks the
same: the key id, the signature over the file (BLAKE2b-512 prehashed, minisign's `ED`, or the
file itself for `Ed`), and the global signature over the signature and its trusted comment.

Ed25519 verification is RFC 8032's reference algorithm, so nothing is installed on a runner.

    python3 scripts/verify-update-signature.py FILE FILE.sig [--conf tauri.conf.json]

Exits 0 when the signature is good, 1 when it is not, and prints the trusted comment only.
"""
import argparse
import base64
import hashlib
import json
import sys
from pathlib import Path

# RFC 8032, section 5.1 (Ed25519), verification only.
P = 2**255 - 19
Q = 2**252 + 27742317777372353535851937790883648493


def _inv(x):
    return pow(x, P - 2, P)


D = -121665 * _inv(121666) % P
SQRT_M1 = pow(2, (P - 1) // 4, P)


def _add(a, b):
    x1, y1, z1, t1 = a
    x2, y2, z2, t2 = b
    aa = (y1 - x1) * (y2 - x2) % P
    bb = (y1 + x1) * (y2 + x2) % P
    cc = 2 * t1 * t2 * D % P
    dd = 2 * z1 * z2 % P
    e, f, g, h = bb - aa, dd - cc, dd + cc, bb + aa
    return (e * f, g * h, f * g, e * h)


def _mul(s, point):
    out = (0, 1, 1, 0)
    while s > 0:
        if s & 1:
            out = _add(out, point)
        point = _add(point, point)
        s >>= 1
    return out


def _equal(a, b):
    return (a[0] * b[2] - b[0] * a[2]) % P == 0 and (a[1] * b[2] - b[1] * a[2]) % P == 0


def _recover_x(y, sign):
    if y >= P:
        return None
    x2 = (y * y - 1) * _inv(D * y * y + 1)
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (P + 3) // 8, P)
    if (x * x - x2) % P != 0:
        x = x * SQRT_M1 % P
    if (x * x - x2) % P != 0:
        return None
    if (x & 1) != sign:
        x = P - x
    return x


def _decompress(s):
    if len(s) != 32:
        return None
    y = int.from_bytes(s, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    return None if x is None else (x, y, 1, x * y % P)


_GY = 4 * _inv(5) % P
_GX = _recover_x(_GY, 0)
G = (_GX, _GY, 1, _GX * _GY % P)


def ed25519_verify(public, msg, signature):
    if len(public) != 32 or len(signature) != 64:
        return False
    a = _decompress(public)
    r = _decompress(signature[:32])
    if a is None or r is None:
        return False
    s = int.from_bytes(signature[32:], "little")
    if s >= Q:
        return False
    h = int.from_bytes(hashlib.sha512(signature[:32] + public + msg).digest(), "little") % Q
    return _equal(_mul(s, G), _add(r, _mul(h, a)))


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


def updater_pubkey(conf):
    return json.loads(Path(conf).read_text())["plugins"]["updater"]["pubkey"]


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("file", type=Path)
    parser.add_argument("sig", type=Path)
    parser.add_argument("--conf", default="apps/desktop/src-tauri/tauri.conf.json")
    args = parser.parse_args(argv)
    try:
        trusted = verify(
            updater_pubkey(args.conf), args.sig.read_text(), data=args.file.read_bytes()
        )
    except ValueError as e:
        print(f"signature refused: {e}", file=sys.stderr)
        return 1
    print(f"signature good: {trusted}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
