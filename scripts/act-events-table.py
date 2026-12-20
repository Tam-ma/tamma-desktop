#!/usr/bin/env python3
"""Prints the action-id coverage table for docs/spec/ACT-EVENTS.md.

Every row of the shipped action matrix: what it is, what records it today, and what records
it after the act-event contract. Run: python3 scripts/act-events-table.py
"""
import pathlib
import re
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
MATRIX = ROOT / "crates/tamma-decide/src/matrix/action-matrix-v2.toml"

GATE = "DECISION.AUDIT.MADE"
CHUNK = "TURN.STREAMED (name, bytes)"
TOOL = "ACT.TOOL.STARTED/COMPLETED"
ASKED = "DECISION.APPROVAL.REQUESTED (reasonCode)"

# Tamma's own record when Tamma itself performs the action (verified event constants).
OWN = [
    ("worktree.merge_back", "THREAD.TRANSFER.COMMITTED"),
    ("doc.accept.", "DOCUMENT.ACCEPT.RECORDED/REJECTED"),
    ("review.settle.", "DOCUMENT.REVIEW.SETTLED"),
    ("agent.delegate", "THREAD.DELEGATION.ADMITTED"),
    ("agent.parallel", "SUBTHREAD.SPAWN.RECORDED"),
    ("agent.", "WORKFLOW.STAGE.COMPLETED/FAILED"),
    ("thread.message.cross_project", "ORC.PEER.SENT"),
    ("peer.message.remote", "ORC.PEER.SENT"),
    ("thread.message", "THREAD.AGENT_MESSAGE.SENT"),
    ("workflow.start", "WORKFLOW.RUN.STARTED"),
    ("workflow.cancel", "WORKFLOW.RUN.CANCELLED"),
    ("workflow.pause", "WORKFLOW.RUN.WAITING"),
    ("worktree.create", "WORKTREE.CREATE.SUCCEEDED/FAILED"),
    ("worktree.remove", "WORKTREE.REMOVE.SUCCEEDED/FAILED"),
    ("worktree.restore", "CHECKPOINT.RESTORE.SUCCEEDED/FAILED"),
    ("watch.cancel", "ORC.WATCH.CANCELLED"),
    ("watch.create", "ORC.WATCH.CREATED"),
    ("schedule.", "SCHEDULE.DEFINITION.* / SCHEDULE.OCCURRENCE.*"),
    ("forge.pr.merge", "PR.MERGE.SETTLED"),
    ("forge.pr.review", "PR.REVIEW.POSTED"),
    ("forge.pr.comment", "PR.REPLY.POSTED"),
    ("forge.pr.create", "PR.LINK.CHANGED"),
    ("forge.pr.edit", "STATUS.STALE.UPDATED/FLAGGED (status-answer fix-stale)"),
    ("forge.pr.label", "STATUS.STALE.UPDATED/FLAGGED (status-answer fix-stale)"),
    ("ci.rerun", "CI.RERUN.REQUESTED"),
    ("tracker.read", None),
    ("tracker.", "TRACKER.MUTATION.SETTLED"),
    ("repo.commit", "REPO.COMMIT_PUSH.RECORDED"),
    ("repo.push", "REPO.COMMIT_PUSH.RECORDED"),
    ("git.init", "PROJECT.GIT.INITIALIZED"),
    ("project.create", "PROJECT.CREATE.COMPLETED"),
    ("browser.", "BROWSER.ACTION.*"),
    ("computer.use", "COMPUTER_USE.ACTION.*"),
    ("device.", "DEVICE_SESSION.ACTION.*"),
    ("xcode.", "XCODE.COMMAND.*"),
    ("lawh.", "LAWH.DECISION.PUBLISHED"),
    ("governance.change", "POLICY.AUTONOMY.CHANGED"),
    ("roles.", "PROVIDER_FAILOVER.CHAIN.UPDATED"),
    ("orchestrator.config.change", "CONFIG.CHANGE.APPLIED"),
    ("account.switch", "THREAD.PROVIDER.SWITCHED"),
    ("net.request.lan.approved", "NET.HOST.GRANTED"),
    ("design.generation.create", "CONNECTOR.MUTATION.*; DESIGN.BUDGET.APPROVED when the Juice budget answers the ask; DESIGN.APPROVAL.ALLOWED when the person allows a held design on its card; DESIGN.BUDGET.SPENT"),
    ("design.generation.", "CONNECTOR.MUTATION.*"),
    ("orc.ask", "THREAD.AGENT_WAIT.STARTED/FINISHED"),
    ("orc.answer", "ORC.MESSAGE.APPENDED"),
    ("orc.resolve.ambiguity", "REQUIREMENTS.RUN.WAITING / REQUIREMENTS.RUN.ANSWERED"),
    ("orc.unblock", "WORKFLOW.LIFECYCLE.RESUMED"),
    ("model.turn", "PROVIDER_RUN.FINISH.* + COST.TURN.RECORDED"),
    ("spend.over_limit", "BUDGET.RESERVE.DENIED"),
    ("deps.", "WORKTREE.SETUP.RESULT"),
    ("storage.clear.", "ACT.STORAGE.CLEARED per item + STORAGE.CLEAR.COMPLETED"),
    ("cache.clear.", "ACT.STORAGE.CLEARED per item (category, never a path) + STORAGE.CLEAR.COMPLETED"),
]

