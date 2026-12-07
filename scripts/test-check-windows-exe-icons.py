"""Tests for check-windows-exe-icons.py, on small exes built here (no Windows needed)."""

import runpy
import struct
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

checker = runpy.run_path(str(Path(__file__).with_name("check-windows-exe-icons.py")))

RT_ICON = 3
RT_GROUP_ICON = 14
REPO = Path(__file__).resolve().parent.parent
APP_ICON = REPO / "apps/desktop/src-tauri/icons/icon.ico"


def ico_entries(ico: bytes):
    """[(header fields, image data)] from an .ico file."""
    _r, _t, count = struct.unpack_from("<HHH", ico, 0)
    entries = []
    for i in range(count):
        fields = struct.unpack_from("<BBBBHHII", ico, 6 + 16 * i)
        entries.append((fields[:6], ico[fields[7] : fields[7] + fields[6]]))
    return entries


def make_ico(entries) -> bytes:
    out = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    blobs = b""
    for fields, data in entries:
        out += struct.pack("<BBBBHHII", *fields, len(data), offset + len(blobs))
        blobs += data
    return out + blobs


def resource_section(tree, base_rva: int) -> bytes:
    """A .rsrc section for {type: {name: {lang: data}}} with integer names."""
    dirs, leaves = [], []

    def plan(node, depth):
        index = len(dirs)
        dirs.append((sorted(node), node, depth))
        for key in sorted(node):
            child = node[key]
            if depth < 2:
                plan(child, depth + 1)
            else:
                leaves.append(child)
        return index

    plan(tree, 0)
    dir_offsets, at = [], 0
    for keys, _node, _depth in dirs:
        dir_offsets.append(at)
        at += 16 + 8 * len(keys)
    leaf_offsets = [at + 16 * i for i in range(len(leaves))]
    at += 16 * len(leaves)
    blob_offsets = []
    for data in leaves:
        blob_offsets.append(at)
        at += (len(data) + 7) & ~7

    out = bytearray(at)
    next_dir, next_leaf = [1], [0]

    def write(index):
        keys, node, depth = dirs[index]
        base = dir_offsets[index]
        struct.pack_into("<IIHHHH", out, base, 0, 0, 0, 0, 0, len(keys))
        for i, key in enumerate(keys):
            if depth < 2:
                child = next_dir[0]
                next_dir[0] += 1
                target = 0x80000000 | dir_offsets[child]
                struct.pack_into("<II", out, base + 16 + 8 * i, key, target)
                write(child)
            else:
                leaf = next_leaf[0]
                next_leaf[0] += 1
                struct.pack_into("<II", out, base + 16 + 8 * i, key, leaf_offsets[leaf])
                data = node[key]
                struct.pack_into("<IIII", out, leaf_offsets[leaf], base_rva + blob_offsets[leaf], len(data), 0, 0)
                out[blob_offsets[leaf] : blob_offsets[leaf] + len(data)] = data

    write(0)
    return bytes(out)


def make_exe(icon_entries=None, extra_group_first=None) -> bytes:
    """A minimal PE32+ file whose resources hold the given icon (as rc.exe lays it out)."""
    tree = {}
    if icon_entries is not None:
        icons, group = {}, struct.pack("<HHH", 0, 1, len(icon_entries))
        for i, (fields, data) in enumerate(icon_entries, start=1):
            icons[i] = {0x409: data}
            group += struct.pack("<BBBBHHIH", *fields, len(data), i)
        tree[RT_ICON] = icons
        tree[RT_GROUP_ICON] = {1: {0x409: group}}
        if extra_group_first is not None:
            tree[RT_GROUP_ICON][0] = {0x409: extra_group_first}
    rva, raw = 0x1000, 0x200
    rsrc = resource_section(tree, rva) if tree else b""
    header = bytearray(raw)
    header[0:2] = b"MZ"
    struct.pack_into("<I", header, 0x3C, 0x40)
    header[0x40:0x44] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", header, 0x44, 0x8664, 1, 0, 0, 0, 240, 0x22)
    optional = 0x58
    struct.pack_into("<H", header, optional, 0x20B)
    struct.pack_into("<I", header, optional + 108, 16)
    if tree:
        struct.pack_into("<II", header, optional + 112 + 16, rva, len(rsrc))
    section = optional + 240
    struct.pack_into("<8sIIII", header, section, b".rsrc", len(rsrc), rva, len(rsrc), raw)
    return bytes(header) + rsrc


class CheckWindowsExeIconsTest(unittest.TestCase):
    def setUp(self):
        self.ico = APP_ICON.read_bytes()
        self.entries = ico_entries(self.ico)
        self.assertGreater(len(self.entries), 1)

    def run_check(self, exe_bytes, ico=None) -> int:
        with TemporaryDirectory() as tmp:
            ico_path = Path(tmp) / "icon.ico"
            ico_path.write_bytes(ico or self.ico)
            exe = Path(tmp) / "tammad.exe"
            exe.write_bytes(exe_bytes)
            return checker["check"](ico_path, [exe])

    def test_reads_the_app_icon(self):
        images = checker["read_ico"](self.ico)
        self.assertEqual(len(images), len(self.entries))
        self.assertIn(256, {im.width for im in images})

    def test_matching_icon_passes(self):
        self.assertEqual(self.run_check(make_exe(self.entries)), 0)

    def test_matching_icon_in_a_different_order_passes(self):
        self.assertEqual(self.run_check(make_exe(list(reversed(self.entries)))), 0)

    def test_exe_without_icon_fails(self):
        self.assertEqual(self.run_check(make_exe(None)), 1)

    def test_changed_pixels_fail(self):
        changed = list(self.entries)
        fields, data = changed[-1]
        changed[-1] = (fields, data[:-1] + bytes([data[-1] ^ 0xFF]))
        self.assertEqual(self.run_check(make_exe(changed)), 1)

    def test_missing_size_fails(self):
        self.assertEqual(self.run_check(make_exe(self.entries[1:])), 1)

    def test_old_icon_fails(self):
        old = make_ico([(fields, b"old art " + data) for fields, data in self.entries])
        self.assertEqual(self.run_check(make_exe(self.entries), ico=old), 1)

    def test_only_the_first_group_counts(self):
        # Windows shows the first icon group; a matching group after it is not enough.
        first = struct.pack("<HHH", 0, 1, 1) + struct.pack("<BBBBHHIH", *self.entries[0][0], 4, 1)
        exe = make_exe(self.entries, extra_group_first=first)
        group, images = checker["exe_icon"](exe)
        self.assertEqual(group, 0)
        self.assertEqual(len(images), 1)
        self.assertEqual(self.run_check(exe), 1)

    def test_not_an_exe_fails(self):
        self.assertEqual(self.run_check(b"not a program"), 1)


if __name__ == "__main__":
    unittest.main()
