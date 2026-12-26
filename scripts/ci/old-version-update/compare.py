"""Strict upgrade comparison for Tamma state snapshots and live daemon reports.

Rules:
- Every SQLite database must pass PRAGMA integrity_check and PRAGMA foreign_key_check.
- No table from `before` may disappear in `after`.
- No column from `before` (especially any column with non-null/non-empty content) may disappear.
- No row from `before` may be lost in `after`.
- Every modified cell in any pre-existing row MUST match an explicit, named rule in
  `ALLOWED_CELL_CHANGES` with its documented reason and invariant validator.
- Anything else fails loudly.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import json
import sys
from pathlib import Path
from typing import Any, Callable

from snapshot import verify_snapshot_integrity


@dataclasses.dataclass(frozen=True)
class AllowedCellChange:
    """One explicitly justified column mutation allowed between `before` and `after`."""

    table_key: str  # "<rel_db_path>:<table_name>"
    column: str
    reason: str
    phases: tuple[str, ...]  # ("upgrade", "second_start") or ("upgrade",)
    validator: Callable[[dict[str, Any], dict[str, Any], Any, Any], bool]


def _int_gt(before_val: Any, after_val: Any) -> bool:
    try:
        return int(after_val) > int(before_val)
    except (TypeError, ValueError):
        return False


def _int_ge(before_val: Any, after_val: Any) -> bool:
    try:
        return int(after_val) >= int(before_val)
    except (TypeError, ValueError):
        return False


def _non_empty_str(val: Any) -> bool:
    return isinstance(val, str) and bool(val.strip())


def _is_meta_key(expected_key: str) -> Callable[[dict[str, Any], dict[str, Any], Any, Any], bool]:
    def _check(before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any) -> bool:
        return before_row.get("key") == expected_key and after_row.get("key") == expected_key and _int_gt(b, a)

    return _check


def _orc_state_boot_counter(
    before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    return (
        before_row.get("orc_id") == after_row.get("orc_id")
        and _non_empty_str(after_row.get("orc_id"))
        and _int_ge(b, a)
    )


def _orc_state_updated_at(
    before_row: dict[str, Any], after_row: dict[str, Any], _b: Any, a: Any
) -> bool:
    return (
        before_row.get("orc_id") == after_row.get("orc_id")
        and _non_empty_str(after_row.get("orc_id"))
        and _non_empty_str(a)
    )


def _thread_attempts_model_migrated(
    _before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    # Thread schema v6 moves legacy requested `model_id` into `requested_model` and sets `model_id` NULL.
    return b is not None and a is None and after_row.get("requested_model") == b


def _threads_legacy_model_cleared(
    before_row: dict[str, Any], _after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    # Thread schema v6 clears non-panel `threads.model_id` (`WHERE panel_id IS NULL AND model_id IS NOT NULL`).
    return before_row.get("panel_id") is None and b is not None and a is None


def _provider_projection_state_ok(
    before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    if before_row.get("provider_instance_id") != after_row.get("provider_instance_id"):
        return False
    if before_row.get("created_seq") != after_row.get("created_seq"):
        return False
    try:
        jb = json.loads(b)
        ja = json.loads(a)
    except (TypeError, ValueError):
        return False
    if not isinstance(jb, dict) or not isinstance(ja, dict):
        return False
    for keep_key in ("provider_instance_id", "driver", "display_name"):
        if keep_key in jb and jb[keep_key] is not None and ja.get(keep_key) != jb[keep_key]:
            return False
    return True


def _project_projection_state_ok(
    before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    if before_row.get("project_id") != after_row.get("project_id"):
        return False
    if before_row.get("created_seq") != after_row.get("created_seq"):
        return False
    try:
        jb = json.loads(b)
        ja = json.loads(a)
    except (TypeError, ValueError):
        return False
    if not isinstance(jb, dict) or not isinstance(ja, dict):
        return False
    for keep_key in ("project_id", "name"):
        if keep_key in jb and jb[keep_key] is not None and ja.get(keep_key) != jb[keep_key]:
            return False
    return True


def _workflow_projection_state_ok(
    before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any
) -> bool:
    if before_row.get("workflow_id") != after_row.get("workflow_id"):
        return False
    if before_row.get("status") != after_row.get("status"):
        return False
    if before_row.get("created_seq") != after_row.get("created_seq"):
        return False
    try:
        jb = json.loads(b)
        ja = json.loads(a)
    except (TypeError, ValueError):
        return False
    if not isinstance(jb, dict) or not isinstance(ja, dict):
        return False
    for keep_key in ("workflow_id", "definition_id", "project_id", "issue_id", "title"):
        if keep_key in jb and jb[keep_key] is not None and ja.get(keep_key) != jb[keep_key]:
            return False
    return True


def _only_moved_forward(*columns: str) -> Callable[[dict[str, Any], dict[str, Any], Any, Any], bool]:
    """Nothing else in the row changed, and `columns` did not go back."""

    def _check(before_row: dict[str, Any], after_row: dict[str, Any], b: Any, a: Any) -> bool:
        same = all(after_row.get(k) == v for k, v in before_row.items() if k not in columns)
        return same and type(a) is type(b) and a >= b

    return _check


# Every allowed change between `from` and `to` is named here one by one with its reason.
# Anything outside this list fails the comparison.
ALLOWED_CELL_CHANGES: tuple[AllowedCellChange, ...] = (
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:meta",
        column="value",
        reason="Workflow database migrations advance meta.schema_version (v0.1.26 is 12 -> 24+).",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:meta",
        column="value",
        reason="tamma_workflows::orc::begin_boot increments meta.boot_seq on every daemon start.",
        phases=("upgrade", "second_start"),
        validator=_is_meta_key("boot_seq"),
    ),
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:orc_state",
        column="boots",
        reason="orc_boot increments orc_state.boots on each daemon start while keeping orc_id unchanged.",
        phases=("upgrade", "second_start"),
        validator=_orc_state_boot_counter,
    ),
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:orc_state",
        column="boot_seq",
        reason="orc_boot records the latest daemon boot_seq on orc_state while keeping orc_id unchanged.",
        phases=("upgrade", "second_start"),
        validator=_orc_state_boot_counter,
    ),
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:orc_state",
        column="updated_at",
        reason="orc_boot refreshes orc_state.updated_at on each daemon start while keeping orc_id unchanged.",
        phases=("upgrade", "second_start"),
        validator=_orc_state_updated_at,
    ),
    AllowedCellChange(
        table_key="workflows/workflows.sqlite:workflows",
        column="updated_at",
        reason="A run that waits for the person is picked up at every start and waits again at the same step.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, b, a: br.get("status") == "waiting"
        and _only_moved_forward("updated_at")(br, ar, b, a),
    ),
    *(
        AllowedCellChange(
            table_key="workflows/workflows.sqlite:schedules",
            column=column,
            reason="The schedule tick records how far it has looked; the cursor only moves forward.",
            phases=("upgrade", "second_start"),
            validator=_only_moved_forward("cursor_ms", "updated_at"),
        )
        for column in ("cursor_ms", "updated_at")
    ),
    AllowedCellChange(
        table_key="threads/threads.sqlite:meta",
        column="value",
        reason="Thread database migrations advance meta.schema_version (v0.1.26 is 3 -> 7+).",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="threads/threads.sqlite:thread_attempts",
        column="model_id",
        reason="Thread schema v6 moves legacy requested model_id into requested_model so reported model_id is never fabricated.",
        phases=("upgrade",),
        validator=_thread_attempts_model_migrated,
    ),
    AllowedCellChange(
        table_key="threads/threads.sqlite:threads",
        column="model_id",
        reason="Thread schema v6 clears legacy non-panel threads.model_id (panels keep theirs).",
        phases=("upgrade",),
        validator=_threads_legacy_model_cleared,
    ),
    AllowedCellChange(
        table_key="connectors/connectors.sqlite:meta",
        column="value",
        reason="Connector database migration advances meta.schema_version (v0.1.26 is 1 -> 2+).",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="lawh/lawh.sqlite:meta",
        column="value",
        reason="Lawh database migration advances meta.schema_version when upgraded.",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="saqr/saqr.sqlite:meta",
        column="value",
        reason="Saqr database migration advances meta.schema_version when upgraded.",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="brain/brain.sqlite:meta",
        column="value",
        reason="Brain database migration advances meta.schema_version when upgraded.",
        phases=("upgrade",),
        validator=_is_meta_key("schema_version"),
    ),
    AllowedCellChange(
        table_key="tamma.db:projection_cursors",
        column="last_seq",
        reason="Startup and migration events appended to dcb_events advance CQRS projection cursors.",
        phases=("upgrade", "second_start"),
        validator=lambda _br, _ar, b, a: _int_ge(b, a),
    ),
    AllowedCellChange(
        table_key="tamma.db:provider_instances",
        column="status",
        reason="Provider hub startup reconciliation updates provider_instances CQRS projection status.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, _b, a: br.get("provider_instance_id") == ar.get("provider_instance_id")
        and _non_empty_str(a),
    ),
    AllowedCellChange(
        table_key="tamma.db:provider_instances",
        column="state",
        reason="Provider hub startup reconciliation or legacy role migration patches provider_instances CQRS state JSON.",
        phases=("upgrade", "second_start"),
        validator=_provider_projection_state_ok,
    ),
    AllowedCellChange(
        table_key="tamma.db:provider_instances",
        column="last_seq",
        reason="Provider hub startup reconciliation advances provider_instances.last_seq.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, b, a: br.get("provider_instance_id") == ar.get("provider_instance_id")
        and _int_ge(b, a),
    ),
    AllowedCellChange(
        table_key="tamma.db:provider_instances",
        column="updated_at",
        reason="Provider hub startup reconciliation updates provider_instances.updated_at.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, _b, a: br.get("provider_instance_id") == ar.get("provider_instance_id")
        and _non_empty_str(a),
    ),
    AllowedCellChange(
        table_key="tamma.db:projects",
        column="status",
        reason="Project projection folds startup PROJECT.* events while preserving project identity.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, _b, a: br.get("project_id") == ar.get("project_id")
        and _non_empty_str(a),
    ),
    AllowedCellChange(
        table_key="tamma.db:projects",
        column="state",
        reason="Project projection folds startup PROJECT.* events while preserving project_id and name.",
        phases=("upgrade", "second_start"),
        validator=_project_projection_state_ok,
    ),
    AllowedCellChange(
        table_key="tamma.db:projects",
        column="last_seq",
        reason="Project projection advances last_seq when startup PROJECT.* events are folded.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, b, a: br.get("project_id") == ar.get("project_id")
        and _int_ge(b, a),
    ),
    AllowedCellChange(
        table_key="tamma.db:projects",
        column="updated_at",
        reason="Project projection updates updated_at when startup PROJECT.* events are folded.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, _b, a: br.get("project_id") == ar.get("project_id")
        and _non_empty_str(a),
    ),
    AllowedCellChange(
        table_key="tamma.db:workflows",
        column="state",
        reason="Workflow CQRS projection may receive additive fields while keeping status and core identifiers unchanged.",
        phases=("upgrade", "second_start"),
        validator=_workflow_projection_state_ok,
    ),
    AllowedCellChange(
        table_key="tamma.db:workflows",
        column="last_seq",
        reason="Workflow CQRS projection advances last_seq when additive workflow events are folded.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, b, a: br.get("workflow_id") == ar.get("workflow_id")
        and br.get("status") == ar.get("status")
        and _int_ge(b, a),
    ),
    AllowedCellChange(
        table_key="tamma.db:workflows",
        column="updated_at",
        reason="Workflow CQRS projection updates updated_at when additive workflow events are folded.",
        phases=("upgrade", "second_start"),
        validator=lambda br, ar, _b, a: br.get("workflow_id") == ar.get("workflow_id")
        and br.get("status") == ar.get("status")
        and _non_empty_str(a),
    ),
)


def _match_allowed(
    table_key: str,
    column: str,
    before_row: dict[str, Any],
    after_row: dict[str, Any],
    before_val: Any,
    after_val: Any,
    phase: str,
) -> AllowedCellChange | None:
    for rule in ALLOWED_CELL_CHANGES:
        if rule.table_key != table_key or rule.column != column:
            continue
        if phase not in rule.phases:
            continue
        if rule.validator(before_row, after_row, before_val, after_val):
            return rule
    return None


def _short(val: Any, limit: int = 120) -> str:
    text = json.dumps(val, sort_keys=True)
    if len(text) > limit:
        return text[: limit - 3] + "..."
    return text


def _row_pk_tuple(row: dict[str, Any], pk_columns: list[str]) -> tuple[str, ...]:
    return tuple(json.dumps(row.get(c), sort_keys=True) for c in pk_columns)


def _row_pk_display(row: dict[str, Any], pk_columns: list[str]) -> str:
    return ", ".join(f"{c}={_short(row.get(c), 48)}" for c in pk_columns)


def _has_content(val: Any) -> bool:
    if val is None:
        return False
    if isinstance(val, str):
        return val != ""
    return True


def compare_snapshots(
    before: dict[str, Any],
    after: dict[str, Any],
    *,
    phase: str = "upgrade",
) -> dict[str, Any]:
    """Compare two SQLite snapshots strictly. Returns a report with `ok`, `errors`, `allowed_changes`, `additions`."""
    if phase not in ("upgrade", "second_start"):
        raise ValueError(f"unsupported comparison phase: {phase}")

    errors: list[str] = []
    allowed_changes: list[dict[str, Any]] = []
    additions: dict[str, list[str]] = {
        "new_databases": [],
        "new_tables": [],
        "new_columns": [],
        "appended_rows": [],
    }

    for label, snap in (("before", before), ("after", after)):
        for err in verify_snapshot_integrity(snap):
            errors.append(f"[{label}] {err}")

    before_dbs = before.get("databases", {})
    after_dbs = after.get("databases", {})

    for db_name in sorted(after_dbs):
        if db_name not in before_dbs:
            additions["new_databases"].append(db_name)

    for db_name, b_db in sorted(before_dbs.items()):
        a_db = after_dbs.get(db_name)
        if a_db is None:
            errors.append(f"DATABASE GONE: {db_name}")
            continue

        b_tables = b_db.get("tables", {})
        a_tables = a_db.get("tables", {})

        for table_name in sorted(a_tables):
            if table_name not in b_tables:
                additions["new_tables"].append(f"{db_name}:{table_name}")

        for table_name, b_tbl in sorted(b_tables.items()):
            table_key = f"{db_name}:{table_name}"
            a_tbl = a_tables.get(table_name)
            if a_tbl is None:
                errors.append(
                    f"TABLE GONE: {table_key} (had {b_tbl.get('row_count', 0)} row(s))"
                )
                continue

            b_cols: list[str] = list(b_tbl.get("columns", []))
            a_cols: list[str] = list(a_tbl.get("columns", []))
            a_col_set = set(a_cols)
            b_rows: list[dict[str, Any]] = list(b_tbl.get("rows", []))
            a_rows: list[dict[str, Any]] = list(a_tbl.get("rows", []))

            for col in a_cols:
                if col not in b_cols:
                    additions["new_columns"].append(f"{table_key}.{col}")

            missing_cols = [c for c in b_cols if c not in a_col_set]
            for col in missing_cols:
                non_empty_count = sum(1 for r in b_rows if _has_content(r.get(col)))
                if non_empty_count > 0:
                    errors.append(
                        f"COLUMN WITH CONTENT LOST: {table_key}.{col} "
                        f"({non_empty_count} non-empty value(s))"
                    )
                else:
                    errors.append(f"COLUMN DROPPED: {table_key}.{col}")

            if not b_rows:
                if a_rows:
                    additions["appended_rows"].append(f"{table_key}: 0 -> {len(a_rows)}")
                continue

            if len(a_rows) < len(b_rows):
                errors.append(
                    f"ROW COUNT SHRANK: {table_key} ({len(b_rows)} -> {len(a_rows)})"
                )
            elif len(a_rows) > len(b_rows):
                additions["appended_rows"].append(
                    f"{table_key}: {len(b_rows)} -> {len(a_rows)}"
                )

            shared_cols = [c for c in b_cols if c in a_col_set]
            b_pk: list[str] = list(b_tbl.get("pk_columns", []))
            a_pk: list[str] = list(a_tbl.get("pk_columns", []))

            if b_pk and all(c in a_col_set for c in b_pk) and (not a_pk or b_pk == a_pk):
                after_by_pk: dict[tuple[str, ...], list[dict[str, Any]]] = collections.defaultdict(
                    list
                )
                for row in a_rows:
                    after_by_pk[_row_pk_tuple(row, b_pk)].append(row)

                for b_row in b_rows:
                    pk_key = _row_pk_tuple(b_row, b_pk)
                    matches = after_by_pk.get(pk_key)
                    if not matches:
                        errors.append(
                            f"ROW LOST: {table_key} ({_row_pk_display(b_row, b_pk)})"
                        )
                        continue
                    a_row = matches.pop(0)
                    for col in shared_cols:
                        b_val = b_row.get(col)
                        a_val = a_row.get(col)
                        if b_val == a_val:
                            continue
                        rule = _match_allowed(
                            table_key, col, b_row, a_row, b_val, a_val, phase
                        )
                        if rule is not None:
                            allowed_changes.append(
                                {
                                    "table": table_key,
                                    "pk": _row_pk_display(b_row, b_pk),
                                    "column": col,
                                    "before": _short(b_val, 80),
                                    "after": _short(a_val, 80),
                                    "reason": rule.reason,
                                }
                            )
                        else:
                            loss_note = (
                                " [CONTENT LOST]"
                                if _has_content(b_val) and not _has_content(a_val)
                                else ""
                            )
                            errors.append(
                                f"UNEXPECTED CELL CHANGE{loss_note}: {table_key} "
                                f"({_row_pk_display(b_row, b_pk)}) column={col}: "
                                f"before={_short(b_val)} after={_short(a_val)}"
                            )
            else:
                # Fallback for tables without a primary key: exact multiset match on shared columns.
                after_counter: collections.Counter[tuple[str, ...]] = collections.Counter(
                    tuple(json.dumps(r.get(c), sort_keys=True) for c in shared_cols)
                    for r in a_rows
                )
                for b_row in b_rows:
                    sig = tuple(json.dumps(b_row.get(c), sort_keys=True) for c in shared_cols)
                    if after_counter[sig] > 0:
                        after_counter[sig] -= 1
                    else:
                        errors.append(
                            f"ROW LOST OR CHANGED (no PK): {table_key} row={_short(b_row, 160)}"
                        )

    return {
        "ok": len(errors) == 0,
        "phase": phase,
        "errors": errors,
        "allowed_changes": allowed_changes,
        "additions": additions,
    }


def _find_by_id(items: list[dict[str, Any]], key: str, value: str) -> dict[str, Any] | None:
    for item in items:
        if item.get(key) == value:
            return item
    return None


def _role_has_entry(roles_payload: dict[str, Any], role_ids: tuple[str, ...], instance_id: str, model: str) -> bool:
    for role in roles_payload.get("roles", []):
        if role.get("id") not in role_ids:
            continue
        for entry in role.get("entries", []):
            if entry.get("instance_id") == instance_id and entry.get("model") == model:
                return True
    return False


def _config_path(doc: Any, dotted: str) -> Any:
    cur = doc
    for part in dotted.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur


def compare_live_states(
    before: dict[str, Any],
    after: dict[str, Any],
    *,
    expected_to_version: str | None = None,
    phase: str = "upgrade",
    forbidden_substrings: tuple[str, ...] = (),
) -> list[str]:
    """Verify the new version still reports every project, thread, message, run, setting, orc_id and dummy key."""
    errors: list[str] = []

    if forbidden_substrings:
        serialized = json.dumps(after)
        for secret in forbidden_substrings:
            if secret and secret in serialized:
                errors.append("SECRET LEAK: a dummy secret value appeared in the recorded state report")

    b_daemon = before.get("daemon", {})
    a_daemon = after.get("daemon", {})
    if expected_to_version is not None:
        want = expected_to_version.removeprefix("v")
        got = str(a_daemon.get("version", ""))
        if got != want:
            errors.append(f"daemon version mismatch: expected {want}, got {got}")
    if b_daemon.get("store_id") != a_daemon.get("store_id") or not a_daemon.get("store_id"):
        errors.append(
            f"store_id changed: before={b_daemon.get('store_id')} after={a_daemon.get('store_id')}"
        )

    # 1. Project
    b_proj = before.get("project", {})
    a_proj = after.get("project", {})
    for field in ("project_id", "name", "path"):
        if not b_proj.get(field):
            errors.append(f"before state missing project.{field}")
        elif a_proj.get(field) != b_proj.get(field):
            errors.append(
                f"project.{field} changed: before={b_proj.get(field)!r} after={a_proj.get(field)!r}"
            )
    if b_proj.get("jev_reasoning_enabled") is not None:
        if a_proj.get("jev_reasoning_enabled") != b_proj.get("jev_reasoning_enabled"):
            errors.append(
                f"project.jev_reasoning_enabled changed: "
                f"before={b_proj.get('jev_reasoning_enabled')!r} after={a_proj.get('jev_reasoning_enabled')!r}"
            )

    # 2. Orchestrator identity
    b_orc = before.get("orc", {})
    a_orc = after.get("orc", {})
    b_orc_id = b_orc.get("orc_id")
    a_orc_id = a_orc.get("orc_id")
    if not _non_empty_str(b_orc_id):
        errors.append("before state missing orchestrator orc_id")
    elif a_orc_id != b_orc_id:
        errors.append(f"Orchestrator orc_id changed: before={b_orc_id!r} after={a_orc_id!r}")
    if int(a_orc.get("boots", 0)) < int(b_orc.get("boots", 0)):
        errors.append(
            f"Orchestrator boots went backwards: before={b_orc.get('boots')} after={a_orc.get('boots')}"
        )
    if int(a_orc.get("channels", {}).get("steer", 0)) < int(b_orc.get("channels", {}).get("steer", 0)):
        errors.append("Orchestrator steer channel count shrank")

    # 3. Thread & messages
    b_thread = before.get("thread", {})
    a_thread = after.get("thread", {})
    b_tid = b_thread.get("thread_id")
    if not _non_empty_str(b_tid):
        errors.append("before state missing thread.thread_id")
    else:
        for field in ("thread_id", "project_id", "title", "task", "role_id"):
            if a_thread.get(field) != b_thread.get(field):
                errors.append(
                    f"thread.{field} changed: before={b_thread.get(field)!r} after={a_thread.get(field)!r}"
                )
        a_thread_list = after.get("threads_list", [])
        if _find_by_id(a_thread_list, "thread_id", b_tid) is None:
            errors.append(f"thread {b_tid} missing from thread.list after upgrade")

    b_msgs = [
        m for m in before.get("thread_messages", [])
        if m.get("kind") == "message"
    ]
    a_msgs = [
        m for m in after.get("thread_messages", [])
        if m.get("kind") == "message"
    ]
    if len(b_msgs) < 2:
        errors.append(f"before state has too few thread messages ({len(b_msgs)} < 2)")
    a_msgs_by_id = {m.get("message_id"): m for m in a_msgs}
    for m in b_msgs:
        mid = m.get("message_id")
        if not mid:
            errors.append("before state has a thread message without message_id")
        found = a_msgs_by_id.get(mid)
        if found is None:
            errors.append(f"thread message {mid} missing after upgrade")
        elif found.get("body") != m.get("body"):
            errors.append(
                f"thread message {mid} body changed: before={m.get('body')!r} after={found.get('body')!r}"
            )

    # 4. Workflow runs (waiting + cancelled) and inbox task
    b_runs = before.get("workflows", {})
    a_runs = after.get("workflows", {})
    for run_kind in ("waiting", "cancelled"):
        b_run = b_runs.get(run_kind, {})
        a_run = a_runs.get(run_kind, {})
        wf_id = b_run.get("workflow_id")
        if not _non_empty_str(wf_id):
            errors.append(f"before state missing {run_kind} workflow_id")
            continue
        for field in ("workflow_id", "definition_id", "status", "project_id"):
            if a_run.get(field) != b_run.get(field):
                errors.append(
                    f"{run_kind} workflow.{field} changed: "
                    f"before={b_run.get(field)!r} after={a_run.get(field)!r}"
                )
        if _find_by_id(after.get("workflows_list", []), "workflow_id", wf_id) is None:
            errors.append(f"{run_kind} workflow {wf_id} missing from workflow.list")

    b_inbox_ids = {t.get("task_id") for t in before.get("inbox_tasks", []) if t.get("task_id")}
    a_inbox_ids = {t.get("task_id") for t in after.get("inbox_tasks", []) if t.get("task_id")}
    if not b_inbox_ids:
        errors.append("before state had no pending inbox task for the waiting workflow")
    missing_tasks = sorted(b_inbox_ids - a_inbox_ids)
    if missing_tasks:
        errors.append(f"pending inbox task(s) lost after upgrade: {missing_tasks}")

    # 5. Settings: automation dial, layered config, routing choices
    b_dial = before.get("dial", {})
    a_dial = after.get("dial", {})
    if b_dial.get("value") is None:
        errors.append("before state missing dial.value")
    elif a_dial.get("value") != b_dial.get("value"):
        errors.append(f"automation dial changed: before={b_dial.get('value')} after={a_dial.get('value')}")

    b_cli_dial = before.get("cli_dial", {})
    a_cli_dial = after.get("cli_dial", {})
    if b_cli_dial.get("value") is not None and a_cli_dial.get("value") != b_cli_dial.get("value"):
        errors.append(
            f"CLI `tamma dial` value changed: before={b_cli_dial.get('value')} after={a_cli_dial.get('value')}"
        )

    b_cfg = before.get("config_global", {})
    a_cfg = after.get("config_global", {})
    for key in (
        "agents.messaging.enabled",
        "agents.messaging.cross_project",
        "decisions.context_mode",
    ):
        bv = _config_path(b_cfg, key)
        av = _config_path(a_cfg, key)
        if bv is None:
            errors.append(f"before state missing global config {key}")
        elif av != bv:
            errors.append(f"global config {key} changed: before={bv!r} after={av!r}")

    b_proj_cfg = before.get("config_project", {})
    a_proj_cfg = after.get("config_project", {})
    b_test_cmd = _config_path(b_proj_cfg, "project.test_command")
    a_test_cmd = _config_path(a_proj_cfg, "project.test_command")
    if not b_test_cmd:
        errors.append("before state missing project.test_command")
    elif a_test_cmd != b_test_cmd:
        errors.append(
            f"project.test_command changed: before={b_test_cmd!r} after={a_test_cmd!r}"
        )

    # Routing switching policy
    b_sw = before.get("switching_policy", {})
    a_sw = after.get("switching_policy", {})
    for field in ("mode", "preemptive_threshold_pct", "auto_return_on_recovery"):
        if field not in b_sw:
            errors.append(f"before state missing switching_policy.{field}")
        elif a_sw.get(field) != b_sw.get(field):
            errors.append(
                f"switching_policy.{field} changed: before={b_sw.get(field)!r} after={a_sw.get(field)!r}"
            )

    # Role ranking (v0.1.26 used "chat"/"developer"/"reviewer"; newer canonical ids use "orchestrator"/"developer"/"reviewer")
    expected_account = before.get("dummy_account", {}).get("instance_id")
    expected_model = before.get("dummy_account", {}).get("model")
    if not expected_account or not expected_model:
        errors.append("before state missing dummy_account metadata")
    else:
        a_roles = after.get("roles", {})
        for label, role_ids in (
            ("orchestrator/chat", ("orchestrator", "chat")),
            ("developer", ("developer",)),
            ("reviewer", ("reviewer",)),
        ):
            if not _role_has_entry(a_roles, role_ids, expected_account, expected_model):
                errors.append(
                    f"routing ranking for {label} lost ({expected_account}, {expected_model})"
                )

    # 6. Provider account + dummy keychain secrets (existence only; never print values)
    a_accounts = after.get("accounts", [])
    a_dummy = _find_by_id(a_accounts, "instance_id", str(expected_account))
    if a_dummy is None:
        errors.append(f"dummy provider account {expected_account!r} missing after upgrade")
    else:
        if a_dummy.get("enabled") is not False:
            errors.append(f"dummy provider account enabled flag changed: {a_dummy.get('enabled')!r}")
        env_var = before.get("dummy_secret", {}).get("env_var")
        env_rows = a_dummy.get("environment", [])
        matching_env = [e for e in env_rows if e.get("name") == env_var]
        if not matching_env or not matching_env[0].get("secret") or not matching_env[0].get("set"):
            errors.append(
                f"dummy account secret env var {env_var!r} missing from provider.account.list"
            )

    a_secret_status = after.get("dummy_secret", {})
    if a_secret_status.get("provider_secret_present") is not True:
        errors.append(
            f"new version could not find dummy provider secret in keychain "
            f"(status={a_secret_status.get('provider_secret_status')!r})"
        )
    if before.get("dummy_secret", {}).get("decision_key_present") is True:
        if a_secret_status.get("decision_key_present") is not True:
            errors.append("new version could not find dummy Fast-decisions key in keychain")

    for field in ("provider_secret_status", "decision_key_status"):
        was, now = before.get("dummy_secret", {}).get(field), a_secret_status.get(field)
        if was != now:
            errors.append(f"keychain item changed: {field} before={was!r} after={now!r}")

    # 7. CLI smoke checks (new version's own `tamma` commands ran and saw data)
    a_cli = after.get("cli", {})
    if not a_cli.get("status_ok"):
        errors.append("`tamma status --json` failed on new version")
    if not a_cli.get("threads_ok"):
        errors.append("`tamma threads --json` failed on new version")
    if not a_cli.get("accounts_ok"):
        errors.append("`tamma accounts --json` failed on new version")
    if not a_cli.get("inbox_ok"):
        errors.append("`tamma inbox --json` failed on new version")
    if not a_cli.get("config_ok"):
        errors.append("`tamma config resolve --json` failed on new version")

    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Compare Tamma upgrade snapshots.")
    parser.add_argument("before_snapshot", type=Path)
    parser.add_argument("after_snapshot", type=Path)
    parser.add_argument("--phase", choices=("upgrade", "second_start"), default="upgrade")
    parser.add_argument("--before-live", type=Path)
    parser.add_argument("--after-live", type=Path)
    parser.add_argument("--expect-version")
    parser.add_argument("--report", type=Path)
    args = parser.parse_args(argv)

    before = json.loads(args.before_snapshot.read_text(encoding="utf-8"))
    after = json.loads(args.after_snapshot.read_text(encoding="utf-8"))
    result = compare_snapshots(before, after, phase=args.phase)

    live_errors: list[str] = []
    if args.before_live and args.after_live:
        b_live = json.loads(args.before_live.read_text(encoding="utf-8"))
        a_live = json.loads(args.after_live.read_text(encoding="utf-8"))
        live_errors = compare_live_states(
            b_live, a_live, expected_to_version=args.expect_version, phase=args.phase
        )
        result["live_errors"] = live_errors
        if live_errors:
            result["ok"] = False

    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(result, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    print(
        f"compare ({args.phase}): ok={result['ok']}, "
        f"snapshot_errors={len(result['errors'])}, "
        f"live_errors={len(live_errors)}, "
        f"allowed_changes={len(result['allowed_changes'])}"
    )
    for ch in result["allowed_changes"]:
        print(
            f"  [allowed] {ch['table']} ({ch['pk']}) {ch['column']}: "
            f"{ch['before']} -> {ch['after']} ({ch['reason']})"
        )
    for err in result["errors"] + live_errors:
        print(f"ERROR: {err}", file=sys.stderr)

    return 0 if result["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
