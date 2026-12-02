# Repo hygiene: shared contract (Desktop ↔ Tamma/Elsa)

This is the shared contract for the `git-commit-push` and `repo-hygiene` workflows. Tamma Desktop and the Tamma side (Elsa) both build against it. The secret-file list it refers to is published at [`secret-paths.v1.json`](secret-paths.v1.json).

**Workflow IDs:** `git-commit-push` and `repo-hygiene`, both version `1`. They use the same strings in Desktop's `catalog()` and in Elsa.

**Step IDs, in order.** The shared step is `hygiene-check` in both workflows. It does the scan and the classification in one pass on the computer, so the owner's separate `scan` and `classify` steps are folded into it.

| `git-commit-push` | `repo-hygiene` |
|---|---|
| `stage` → `hygiene-check` → `approve` → `commit` → `push` → `report` | `hygiene-check` → `propose` → `approve` → `apply` → `report` |

**Step outcomes** (exact kebab-case):
- `stage`: `staged` · `nothing-to-commit` · `failed`
- `hygiene-check`: `clean` · `gaps-found` · `secret-staged` · `secret-tracked` · `failed`
- `propose`: `proposed` · `nothing-to-propose`
- `approve`: `not-needed` · `waiting-approval` · `approved` · `declined`
- `apply`: `applied` · `skipped` · `failed`
- `commit`: `committed` · `failed`
- `push`: `pushed` · `not-requested` · `blocked-secret` · `failed`. This step reruns the shared check over the paths added in the push range.
- `report`: `reported`

**Workflow outcomes:**
- `repo-hygiene`: `clean` · `fixed` · `needs-you` · `secret-tracked-rotate` · `failed`.
  - `secret-tracked-rotate` wins over `fixed`, because the secret stays in history.
  - It clears only when the person marks the secret as replaced.
- `git-commit-push`: `committed` · `pushed` · `nothing-to-commit` · `blocked-secret` · `waiting-approval` · `declined` · `failed`.
  - `waiting-approval` is the paused status, not a final one.

**Triggers:**
- `repo-hygiene`: `project-added` · `project-opened` · `schedule` · `chat-request`
- `git-commit-push`: `agent-commit` (commit, then push if asked) · `agent-push` (push only)
- Each run also carries a `source`: `agent-tool` · `workflow` · `brain`.

**What crosses to Brain.** This is the only allowed shape:
```json
{"workflow_id":"git-commit-push","run_id":"<uuid v7>","step_id":"hygiene-check","outcome":"secret-staged",
 "counts":{"secret":1,"generated":0,"local":2},"rules_added":0,"files_untracked":0}
```
- Allowed fields: categories (`secret` / `generated` / `local`), counts, step IDs, outcomes and the opaque `run_id`.
- Never sent: paths, file names, glob patterns, diffs, digests of paths, or commit messages from the scan.

**Where each step runs.** Every step runs on the computer. Brain only orders `git-commit-push` (via `GitAction`) and reads `{step_id, outcome, counts}` receipts.

**Resume IDs.** A paused run is identified by:
- `run_id`: the Desktop `workflow_id`, uuid v7. This is the only ID Brain holds.
- `generation`.
- `bookmark_id`, which is Desktop-only, derived by `tasks::bookmark_id(run_id, generation, "action", "approve", revision, 0)`.

The `revision` is `g{generation}:{fingerprint}`. The fingerprint is a local SHA-256 over the sorted (path, blob id) pairs being committed or changed, and it never leaves the computer.

How resuming works:
- If the set of files changes while the run waits, the fingerprint changes, the old approval no longer applies, and a new approval opens.
- Bookmarks and tasks are durable, and `running_workflows()` drives the run again after a restart.
- Brain resumes by waiting on its own `(run_id, step_id)` receipt. It never sends a token back.

**Requirements for the Tamma side (Elsa).** These are requirements only; their code is not planned here.
- **`CommitChangesActivity` and `CommitFixActivity`:**
  - Replace the inline commit with dispatching `git-commit-push` (trigger `agent-commit`, input: message, push flag) to the Desktop that holds the checkout.
  - While the receipt is `waiting-approval`, suspend on a bookmark keyed by `(run_id, step_id)`.
  - Continue on `committed` / `pushed`. Stop on `blocked-secret` / `declined` / `failed`.
- **SaaS agent in GitHub Actions** (no Desktop present):
  - Before committing, run the same check in the Action from the published `secret-paths.v1.json` (see §2) against `git diff --cached --name-only`.
  - A secret file means no commit, and the run reports `blocked-secret` with the same step IDs.
- **Brain DTOs** keep `deny_unknown_fields`, and receipts accept only the strings above. That means adding them to the `receipt_reason` allowlist in `crates/tamma-brain-client/src/protocol.rs:343`.
