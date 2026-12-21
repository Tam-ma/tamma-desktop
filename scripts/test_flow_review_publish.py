#!/usr/bin/env python3
"""Contract & regression tests for Epic D15 Wave 7 — Story D15-25 (`scripts/flow-review-publish`).

Verifies:
  1. Zero synthetic receipts/traces: every tier entry in `trace-bundle.v1.json` is either a real
     captured runner trace (`captured_elsa_runner` from `Tam-ma/flows:expected/brain/`) or explicitly
     `trace_source: "pending_real_run"` with `trace: None` (never manufactured receipts or roles).
  2. Local 17-flow Rust parser matches `schemas/flow-catalog.v1.json` 1-to-1.
  3. Strictly 120 Lawh HTML sections (`<section id="job-<job_id>">`) and strictly 120 decisions
     (1-to-1 per job, never split per tier), self-contained dark/light HTML, zero external CDNs,
     zero secrets or personal machine paths.
  4. Full HTML escaping on `reach`, `title`, `brief`, `action.about`, and `trace.run_id` (no raw
     `<script>` or attribute-breakout XSS).
  5. Area-split Lawh bundles emit 6 pages summing to strictly 120 unique decisions (each <= 50).
  6. Strict `--sync-status` recomputation:
     - Approving 1 single job with real captured trace evidence immediately flips that job to `done`
       independently of the other 119 while `epic_exit_ready` stays `false`.
     - Open, stale, withdrawn, or `decides != True` Lawh records NEVER flip a job to `done`.
     - Regression: 120 previously persisted `status: done` rows in `review-status.yaml` with open
       Lawh decisions MUST reset all 120 rows to `pending` and set `epic_exit_ready == False`.
     - Pending-real-run traces block `done` and `epic_exit_ready` even if all 120 Lawh decisions
       are approved.
  7. Complete terminal validation:
     - Final event must have `terminal == True`, max 1 terminal event per generation, and summary
       `terminal_end` must strictly match the final terminal event's `status` and `outcome`.
     - Contradictory summary vs final event, trailing non-terminal event after terminal event, or
       >1 terminal event in a generation MUST fail validation.
  8. Checked-in `docs/stories/epic-D15/review-status.yaml` consistency invariant (allows legitimate
     final 120/120 sign-off once all real traces & approvals exist, while catching any forgery).
"""
from __future__ import annotations

import copy
import importlib.machinery
import importlib.util
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "flow-review-publish"
CATALOG_PATH = REPO_ROOT / "schemas" / "flow-catalog.v1.json"
ACTION_MATRIX_PATH = REPO_ROOT / "crates" / "tamma-decide" / "src" / "matrix" / "action-matrix-v2.toml"
TRACE_BUNDLE_PATH = REPO_ROOT / "docs" / "stories" / "epic-D15" / "trace-bundle.v1.json"
REVIEW_STATUS_PATH = REPO_ROOT / "docs" / "stories" / "epic-D15" / "review-status.yaml"

LAWH_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,39}$")
SECRET_OR_PATH_RE = re.compile(
    "("
    + "/Users/[a-zA-Z0-9._-]+/"
    + r"|C:\\Users\\[a-zA-Z0-9._-]+\\"
    + "|"
    + "sk" + "-ant-"
    + "|"
    + "sk" + "-proj-"
    + "|"
    + "ghp" + "_[A-Za-z0-9]{20,}"
    + "|"
    + "lin" + "_api_"
    + ")"
)


def _load_module():
    loader = importlib.machinery.SourceFileLoader("flow_review_publish", str(SCRIPT_PATH))
    spec = importlib.util.spec_from_loader("flow_review_publish", loader)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


FRP = _load_module()


