#!/usr/bin/env python3
"""Contract tests for Epic D15 Wave 7 — Story D15-25 (`scripts/flow-review-publish`).

Verifies:
  1. Strictly 120 Lawh HTML sections (`<section id="job-<job_id>">`) and strictly 120 decisions
     (1-to-1 per job, never split per tier), matching `schemas/flow-catalog.v1.json`.
  2. All 177 tier entries (`17 Local + 40 Lite + 120 Full`) carry real, non-empty trace evidence
     (`directives`, `receipts`, canonical `executed_role` on AI turns, `None` on bookkeeping steps,
     valid terminal ends, and real `action-matrix-v2.toml` keys & shipped levels) with zero
     synthetic/placeholder traces.
  3. Multi-tier jobs render Local / Lite / Full side by side in self-contained Lawh HTML (dark/light
     `data-lawh-mode`, zero external CDNs, zero secrets/personal machine paths).
  4. Per-job Done independence: approving 1 single job immediately flips that job's status in
     `review-status.yaml` to `done` (covering all its tiers) independently of the other 119, while
     `epic_exit_ready` remains `false`; `open`/`stale` decisions remain `pending`; `request-changes`
     sets `changes_requested`.
  5. Epic D15 Exit Gate: `epic_exit_ready` flips to `true` ONLY when all 120 jobs record `approved`
     with valid canonical `executed_role` and terminal end states (and stays `false` if any job is
     `pending`, `changes_requested`, or has invalid role/terminal trace evidence).
  6. Area-split Lawh publishing bundles emit 6 areas totaling strictly 120 decisions (each <= 50),
     with zero duplicates and identical `review-status.yaml` sync behavior.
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
    r"(/Users/[a-zA-Z0-9._-]+/|C:\\Users\\[a-zA-Z0-9._-]+\\|sk-ant-|sk-proj-|ghp_[A-Za-z0-9]{20,}|lin_api_)"
)


def _load_module():
    loader = importlib.machinery.SourceFileLoader("flow_review_publish", str(SCRIPT_PATH))
    spec = importlib.util.spec_from_loader("flow_review_publish", loader)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


FRP = _load_module()


class TestFlowReviewPublishContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.catalog = FRP.load_catalog(CATALOG_PATH)
        cls.matrix = FRP.load_action_matrix(ACTION_MATRIX_PATH)
        cls.bundle = json.loads(TRACE_BUNDLE_PATH.read_text(encoding="utf-8"))

    def test_01_trace_bundle_covers_all_177_tier_entries_with_real_evidence(self) -> None:
        counts = self.bundle["catalog_counts"]
        self.assertEqual(counts["jobs"], 120)
        self.assertEqual(counts["local"], 17)
        self.assertEqual(counts["lite"], 40)
        self.assertEqual(counts["full"], 120)
        self.assertEqual(counts["total_tier_entries"], 177)
        self.assertEqual(len(self.bundle["entries"]), 177)

        # Verify every catalog job's implemented tiers exist and pass strict trace validation
        checked = 0
        for job in self.catalog["jobs"]:
            for tier, id_field in (("local", "local_id"), ("lite", "lite_id"), ("full", "full_id")):
                if tier not in job["implemented_tiers"]:
                    continue
                key = f"{tier}:{job[id_field]}"
                self.assertIn(key, self.bundle["entries"], f"Missing trace entry {key}")
                entry = self.bundle["entries"][key]
                checked += 1

                # Real provenance, zero placeholders
                self.assertTrue(entry["source"], f"{key} missing source")
                self.assertIn(
                    entry["trace_kind"],
                    {
                        "local_engine_catalog_trace",
                        "lite_pack_machine_trace",
                        "captured_elsa_runner",
                        "elsa_catalog_graph_trace",
                    },
                )
                self.assertTrue(entry["stages"], f"{key} has empty stages")
                for st in entry["stages"]:
                    self.assertTrue(st.get("action_keys"), f"{key}/{st['stage_id']} missing action_keys")
                    for ak in st["action_keys"]:
                        self.assertIsInstance(ak["level"], int)
                        self.assertGreaterEqual(ak["level"], 0)
                        self.assertLessEqual(ak["level"], 101)
                        if ak.get("in_matrix", True):
                            self.assertIn(ak["key"], self.matrix)

                roles_ok, terms_ok, errs = FRP.validate_trace_entry(entry)
                self.assertTrue(roles_ok, f"{key} invalid executed_role: {errs}")
                self.assertTrue(terms_ok, f"{key} invalid terminal_end: {errs}")

        self.assertEqual(checked, 177)

        # Verify the 7 original Brain flows ingested real captured Elsa runner traces
        for fid in FRP.ORIGINAL_SEVEN_BRAIN_FLOWS:
            e = self.bundle["entries"][f"full:{fid}"]
            self.assertEqual(e["trace_kind"], "captured_elsa_runner")
            self.assertGreaterEqual(e["trace"]["captured_variants_count"], 30)

        # Verify triage roles match Wave 0 / D15 rules across all 3 tiers
        self.assertEqual(self.bundle["entries"]["local:adl.triage"]["trace"]["executed_roles"], ["orchestrator"])
        self.assertEqual(self.bundle["entries"]["lite:lite-triage"]["trace"]["executed_roles"], ["product_owner"])
        self.assertEqual(
            self.bundle["entries"]["full:desktop-triage"]["trace"]["executed_roles"],
            ["developer", "devops", "pentester", "product_owner", "tester"],
        )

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

            # Strictly 120 <section id="job-<job_id>"> elements (never split per tier)
            section_ids = re.findall(r'<section id="(job-[a-z0-9-]+)"', html_text)
            expected_ids = [f"job-{j['job_id']}" for j in self.catalog["jobs"]]
            self.assertEqual(len(section_ids), 120)
            self.assertEqual(section_ids, expected_ids)

            # Strictly 120 decisions, 1-to-1 with sections, passing Lawh schema rules
            self.assertEqual(len(decisions), 120)
            self.assertLess(len((out_dir / "decisions.json").read_bytes()), 500_000)
            for dec, job in zip(decisions, self.catalog["jobs"]):
                jid = job["job_id"]
                self.assertEqual(dec["key"], f"job-{jid}")
                self.assertEqual(dec["section"], f"job-{jid}")
                self.assertRegex(dec["key"], LAWH_NAME_RE)
                self.assertEqual(dec["question"], f"{jid}: approve this flow across its tiers?")
                opt_ids = [o["id"] for o in dec["options"]]
                self.assertEqual(opt_ids, ["approve", "approve-move-tier", "request-changes"])
                for oid in opt_ids:
                    self.assertRegex(oid, LAWH_NAME_RE)

            # Multi-tier side-by-side layout present (cols-3 for 3-tier jobs, cols-2 for 2-tier, cols-1 for Full-only)
            self.assertIn('class="tier-grid cols-3"', html_text)
            self.assertIn('class="tier-grid cols-2"', html_text)
            self.assertIn('class="tier-grid cols-1"', html_text)

            # Dark/light Lawh theme support & self-contained (zero external CDN script/stylesheet links)
            self.assertIn("data-lawh-mode", html_text)
            self.assertIn("lawh:theme", html_text)
            self.assertNotRegex(html_text, r'<script[^>]+src="https?://')
            self.assertNotRegex(html_text, r'<link[^>]+href="https?://')
            self.assertNotIn("@import url(", html_text)

            # Zero personal machine paths or secrets
            self.assertIsNone(SECRET_OR_PATH_RE.search(html_text))
            self.assertIsNone(SECRET_OR_PATH_RE.search((out_dir / "decisions.json").read_text(encoding="utf-8")))

    def test_04_split_by_area_emits_6_pages_summing_to_120_decisions_under_lawh_cap(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "split"
            summary = FRP.generate_review_package(
                out_dir, self.catalog, self.bundle, self.matrix, split_by_area=True
            )
            self.assertEqual(len(summary["areas"]), 6)
            seen_keys: list[str] = []
            for a in summary["areas"]:
                self.assertLessEqual(a["decisions_count"], 50, f"Area {a['area']} exceeds Lawh 50-decision cap")
                decs = json.loads((Path(a["dir"]) / "decisions.json").read_text(encoding="utf-8"))
                self.assertEqual(len(decs), a["decisions_count"])
                seen_keys.extend(d["key"] for d in decs)
                area_html = (Path(a["dir"]) / "index.html").read_text(encoding="utf-8")
                area_sections = re.findall(r'<section id="(job-[a-z0-9-]+)"', area_html)
                self.assertEqual(area_sections, [d["key"] for d in decs])

            self.assertEqual(len(seen_keys), 120)
            self.assertEqual(len(set(seen_keys)), 120)
            self.assertEqual(set(seen_keys), {f"job-{j['job_id']}" for j in self.catalog["jobs"]})

    def test_05_single_job_approval_flips_done_immediately_while_epic_exit_stays_false(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            status_file = tmp_path / "review-status.yaml"
            dec_file = tmp_path / "decisions-one.json"

            # Initialize clean status file
            subprocess.run(
                [sys.executable, str(SCRIPT_PATH), "--init-status", "--status-file", str(status_file)],
                check=True,
                capture_output=True,
                text=True,
            )
            # Approve ONLY 1 job (`triage`, which has 3 tiers: local/lite/full);
            # leave another job `open` (untrusted / must stay pending) and another `request-changes`
            dec_file.write_text(
                json.dumps(
                    {
                        "items": [
                            {
                                "key": "job-triage",
                                "status": "answered",
                                "answer": {"optionId": "approve", "at": 1797900000000},
                            },
                            {
                                "key": "job-requirements",
                                "status": "open",
                                "answer": {"optionId": "approve"},
                            },
                            {
                                "key": "job-coding",
                                "status": "answered",
                                "answer": {"optionId": "request-changes", "note": "Tighten red-lock wording"},
                            },
                        ]
                    }
                ),
                encoding="utf-8",
            )
            subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_PATH),
                    "--sync-status",
                    str(dec_file),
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
            # Open decision must NOT flip to done (Lawh trust rule)
            self.assertEqual(state["jobs"]["requirements"]["status"], "pending")
            # Request changes flips to changes_requested (not done)
            self.assertEqual(state["jobs"]["coding"]["status"], "changes_requested")
            self.assertEqual(state["approved_count"], 1)
            self.assertEqual(state["changes_requested_count"], 1)
            self.assertEqual(state["pending_count"], 118)
            self.assertFalse(state["epic_exit_ready"])

    def test_06_epic_exit_gate_requires_all_120_approved_with_valid_roles_and_terminal_ends(self) -> None:
        all_120_approved = [
            {
                "key": f"job-{j['job_id']}",
                "status": "answered",
                "answer": {"optionId": "approve", "at": "2026-12-21T18:00:00Z"},
            }
            for j in self.catalog["jobs"]
        ]

        # 119 approved + 1 pending -> epic_exit_ready MUST be False
        state_119 = FRP.sync_review_status(self.catalog, self.bundle, [all_120_approved[:-1]])
        self.assertEqual(state_119["approved_count"], 119)
        self.assertEqual(state_119["pending_count"], 1)
        self.assertFalse(state_119["epic_exit_ready"])

        # 119 approved + 1 changes_requested -> epic_exit_ready MUST be False
        with_changes = copy.deepcopy(all_120_approved)
        with_changes[-1]["answer"]["optionId"] = "request-changes"
        state_chg = FRP.sync_review_status(self.catalog, self.bundle, [with_changes])
        self.assertEqual(state_chg["approved_count"], 119)
        self.assertEqual(state_chg["changes_requested_count"], 1)
        self.assertFalse(state_chg["epic_exit_ready"])

        # 120 approved with invalid executed_role (legacy `triager`) -> epic_exit_ready MUST be False
        bad_role_bundle = copy.deepcopy(self.bundle)
        bad_role_bundle["entries"]["local:adl.triage"]["trace"]["receipts"][0]["executed_role"] = "triager"
        state_bad_role = FRP.sync_review_status(self.catalog, bad_role_bundle, [all_120_approved])
        self.assertFalse(state_bad_role["jobs"]["triage"]["executed_roles_valid"])
        self.assertEqual(state_bad_role["jobs"]["triage"]["status"], "blocked_invalid_evidence")
        self.assertFalse(state_bad_role["epic_exit_ready"])

        # 120 approved with non-terminal end (`paused`) -> epic_exit_ready MUST be False
        bad_end_bundle = copy.deepcopy(self.bundle)
        bad_end_bundle["entries"]["full:status-answer"]["trace"]["terminal_end"] = "paused"
        state_bad_end = FRP.sync_review_status(self.catalog, bad_end_bundle, [all_120_approved])
        self.assertFalse(state_bad_end["jobs"]["status-answer"]["terminal_ends_valid"])
        self.assertEqual(state_bad_end["jobs"]["status-answer"]["status"], "blocked_invalid_evidence")
        self.assertFalse(state_bad_end["epic_exit_ready"])

        # All 120 approved with valid executed_role + terminal ends -> epic_exit_ready == True!
        state_all = FRP.sync_review_status(self.catalog, self.bundle, [all_120_approved])
        self.assertEqual(state_all["approved_count"], 120)
        self.assertEqual(state_all["pending_count"], 0)
        self.assertEqual(state_all["changes_requested_count"], 0)
        self.assertTrue(state_all["epic_exit_ready"])

    def test_07_checked_in_review_status_yaml_matches_catalog_and_is_clean(self) -> None:
        self.assertTrue(REVIEW_STATUS_PATH.exists(), "docs/stories/epic-D15/review-status.yaml must exist")
        state = FRP.load_review_status_yaml(REVIEW_STATUS_PATH)
        self.assertEqual(state["total_jobs"], 120)
        self.assertEqual(len(state["jobs"]), 120)
        self.assertEqual(set(state["jobs"].keys()), {j["job_id"] for j in self.catalog["jobs"]})
        self.assertFalse(state["epic_exit_ready"])
        for jid, row in state["jobs"].items():
            self.assertTrue(row["executed_roles_valid"], f"{jid} executed_roles_valid must be true")
            self.assertTrue(row["terminal_ends_valid"], f"{jid} terminal_ends_valid must be true")


if __name__ == "__main__":
    unittest.main(verbosity=2)
