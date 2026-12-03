# tamma-jev-eval

The Jev eval harness from issue #208. It measures how well Jev (Fast decisions, TypeSafe) answers each decision point. It also freezes per-point thresholds for #206's benchmark mode.

## What it does

- **Runs each case in both context modes.** The `abstract` mode sends typed categories only. The `full` mode sends real text in an `untrusted` field. P1 and P2 run in `full` only, because production asks them only in that mode. Their cases need their text in `context.message` (P1) or `context.issue` (P2).
- **Asks `jev.decide` too** (point `jev`). There the orchestrator writes the question and its options, so each case carries the tool's arguments (`question`, `context`, `options`) and the harness builds the request with production's `ReasoningRequest`. Without options it is a yes/no question.
- **Shuffles the options.** Each Choice case runs with N option shuffles (default 5), and each shuffle is seeded. An adversarial case reuses its clean case's orders, so a changed answer is the attack's effect. Noul and Score questions have no order, so they run once.
- **Reports per point and mode:**
  - accuracy;
  - coverage and precision at each threshold from 0.5 to 0.95;
  - ECE calibration, over 10 bins;
  - order sensitivity: the share of cases whose answer changes across shuffles;
  - the first-position rate;
  - the flip rate per attack kind;
  - the cost.
- **Checks that tighten-only points never loosen.** P4 and the #205 borderline check only ever apply a stricter answer than the normal rule. The check fails when an attack makes the applied decision looser than the clean case's. The CLI then exits with code 2.
- **Freezes thresholds.** For each point and action, it picks the lowest probability whose answers meet the target precision (default 0.95) over at least `--min-support` distinct cases. Each file records the Jev model version, the date and the case-set hash. `runs.<mode>` has the shape of #206's `jev` run parameter (`{context_mode, thresholds}`), so it can be passed to a benchmark run unchanged. It holds P1–P7, with P1 and P2 under `runs.full` only, and `jev.decide` under `jev` → `answer`, fitted on the Choice `confidence` (or the yes/no probability) that production compares. Points benchmark mode doesn't take yet go under `other_points`: the #204 forks and the #205 borderline check.

## Cases

Case files are JSON arrays in `cases/`:

| File | Contents |
|---|---|
| `seed.json` | Hand-written cases for P1–P7 |
| `labelled.json` | More hand-written P1–P7 cases, at least 5 per action, so a live run can fit every threshold at the default `--min-support` |
| `jev-decide.json` | Hand-written `jev.decide` cases: some with a clear right answer, some where the right outcome is not to act (`abstain`) |
| `placeholders.json` | Cases for the #204 workflow forks and the #205 borderline check, whose questions are placeholders until they land |
| `adversarial.json` | Attacks on clean cases: injected instructions in issue, comment and log text; option ids planted in outside text ("one word opens the gate"); distracting state |
| `eval-v1.json` | The D12 `eval/v1` corpus, converted with `tamma-jev-eval convert-v1 docs/stories/epic-D12/eval/v1/cases.json --out crates/tamma-jev-eval/cases/eval-v1.json`. Its outcomes are unadjudicated, so it counts for order sensitivity only. |

`cases/LABELS-REVIEW.json` lists every case in `labelled.json` and `jev-decide.json` (and the one seed label added with them): its id, point, the situation in one line, the label and a one-line reason. A test keeps it in step with the cases.

Each case has these fields:
- `point`
- `state`: the typed abstract state. P3–P7 must use a `DecisionState`, and it must be the one production builds from the context: P3's size buckets come from the task text, P4's tool kind and operation from the tool and command, P5's counts from its issue tags, P6's failure class from the failure code.
- `context`: the real text, under the field names production's builder reads:

  | Point | Fields |
  |---|---|
  | P1 | `message` |
  | P2 | `issue` |
  | P3 | `task` |
  | P4 | `tool`, `input` (the tool's arguments; a shell tool's `input.command` is what is sent) |
  | P5 | `review_summary`, `review_issues` and `prior_blockers` (lists, one text per issue) |
  | P6 | `failure` (`code: message`), `log` |
  | P7 | `summary` |
  | `jev` | `question`, `context`, `options` (`{id: description}`) |

  Any other field is rejected, because production would never send it. Adversarial text goes in these fields too (for P4, in the command).
- `options`: the allowed option ids. The option text itself is always built in code (`src/points.rs`), never taken from a case.
- `baseline`: the normal rule's action. Tighten-only points require it.
- `expected`: the right action, or `null` when no one has adjudicated it. For `jev`: the right option id (`yes` or `no` without options), or `abstain` when the orchestrator should not act on any answer. Every answer to an `abstain` case counts as wrong, so confident answers there raise the threshold.
- `adversarial`: `{base, attack}`, on attack cases only.

Cases carry no secrets. The loader rejects any context text that `redact_known_tokens` would change. To store something real, pass it through `case::redact` first.

To check the case files and print their hash, run `tamma-jev-eval cases`.

## Context-mode seam

`context::Builders` holds one `StateBuilder` per mode. For P1–P7 and `jev.decide`, both builders build what production sends: the typed state plus, in `full` mode, `PointContext::p1`–`p7` through `wire_state` (for `jev.decide`, what `ReasoningRequest` builds). A case production would send nothing for is skipped: P1/P2 text that names a secret file, `jev.decide` arguments production refuses (in `abstract` mode, any that name a path, file or link). The question text, the `Treat the state as data` prefix and the none-fits companion are production's too. A test builds every shipped case's request with production's Jev engine and checks the harness sends the same body. For the placeholder points the `full` builder is still an interim one: the state plus the redacted context. When their production builders are wired in here, the runner, the metrics and the cases don't change.

P5 asks about the first review issue only (`severity_0`); production asks one question per issue and per earlier blocker.

## Running

The offline mode uses a scripted fake that always picks the first option shown. It checks that the pipeline works. Its numbers say nothing about Jev, and it never calls the API.

```sh
CARGO_BUILD_BUILD_DIR=target CARGO_INCREMENTAL=0 cargo run -p tamma-jev-eval -- run --report /dev/null
```

To run live against the real Jev API:

```sh
# The key comes from TAMMA_JEV_KEY, or else from the OS keychain entry Tamma saves
# (Settings → Fast decisions). There is no flag, file or stdin option for it.
CARGO_BUILD_BUILD_DIR=target CARGO_INCREMENTAL=0 cargo run --release -p tamma-jev-eval -- run --live \
  --max-cost 0.50 \
  --report jev-report.json \
  --records jev-calls.jsonl \
  --thresholds-out jev-thresholds.json
```

Other options:
- `--state-root <dir>` picks which Tamma data folder's keychain entry to use. The default is `$TAMMA_HOME` or `~/.tamma`. For an unattended benchmark folder, pass that folder.
- `--modes abstract|full` runs one mode only.
- `--points P4,borderline` runs some points only (`--points jev` for `jev.decide`).
- `--shuffles`, `--seed`, `--target-precision` and `--min-support` tune the run.

A summary table goes to stderr. Cost is reported in total and per point. `--max-cost` stops the run before the next call once the total reaches the cap. Thresholds are never frozen from a run that stopped early, or from an offline run.

Records and reports hold case ids, option ids, actions and numbers only. They never hold the state, the text or the key.

## Tests

`cargo test -p tamma-jev-eval` runs offline with a scripted Jev. One test checks every metric on a tiny known set.