# What the act-event contract adds for an action reached through a tool call.
AFTER = [
    ("git.read", "act.kind=shell, program git"),
    ("git.fetch", "ACT.GIT.FETCHED"),
    ("git.pull", "ACT.GIT.PULLED (+ COMMITTED/MERGED)"),
    ("git.push", "ACT.GIT.PUSHED"),
    ("git.tag.push", "ACT.GIT.PUSHED"),
    ("git.tag", "ACT.GIT.TAGGED"),
    ("git.commit", "ACT.GIT.COMMITTED"),
    ("git.cherry_pick", "ACT.GIT.COMMITTED (via cherry-pick)"),
    ("git.merge", "ACT.GIT.MERGED (+ COMMITTED)"),
    ("git.rebase", "ACT.GIT.REBASED"),
    ("git.reset", "ACT.GIT.RESET"),
    ("git.restore", "COMPLETED.changed (restored)"),
    ("git.stash", "ACT.GIT.STASHED"),
    ("git.branch.create.remote", "ACT.GIT.PUSHED"),
    ("git.branch.create", "ACT.GIT.BRANCH_CREATED"),
    ("git.switch.ref", "ACT.GIT.BRANCH_SWITCHED"),
    ("git.branch.delete.remote", "ACT.GIT.PUSHED (deleted)"),
    ("git.branch.delete", "ACT.GIT.BRANCH_DELETED"),
    ("git.init", "COMPLETED.changed"),
    ("git.release", "act.kind=shell"),
    ("git.config", "act.kind=shell"),
    ("repo.commit", "ACT.GIT.COMMITTED"),
    ("repo.push", "ACT.GIT.PUSHED"),
    ("worktree.", "ACT.GIT.WORKTREE_ADDED/REMOVED when an agent's shell does it"),
    ("fs.read", "act.kind=file_read, path"),
    ("fs.write", "act.kind=file_write + COMPLETED.changed"),
    ("fs.delete", "act.kind=file_write + COMPLETED.changed (deleted)"),
    ("repo.ignore", "COMPLETED.changed"),
    ("repo.untrack", "COMPLETED.changed"),
    ("net.listen.local", "act.kind=shell; ACT.SANDBOX.CREATED sandbox.localServers, once per turn (never asked)"),
    ("net.", "act.kind=web_fetch (scheme, host, path, host class) or shell"),
    ("web.", "act.kind=web_fetch (scheme, host, path, host class) or web_search"),
    ("mcp.", "act.kind=mcp: server, tool, sizes, status"),
    ("shell.", "act.kind=shell: program, redacted line, cwd, exit, duration, sandboxed"),
    ("process.", "act.kind=shell"),
    ("agent.delegate", "act.kind=agent (sub-agent type)"),
    ("agent.parallel", "act.kind=agent"),
]

