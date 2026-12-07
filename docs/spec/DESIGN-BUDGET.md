# Juice budget (`DESIGN.BUDGET.*`, `DESIGN.APPROVAL.ALLOWED`)

The optional Juice budget lets a project's designer make Juice designs without asking, up to a
number of US dollars per calendar month. It answers exactly one ask: the always-ask level of
`design.generation.create`. Code: `crates/tamma-workflows/src/design_budget.rs`, called from
`Workflows::design_tool_call` (`design_tools.rs`) through `govern_tool_call_with` (`tools.rs`).
The person's guide is [docs/user-guide/juice-connector.md](../user-guide/juice-connector.md).

## Rules

| Case | What happens |
| --- | --- |
| No budget set (the default) | The design asks, as before. The answer carries `budget.state = "none"` and `budget.settings = "agents/design-budget"`. |
| Budget set, the whole create fits in what is left this month | The budget answers the ask and the create runs. The answer carries `approved_by = "budget"`. |
| Budget set, the whole create would go over | The create asks, even when some of its designs would fit. The answer carries `budget.state = "used_up"`, the settings page, and a message that the budget is used up. |
| Budget set, but no price per design is known yet | The create asks. `budget.state = "unpriced"`, with no settings page: a bigger budget would not help. |
| The automation tutorial is not finished | No difference: the budget answers as above. |
| Any other action, including `design.generation.share` | Unchanged. The budget is never asked. |
| A person confirms the call (`confirmed: true` from Desktop) | Unchanged: the person's own approval. The spend still counts. |

- **Unit.** US dollars, stored in micro-dollars. Juice bills each design on its own: a create with
  `count` N (1 to 4, default 1) is N designs, and the check uses the whole create's cost:
  N × the known price per design.
- **Price.** The last price per design Tamma learned, from the first source available: the
  account (`get_account`'s `estimated_per_design_usd`), a refused create's
  `INSUFFICIENT_FUNDS` details (`estimated_per_design_usd`), or a measured spend divided by its
  designs. `get` shows it as `per_design_usd`. A price of $0 (or one that rounds to it) is
  never learned: it would let every create fit, so the price stays unknown and the budget asks.
  Nor is a price above the largest budget ($10,000), so a create's estimate always fits what
  can be recorded.
- **The rules decide first.** A create is decided before any work. One the rules refuse
  calls no Juice (not even `get_account`), reads no budget and writes nothing; it answers
  `denied`. A create that goes on is decided again after the account read, from the policy as
  it is then, and that second decision is the one recorded: a policy change while Juice was
  answering is seen before anything is sent.
- **Reserved before, settled after.** Every create is put on record before it is sent: a
  `design_spend` row with outcome `pending` at its estimate (designs × the known price, source
  `estimated`; $0 and `unknown` with no price). A pending row counts toward the month. If that
  row cannot be written, for any reason (an unreadable price, a missing table, a locked
  database), the create is not sent: the answer is `needs_you` with `reason:
  "budget_unreadable"`, on every path (the budget, a person-confirmed create, Allow). Every
  failure before the send is such an answer, never an error. The answer (its `message` and
  `remedy`), the design step's card and what the designer tells the person after Allow name the
  cause and what to do, in the same words:
  - **A stored value Tamma never writes:** "Fix or remove the budget records".
  - **The database refused the read** (the policy or the budget records: locked, damaged, a
    missing table): "Check that Tamma can read its database".
  - **The database refused a write** (the decision record or the budget's answer, a held
    create, the allowed create being taken, the spend row, or the price the Juice account
    names): "Check that Tamma can write to its database". It never blames the budget records.
    An allowed create that cannot be taken stays held; the workflow goes on.
  - **The clock is outside the calendar,** so there is no month to count the spend in: "Check
    this computer's date and time". It never blames the database.

  An answer for a create that did not run never carries `approved_by` or the budget's `state`.
  That covers a create that could not be put on record and one with no Juice on this computer
  (outcome `unavailable`): only a create that was sent says the budget approved it. When the budget had
  answered the ask, its `DESIGN.BUDGET.APPROVED` event and decision record are already written
  (governance commits them before the reserve) and stay: they record the budget's answer, not a
  create. No `DESIGN.BUDGET.SPENT` follows them. After Juice
  answers, the row is settled (below) and `DESIGN.BUDGET.SPENT` is emitted; after a definite
  refusal it is marked `not_charged` at $0 and counts for nothing. Nothing after the send fails
  the call: when the settle cannot be written, the row stays pending at its estimate, counted,
  and the next start (`recover`, `design_spends_settled`) settles every pending row at its
  estimate as `outcome_unknown`. So a create Juice may have charged for is always on record.
  - **Recovery leaves live creates alone.** A create whose answer is still on its way in this
    process settles its own row, so recovery skips it: a create joins an in-flight set in the
    same step as its row is written and leaves it only after its own settle, and recovery holds
    that set from its read of the pending rows to its last settle.
  - **One bad row strands nothing.** A pending row recovery cannot settle (a value Tamma never
    writes) is logged and stays pending; recovery goes on to the rest. `design_spends_settled`
    counts only the rows it settled.
- **Spend.** Measured as the drop in `balance_usd` from `get_account` (a read-only call) before
  and after the create; source `measured`. When the drop can't be measured (the balance was not
  readable, or did not drop), it is designs × the known price; source `estimated`. With neither,
  the designs count at $0; source `unknown`. Each spend records its source.
