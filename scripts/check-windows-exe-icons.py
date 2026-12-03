#!/usr/bin/env python3
"""Check that Windows exes embed Tamma's app icon.

    python3 scripts/check-windows-exe-icons.py --ico apps/desktop/src-tauri/icons/icon.ico \
        path/to/TammaDesktop.exe path/to/tammad.exe path/to/tamma.exe

For each exe it reads the first icon group in the exe's resources (the one Explorer, the
taskbar and shortcuts show) and compares its images with the images in the .ico file: the same
sizes, and byte-for-byte the same image data (so the same pixels). Exits 1 and prints a GitHub
`::error::` line for every exe that has no icon or a different one.

Standard library only, so it runs on any OS and needs no install step.
"""

from __future__ import annotations

import argparse
import hashlib
import struct
import sys
from dataclasses import dataclass
from pathlib import Path

RT_ICON = 3
RT_GROUP_ICON = 14
IMAGE_DIRECTORY_ENTRY_RESOURCE = 2


class IconCheckError(Exception):
    pass


@dataclass(frozen=True)
class IconImage:
    width: int
    height: int
    data: bytes

    @property
    def sha256(self) -> str:
        return hashlib.sha256(self.data).hexdigest()

    def label(self) -> str:
        return f"{self.width}x{self.height} ({len(self.data)} bytes, sha256 {self.sha256[:12]})"


def _unpack(fmt: str, data: bytes, offset: int, what: str) -> tuple:
    size = struct.calcsize(fmt)
    if offset < 0 or offset + size > len(data):
        raise IconCheckError(f"truncated {what} at offset {offset}")
    return struct.unpack_from(fmt, data, offset)


def _dimension(value: int) -> int:
    # In icon directories a width or height of 0 means 256.
    return value or 256


def read_ico(data: bytes) -> list[IconImage]:
    reserved, kind, count = _unpack("<HHH", data, 0, "icon header")
    if reserved != 0 or kind != 1 or count == 0:
        raise IconCheckError("not an .ico file")
    images = []
    for i in range(count):
        w, h, _colors, _res, _planes, _bits, size, offset = _unpack(
            "<BBBBHHII", data, 6 + 16 * i, "icon directory entry"
        )
        image = data[offset : offset + size]
        if len(image) != size:
            raise IconCheckError(f"icon image {i} runs past the end of the file")
        images.append(IconImage(_dimension(w), _dimension(h), image))
    return images


class PeFile:
    def __init__(self, data: bytes):
        self.data = data
        if data[:2] != b"MZ":
            raise IconCheckError("not a Windows exe (no MZ header)")
        (pe_offset,) = _unpack("<I", data, 0x3C, "DOS header")
        if data[pe_offset : pe_offset + 4] != b"PE\0\0":
            raise IconCheckError("not a Windows exe (no PE header)")
        coff = pe_offset + 4
        _machine, sections, _ts, _sym, _nsym, optional_size, _chars = _unpack(
            "<HHIIIHH", data, coff, "COFF header"
        )
        optional = coff + 20
        (magic,) = _unpack("<H", data, optional, "optional header")
        if magic == 0x10B:  # PE32
            count_at, dirs_at = 92, 96
        elif magic == 0x20B:  # PE32+
            count_at, dirs_at = 108, 112
        else:
            raise IconCheckError(f"unknown optional header magic {magic:#x}")
        (dir_count,) = _unpack("<I", data, optional + count_at, "optional header")
        self.resource_rva = 0
        if dir_count > IMAGE_DIRECTORY_ENTRY_RESOURCE:
            self.resource_rva, _size = _unpack(
                "<II", data, optional + dirs_at + 8 * IMAGE_DIRECTORY_ENTRY_RESOURCE, "data directory"
            )
        self.sections = []
        table = optional + optional_size
        for i in range(sections):
            _name, vsize, vaddr, raw_size, raw_ptr = _unpack(
                "<8sIIII", data, table + 40 * i, "section header"
            )
            self.sections.append((vaddr, max(vsize, raw_size), raw_ptr, raw_size))

    def offset_of(self, rva: int) -> int:
        for vaddr, span, raw_ptr, raw_size in self.sections:
            if vaddr <= rva < vaddr + span:
                delta = rva - vaddr
                if delta >= raw_size:
                    break
                return raw_ptr + delta
        raise IconCheckError(f"address {rva:#x} is in no section of the file")

    def resources(self) -> dict[int, list[tuple[object, list[tuple[object, bytes]]]]]:
        """{type id: [(name, [(language, data)])]} in file order (named first, then by ID)."""
        if not self.resource_rva:
            return {}
        root = self.offset_of(self.resource_rva)
        result: dict[int, list] = {}
        for type_id, type_dir in self._entries(root, root, want_dir=True):
            if not isinstance(type_id, int):
                continue
            names = []
            for name, name_dir in self._entries(root, type_dir, want_dir=True):
                langs = []
                for lang, entry in self._entries(root, name_dir, want_dir=False):
                    rva, size, _cp, _res = _unpack("<IIII", self.data, entry, "resource data entry")
                    start = self.offset_of(rva)
                    blob = self.data[start : start + size]
                    if len(blob) != size:
                        raise IconCheckError("resource data runs past the end of the file")
                    langs.append((lang, blob))
                names.append((name, langs))
            result[type_id] = names
        return result

    def _entries(self, root: int, directory: int, *, want_dir: bool):
        _chars, _ts, _major, _minor, named, ids = _unpack(
            "<IIHHHH", self.data, directory, "resource directory"
        )
        for i in range(named + ids):
            name, target = _unpack("<II", self.data, directory + 16 + 8 * i, "resource entry")
            if name & 0x80000000:
                at = root + (name & 0x7FFFFFFF)
                (length,) = _unpack("<H", self.data, at, "resource name")
                key: object = self.data[at + 2 : at + 2 + 2 * length].decode("utf-16-le")
            else:
                key = name
            is_dir = bool(target & 0x80000000)
            if is_dir != want_dir:
                raise IconCheckError("unexpected resource directory layout")
            yield key, root + (target & 0x7FFFFFFF)


