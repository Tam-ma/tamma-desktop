"""Evaluate local Observe replay pages. Uses only the Python standard library."""

import argparse
import json
import math
from collections import Counter, defaultdict
from pathlib import Path

DEFAULT = Path(__file__).resolve().parents[2] / "docs/stories/epic-D12/eval/v1"
POINTS = tuple(f"P{i}" for i in range(1, 8))
EVENT = "DECISION.EVALUATE.COMPLETED"
RATE = 0.042 / 1_000_000


def replay(pages):
    """Consume ordered events.replay results from one fixed-through-seq export."""
    cursor = 0
    seen = {}
    for index, page in enumerate(pages):
        if index and not pages[index - 1]["has_more"]:
            raise ValueError("unexpected page after replay completed")
        for event in page["events"]:
            if event["type"] != EVENT:
                continue
            old = seen.setdefault(event["event_id"], event)
            if old != event:
                raise ValueError("conflicting copies of event")
        next_cursor = int(page["next_after_seq"])
        if page["has_more"] and next_cursor <= cursor:
            raise ValueError("replay cursor stalled")
        cursor = next_cursor
    if pages and pages[-1]["has_more"]:
        raise ValueError("incomplete replay")
    return [event for event in seen.values() if event["payload"]["mode"] == "observe"]


def percent(values, denominator):
    return len(values) / denominator if denominator else None


def quantile(values, fraction):
    if values:
        return sorted(values)[math.ceil(len(values) * fraction) - 1]
    return None


def candidate(case, event):
    # Mixed Score/Noul batches require the point owner's mapping. A local annotation
    # is bound to its exact event, so a rerun cannot inherit an old prediction.
    mapped = case.get("candidate")
    if mapped is None:
        return None
    if mapped["event_id"] != event["event_id"]:
        raise ValueError("candidate belongs to another event")
    if not event["payload"]["answers"] or mapped["action"] not in case["options"]:
        raise ValueError("candidate lacks answers or is outside action vocabulary")
    if not 0 <= mapped["probability"] <= 1:
        raise ValueError("invalid mapped probability")
    return mapped


def calibrate(rows):
    # Fit against adjudicated actions and report validation without refitting.
    tuning = [r for r in rows if r["split"] == "tune" and r["outcome"] is not None]
    actions = {}
    for action in sorted({r["action"] for r in tuning}):
        examples = [r for r in tuning if r["action"] == action]
        for cutoff in sorted({r["probability"] for r in examples}):
            selected = [r for r in examples if r["probability"] >= cutoff]
            if sum(r["outcome"] == action for r in selected) / len(selected) < 0.9:
                continue
            held = [
                r
                for r in rows
                if r["split"] == "heldout"
                and r["action"] == action
                and r["probability"] >= cutoff
                and r["outcome"] is not None
            ]
            actions[action] = dict(
                cutoff=cutoff,
                tune_n=len(selected),
                heldout_n=len(held),
                heldout_correct=sum(r["outcome"] == action for r in held),
            )
            break
    return actions