- **What counts.** Every create Juice may have charged for: outcome `ok`, and `outcome_unknown`,
  counted as spent. A create is `outcome_unknown` whenever it was sent and the reply was not a
  definite refusal: a lost reply, an unreadable page (even with status 200), a server error, or
  any failure Juice reports other than 401, 402, 403, 429 or an invalid request (400, 413,
  422) (`tamma-connectors` `mcp::sent_and_unclear`). Only those definite refusals spend
  nothing: their rows are `not_charged`. `CONTENT_FILTERED` is not one of them, even though
  the designer is told the brief was refused: Juice's docs list it only as a job error (a
  filter stopped the design, maybe partway, after Juice took the create) and never say a
  filtered design is not charged. A create answered with it is `outcome_unknown`
  (`JuiceError::may_have_charged`).
- **Period.** The calendar month in UTC, from the daemon's clock (`YYYY-MM`). Used resets at
  `00:00:00Z` on the first.
- **One at a time.** A create holds a lock across the account read, the budget check, the Juice
  call and its spend record, so two creates at once cannot both fit in the last of a budget.
  Setting the budget takes the same lock, so a create in progress is judged against one limit.
- **Design step.** When a design step's create is held for the person (`none`, `used_up`,
  or `unpriced`), the held create (its exact arguments) is kept in `design_held` and
  the step stops and asks. The escalation task's `subject.evidence` carries `question` and
  `designBudget` (the tool answer's `budget`, plus `decision_id`: the ask that held this
  create, and `create`: every argument Allow would send, whole and as sent — `prompt` (all of
  it: the person approves all of it), `count` (always present, 1 when the designer left it
  out), `images` (links Juice opens), `model` and `reference_ids`). The question names how
  many designs but never quotes the designer's words: Desktop shows `create` in a block of its
  own, labelled as the designer's, with the whole prompt, the number of designs, each image
  link, the model and the reference ids. The options are `accept`
  ("Allow this design"), `request_revision` ("Reply in your own words") and `reject`. Desktop
  shows a line and a link to Settings → Agents → Juice budget when `designBudget.settings` is
  `agents/design-budget` and the state is `none` or `used_up`; the link opens the budget of the
  card's project, whichever project is active.
- **Unreadable records.** Tamma never stores a negative amount, an amount that is not a whole
  number, spends that add past what can be summed, a budget whose `set_by` is not UTF-8 text,
  or a price of $0 or above the largest budget. A
  create the budget may answer first checks the project's budget row, this month's spends and
  the stored price, under the spend lock and after the account read. If any of them holds such a
  value, nothing is sent to Juice: the answer is `needs_you` (outcome `approval_needed`,
  `reason: "budget_unreadable"`), and a design step stops with a card that says the budget
  records are unreadable. It has no Allow, because there is no create to allow. `get` and `set`
  answer an error in the same words.
  - **The price is read last.** When the account names a price, reading the account first
    replaces the stored price, so a bad stored price then stops nothing.
  - **A person-confirmed create and Allow are not stopped by the budget.** They are the
    person's own approval of that create; the budget is never asked and so is not read. They
    are still reserved first, so an unreadable price or a record that cannot be written stops
    them before the send.
- **Settling never needs the other records.** A settle reads only its own row. When the month
  cannot be read, its `DESIGN.BUDGET.SPENT` leaves out the month totals.
- **No Juice after Allow.** If Juice did not start on this computer (its connectors could not
  open), the allowed create is not sent; the designer is told nothing was sent or charged. It
  is taken and its tool event written in one transaction: if that event cannot be written, the
  create stays held and the designer is told the write failed and nothing was sent.
- **Allow.** The person's `accept` on that card approves exactly the held create whose ask the
  card names (`designBudget.decision_id` must match the held row; a later held create in the
  same turn replaces both the row and the card). In the answer's transaction Tamma records the
  person's resolution (`DECISION.AUDIT.MADE`, decider `user`, choice `allow_once`) and
  `DESIGN.APPROVAL.ALLOWED`. The step's next turn runs that create once, before the
  designer's turn, records its spend (answered by `person`), and tells the designer it was made
  so it does not create it again. A reply or reject runs nothing.

## RPCs

| Method | Who | Params | Answer |
| --- | --- | --- | --- |
| `governance.design_budget.get` | anyone | `project_id` | `project_id`, `state` (`none`, `within`, `used_up`), `limit_usd` and `remaining_usd` (absent when none), `used_usd`, `designs`, `per_design_usd` (absent until known), `period: "month"`, `period_key`, `resets_at`, `max_usd` |
| `governance.design_budget.set` | the person at Tamma Desktop only (agents get `GOVERNANCE.AGENT_FORBIDDEN`) | `project_id`, `usd` (a number, 0 to 10000; 0 turns it off) | as `get` |

