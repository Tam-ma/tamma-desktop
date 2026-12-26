"""Read-only snapshot of every SQLite database and persistent file in a Tamma state folder.

Captures:
- Every SQLite database under the state folder (detected by extension or SQLite header):
  - PRAGMA integrity_check
  - PRAGMA foreign_key_check
  - Table schemas (columns and primary key columns)
  - Every row of every non-sqlite_* table, with lossless typing (BLOBs base64-tagged)
- Persistent non-database files (relative path, size, SHA-256) outside ephemeral runtime files
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import sqlite3
import sys
from pathlib import Path
from typing import Any

SQLITE_MAGIC = b"SQLite format 3\x00"
SQLITE_EXTENSIONS = {".db", ".sqlite", ".sqlite3"}
EPHEMERAL_NAMES = {
    "daemon.sock",
    "daemon.pid",
    "daemon.lock",
}
EPHEMERAL_SUFFIXES = (
    "-wal",
    "-shm",
    "-journal",
)
EPHEMERAL_DIRS = {
    "logs",
}


def is_sqlite_file(path: Path) -> bool:
    """True when `path` is a regular SQLite database file (never WAL/SHM/journal/socket)."""
    if path.is_symlink() or not path.is_file():
        return False
    name = path.name
    if any(name.endswith(s) for s in EPHEMERAL_SUFFIXES):
        return False
    if path.suffix.lower() in SQLITE_EXTENSIONS:
        return True
    try:
        with path.open("rb") as fh:
            return fh.read(len(SQLITE_MAGIC)) == SQLITE_MAGIC
    except OSError:
        return False


def _decode_text(raw: bytes) -> Any:
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return {"__non_utf8_b64__": base64.b64encode(raw).decode("ascii")}


def _encode_cell(value: Any) -> Any:
    if value is None or isinstance(value, (int, float, str)):
        return value
    if isinstance(value, (bytes, bytearray, memoryview)):
        return {"__blob_b64__": base64.b64encode(bytes(value)).decode("ascii")}
    if isinstance(value, dict) and "__non_utf8_b64__" in value:
        return value
    return {"__repr__": repr(value)}


def _quote_ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def snapshot_sqlite(db_path: Path) -> dict[str, Any]:
    """Read-only dump + integrity/FK check for one SQLite database."""
    conn = sqlite3.connect(f"file:{db_path.as_posix()}?mode=ro", uri=True, timeout=5.0)
    conn.text_factory = _decode_text
    try:
        integrity_rows = [row[0] for row in conn.execute("PRAGMA integrity_check").fetchall()]
        fk_rows = [
            {
                "table": row[0],
                "rowid": row[1],
                "parent": row[2],
                "fkid": row[3],
            }
            for row in conn.execute("PRAGMA foreign_key_check").fetchall()
        ]
        table_names = [
            row[0]
            for row in conn.execute(
                "SELECT name FROM sqlite_master "
                "WHERE type='table' AND name NOT LIKE 'sqlite_%' "
                "ORDER BY name"
            ).fetchall()
        ]
        tables: dict[str, Any] = {}
        for table in table_names:
            quoted = _quote_ident(table)
            info = conn.execute(f"PRAGMA table_info({quoted})").fetchall()
            columns = [col[1] for col in info]
            pk_pairs = sorted(
                [(int(col[5]), col[1]) for col in info if int(col[5]) > 0],
                key=lambda pair: pair[0],
            )
            pk_columns = [name for _, name in pk_pairs]

            cur = conn.execute(f"SELECT * FROM {quoted}")
            col_names = [desc[0] for desc in (cur.description or ())]
            rows = [
                {col: _encode_cell(val) for col, val in zip(col_names, row)}
                for row in cur.fetchall()
            ]
            # Sort rows deterministically so snapshot files diff cleanly.
            if pk_columns:
                rows.sort(
                    key=lambda r: tuple(
                        json.dumps(r.get(c), sort_keys=True) for c in pk_columns
                    )
                )
            else:
                rows.sort(key=lambda r: json.dumps(r, sort_keys=True))

            tables[table] = {
                "columns": columns,
                "pk_columns": pk_columns,
                "row_count": len(rows),
                "rows": rows,
            }
        return {
            "integrity_check": integrity_rows,
            "integrity_ok": integrity_rows == ["ok"],
            "foreign_key_check": fk_rows,
            "foreign_keys_ok": len(fk_rows) == 0,
            "tables": tables,
        }
    finally:
        conn.close()


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def snapshot_state_dir(state_dir: Path) -> dict[str, Any]:
    """Capture every SQLite DB and persistent file in `state_dir`."""
    root = state_dir.resolve()
    if not root.is_dir():
        raise FileNotFoundError(f"state directory does not exist: {root}")

    databases: dict[str, Any] = {}
    files: dict[str, Any] = {}

    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        rel_dir = Path(dirpath).relative_to(root)
        if rel_dir.parts and rel_dir.parts[0] in EPHEMERAL_DIRS:
            dirnames[:] = []
            continue
        for filename in sorted(filenames):
            if filename in EPHEMERAL_NAMES or any(
                filename.endswith(suffix) for suffix in EPHEMERAL_SUFFIXES
            ):
                continue
            full = Path(dirpath) / filename
            if full.is_symlink() or not full.is_file():
                continue
            rel = full.relative_to(root).as_posix()
            if is_sqlite_file(full):
                databases[rel] = snapshot_sqlite(full)
            else:
                files[rel] = {
                    "size": full.stat().st_size,
                    "sha256": _sha256_file(full),
                }

    total_tables = sum(len(db["tables"]) for db in databases.values())
    total_rows = sum(
        tbl["row_count"]
        for db in databases.values()
        for tbl in db["tables"].values()
    )
    return {
        "schema_version": 1,
        "database_count": len(databases),
        "table_count": total_tables,
        "row_count": total_rows,
        "databases": databases,
        "files": files,
    }


def verify_snapshot_integrity(snapshot: dict[str, Any]) -> list[str]:
    """Return a list of integrity/FK errors across all databases in `snapshot`."""
    errors: list[str] = []
    databases = snapshot.get("databases", {})
    if not databases:
        errors.append("snapshot contains zero SQLite databases")
        return errors
    for db_name, db in sorted(databases.items()):
        if not db.get("integrity_ok"):
            errors.append(
                f"{db_name}: PRAGMA integrity_check failed: {db.get('integrity_check')}"
            )
        if not db.get("foreign_keys_ok"):
            errors.append(
                f"{db_name}: PRAGMA foreign_key_check found "
                f"{len(db.get('foreign_key_check', []))} violation(s): "
                f"{db.get('foreign_key_check', [])[:5]}"
            )
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Snapshot every SQLite DB in a Tamma state dir.")
    parser.add_argument("state_dir", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument(
        "--check-integrity",
        action="store_true",
        help="Fail with exit code 1 if any database fails integrity_check or foreign_key_check.",
    )
    args = parser.parse_args(argv)

    snap = snapshot_state_dir(args.state_dir)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(snap, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(
        f"snapshot: {snap['database_count']} dbs, {snap['table_count']} tables, "
        f"{snap['row_count']} rows, {len(snap['files'])} files -> {args.output}"
    )

    if args.check_integrity:
        errors = verify_snapshot_integrity(snap)
        if errors:
            for err in errors:
                print(f"ERROR: {err}", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
