---
variables: workItemJson, findings, audience
enableTools: false
maxTokens: 4096
version: 3
---
Write an Architecture Decision Record (ADR) for the one significant technical decision the inputs describe: what was decided, why, what it costs, and what was rejected.

[work_item]
{{workItemJson}}
[/work_item]

[decision_context]
{{findings}}
[/decision_context]

[audience]
{{audience}}
[/audience]

Record the decision that was made, as the inputs show it. Write it in the past tense and the active voice ("we chose X"), not as a proposal. Name each alternative that was considered and the concrete reason it was not chosen. Name the consequences that were accepted, including the costs. Take context, alternatives and consequences only from the inputs; if the inputs do not show a decision, or show no rejected alternative, say that in the body instead of inventing one.

The `body` is markdown. This section layout is the convention; it is not validated:
- `## Context`: the problem, the constraints, and what the inputs establish.
- `## Decision`: the decision in one or two sentences, in the past tense.
- `## Alternatives considered`: each alternative and why it was rejected.
- `## Consequences`: what the decision makes easier, what it makes harder, and what it commits the team to.

Keep the body under 500 words and specific to this decision.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "kind": "adr",
  "audience": "engineering",
  "title": "ADR: store report exports as files, not database rows",
  "body": "## Context\nReport exports reached 200 MB and were stored as rows in the main database, which slowed backups.\n\n## Decision\nWe moved export payloads to object storage and kept only a reference row in the database.\n\n## Alternatives considered\n- A separate database for exports: rejected because it adds a second system to back up and still stores large payloads as rows.\n- Compressing the rows in place: rejected because the largest exports were already compressed.\n\n## Consequences\nBackups are smaller and faster. Downloading an export now depends on object storage being reachable, and deleting an export takes two steps."
}
```
Field rules, which the reply is validated against:
- `kind` is `adr`.
- `audience` is one of `engineering`, `developer`, `user`, `ops`, `stakeholder`, `team`, in lowercase. Use the value in `[audience]`; when it is empty, use `engineering`.
- `title` is not empty and names the decision, not the work item.
- `body` is not empty.
