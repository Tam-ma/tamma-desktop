"""Print weighted coverage tables from LLVM and Vitest's per-file counters."""

import json
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "target/coverage"


def table(title, metrics, rows):
    print(f"## {title}\n")
    print("| Scope | " + " | ".join(metric.title() for metric in metrics) + " |")
    print("| --- | " + " | ".join("---:" for _ in metrics) + " |")
    for name, counts in rows.items():
        cells = []
        for metric in metrics:
            hit, total = counts[metric, "covered"], counts[metric, "total"]
            cells.append(f"{100 * hit / total:.2f}% ({hit}/{total})" if total else "—")
        print(f"| {name} | " + " | ".join(cells) + " |")
    print()


def add(rows, labels, metrics, stats, total_key):
    for label in labels:
        for metric in metrics:
            rows[label][metric, "total"] += stats[metric][total_key]
            rows[label][metric, "covered"] += stats[metric]["covered"]


def rust():
    metrics = ("lines", "functions", "regions")
    rows = defaultdict(Counter)
    for project in ("workspace", "desktop"):
        report = json.loads((OUT / f"{project}.json").read_text())
        for item in report["data"][0]["files"]:
            path = Path(item["filename"]).relative_to(ROOT)
            if path.parts[:3] == ("apps", "desktop", "src-tauri"):
                crate = "apps/desktop/src-tauri"
            elif path.parts[0] == "crates":
                crate = path.parts[1]
            else:
                crate = path.parts[0]
            labels = ["Combined", crate]
            if project == "workspace":
                labels.append("Root Cargo workspace")
            add(rows, labels, metrics, item["summary"], "count")
    table("Rust · macOS", metrics, dict(sorted(rows.items())))


def typescript():
    metrics = ("lines", "functions", "branches")
    rows = defaultdict(Counter)
    report = json.loads((OUT / "typescript/coverage-summary.json").read_text())
    for filename, stats in report.items():
        if filename == "total":
            continue
        parts = Path(filename).relative_to(ROOT).parts
        package = "/".join(parts[:2])
        labels = ["Combined", package]
        if package == "apps/desktop":
            if parts[3] != "lib":
                folder = "src (outside lib)"
            else:
                # Files immediately in lib or components form their own group.
                depth = 6 if parts[4] == "components" else 5
                folder = "/".join(parts[2:-1][: depth - 2])
            labels.append(f"apps/desktop · {folder}")
        add(rows, labels, metrics, stats, "total")
    table("TypeScript and Svelte · V8", metrics, dict(sorted(rows.items())))


if __name__ == "__main__":
    missing = False
    for title, render in [("Rust", rust), ("TypeScript and Svelte", typescript)]:
        try:
            render()
        except FileNotFoundError as error:
            print(f"**{title} coverage incomplete.** Missing `{Path(error.filename).name}`.\n")
            missing = True
    print("Percentages use summed covered and instrumented counts. "
          "Rust uses macOS default features and both Cargo workspaces. "
          "Inline unit tests can contribute to LLVM source counters. "
          "V8 measures runtime lines in application and package sources and scripts. "
          "A dash indicates no instrumented items.")
    sys.exit(int(missing))
