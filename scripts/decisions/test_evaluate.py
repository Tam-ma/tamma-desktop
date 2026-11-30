"""Scripted evidence exercises the calculation paths without real measurements."""

import copy
import json
import unittest

from evaluate import DEFAULT, EVENT, evaluate


def sample():
    manifest = dict(
        revision="unit",
        schema="test",
        model="scripted",
        source="fixture",
        runs={
            "a": dict(project="one", split="tune"),
            "b": dict(project="two", split="heldout"),
        },
    )
    cases, pages = [], []
    for i, (run, actual, prob) in enumerate(
        [("a", "run", 0.5), ("a", "ask", 0.9), ("b", "run", 0.95), ("b", None, None)]
    ):
        op, eid = f"op-{i}", f"event-{i}"
        case = dict(
            run=run,
            phase="approval",
            point="P4",
            operation_id=op,
            generation=0,
            schema="test",
            options=["run", "ask"],
            baseline=actual,
            outcome=actual,
        )
        payload = dict(
            mode="observe",
            point_id="P4",
            chosen_action="baseline",
            model="scripted",
            answers={},
            option_order={},
            latency_ms=100 * (i + 1),
            input_tokens=100,
            fallback_reason=None,
        )
        if prob:
            case["candidate"] = dict(event_id=eid, action="ask", probability=prob)
            payload.update(
                answers={
                    "disposition": {
                        "type": "choice",
                        "choice": "ask",
                        "confidence": prob,
                        "probabilities": {"run": 1 - prob, "ask": prob},
                    }
                },
                option_order={"disposition": ["run", "ask"]},
            )
        else:
            payload.update(fallback_reason="deadline", input_tokens=0, model=None)
        if i == 2:
            case["permutations"] = [
                dict(
                    seed=11,
                    question="disposition",
                    order=["ask", "run"],
                    choice="ask",
                    action="ask",
                ),
                dict(
                    seed=12,
                    question="disposition",
                    order=["run", "ask"],
                    choice="run",
                    action="run",
                ),
            ]
        cases.append(case)
        event = dict(type=EVENT, event_id=eid, correlation_id=op, payload=payload)
        pages.append(dict(events=[event], has_more=i < 3, next_after_seq=str(i + 1)))
    return manifest, cases, pages


class EvaluationTests(unittest.TestCase):
    def test_replay_calibration_and_bias(self):
        m, c, p = sample()
        p[-1]["events"].append(p[0]["events"][0])
        c.append(dict(c[-1], operation_id="dropped"))
        report = evaluate(m, c, p)
        self.assertEqual(report, evaluate(m, c, p))
        point = report["points"]["P4"]
        self.assertEqual(
            (point["eligible"], point["observed"], point["abstentions"]), (5, 4, 1)
        )
        self.assertEqual(point["confusion"], {"run": {"ask": 2}, "ask": {"ask": 1}})
        self.assertEqual(point["agreement"], 1 / 3)
        self.assertEqual(point["latency_ms"], {"p50": 200, "p95": 400})
        self.assertAlmostEqual(point["cost_usd"], 0.042 * 300 / 1e6)
        self.assertEqual(
            point["fitted_cutoffs"]["ask"],
            dict(cutoff=0.9, tune_n=1, heldout_n=1, heldout_correct=0),
        )
        self.assertEqual(point["action_flips"], 1)
        self.assertEqual(point["first_position_rate"], 1)
        self.assertEqual(report["gates"]["vendor_p95_under_1s"], "pending")

    def test_fail_closed_or_unmatched(self):
        m, c, p = sample()
        self.assertEqual(evaluate(m, c[:-1], p)["unmatched_events"], 1)
        for change in (
            "leak",
            "duplicate",
            "conflict",
            "partial",
            "stalled",
            "wrong point",
            "stale",
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                manifest, cases, pages = copy.deepcopy((m, c, p))
                if change == "leak":
                    manifest["runs"]["b"]["project"] = "one"
                elif change == "duplicate":
                    cases.append(cases[0])
                elif change == "partial":
                    pages.pop()
                elif change == "conflict":
                    pages[-1]["events"].append(
                        dict(pages[0]["events"][0], correlation_id="other")
                    )
                elif change == "stalled":
                    pages[0]["next_after_seq"] = "0"
                elif change == "wrong point":
                    cases[0]["point"] = "P2"
                else:
                    cases[0]["candidate"]["event_id"] = "stale"
                evaluate(manifest, cases, pages)

    def test_checked_in_report(self):
        def read(name):
            return json.loads((DEFAULT / (name + ".json")).read_text())

        self.assertEqual(
            evaluate(read("manifest"), read("cases"), read("pages")), read("report")
        )
