---
variables: suspectTestJson, ciHistoryJson, repository
enableTools: false
maxTokens: 2048
version: 2
---
Draft a triage decision for the suspect test below, which repeated failures in the CI history brought up. Decide whether it shows a real regression, is a flaky test, or fails because of its environment. Reviewers check the draft before it is accepted.

[suspect_test]
{{suspectTestJson}}
[/suspect_test]

[ci_history]
{{ciHistoryJson}}
[/ci_history]

[repository]
{{repository}}
[/repository]

Judge from the failure pattern: a test that fails on every run since one change points to a regression; one that passes and fails on the same commit is flaky; failures that follow a runner, a time of day or an external service point to the environment. Put your verdict in `labels` as one of `regression`, `flaky` or `environmental`. A regression is as urgent as what the test guards. A flaky test costs trust in the whole suite, so do not rank it lowest by default. When the history is too short to tell, say so in `reasoning` and choose `needs-human`.

Reply with one JSON object of this shape:
```json
{
  "kind": "ui-bug | backend-bug | security-bug | feature | docs | design | test | investigation | chore | question",
  "priority": "p0 | p1 | p2 | p3",
  "complexity": "trivial | simple | medium | complex | epic",
  "automation": "auto | assist | needs-human",
  "reasoning": "why this classification: the failure pattern, the evidence for or against determinism, and what the test guards",
  "labels": ["flaky"],
  "comment": "optional next step: quarantine the test, fix it, or add a regression test"
}
```
Field rules, which the reply is validated against:
- `kind`, `priority`, `complexity` and `automation` are each one value from the sets shown. `p0` is the most urgent. Use `test` for a flaky test, `chore` for an environmental failure, and the bug kind that fits for a regression.
- `reasoning` is not empty.
- `labels` holds exactly one of `regression`, `flaky`, `environmental`.
- `automation`: `auto` when the follow-up is safe to do end to end without a person; `assist` when a person should steer; `needs-human` when a person has to decide.