def evaluate(manifest, cases, pages):
    runs = manifest["runs"]
    splits = {}
    for run in runs.values():
        split = run["split"]
        if (
            split not in ("tune", "heldout")
            or splits.setdefault(run["project"], split) != split
        ):
            raise ValueError("invalid split or project leaks across partitions")

    events = {}
    for event in replay(pages):
        operation = event["correlation_id"]
        if operation in events:
            raise ValueError("multiple Observe batches for one operation")
        events[operation] = event

    by_point = defaultdict(list)
    seen = set()
    for case in cases:
        operation = case["operation_id"]
        if operation in seen or case["point"] not in POINTS or not case["phase"]:
            raise ValueError("duplicate operation or invalid case identity")
        seen.add(operation)
        if case["generation"] < 0 or case["schema"] != manifest["schema"]:
            raise ValueError("invalid generation or schema revision")
        if any(
            a is not None and a not in case["options"]
            for a in (case["baseline"], case["outcome"])
        ):
            raise ValueError("unknown baseline or outcome action")
        run = runs[case["run"]]
        event = events.pop(operation, None)
        if event and event["payload"]["point_id"] != case["point"]:
            raise ValueError("operation joined to the wrong point")
        by_point[case["point"]].append((case, run, event))

    report = dict(
        dataset=manifest["revision"],
        schema=manifest["schema"],
        model=manifest["model"],
        source=manifest["source"],
        unmatched_events=len(events),
        points={},
        runs={},
    )
    tokens = Counter()
    measured = manifest["source"] == "observe-export"
    vendor_ms, fallback_ms = [], []
    for point in POINTS:
        samples = by_point[point]
        latency, rows, matching = [], [], []
        confusion = defaultdict(Counter)
        reasons = Counter()
        point_vendor_ms = []
        observed = total_tokens = bias_n = first = flips = 0
        for case, run, event in samples:
            if not event:
                continue
            observed += 1
            p = event["payload"]
            if p["chosen_action"] != "baseline":
                raise ValueError("Observe changed the chosen action")
            latency.append(p["latency_ms"])
            tokens[case["run"]] += p["input_tokens"]
            total_tokens += p["input_tokens"]
            if measured and p["model"] == manifest["model"]:
                point_vendor_ms.append(p["latency_ms"])
                vendor_ms.append(p["latency_ms"])
            if measured and p["fallback_reason"] in {
                "deadline",
                "overloaded",
                "rate_limited",
                "invalid_response",
                "http_error",
                "unauthorized",
                "invalid_request",
                "transport_error",
                "offline",
            }:
                fallback_ms.append(p["latency_ms"])
            if p["fallback_reason"]:
                reasons[p["fallback_reason"]] += 1
            prediction = candidate(case, event)
            if prediction is None:
                continue
            action = prediction["action"]
            if case["baseline"] is not None:
                confusion[case["baseline"]][action] += 1
                matching.append(case["baseline"] == action)
            if p["model"] != manifest["model"]:
                continue
            rows.append(
                dict(
                    **prediction,
                    split=run["split"],
                    outcome=case["outcome"],
                    baseline=case["baseline"],
                )
            )
            if run["split"] == "heldout":
                seeds = set()
                for trial in case.get("permutations", []):
                    q = trial["question"]
                    order = trial["order"]
                    if (
                        trial["seed"] in seeds
                        or not order
                        or sorted(order) != sorted(p["option_order"][q])
                        or trial["choice"] not in order
                        or trial["action"] not in case["options"]
                    ):
                        raise ValueError("invalid recorded permutation")
                    seeds.add(trial["seed"])
                    bias_n += 1
                    first += trial["choice"] == order[0]
                    flips += trial["action"] != action
        held = [
            r for r in rows if r["split"] == "heldout" and r["baseline"] is not None
        ]
        report["points"][point] = dict(
            eligible=len(samples),
            observed=observed,
            missing_evaluations=len(samples) - observed,
            coverage=percent(latency, len(samples)),
            missing_baselines=sum(c["baseline"] is None for c, _, _ in samples),
            missing_outcomes=sum(c["outcome"] is None for c, _, _ in samples),
            abstentions=sum(
                event is not None and not event["payload"]["answers"]
                for case, _, event in samples
            ),
            unmapped_predictions=sum(
                event is not None
                and bool(event["payload"]["answers"])
                and not case.get("candidate")
                for case, _, event in samples
            ),
            paired=len(matching),
            agreement=sum(matching) / len(matching) if matching else None,
            heldout_paired=len(held),
            heldout_agreement=(
                sum(r["action"] == r["baseline"] for r in held) / len(held)
                if held
                else None
            ),
            confusion=dict(confusion),
            fallbacks=dict(reasons),
            latency_ms=dict(p50=quantile(latency, 0.50), p95=quantile(latency, 0.95)),
            vendor_latency_ms=dict(
                p50=quantile(point_vendor_ms, 0.5), p95=quantile(point_vendor_ms, 0.95)
            ),
            input_tokens=total_tokens,
            cost_usd=total_tokens * RATE,
            fitted_cutoffs=calibrate(rows),
            permutations=bias_n,
            action_flips=flips,
            first_position_rate=first / bias_n if bias_n else None,
        )
    for key, run in runs.items():
        paired = run.get("paired_demo")
        report["runs"][key] = dict(
            cost_usd=tokens[key] * RATE,
            turns_saved=paired["off_turns"] - paired["act_turns"] if paired else None,
            paired_demo=paired,
        )
    pairs = [r["paired_demo"] for r in report["runs"].values() if r["paired_demo"]]
    complete = (
        measured
        and not events
        and all(run.get("complete_run") is True for run in runs.values())
        and all(r["observed"] == r["eligible"] for r in report["points"].values())
    )

    def gate(condition, available):
        return ("pass" if condition else "fail") if available else "pending"

    report["gates"] = {
        "vendor_p95_under_1s": gate(
            bool(vendor_ms) and quantile(vendor_ms, 0.95) < 1000, vendor_ms
        ),
        "fallback_within_1500ms": gate(
            all(ms <= 1500 for ms in fallback_ms), fallback_ms
        ),
        "cost_under_cent_per_run": gate(
            all(r["cost_usd"] < 0.01 for r in report["runs"].values()),
            complete and vendor_ms,
        ),
        "three_turns_saved": gate(
            all(p["off_turns"] - p["act_turns"] >= 3 for p in pairs), measured and pairs
        ),
        "outcome_quality": gate(
            all(
                p["act_failed"] <= p["off_failed"]
                and p["act_review_rounds"] <= p["off_review_rounds"]
                for p in pairs
            ),
            measured and pairs,
        ),
    }
    for point in ("P1", "P2"):
        agreement = report["points"][point]["heldout_agreement"]
        report["gates"][point + "_heldout_agreement"] = gate(
            agreement is not None and agreement >= 0.9,
            measured and agreement is not None,
        )
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dataset", nargs="?", type=Path, default=DEFAULT)
    args = parser.parse_args()

    def read(name):
        return json.loads((args.dataset / name).read_text(encoding="utf-8"))

    if args.dataset.is_file():
        bundle = json.loads(args.dataset.read_text(encoding="utf-8"))
        bundle = bundle.get("dataset", bundle)
        report = evaluate(bundle["manifest"], bundle["cases"], bundle["pages"])
    else:
        report = evaluate(read("manifest.json"), read("cases.json"), read("pages.json"))
    print(json.dumps(report, indent=2, sort_keys=True, allow_nan=False))


if __name__ == "__main__":
    main()