def _make_captured_bundle_fixture(base_bundle: dict) -> dict:
    """Create an in-memory test fixture where all 177 tier entries carry valid captured traces."""
    fixture = copy.deepcopy(base_bundle)
    source_by_tier = {
        "local": "captured_local_runner",
        "lite": "captured_lite_runner",
        "full": "captured_elsa_runner",
    }
    for key, entry in fixture["entries"].items():
        tier = entry["tier"]
        def_id = entry["definition_id"]
        run_id = f"fixture-captured-{tier}-{def_id}"
        directives = []
        receipts = []
        exec_roles = set()
        events = [
            {
                "definitionId": def_id,
                "runId": run_id,
                "generation": 1,
                "eventType": "RUN.STARTED",
                "status": "running",
                "outcome": "started",
                "terminal": False,
            }
        ]
        for st in entry["stages"]:
            is_ai = bool(st.get("is_ai_turn"))
            role = st["role"]
            exec_role = role if is_ai else None
            if exec_role:
                exec_roles.add(exec_role)
            directives.append(
                {
                    "stage_id": st["stage_id"],
                    "kind": st.get("kind") or "work",
                    "role": role,
                    "skill": st.get("skill"),
                    "is_ai_turn": is_ai,
                    "human_approval_action": st.get("human_approval_action"),
                }
            )
            receipts.append(
                {
                    "stage_id": st["stage_id"],
                    "status": "succeeded",
                    "executed_role": exec_role,
                    "directive_role": role,
                    "proof_kind": st.get("proof_kind") or "receipt",
                    "outcome": "succeeded",
                }
            )
            events.append(
                {
                    "definitionId": def_id,
                    "runId": run_id,
                    "generation": 1,
                    "eventType": "STAGE.STARTED",
                    "stageId": st["stage_id"],
                    "role": role,
                    "status": "running",
                    "outcome": "started",
                    "terminal": False,
                }
            )
            events.append(
                {
                    "definitionId": def_id,
                    "runId": run_id,
                    "generation": 1,
                    "eventType": "STAGE.COMPLETED",
                    "stageId": st["stage_id"],
                    "role": role,
                    "status": "running",
                    "outcome": "succeeded",
                    "terminal": False,
                }
            )
        events.append(
            {
                "definitionId": def_id,
                "runId": run_id,
                "generation": 1,
                "eventType": "RUN.COMPLETED",
                "status": "completed",
                "outcome": "completed",
                "terminal": True,
                "reasonCode": "completed",
            }
        )
        entry["trace_source"] = source_by_tier[tier]
        entry["trace"] = {
            "is_captured": True,
            "run_id": run_id,
            "run_scenario": "v3, pass",
            "definition_id": def_id,
            "generation": 1,
            "directives": directives,
            "receipts": receipts,
            "executed_roles": sorted(exec_roles),
            "events": events,
            "terminal_end": "completed",
            "captured_variants_count": 1,
        }
    fixture["catalog_counts"]["captured_traces"] = 177
    fixture["catalog_counts"]["pending_real_runs"] = 0
    return fixture


def _verified_lawh_approval(job_id: str, option_id: str = "approve") -> dict:
    return {
        "key": f"job-{job_id}",
        "status": "answered",
        "answer": {
            "optionId": option_id,
            "decides": True,
            "answeredAt": 1797900000000,
            "notes": "",
        },
    }


class TestFlowReviewPublishContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.catalog = FRP.load_catalog(CATALOG_PATH)
        cls.matrix = FRP.load_action_matrix(ACTION_MATRIX_PATH)
        cls.bundle = json.loads(TRACE_BUNDLE_PATH.read_text(encoding="utf-8"))
        cls.captured_fixture = _make_captured_bundle_fixture(cls.bundle)

    def test_01_trace_bundle_has_zero_synthetic_receipts_and_covers_all_177_tiers(self) -> None:
        counts = self.bundle["catalog_counts"]
        self.assertEqual(counts["jobs"], 120)
        self.assertEqual(counts["local"], 17)
        self.assertEqual(counts["lite"], 40)
        self.assertEqual(counts["full"], 120)
        self.assertEqual(counts["total_tier_entries"], 177)
        self.assertEqual(len(self.bundle["entries"]), 177)
        self.assertEqual(counts["captured_traces"] + counts["pending_real_runs"], 177)

        captured_seen = 0
        pending_seen = 0
        for job in self.catalog["jobs"]:
            for tier, id_field in (("local", "local_id"), ("lite", "lite_id"), ("full", "full_id")):
                if tier not in job["implemented_tiers"]:
                    continue
                key = f"{tier}:{job[id_field]}"
                self.assertIn(key, self.bundle["entries"], f"Missing tier entry {key}")
                entry = self.bundle["entries"][key]
                self.assertTrue(entry["source"], f"{key} missing source")
                self.assertTrue(entry["stages"], f"{key} has empty stages")

                for st in entry["stages"]:
                    self.assertTrue(st.get("action_keys"), f"{key}/{st['stage_id']} missing action_keys")
                    for ak in st["action_keys"]:
                        self.assertIsInstance(ak["level"], int)
                        self.assertGreaterEqual(ak["level"], 0)
                        self.assertLessEqual(ak["level"], 101)
                        if ak.get("in_matrix", True):
                            self.assertIn(ak["key"], self.matrix)

                ts = entry["trace_source"]
                if ts in FRP.CAPTURED_TRACE_SOURCES:
                    captured_seen += 1
                    self.assertIsInstance(entry["trace"], dict)
                    self.assertTrue(entry["trace"]["is_captured"])
                    # Captured Elsa runner traces from expected/brain/ have genuine scenario counts;
                    # external Local/Lite/Full runner captures do not require expected/brain/ origin.
                    if ts == "captured_elsa_runner" and "expected/brain/" in entry.get("source", ""):
                        self.assertGreaterEqual(entry["trace"]["captured_variants_count"], 30)
                    tc, _, term_ok, errs = FRP.validate_trace_entry(
                        entry,
                        expected_job_id=job["job_id"],
                        expected_tier=tier,
                        expected_definition_id=job[id_field],
                    )
                    self.assertTrue(tc, f"{key} should be marked captured: {errs}")
                    self.assertTrue(term_ok, f"{key} captured terminal validation failed: {errs}")
                else:
                    pending_seen += 1
                    self.assertEqual(ts, FRP.PENDING_TRACE_SOURCE, f"{key} unexpected trace_source {ts!r}")
                    # Strictly ZERO synthetic receipts/traces when pending_real_run
                    self.assertIsNone(entry["trace"], f"{key} must have trace=None while pending_real_run")
                    tc, rv, tv, _ = FRP.validate_trace_entry(entry)
                    self.assertFalse(tc)
                    self.assertFalse(rv)
                    self.assertFalse(tv)

        self.assertEqual(captured_seen, counts["captured_traces"])
        self.assertEqual(pending_seen, counts["pending_real_runs"])
        # At least the 7 real Tamma.FlowRunner captures from expected/brain/ must be present
        self.assertGreaterEqual(captured_seen, 7)

        # Even if all 120 Lawh decisions are approved, pending_real_run MUST block epic_exit_ready
        all_120 = [_verified_lawh_approval(j["job_id"]) for j in self.catalog["jobs"]]
        state_real = FRP.sync_review_status(self.catalog, self.bundle, [all_120])
        if pending_seen > 0:
            self.assertFalse(state_real["epic_exit_ready"])

    def test_02_local_parser_matches_all_17_catalog_local_flows(self) -> None:
        local_defs = FRP.load_all_local_definitions(REPO_ROOT)
        expected_local = {j["local_id"] for j in self.catalog["jobs"] if "local" in j["implemented_tiers"]}
        self.assertEqual(len(expected_local), 17)
        self.assertEqual(set(local_defs.keys()), expected_local)

    def test_03_generator_emits_strictly_120_sections_and_120_decisions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "review"
            proc = subprocess.run(
                [sys.executable, str(SCRIPT_PATH), "--out", str(out_dir)],
                capture_output=True,
                text=True,
                check=True,
            )
            summary = json.loads(proc.stdout)
            self.assertEqual(summary["sections_count"], 120)
            self.assertEqual(summary["decisions_count"], 120)

            html_text = (out_dir / "index.html").read_text(encoding="utf-8")
            decisions = json.loads((out_dir / "decisions.json").read_text(encoding="utf-8"))

            section_ids = re.findall(r'<section id="(job-[a-z0-9-]+)"', html_text)
            expected_ids = [f"job-{j['job_id']}" for j in self.catalog["jobs"]]
            self.assertEqual(len(section_ids), 120)
            self.assertEqual(section_ids, expected_ids)

            self.assertEqual(len(decisions), 120)
            self.assertLess(len((out_dir / "decisions.json").read_bytes()), 500_000)
            for dec, job in zip(decisions, self.catalog["jobs"]):
                jid = job["job_id"]
                self.assertEqual(dec["key"], f"job-{jid}")
                self.assertEqual(dec["section"], f"job-{jid}")
                self.assertRegex(dec["key"], LAWH_NAME_RE)
                self.assertEqual(dec["question"], f"{jid}: approve this flow across its tiers?")
                self.assertEqual([o["id"] for o in dec["options"]], ["approve", "approve-move-tier", "request-changes"])

            self.assertIn('class="tier-grid cols-3"', html_text)
            self.assertIn('class="tier-grid cols-2"', html_text)
            self.assertIn('class="tier-grid cols-1"', html_text)
            self.assertIn("data-lawh-mode", html_text)
            self.assertIn("lawh:theme", html_text)
            self.assertNotRegex(html_text, r'<script[^>]+src="https?://')
            self.assertNotRegex(html_text, r'<link[^>]+href="https?://')
            self.assertNotIn("@import url(", html_text)
            self.assertIsNone(SECRET_OR_PATH_RE.search(html_text))
            self.assertIsNone(SECRET_OR_PATH_RE.search((out_dir / "decisions.json").read_text(encoding="utf-8")))

    def test_04_html_escaping_prevents_xss_in_reach_and_metadata(self) -> None:
        cat_xss = copy.deepcopy(self.catalog)
        bundle_xss = copy.deepcopy(self.captured_fixture)
        matrix_xss = copy.deepcopy(self.matrix)

        xss_payload = '"><script>alert("xss")</script>'
        cat_xss["jobs"][0]["reach"] = ["O", xss_payload]
        cat_xss["jobs"][0]["title"] = f"Triage {xss_payload}"
        entry = bundle_xss["entries"]["full:desktop-triage"]
        entry["stages"][0]["brief"] = f"Brief {xss_payload}"
        entry["trace"]["run_id"] = f"run-{xss_payload}"
        matrix_xss["fs.read"]["about"] = f"Read {xss_payload}"

        rendered = FRP.render_html(
            [cat_xss["jobs"][0]],
            bundle_xss,
            matrix_xss,
            title=f"Title {xss_payload}",
            subtitle=f"Sub {xss_payload}",
        )
        self.assertNotIn('<script>alert("xss")</script>', rendered)
        self.assertIn("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;", rendered)

    def test_05_split_by_area_emits_6_pages_summing_to_120_decisions_under_lawh_cap(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "split"
            summary = FRP.generate_review_package(
                out_dir, self.catalog, self.bundle, self.matrix, split_by_area=True
            )
            self.assertEqual(len(summary["areas"]), 6)
            seen_keys: list[str] = []
            for a in summary["areas"]:
                self.assertLessEqual(a["decisions_count"], 50)
                decs = json.loads((Path(a["dir"]) / "decisions.json").read_text(encoding="utf-8"))
                self.assertEqual(len(decs), a["decisions_count"])
                seen_keys.extend(d["key"] for d in decs)
            self.assertEqual(len(seen_keys), 120)
            self.assertEqual(len(set(seen_keys)), 120)

    def test_06_single_job_approval_and_strict_recomputation_never_trusts_persisted_done(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            fixture_bundle_path = tmp_path / "captured-bundle.json"
            fixture_bundle_path.write_text(json.dumps(self.captured_fixture), encoding="utf-8")
            status_file = tmp_path / "review-status.yaml"

            # 1) Regression for Astra P0 Finding #2:
            # Persist a forged review-status.yaml with ALL 120 jobs marked `done` and `epic_exit_ready: true`,
            # then run `--sync-status` against all-open Lawh decisions (0 approvals).
            forged = FRP.init_review_status(self.catalog, self.captured_fixture)
            for row in forged["jobs"].values():
                row["status"] = "done"
                row["lawh_status"] = "answered"
                row["decision"] = "approve"
                row["approved_at"] = "2026-12-21T00:00:00Z"
            forged["approved_count"] = 120
            forged["pending_count"] = 0
            forged["epic_exit_ready"] = True
            status_file.write_text(FRP.dump_review_status_yaml(forged), encoding="utf-8")

            all_open_file = tmp_path / "decisions-all-open.json"
            all_open_file.write_text(
                json.dumps(
                    {
                        "items": [
                            {"key": f"job-{j['job_id']}", "status": "open", "answer": None}
                            for j in self.catalog["jobs"]
                        ]
                    }
                ),
                encoding="utf-8",
            )
            subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_PATH),
                    "--trace-bundle",
                    str(fixture_bundle_path),
                    "--sync-status",
                    str(all_open_file),
                    "--status-file",
                    str(status_file),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            recomputed = FRP.load_review_status_yaml(status_file)
            self.assertFalse(recomputed["epic_exit_ready"])
            self.assertEqual(recomputed["approved_count"], 0)
            self.assertEqual(recomputed["pending_count"], 120)
            for jid, row in recomputed["jobs"].items():
                self.assertEqual(row["status"], "pending", f"Forged persisted done row for {jid} was not reset!")

            # 2) Approve ONLY 1 job (`triage`, 3 tiers); include a non-deciding answer (`decides: false`),
            # an `open` decision, and a `request-changes` decision.
            dec_one_file = tmp_path / "decisions-one.json"
            dec_one_file.write_text(
                json.dumps(
                    {
                        "items": [
                            _verified_lawh_approval("triage", "approve"),
                            {
                                "key": "job-requirements",
                                "status": "answered",
                                "answer": {"optionId": "approve", "decides": False, "answeredAt": 1797900000000},
                            },
                            {
                                "key": "job-research",
                                "status": "open",
                                "answer": {"optionId": "approve", "decides": True},
                            },
                            _verified_lawh_approval("coding", "request-changes"),
                        ]
                    }
                ),
                encoding="utf-8",
            )
            subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_PATH),
                    "--trace-bundle",
                    str(fixture_bundle_path),
                    "--sync-status",
                    str(dec_one_file),
                    "--status-file",
                    str(status_file),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            state = FRP.load_review_status_yaml(status_file)
            self.assertEqual(state["jobs"]["triage"]["status"], "done")
            self.assertEqual(state["jobs"]["triage"]["tiers"], ["local", "lite", "full"])
            self.assertIsNotNone(state["jobs"]["triage"]["approved_at"])
            # decides=False and status=open MUST remain pending
            self.assertEqual(state["jobs"]["requirements"]["status"], "pending")
            self.assertEqual(state["jobs"]["research"]["status"], "pending")
            self.assertEqual(state["jobs"]["coding"]["status"], "changes_requested")
            self.assertEqual(state["approved_count"], 1)
            self.assertEqual(state["changes_requested_count"], 1)
            self.assertEqual(state["pending_count"], 118)
            self.assertFalse(state["epic_exit_ready"])

    def test_07_terminal_validation_rejects_contradictory_or_malformed_events(self) -> None:
        base_entry = copy.deepcopy(self.captured_fixture["entries"]["full:status-answer"])
        tc, rv, tv, errs = FRP.validate_trace_entry(base_entry)
        self.assertTrue(tc and rv and tv, f"Valid entry failed: {errs}")

        # (a) Contradictory summary terminal_end ("completed") vs final event ("failed")
        contradictory = copy.deepcopy(base_entry)
        contradictory["trace"]["events"][-1]["eventType"] = "RUN.FAILED"
        contradictory["trace"]["events"][-1]["status"] = "failed"
        contradictory["trace"]["events"][-1]["outcome"] = "failed"
        _, _, tv_c, errs_c = FRP.validate_trace_entry(contradictory)
        self.assertFalse(tv_c, "Contradictory summary vs final terminal event must fail validation")
        self.assertTrue(any("contradicts" in e for e in errs_c))

        # (b) Trailing non-terminal event after a terminal event (final event terminal != True)
        trailing = copy.deepcopy(base_entry)
        trailing["trace"]["events"].append(
            {
                "definitionId": "status-answer",
                "runId": trailing["trace"]["run_id"],
                "generation": 1,
                "eventType": "STAGE.COMPLETED",
                "status": "running",
                "outcome": "succeeded",
                "terminal": False,
            }
        )
        _, _, tv_t, _ = FRP.validate_trace_entry(trailing)
        self.assertFalse(tv_t, "Trace whose final event is non-terminal must fail validation")

        # (c) Two terminal events in the same generation (>1 per generation)
        double_term = copy.deepcopy(base_entry)
        double_term["trace"]["events"].append(copy.deepcopy(double_term["trace"]["events"][-1]))
        _, _, tv_d, _ = FRP.validate_trace_entry(double_term)
        self.assertFalse(tv_d, "Multiple terminal events in the same generation must fail validation")

        # (d) Non-terminal status (`paused`) as summary
        paused = copy.deepcopy(base_entry)
        paused["trace"]["terminal_end"] = "paused"
        _, _, tv_p, _ = FRP.validate_trace_entry(paused)
        self.assertFalse(tv_p)

    def test_08_epic_exit_gate_strict_conditions(self) -> None:
        all_120 = [_verified_lawh_approval(j["job_id"]) for j in self.catalog["jobs"]]

        # 119 approved + 1 pending -> False
        self.assertFalse(FRP.sync_review_status(self.catalog, self.captured_fixture, [all_120[:-1]])["epic_exit_ready"])

        # 119 approved + 1 changes_requested -> False
        with_chg = copy.deepcopy(all_120)
        with_chg[-1]["answer"]["optionId"] = "request-changes"
        self.assertFalse(FRP.sync_review_status(self.catalog, self.captured_fixture, [with_chg])["epic_exit_ready"])

        # 120 approved with legacy executed_role (`triager`) -> False
        bad_role = copy.deepcopy(self.captured_fixture)
        bad_role["entries"]["local:adl.triage"]["trace"]["receipts"][0]["executed_role"] = "triager"
        self.assertFalse(FRP.sync_review_status(self.catalog, bad_role, [all_120])["epic_exit_ready"])

        # 120 approved with 1 pending_real_run tier -> False
        one_pending = copy.deepcopy(self.captured_fixture)
        one_pending["entries"]["local:adl.triage"]["trace_source"] = FRP.PENDING_TRACE_SOURCE
        one_pending["entries"]["local:adl.triage"]["trace"] = None
        self.assertFalse(FRP.sync_review_status(self.catalog, one_pending, [all_120])["epic_exit_ready"])

        # All 120 approved with valid non-synthetic captured traces, roles, and terminal ends -> True!
        state_ok = FRP.sync_review_status(self.catalog, self.captured_fixture, [all_120])
        self.assertEqual(state_ok["approved_count"], 120)
        self.assertEqual(state_ok["pending_count"], 0)
        self.assertEqual(state_ok["changes_requested_count"], 0)
        self.assertTrue(state_ok["epic_exit_ready"])

    def test_09_checked_in_review_status_yaml_consistency_allows_legitimate_signoff(self) -> None:
        self.assertTrue(REVIEW_STATUS_PATH.exists(), "docs/stories/epic-D15/review-status.yaml must exist")
        state = FRP.load_review_status_yaml(REVIEW_STATUS_PATH)
        self.assertEqual(state["total_jobs"], 120)
        self.assertEqual(len(state["jobs"]), 120)
        self.assertEqual(set(state["jobs"].keys()), {j["job_id"] for j in self.catalog["jobs"]})

        # Assert strict internal consistency (never blocks eventual legitimate 120/120 sign-off!)
        expected_done = 0
        expected_chg = 0
        for jid, row in state["jobs"].items():
            job_meta = next(j for j in self.catalog["jobs"] if j["job_id"] == jid)
            tier_entries = FRP._tier_entries_for_job(job_meta, self.bundle)
            tc = all(FRP.validate_trace_entry(te)[0] for te in tier_entries)
            rv = all(FRP.validate_trace_entry(te)[1] for te in tier_entries)
            tv = all(FRP.validate_trace_entry(te)[2] for te in tier_entries)
            self.assertEqual(row["traces_captured"], tc, f"{jid} traces_captured out of sync with trace-bundle")
            self.assertEqual(row["executed_roles_valid"], rv, f"{jid} executed_roles_valid out of sync with trace-bundle")
            self.assertEqual(row["terminal_ends_valid"], tv, f"{jid} terminal_ends_valid out of sync with trace-bundle")
            if (
                row["status"] == "done"
                and row["lawh_status"] == "answered"
                and row["decision"] in ("approve", "approve-move-tier")
                and tc
                and rv
                and tv
            ):
                expected_done += 1
            elif row["status"] == "changes_requested":
                expected_chg += 1

        self.assertEqual(state["approved_count"], expected_done)
        self.assertEqual(state["changes_requested_count"], expected_chg)
        self.assertEqual(state["pending_count"], 120 - expected_done - expected_chg)
        self.assertEqual(state["epic_exit_ready"], expected_done == 120)

    def test_10_missing_receipt_or_terminal_marker_is_never_fabricated(self) -> None:
        job = next(j for j in self.catalog["jobs"] if j["full_id"] == "repo-hygiene")
        brain_doc = {"name": "Repo Hygiene", "description": "test"}
        truncated_expected = {
            "directives": {
                "d1": {
                    "kind": "step",
                    "body": {
                        "stage_id": "hygiene-check",
                        "role": "developer",
                        "exact_calls": [{"type": "provider_turn", "allowed_tools": ["read_file"]}],
                        "brief": "Scan repo",
                    },
                }
            },
            "receipts": {},
            "runs": {
                "v3, pass": ["d1"],  # No `-> r1` receipt and no `finished: ...` terminal marker
            },
        }
        entry = FRP.build_full_entry_from_expected(
            job, brain_doc, truncated_expected, ["desktop", "saas"], "abc1234", self.matrix
        )
        trace = entry["trace"]
        self.assertEqual(len(trace["directives"]), 1)
        self.assertEqual(len(trace["receipts"]), 0)
        self.assertIsNone(trace["terminal_end"])
        self.assertFalse(any(ev.get("terminal") is True for ev in trace["events"]))
        _, roles_ok, term_ok, errs = FRP.validate_trace_entry(
            entry,
            expected_job_id=job["job_id"],
            expected_tier="full",
            expected_definition_id=job["full_id"],
        )
        self.assertFalse(roles_ok, f"Missing receipt must fail role validation: {errs}")
        self.assertFalse(term_ok, f"Missing terminal marker must fail terminal validation: {errs}")

    def test_11_reusing_single_trace_across_entries_is_rejected(self) -> None:
        cloned = copy.deepcopy(self.captured_fixture)
        donor = copy.deepcopy(cloned["entries"]["local:adl.triage"]["trace"])
        for key, entry in cloned["entries"].items():
            entry["trace_source"] = "captured_local_runner"
            entry["trace"] = copy.deepcopy(donor)
        all_120 = [_verified_lawh_approval(j["job_id"]) for j in self.catalog["jobs"]]
        state = FRP.sync_review_status(self.catalog, cloned, [all_120])
        self.assertFalse(state["epic_exit_ready"])
        self.assertEqual(state["approved_count"], 0)
        for jid, row in state["jobs"].items():
            self.assertFalse(row["traces_captured"], f"Reused trace must fail traces_captured for {jid}")
            self.assertNotEqual(row["status"], "done", f"Reused trace must not mark {jid} done")
            self.assertEqual(row["status"], "blocked_invalid_evidence")

    def test_12_event_run_id_empty_stages_and_incomplete_terminal_are_rejected(self) -> None:
        # 1) Unrecognized terminal tokens like `finished: incomplete` must map to None,
        # while exact FlowRunner tokens (including `kind:reason`) map cleanly.
        self.assertIsNone(FRP._map_runner_terminal("finished: incomplete"))
        self.assertIsNone(FRP._map_runner_terminal("finished: complete with errors"))
        self.assertEqual(FRP._map_runner_terminal("finished: complete"), "completed")
        self.assertEqual(FRP._map_runner_terminal("finished: escalate:blocked"), "halted")
        self.assertEqual(FRP._map_runner_terminal("finished: halt:cancelled"), "cancelled")
        self.assertEqual(FRP._map_runner_terminal("finished: not_delivered"), "halted")

        # 2) Mismatched event runId must fail validation
        bad_run_id = copy.deepcopy(self.captured_fixture["entries"]["local:adl.triage"])
        bad_run_id["trace"]["events"][-1]["runId"] = "other-shared-run-id"
        tc, rv, tv, _ = FRP.validate_trace_entry(
            bad_run_id,
            expected_job_id="triage",
            expected_tier="local",
            expected_definition_id="adl.triage",
        )
        self.assertFalse(tc)
        self.assertFalse(rv)
        self.assertFalse(tv)

        # 3) Clearing declared stages must NOT bypass stage membership validation
        empty_stages = copy.deepcopy(self.captured_fixture["entries"]["local:adl.triage"])
        empty_stages["stages"] = []
        tc2, rv2, tv2, _ = FRP.validate_trace_entry(
            empty_stages,
            expected_job_id="triage",
            expected_tier="local",
            expected_definition_id="adl.triage",
        )
        self.assertFalse(tc2)
        self.assertFalse(rv2)
        self.assertFalse(tv2)




if __name__ == "__main__":
    unittest.main(verbosity=2)
