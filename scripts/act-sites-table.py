#!/usr/bin/env python3
"""Renders docs/spec/ACT-SITES.md from docs/spec/act-sites.v1.json.

The JSON is written by `ACT_SITES_BLESS=1 cargo test -p tamma-store --test act_sites`, which scans
production Rust for every spawn, file-system write, network connection and durable-state write.
Run: python3 scripts/act-sites-table.py
"""
import collections
import json
import pathlib
import re

ROOT = pathlib.Path(__file__).resolve().parent.parent
SITES = ROOT / "docs/spec/act-sites.v1.json"
OUT = ROOT / "docs/spec/ACT-SITES.md"
EVENT = re.compile(r'"([A-Z][A-Z_]+\.[A-Z][A-Z_]+\.[A-Z][A-Z_]+)"')

TURN = "ACT.* from the turn that runs it (this PR)"
GAP = "gap: no act event yet"

# Subsystem → (what it does, the event after this PR). Ordered: the first matching prefix wins.
SUBSYSTEMS = [
    ("crates/tamma-providers/src/drivers/", "Provider drivers: start the agent CLI, its MCP config, skills and session files",
     "ACT.SESSION.STARTED/ENDED, ACT.MCP.CONFIGURED, ACT.PLUGINS.LOADED, ACT.TOOL.* for every call the agent makes; Tamma's own setup writes (skills, config files) are a " + GAP),
    ("crates/tamma-providers/src/sandbox.rs", "Turn sandbox: profile, launcher, scratch folder",
     "ACT.SANDBOX.CREATED per turn (stored once per thread while unchanged; sandbox.localServers says what its commands get for local servers), ACT.SESSION.ENDED sandboxRemoved, ACT.SANDBOX.BYPASSED when a call runs outside it; denied operations inside the OS sandbox are a " + GAP),
    ("crates/tamma-providers/src/turns/store_writer.rs", "Approval journal: records journaled before the answer, under the state root",
     GAP + ": approval journal under the state root, internal record keeping (the records it holds are the store events themselves), not an agent act"),
    ("crates/tamma-providers/src/turns", "Live turn registry", TURN),
    ("crates/tamma-providers/", "Provider hub: accounts, profiles, leases, plan sources, run ports, project checks",
     GAP + " (Tamma config and account state; candidates for an ACT.CONFIG.CHANGED family)"),
    ("crates/tamma-sandbox/", "OS sandbox backends (Seatbelt, Landlock, Windows) and probes",
     "ACT.SANDBOX.CREATED / REMOVED from the turn that uses it; probes and profile files are a " + GAP),
    ("crates/tamma-git/src/install_proxy.rs", "Per-install package proxy: outbound connections for sandboxed installs, local listener, and socket cleanup",
     "`resolve_and_connect` is Tamma contacting outside package sites on behalf of a sandboxed dependency install, covered by the install's own record (`ACT.PROCESS.STARTED` with `deps.install` and `WORKTREE.SETUP.RESULT`, plus local blocked-host records and computer-only approval cards for refused sites); the per-install proxy listener, setup-log writes, and socket folder cleanup are a " + GAP),
    ("crates/tamma-git/", "Tamma's own git: checkpoints, worktrees, merge back, restore, hooks, dependency installs",
     "every git run is ACT.PROCESS.STARTED with the subcommand's action id (the runner builds on `Cmd`), beside the family events at the caller (THREAD.TRANSFER.COMMITTED, CHECKPOINT and WORKTREE events); a git act an agent runs is ACT.GIT.* through observation; file writes are a " + GAP),
    ("crates/tamma-store/", "The event store itself: events, projections, blobs, backups",
     "none needed: these writes are the event store (an event cannot record its own append); blob eviction keeps the event and reads the blob as Expired"),
    ("crates/tamma-context/", "The context store (store B): segments, index, blobs, quarantine",
     "none needed: Tamma's own context store files, not an agent act; the turn whose output lands here is recorded on store A"),
    ("crates/tamma-workflows/src/held_record.rs", "Held-call records: an automatic allow's record journaled before the answer, written after it; parked records; terminal denial rows",
     "DECISION.AUDIT.MADE (and DECISION.TARGET.MISSED over the 100 ms target) when the writer commits the record; ACT.STATE.WRITTEN (`file`: `journal` or `parked`) for each append to the journal or the parked-record file; DECISION.HELD.DENIED with each terminal denial row. Gaps, by design: the journal's truncation once its records are written (`written`) and its rewrite at start (`rewrite_journal`) only drop records the store already holds or rewrite the same records, and the writer's `probe` row and the rows written with a DECISION.AUDIT.MADE (`upsert_held_tool_decision`) carry no decision of their own (see ACT-EVENTS.md)"),
    ("crates/tamma-workflows/src/db.rs", "Workflow read models written with their events",
     "the workflow events written in the same transaction (WORKFLOW.*, DOCUMENT.*)"),
    ("crates/tamma-workflows/src/devruns", "Dev runs: build, test and serve processes, reports",
     "DEVRUN events for the run; ACT.PROCESS.STARTED for each program it starts; its file writes are a " + GAP),
    ("crates/tamma-workflows/", "Workflow engine: stages, evidence, intake, hygiene, visual checks, completion",
     "WORKFLOW.* / DOCUMENT.* at the stage level; ACT.PROCESS.STARTED for each program; individual file writes are a " + GAP),
    ("crates/tamma-threads/", "Threads: tree, prompts, transfer", "THREAD.* at the thread level; individual writes are a " + GAP),
    ("crates/tamma-connectors/", "Connectors and plugins (forge, publish, vault, cache)", GAP + " (connector calls go out without an act event)"),
    ("crates/tamma-brain-client/", "Cloud client: auth, device keys, sync", GAP),
    ("crates/tamma-lawh/", "Lawh publishing", GAP),
    ("crates/tamma-saqr", "Saqr service", GAP),
    ("crates/tamma-computer-use/", "Computer use: headless browser", "ACT.TOOL.* when an agent calls it; the browser process itself is a " + GAP),
    ("crates/tamma-mcp/", "Tamma's MCP server (system tools)", "ACT.TOOL.* with kind tamma for each call an agent makes (this PR)"),
    ("crates/tamma-core/src/process.rs", "The recording helper for programs: `Cmd`",
     "ACT.PROCESS.STARTED on every run, before the program starts (this is the site every other spawn goes through)"),
    ("crates/tamma-core/", "Shared helpers: tool paths, unattended mode, spawn retry", GAP + " (helpers; the act belongs to the caller)"),
    ("crates/tamma-pty/", "Terminals", GAP),
    ("crates/tammad/", "Daemon: IPC handlers, telemetry, native hosts, handoff", GAP),
    ("crates/tamma-cli/", "CLI", GAP),
    ("apps/desktop/src-tauri/", "Desktop shell: daemon service, CLI install, project create, consent, connectors", GAP),
    ("crates/", "Other crates", GAP),
]


