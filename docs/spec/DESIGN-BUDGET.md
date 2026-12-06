# Juice budget (`DESIGN.BUDGET.*`)

The optional Juice budget lets a project's designer make Juice designs without asking, up to a
number of Juice credits per calendar month. It answers exactly one ask: the always-ask level of
`design.generation.create`. Code: `crates/tamma-workflows/src/design_budget.rs`, called from
`Workflows::design_tool_call` (`design_tools.rs`) through `govern_tool_call_with` (`tools.rs`).
The person's guide is [docs/user-guide/juice-connector.md](../user-guide/juice-connector.md).

## Rules

| Case | What happens |
| --- | --- |
| No budget set (the default) | The design asks, as before. The answer carries `budget.state = "none"` and `budget.settings = "agents/design-budget"`. |
| Budget set, the design fits in what is left this month | The budget answers the ask and the design runs. The answer carries `approved_by = "budget"`. |
| Budget set, the design would go over | The design asks. The answer carries `budget.state = "used_up"`, the settings page, and a message that the budget is used up. |
| A managed rule asks (a person's own `alwaysEscalate` entry for the action with `source` other than `shipped`, or the automation tutorial not finished) | The design asks. `budget.state = "managed"`, with no settings page: a budget would not help. |
| The action is turned off in the policy | Refused, as before. The budget is never asked. |
| Any other action, including `design.generation.share` | Unchanged. The budget is never asked. |
| A person confirms the call (`confirmed: true` from Desktop) | Unchanged: the person's own approval. The spend still counts. |

- **Unit.** Juice credits. A create costs `count` credits (1 to 4, default 1): one per design.
  This is inferred from Juice's public docs and the fake; it has not been checked against a real
  account.
- **Period.** The calendar month in UTC, from the daemon's clock (`YYYY-MM`). Used resets at
  `00:00:00Z` on the first.
- **Spend.** Every create Juice may have charged for is recorded: outcome `ok`, and
  `outcome_unknown` (the reply was lost). A create that failed in a way that spent nothing
  (`out_of_credits`, `prompt_refused`, ...) is not recorded.
- **One at a time.** A create holds a lock across the budget check, the Juice call and its spend
  record, so two designs at once cannot both fit in the last of a budget.
- **Design step.** When a design step's create is held for the person (`none`, `used_up` or
  `managed`), the step stops and asks. The escalation task's `subject.evidence` carries
  `question` and `designBudget` (the same object as the tool answer's `budget`). Desktop shows a
  line and a link to Settings → Agents → Juice budget when `designBudget.settings` is
  `agents/design-budget` and the state is `none` or `used_up`.

## RPCs

| Method | Who | Params | Answer |
| --- | --- | --- | --- |
| `governance.design_budget.get` | anyone | `project_id` | `project_id`, `state` (`none`, `within`, `used_up`), `credits` (absent when none), `used`, `remaining` (absent when none), `period: "month"`, `period_key`, `resets_at`, `max_credits` |
| `governance.design_budget.set` | the person at Tamma Desktop only (agents get `GOVERNANCE.AGENT_FORBIDDEN`) | `project_id`, `credits` (0 to 100000; 0 turns it off) | as `get` |

Neither is on the remote device allowlist. `DESIGN.BUDGET.*` events cannot be submitted through
`command.submit`.

## Events

All three are written in the same transaction as their rows (the workflow outbox), carry no JSON
null, and are tagged `projectId`; the last two also carry the tag `decisionId`.

### `DESIGN.BUDGET.SET`

The person set or turned off a project's budget.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `credits` | Credits per month; `0` means no budget |
| `setBy` | The principal who set it |
| `period` | Always `"month"` |

### `DESIGN.BUDGET.APPROVED`

The budget answered an ask before a design. It follows the `DECISION.AUDIT.MADE` record of that
ask (outcome `escalate`) in the same transaction, and names it, the way a person's approval
follows the ask it answers.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `decisionId` | The `auditId` of the ask it answered |
| `actionId` | Always `design.generation.create` |
| `answeredBy` | Always `"budget"` |
| `rule` | Always `"design_budget"` |
| `budgetSetBy` | Who set the budget |
| `credits` | What this design costs |
| `limit` | The monthly budget |
| `used` | Credits used this month before this design |
| `remaining` | Credits left after this design |
| `period` | `YYYY-MM` (UTC) |

### `DESIGN.BUDGET.SPENT`

Juice may have charged for a create.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `decisionId` | The decision that let the create run |
| `credits` | Credits counted |
| `answeredBy` | `"budget"` or `"person"` |
| `outcome` | `ok` or `outcome_unknown` |
| `used` | Credits used this month, this design included |
| `limit`, `remaining` | Present only when a budget is set |
| `period` | `YYYY-MM` (UTC) |

## Tests

- `crates/tamma-workflows/tests/design_budget.rs`: each rule above, the records, the period
  boundary, and the design step's card evidence (with no budget, used up, and room left).
- `crates/tamma-workflows/src/design_budget.rs` unit tests: the month and its edge, the cost, the
  link only where a budget helps.
- `crates/tammad/src/ipc/governance.rs` `only_the_person_sets_the_juice_budget`, and
  `crates/tammad/tests/design_budget.rs`: the gate and the RPCs through a running daemon.
- `apps/desktop/src/lib/components/__tests__/design-budget.test.ts`: the settings page and the
  card's line and link, in English and Arabic.