def exe_icon(data: bytes) -> tuple[object, list[IconImage]]:
    """The exe's first icon group (the one Windows shows) and its images."""
    resources = PeFile(data).resources()
    groups = resources.get(RT_GROUP_ICON, [])
    if not groups or not groups[0][1]:
        raise IconCheckError("the exe has no icon (no RT_GROUP_ICON resource)")
    group_name, langs = groups[0]
    group = langs[0][1]
    icons = {name: langs[0][1] for name, langs in resources.get(RT_ICON, []) if langs}
    reserved, kind, count = _unpack("<HHH", group, 0, "icon group header")
    if reserved != 0 or kind != 1 or count == 0:
        raise IconCheckError(f"icon group {group_name} is not a valid icon group")
    images = []
    for i in range(count):
        w, h, _colors, _res, _planes, _bits, _size, icon_id = _unpack(
            "<BBBBHHIH", group, 6 + 14 * i, "icon group entry"
        )
        if icon_id not in icons:
            raise IconCheckError(f"icon group {group_name} names a missing icon {icon_id}")
        images.append(IconImage(_dimension(w), _dimension(h), icons[icon_id]))
    return group_name, images


def compare(expected: list[IconImage], actual: list[IconImage]) -> list[str]:
    """Problems found, or [] when the exe's icon is the expected one."""

    def key(image: IconImage) -> tuple:
        return (image.width, image.height, image.sha256)

    problems = []
    largest = max(expected, key=lambda im: (im.width * im.height, len(im.data)))
    if key(largest) not in {key(im) for im in actual}:
        problems.append(f"its largest image differs from the .ico's {largest.label()}")
    want = sorted(key(im) for im in expected)
    have = sorted(key(im) for im in actual)
    if want != have:
        missing = [im.label() for im in expected if key(im) not in have]
        extra = [im.label() for im in actual if key(im) not in want]
        if missing:
            problems.append("missing or different: " + ", ".join(missing))
        if extra:
            problems.append("not in the .ico: " + ", ".join(extra))
        if not missing and not extra:
            problems.append("the images match but their counts differ")
    return problems


def check(ico: Path, exes: list[Path]) -> int:
    expected = read_ico(ico.read_bytes())
    print(f"{ico}: {len(expected)} images: " + ", ".join(im.label() for im in expected))
    failures = 0
    for exe in exes:
        try:
            group, actual = exe_icon(exe.read_bytes())
            problems = compare(expected, actual)
        except (IconCheckError, OSError) as err:
            problems = [str(err)]
            group = None
        if problems:
            failures += 1
            for problem in problems:
                print(f"::error::{exe.name} does not embed {ico.name}: {problem}")
        else:
            print(f"OK {exe}: icon group {group} matches ({len(actual)} images)")
    return 1 if failures else 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--ico", type=Path, required=True, help="the expected .ico file")
    parser.add_argument("exes", type=Path, nargs="+", help="Windows exes to check")
    args = parser.parse_args(argv)
    return check(args.ico, args.exes)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