PROCESS = "ACT.PROCESS.STARTED when Tamma itself runs it"


def own_process_ids():
    """Action ids Tamma's own program runs record: the git subcommand map in
    `tamma_core::process` and every `act_as("…")` in production code."""
    text = (ROOT / "crates/tamma-core/src/process.rs").read_text().split("#[cfg(test)]")[0]
    ids = set(re.findall(r'=> "([a-z][a-z0-9_.]+)"', text))
    ids.update(re.findall(r'unwrap_or_else\(\|\| \{[^}]*"([a-z][a-z0-9_.]+)"', text, re.S))
    ids.add("shell.run.local")
    for root in ("crates", "apps/desktop/src-tauri/src"):
        for rs in (ROOT / root).rglob("*.rs"):
            if "/tests/" in str(rs) or "target" in rs.parts:
                continue
            body = rs.read_text(errors="replace")
            ids.update(re.findall(r'act_as\("([a-z][a-z0-9_.]+)"\)', body))
            ids.update(re.findall(r'Some\(if [^)]*\{\s*"([a-z][a-z0-9_.]+)"', body))
    return ids


TOOL_KINDS = ("Bash", "Edit", "Read", "Write", "WebFetch", "WebSearch", "mcp__", "mcp(", "Agent", "tool(")


def first(rules, key):
    for prefix, value in rules:
        if key == prefix or key.startswith(prefix):
            return value, True
    return None, False


def shell_reached():
    """Action ids the shell lowering can produce: command-map forms and the Rust lowering."""
    text = (ROOT / "crates/tamma-decide/src/matrix/command-map-v1.toml").read_text()
    ids = set(re.findall(r'action_id = "([a-z0-9_.]+)"', text))
    for rs in (ROOT / "crates/tamma-decide/src").rglob("*.rs"):
        if "test" in rs.name or "fixtures" in rs.name:
            continue
        ids.update(re.findall(r'"([a-z][a-z0-9_]*(?:\.[a-z0-9_]+)+)"', rs.read_text()))
    return ids


def main():
    matrix = tomllib.loads(MATRIX.read_text())
    shell = shell_reached()
    process = own_process_ids()
    print("| action id | level | what it is | event today | event after |")
    print("|---|---|---|---|---|")
    for a in matrix["action"]:
        aid, level = a["id"], a["level"]
        about = a["about"].replace("|", "/").replace("\n", " ")
        if len(about) > 90:
            about = about[:87].rstrip() + "…"
        matches = a.get("match", [])
        # No `match` entry, or a command-map form or Rust lowering names it: reached by a tool call.
        tool = not matches or aid in shell or any(m.startswith(TOOL_KINDS) for m in matches)
        own, _ = first(OWN, aid)
        today = []
        if tool:
            today.append(f"{GATE} + {CHUNK}")
        else:
            today.append(GATE)
        if own:
            today.append(own)
        after = []
        if tool:
            extra, _ = first(AFTER, aid)
            after.append(TOOL + (f"; {extra}" if extra else "") + f"; {ASKED} when asked")
        if own:
            after.append(own)
        if aid in process:
            after.append(PROCESS)
        if not after:
            # Matched only by a Tamma cloud API route or cloud workflow: no Desktop code path.
            today = [f"{GATE} when asked (cloud API route only; no Desktop code performs it)"]
            after.append(
                f"{GATE} when asked; on Desktop the same act through a tool call is "
                f"{TOOL} under the action that call classifies to"
            )
        lvl = "never" if level == 101 else str(level)
        print(f"| `{aid}` | {lvl} | {about} | {'; '.join(today)} | {'; '.join(after)} |")


if __name__ == "__main__":
    main()
