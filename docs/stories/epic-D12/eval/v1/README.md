# Observe evaluation corpus v1

The [epic's published v0.1.5 real-tools summary](../../README.md) reports that research and clarity used a large model. The two P3 cases retain only the stage and observed size. The historical grouping keeps both observations together. No operation IDs, Jev responses, per-run token counts, or adjudicated labels were published. The case IDs are local placeholders and the unknown labels are null. The summary's range of 11–13 provider turns cannot establish paired turn savings. There are zero paired predictions in this revision. Every rollout gate is pending.

## Export a consenting run

1. Once the point-owner hooks are installed, run the same issue-to-PR demo with the points Off and then in Observe. Use the daemon launch flag `--experimental=jev`, the vault key, and explicit consent for the Observe run. Set `decisions.consent` and per-point modes through the existing layered configuration. Keep provider configuration, autonomy and task fixed. Include approval, failure, clarification, review and notification paths. Enumerate eligible operations even if their observation was dropped.
2. Prepare a **private** local JSON array with one entry per eligible batch. Use its caller-supplied operation UUID (the evaluation envelope's correlation_id), generation, and a numeric phase index. Assign numeric project/run aliases. Mark every run from the same project with the same heldout flag before examining predictions. Record the action actually taken as baseline and the independently adjudicated best action as outcome. Use null for unknowns. Preserve eligible rows without an event. A mapped candidate uses the point owner's mapping on the exact recorded answers. Record its action, weakest supporting probability and event_id. Omit the candidate for an abstention. Never use chosen_action as the prediction in Observe.

   Example private index (illustrative identifiers):

   ```json
   [{
     "operation_id": "00000000-0000-4000-8000-000000000001",
     "run": 1, "project": 1, "generation": 0, "phase": 1, "heldout": true,
     "point": "P4", "baseline": "run", "outcome": "ask",
     "candidate": {"event_id": "00000000-0000-4000-8000-000000000002", "action": "ask", "probability": 0.95}
   }]
   ```

3. Export and evaluate locally:

   ```sh
   tamma --json export-decisions --index private-index.json --consent > local-corpus.json
   python3 scripts/decisions/evaluate.py local-corpus.json > local-report.json
   ```

   The command snapshots the daemon head and pages through decision events up to that sequence. It selects only the listed Observe operations. It replaces operation, event, question and option identifiers with local aliases. The export uses categorical labels, numbers and approved model/fallback codes. State is empty. It excludes timestamps, hashes, raw state, paths, project names, prompts and credentials. Keep the private index on the machine. Review the exported bundle and obtain permission before sharing it. Give each cleared dataset a distinct manifest revision before freezing its report.

## Labels and measurements

| Point | Case action labels |
|---|---|
| P1 | answer, propose_work, settings |
| P2 | plan, clarify, escalate |
| P3 | small, large |
| P4 | run, ask, refuse |
| P5 | review_again, accept_nits |
| P6 | retry_once, ask, stop |
| P7 | notify, quiet |

A case also carries the question-schema revision, minimal state and permitted actions. Assign distinct schema revisions when mappings change. Each unique operation resolves to exactly one run, generation, point and phase. Duplicate batches for an operation are an error. Separate dependent batches use distinct operation IDs. The confusion matrix uses baseline rows and predicted columns. Coverage divides observations by eligible cases. Agreement divides equal predictions by paired labels. Abstentions and missing labels have separate counts. A fallback with billed tokens still counts towards cost. Percentiles use nearest rank, including retries. Vendor latency uses only consented exports with the pinned returned model. Scripted data lives in the unit tests.

For each action, sweep the observed tuning probabilities, taking the lowest cutoff with at least 90% agreement with adjudication on that action. Report its held-out support and accuracy. The fitted cutoff is a calibration candidate. Missing support, a failed quality gate or insufficient sample size leaves the action observation-only. Never copy fixture cutoffs to configuration.

For a held-out Choice, repeat the same consented evaluation with the same state and mapping and several seeded permutations. Preserve the ordered option aliases, selected option and mapped action. Attach each independent capture to the case as a `permutations` row with `seed`, `question`, `order`, `choice` and `action`. Reuse the export's q/o aliases consistently. The report counts action flips against the original predicted action and how often the first option was selected. Reordering an existing response provides no measurement.

For a paired Off/Act issue-to-PR demo attach `paired_demo` to its manifest run with integer `off_turns`, `act_turns`, `off_review_rounds`, `act_review_rounds` and boolean `off_failed`, `act_failed`. Set the manifest run’s `complete_run` to true only after accounting for every eligible batch. The full-run cost gate remains pending for partial exports. Use actual completed generative turns. Observe follows baseline and supplies no evidence for saved turns. Evaluate the held-out P1/P2 agreement, failed runs, review rounds, vendor latency, fallback deadline, full-run cost and turn savings before changing settings. Preserve original splits on re-evaluation.

## Reproduce

```sh
python3 -m unittest discover -s scripts/decisions
python3 scripts/decisions/evaluate.py > report-check.json
diff docs/stories/epic-D12/eval/v1/report.json report-check.json
cargo test -p tamma-cli --test decision_export
cargo test -p tammad --test d12_2
cargo test --manifest-path apps/desktop/src-tauri/Cargo.toml --test golden_path
```

The real-daemon tests cover the export command and paged event correlation for all seven point IDs. Final producer parity requires the integrated point hooks. Run the D12-3 through D12-7 daemon scenarios with the scripted engine, compare Off and Observe domain outputs and provider-turn counts, and assert one correlated batch per eligible phase and zero transport calls with consent withheld. Repeat the paired demo with consented vendor measurements before publishing rollout evidence.

## Jev eval harness

The offline Jev eval harness (#208) in [`crates/tamma-jev-eval`](../../../../../crates/tamma-jev-eval/README.md) reuses this corpus. Its converted copy is `crates/tamma-jev-eval/cases/eval-v1.json`. It runs every case in the `abstract` and `full` context modes with seeded option shuffles, and freezes per-point thresholds for benchmark mode.