# Processes with no event store of their own: their programs go through `Cmd`, but `record`
# only counts the act as dropped there until they forward acts to the daemon.
NO_SINK = [
    ("apps/desktop/src-tauri/src", "the Desktop app"),
    ("crates/tamma-cli/src", "the `tamma` CLI"),
    ("crates/tamma-mcp/src", "the `tamma mcp` server"),
    ("crates/tamma-sandbox/src/probe.rs", "the sandbox probe"),
]


def no_sink_runs():
    """`Cmd::new(` calls in production code (before any `#[cfg(test)]`) per no-sink process."""
    import glob
    import os
    rows = []
    for root, name in NO_SINK:
        n = 0
        full = os.path.join(ROOT, root)
        paths = [full] if root.endswith(".rs") else glob.glob(os.path.join(full, "**", "*.rs"), recursive=True)
        for path in paths:
            if "/tests" in path or path.endswith("_tests.rs"):
                continue
            text = open(path, encoding="utf-8").read().split("#[cfg(test)]")[0]
            n += len(re.findall(r"\bCmd::new\(", text))
        rows.append((name, root, n))
    return rows


def subsystem(path):
    for prefix, what, after in SUBSYSTEMS:
        if path.startswith(prefix):
            return prefix, what, after
    raise SystemExit(f"no subsystem for {path}")


