#!/usr/bin/env python3
"""List the shell commands Tamma could not read, from one or more event stores.

Usage:
    python3 -I scripts/unread-shell.py [--json] [--fail-on ACTIONS] STORE [STORE ...]

STORE is a `tamma.db` file or a folder holding one. Each store is opened read only.

A shell decision is watched when the command, or any part of it, was decided as one of:

    unknown         nothing read it (the shell reader must never leave valid shell here)
    shell.invalid   the shell itself would refuse it: the part records the parse error
    shell.oversize  past one of the reader's limits: the part records which
    shell.opaque    read, but what runs is only known while it runs (`eval`, `sh -c "$X"`,
                    `npx`), or the reader does not model the shape yet (`unread: …`)
    shell.run       read, but no rule more specific than "any command" matched

or when a part is one of the reader's placeholders (`<unread>`, `<invalid>`, `<size>`,
`<dynamic>`, `<grammar_rejected>`).

Only the rules' decisions are counted (`decider` = `rules`), so a person's answer to the
same request is not counted twice. Commands are grouped by their normalised shape: the
program (and subcommand) of each part, with the action and reason of each watched part.
The store records no command text, so the shape is all there is to group by.

`--fail-on unknown,shell.invalid` exits 1 when any decision of those actions is found, so a
release check can hold a build back. Without it the script only reports.
"""

from __future__ import annotations

import argparse
import collections
import json
import sqlite3
import sys
from pathlib import Path

WATCHED = ("unknown", "shell.invalid", "shell.oversize", "shell.opaque", "shell.run")
PLACEHOLDERS = ("<unread>", "<invalid>", "<size>", "<dynamic>", "<grammar_rejected>")

QUERY = """
SELECT seq, payload FROM dcb_events
WHERE type = 'DECISION.AUDIT.MADE'
  AND json_extract(payload, '$.decider') = 'rules'
  AND json_extract(payload, '$.decisionKind') = 'tool_approval'
  AND (json_extract(payload, '$.shape.app') = 'shell'
       OR (json_extract(payload, '$.actionId') = 'unknown'
           AND json_extract(payload, '$.shape') IS NULL))
ORDER BY seq
"""

# The tool an `unknown` decision was for: an `unknown` decision records no shape, so the next
# approval request of the same workflow names it, when the store kept that event.
NEXT_TOOL = """
SELECT json_extract(payload, '$.event.tool_name') FROM dcb_events
WHERE type = 'PROVIDER_RUN.TURN.STREAMED'
  AND seq > ? AND seq <= ? + 8
  AND json_extract(payload, '$.workflowId') = ?
  AND json_extract(payload, '$.event.type') = 'approval_requested'
ORDER BY seq LIMIT 1
"""


def store_path(arg: str) -> Path:
    p = Path(arg)
    return p / "tamma.db" if p.is_dir() else p


def open_read_only(path: Path) -> sqlite3.Connection:
    return sqlite3.connect(f"{path.resolve().as_uri()}?mode=ro", uri=True)


def watched_part(part: dict) -> bool:
    return part.get("action_id") in WATCHED or part.get("command") in PLACEHOLDERS


def shape_of(parts: list[dict]) -> str:
    """The parts in order: `program[ subcommand]`, plus `=action(reason)` when watched."""
    out = []
    for p in parts:
        name = p.get("command") or "?"
        if p.get("subcommand"):
            name += " " + p["subcommand"]
        if watched_part(p):
            name += f"={p.get('action_id')}({p.get('reason')})"
        out.append(name)
    return " ; ".join(out)


def scan(paths: list[Path]) -> tuple[collections.Counter, collections.Counter, int]:
    """(shapes, actions, total shell decisions): shapes keyed by (action, shape)."""
    shapes: collections.Counter = collections.Counter()
    actions: collections.Counter = collections.Counter()
    total = 0
    for path in paths:
        con = open_read_only(path)
        try:
            for seq, payload in con.execute(QUERY).fetchall():
                d = json.loads(payload)
                action = d.get("actionId")
                if d.get("shape") is None:
                    # No shape: only the tool's name, from the request that follows, if kept.
                    row = con.execute(NEXT_TOOL, (seq, seq, d.get("runId"))).fetchone()
                    tool = row[0] if row and row[0] else "?"
                    if tool not in ("Bash", "shell", "bash", "?"):
                        continue
                    total += 1
                    shapes[(action, f"(no shape recorded; tool {tool})")] += 1
                    actions[action] += 1
                    continue
                total += 1
                parts = d["shape"].get("parts") or []
                if action not in WATCHED and not any(watched_part(p) for p in parts):
                    continue
                shapes[(action, shape_of(parts))] += 1
                actions[action] += 1
        finally:
            con.close()
    return shapes, actions, total


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("stores", nargs="+", help="tamma.db files, or folders holding one")
    ap.add_argument("--json", action="store_true", help="print JSON instead of a table")
    ap.add_argument(
        "--fail-on",
        default="",
        help="comma-separated actions; exit 1 when any decision of them is found",
    )
    args = ap.parse_args(argv)
    paths = [store_path(s) for s in args.stores]
    missing = [str(p) for p in paths if not p.is_file()]
    if missing:
        print(f"no event store at: {', '.join(missing)}", file=sys.stderr)
        return 2
    shapes, actions, total = scan(paths)
    if args.json:
        print(
            json.dumps(
                {
                    "shell_decisions": total,
                    "watched": dict(actions),
                    "shapes": [
                        {"action": a, "shape": s, "count": n}
                        for (a, s), n in shapes.most_common()
                    ],
                },
                indent=2,
            )
        )
    else:
        print(f"{total} shell decisions by the rules; watched: {sum(actions.values())}")
        for action in WATCHED:
            print(f"  {action:<15} {actions.get(action, 0)}")
        others = sum(n for a, n in actions.items() if a not in WATCHED)
        if others:
            print(f"  {'(a part only)':<15} {others}")
        print()
        for (action, shape), n in shapes.most_common():
            print(f"{n:>5}  {action:<15} {shape}")
    fail_on = {a.strip() for a in args.fail_on.split(",") if a.strip()}
    return 1 if any(actions.get(a) for a in fail_on) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