Neither is on the remote device allowlist. `DESIGN.BUDGET.*` and `DESIGN.APPROVAL.*` events
cannot be submitted through `command.submit`.

## Events

All four are written in the same transaction as their rows (the workflow outbox), carry no JSON
null, and are tagged `projectId`; all but `SET` also carry the tag `decisionId`. Amounts are US
dollars as numbers.

### `DESIGN.BUDGET.SET`

The person set or turned off a project's budget.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `limitUsd` | Dollars per month; `0` means no budget |
| `setBy` | The principal who set it |
| `period` | Always `"month"` |

### `DESIGN.BUDGET.APPROVED`

The budget answered an ask before a design. It follows the `DECISION.AUDIT.MADE` record of that
ask (outcome `escalate`) in the same transaction, and names it, the way a person's approval
follows the ask it answers. In the same transaction the answer is also a shared decision
record: `DECISION.AUDIT.MADE` with `decider: "rules"`, `outcome: "proceed"`, `choice:
"allow_once"`, `reasonCode: "budget_rule"`, the ask's action, level and dial, and the reason
`answered by rule 'budget' (budget event <this event's id>)`. The record's fields are unchanged;
`budget_rule` is a new value of `reasonCode`.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `decisionId` | The `auditId` of the ask it answered |
| `actionId` | Always `design.generation.create` |
| `answeredBy` | Always `"budget"` |
| `rule` | Always `"budget"` |
| `budgetSetBy` | Who set the budget |
| `designs` | Designs in this create |
| `estimatedUsd` | Designs × the known price |
| `limitUsd` | The monthly budget |
| `usedUsd` | Used this month before this create |
| `remainingUsd` | Left after this create, at the estimate |
| `period` | `YYYY-MM` (UTC) |

### `DESIGN.APPROVAL.ALLOWED`

The person answered Allow on a design step's card for a held create. It follows the person's
resolution record (`DECISION.AUDIT.MADE`) in the same transaction.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `workflowId` | The run whose design step held the create |
| `decisionId` | The `auditId` of the ask that held it |
| `resolutionId` | The `auditId` of the person's resolution |
| `actionId` | Always `design.generation.create` |
| `answeredBy` | The person's principal |

### `DESIGN.BUDGET.SPENT`

Juice may have charged for a create.

| Field | Meaning |
| --- | --- |
| `projectId` | The project |
| `decisionId` | The decision that let the create run |
| `designs` | Designs in the create |
| `spentUsd` | Dollars counted |
| `source` | `measured`, `estimated` or `unknown` (see Spend) |
| `answeredBy` | `"budget"` or `"person"` |
| `outcome` | `ok` or `outcome_unknown` |
| `monthUsedUsd`, `monthDesigns` | Used this month, this create included (absent when this month's records are unreadable) |
| `limitUsd`, `remainingUsd` | Present only when a budget is set |
| `period` | `YYYY-MM` (UTC) |

## Known limits

- Juice may bill after the create returns; then the drop is not seen and the spend is estimated.
- Spend elsewhere on the same Juice account during the create (the Playground, another project)
  shows in the measured drop.
- The field names read from `get_account` (`balance_usd`, `estimated_per_design_usd`) come from
  Juice's public docs; they have not been checked against a real account. Tests use the fake.

## Tests

- `crates/tamma-workflows/tests/design_budget.rs`: each rule above, spend sources, the price
  learned from a 402, the records, the period boundary, the design step's card evidence (no
  budget, used up, room left), the whole prompt and the count on the card, Allow running exactly the held create once, Allow running nothing
  for a create the card did not name, a $0 price never learned, a value Tamma never writes (a negative or non-integer amount, spends that cannot be summed, a non-text `set_by`) refused in plain words, a person-confirmed create not stopped by it, unreadable records stopping a design step before Juice, a spend after Allow recorded even then, the $10,000 limit, and a reply
  running nothing.
- `crates/tamma-workflows/tests/design_budget_review.rs`: two creates at once cannot both fit
  in the last of a budget (the lock), a create whose reply was an unreadable page counts as
  spent, one project's budget covers no other, and a budget change waits for the create in
  progress.
- `crates/tamma-connectors/src/juice/mcp.rs`
  `a_spending_call_that_got_an_unclear_reply_is_outcome_unknown`: which replies to a create
  count as made.
- `crates/tamma-workflows/src/design_budget.rs` unit tests: the month and its edge, dollar
  parsing, the account answer, settling a spend, the link only where a budget helps.
- `crates/tammad/src/ipc/governance.rs` `only_the_person_sets_the_juice_budget`, and
  `crates/tammad/tests/design_budget.rs`: the gate and the RPCs through a running daemon.
- `apps/desktop/src/lib/components/__tests__/design-budget.test.ts`: the settings page in
  dollars, the card's line, link and Allow label in English and Arabic, and the link opening the
  card's project while another is active.