def main():
    rows = json.loads(SITES.read_text())["sites"]
    by_file = collections.defaultdict(list)
    for r in rows:
        by_file[r["file"]].append(r)
    totals = collections.Counter()
    gaps = collections.Counter()
    for r in rows:
        totals[r["kind"]] += r["count"]
        if not r["events"]:
            gaps[r["kind"]] += r["count"]
    groups = collections.OrderedDict((p, []) for p, _, _ in SUBSYSTEMS)
    for path in sorted(by_file):
        groups[subsystem(path)[0]].append(path)

    out = [
        "# Act sites",
        "",
        "Every place in production Rust (`crates/*/src`, `apps/desktop/src-tauri/src`) that spawns a",
        "process, writes the file system, opens a network connection or writes durable state, and the",
        "event that records it. Generated by `python3 scripts/act-sites-table.py` from",
        "[act-sites.v1.json](act-sites.v1.json); the contract is [ACT-EVENTS.md](ACT-EVENTS.md).",
        "",
        "## How this is kept true",
        "",
        "`crates/tamma-store/tests/act_sites.rs` scans the code on every test run. The baseline lists",
        "each site (file, function, kind and line text). A site counts as instrumented when the",
        "function it sits in makes a real emit call: it builds an event (`NewEvent`, `ProviderEvent`,",
        "`AppendRequest`, `act_emit`, `act_fact`, or a row in a crate's event outbox), or calls, by a",
        "name unique in its crate, a function that does, through any number of helpers. Naming an",
        "event type in a string does not count. The test fails on a new site with no event, on an",
        "extra copy of a listed gap, and on an instrumented site whose function loses its event, until",
        "the function records an act event or the baseline lists the site as a known gap",
        "(`ACT_SITES_BLESS=1 cargo test -p tamma-store --test act_sites`, then run this script). So",
        "the gap list below can only shrink without someone choosing to grow it.",
        "",
        "What the scan matches: `Command::new`, `CommandBuilder::new`, `.spawn_command(` (spawn);",
        "`fs::write/create_dir*/remove_*/rename/copy/hard_link/set_permissions`,",
        "`File::create`, `OpenOptions::new` (unless the same function opens it in no write mode),",
        "`symlink`, atomic writes (fs_write); `reqwest`, TCP/Unix",
        "socket connect and bind, WebSocket connect, named pipes (network); `Connection::open`,",
        "`execute`, `execute_batch` (durable_state). \"Event today\" lists the event types written in",
        "the same function, and the ones written elsewhere in the same file in brackets.",
        "",
        "A call to a recording helper is not a site: the helper records the act itself. Every program",
        "Tamma starts goes through `tamma_core::process::Cmd` (std's `Command`, recording",
        "`ACT.PROCESS.STARTED` on every run), and the git runner (`Git::cmd`) builds on it. The",
        "helper's own raw site is listed under it.",
        "",
        "### Converted, but no sink yet",
        "",
        "These processes have no event store of their own. Their programs go through `Cmd`, so they",
        "are not sites, but `record` only counts each act as dropped there: none of these runs",
        "reaches store A until the process forwards its acts to the daemon (a later change). They are",
        "not counted as recorded. The counts are the direct calls; library code these processes run",
        "(the git runner, tool detection) records nothing there either.",
        "",
        "| Process | Folder | Program runs (`Cmd::new`) |",
        "|---|---|---:|",
    ] + [f"| {name} | `{root}` | {n} |" for name, root, n in no_sink_runs()] + [
        "",
        "## What an agent does is covered whatever the site",
        "",
        "Any act an agent performs, through any tool of any provider, is recorded by the live-turn",
        "registry as `ACT.TOOL.STARTED/COMPLETED`, and its effect on the checkout as `ACT.FILES.CHANGED` /",
        "`ACT.GIT.*`, whichever site in Tamma or the agent's own CLI ends up doing it. The gaps below are",
        "acts **Tamma itself** performs outside a turn.",
        "",
        "## Totals",
        "",
        "| Kind | Sites | In a function with no event (listed gaps) |",
        "|---|---:|---:|",
    ]
    for kind in ["spawn", "fs_write", "network", "durable_state"]:
        out.append(f"| {kind} | {totals[kind]} | {gaps[kind]} |")
    out.append(f"| **all** | **{sum(totals.values())}** | **{sum(gaps.values())}** |")
    out.append("")
    for prefix, what, after in SUBSYSTEMS:
        files = groups[prefix]
        if not files:
            continue
        out += [f"## {what}", "", f"`{prefix}`. **Event after:** {after}.", "",
                "| File | Function: sites | Event today |", "|---|---|---|"]
        for path in files:
            text = (ROOT / path).read_text(errors="replace")
            in_file = sorted(set(EVENT.findall(text)))
            funcs = collections.defaultdict(collections.Counter)
            same = set()
            for r in by_file[path]:
                funcs[r["function"]][r["kind"]] += r["count"]
                same.update(e for e in r["events"])
            listed = "; ".join(
                f"`{f}`: {', '.join(f'{n} {k}' for k, n in sorted(kinds.items()))}"
                for f, kinds in sorted(funcs.items()))
            today = ", ".join(sorted(same)) if same else "none"
            others = [e for e in in_file if e not in same]
            if others:
                shown = ", ".join(others[:6]) + (", …" if len(others) > 6 else "")
                today += f" [{shown}]"
            out.append(f"| `{path.split('/src/')[-1] if '/src/' in path else path}` | {listed} | {today} |")
        out.append("")
    OUT.write_text("\n".join(out))


main()
