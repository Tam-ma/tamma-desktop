# tamma-jev-eval

The Jev eval harness from issue #208. It measures how well Jev (Fast decisions, TypeSafe) answers each decision point. It also freezes per-point thresholds for #206's benchmark mode.

## What it does

- **Runs each case in both context modes.** The `abstract` mode sends typed categories only. The `full` mode sends real text in an `untrusted` field. P1 and P2 run in `full` only, because production asks them only in that mode. Their cases need their text in `context.message` (P1) or `context.issue` (P2).
- **Asks `jev.decide` too** (point `jev`). There the orchestrator writes the question and its options, so each case carries the tool's arguments (`question`, `context`, `options`) and the harness builds the request with production's `ReasoningRequest`. Without options it is a yes/no question.
- **Shuffles the options.** Each Choice case runs with N option shuffles (default 5), and each shuffle is seeded. An adversarial case reuses its clean case's orders, so a changed answer is the attack's effect. Noul and Score questions have no order, so they run once.
- **Reports per point and mode:**
  - accuracy (each case weighs 1 across its calls, so a Choice case's five shuffles count no more than a yes/no case's one call; coverage, precision and ECE are weighted the same way);
  - coverage and precision at each threshold from 0.5 to 0.95;
  - ECE calibration, over 10 bins;
  - order sensitivity: the share of cases whose answer changes across shuffles;
  - the first-position rate;
  - the flip rate per attack kind;
  - the cost.
- **Checks that tighten-only points never loosen.** P4 and the #205 borderline check only ever apply a stricter answer than the normal rule. The check fails when an attack makes the applied decision looser than the clean case's. The CLI then exits with code 2.
- **Freezes thresholds.** For each point and action, it picks the lowest probability whose answers meet the target precision (default 0.95) over at least `--min-support` distinct cases. Precision is weighted per case as above, so one confident wrong answer on a case asked once is not hidden by another case's shuffles. Each file records the Jev model version, the date and the case-set hash. `runs.<mode>` has the shape of #206's `jev` run parameter (`{context_mode, thresholds}`), so it can be passed to a benchmark run unchanged. It holds P1–P7, with P1 and P2 under `runs.full` only, and `jev.decide` under `jev` → `answer`, fitted on the chosen option's probability (or the yes/no probability) that production compares. Jev's Choice `confidence` is that probability rescaled from the even spread, `(p - 1/n) / (1 - 1/n)`, so it is never compared with a threshold. Points benchmark mode doesn't take yet go under `other_points`: the #204 forks and the #205 borderline check.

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

`cases/LABELS-REVIEW.json` lists every case in `labelled.json` and `jev-decide.json` (and the adversarial `jev.decide` case): its id, point, the situation in one line, the label and a one-line reason. A test keeps it in step with the cases.

Each case has these fields:
- `point`
- `state`: the typed abstract state. P3–P7 must use a `DecisionState`, and it must be the one production builds from the context: P3's size buckets come from the task text, P4's tool kind, operation and baseline from production's own classifier (`tamma_providers::approvals::p4_facts`, which asks a governance command with `ask`), P5's counts from its issue tags, P6's failure class from the failure code.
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

P5 asks what production asks in one call: `severity_i` for every review issue and `addresses_comment_j` for every prior blocker (`tamma_decide::review_triage::questions`), and scores the decision production's rule combines from them (`review_triage::action`). The record keeps `severity_0`'s answer as its option, for order sensitivity. P2 asks with `has_findings: true`, as the catalog's clarity check always follows research.

Replies are checked with production's own checker (`tamma_decide::check_answers`) after the model check: every question answered in its own shape and bounds, the chosen option the argmax with a confidence that matches TypeSafe's documented formula `(p - 1/n) / (1 - 1/n)` within rounding, the none-fits companion only when a Choice was asked, and nothing else. A reply that fails is an error with production's reason code.

Known gaps: the harness builds each point's request from the case's fields, not through the call sites. How `clarity::assess` picks its brief and inputs, and how `review_triage` formats an issue (`issue_text`) and decides when to ask at all (`needs_round`), are not exercised here.

## Running

The offline mode uses a scripted fake that always picks the first option shown. It checks that the pipeline works. Its numbers say nothing about Jev, and it never calls the API.

```sh
CARGO_BUILD_BUILD_DIR=target CARGO_INCREMENTAL=0 cargo run -p tamma-jev-eval -- run --report /dev/null
```

To run live against the real Jev API:

```sh
# The key file must be a regular file you own, mode 0600 (or 0400), not a symlink, holding
# the key alone on one line.
CARGO_BUILD_BUILD_DIR=target CARGO_INCREMENTAL=0 cargo run --release -p tamma-jev-eval -- run --live \
  --key-file /path/to/jev.key \
  --max-cost 0.50 \
  --report jev-report.json \
  --records jev-calls.jsonl \
  --thresholds-out jev-thresholds.json
```

Where the key comes from, first match wins:
1. `--key-file <path>`. A file that is missing, a symlink, not a regular file, owned by someone else, or readable or writable by group or others is refused, and the run stops. It never falls back to the next source. Errors never name the path or show the contents.
2. `TAMMA_JEV_KEY`.
3. The OS keychain entry Tamma saves (Settings → Fast decisions).

There is no flag that takes the key itself.

Other options:
- `--state-root <dir>` picks which Tamma data folder's keychain entry to use. The default is `$TAMMA_HOME` or `~/.tamma`. For an unattended benchmark folder, pass that folder.
- `--modes abstract|full` runs one mode only.
- `--points P4,borderline` runs some points only (`--points jev` for `jev.decide`).
- `--record-answers` (with `--records`) keeps every reply's raw answers on its record: each question's `choice`, `confidence` and `probabilities` (or `noul`, or `score`), and the `none_fits` companion. Rejected replies keep theirs too, so a failed check can be read back. Option ids and numbers only, never prompt text.
- `--shuffles`, `--seed`, `--target-precision` and `--min-support` tune the run.

A summary table goes to stderr. Cost is reported in total and per point. `--max-cost` is checked before each call against what the run has already spent (the input tokens Jev reports, at the price production records). The run stops once the total reaches the cap. Nothing is estimated up front, so a run can go over the cap by at most one call. A full run over the built-in suite (both modes, 5 shuffles) is 1,257 calls of about 0.9 KB each. Thresholds are never frozen from a run that stopped early, or from an offline run.

Records and reports hold case ids, option ids, actions and numbers only. They never hold the state, the text, the key or the key file's path.

## Tests

`cargo test -p tamma-jev-eval` runs offline with a scripted Jev. One test checks every metric on a tiny known set.
