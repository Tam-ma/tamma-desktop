---
variables: backlogJson, teamCapacity, carryOverJson, conventions
enableTools: false
maxTokens: 4096
version: 3
---
Plan a sprint: commit a set of prioritised backlog items that fits the team's capacity, each with an owner role and an estimate.

[backlog]
{{backlogJson}}
[/backlog]

[team_capacity]
{{teamCapacity}}
[/team_capacity]

[carry_over]
{{carryOverJson}}
[/carry_over]

[conventions]
{{conventions}}
[/conventions]

Commit only what fits the stated capacity, taking items in backlog order. Items in `[carry_over]` are unfinished work from the last sprint: they count against capacity first, and each is listed in `carryOver` with the reason it did not finish. Give every committed item an owner role and a positive estimate in the same unit as the capacity. Use only items and capacity that appear in the inputs. If `[team_capacity]` is empty, do not guess a capacity: return `"capacity": 0` with an empty `committed` list. That plan is rejected, and a person then supplies the capacity.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "sprintId": "sprint-2026-08-A",
  "capacity": 20,
  "committed": [
    {
      "issueId": "the backlog item's issue id",
      "ownerRole": "developer",
      "estimate": 5
    }
  ],
  "carryOver": [
    {
      "issueId": "issue-3",
      "reason": "why this item did not finish last sprint"
    }
  ]
}
```
Field rules, which the reply is validated against:
- `sprintId` names the sprint, and `capacity` is a positive number.
- `committed` has at least one item, and the sum of its `estimate` values does not exceed `capacity`.
- Every committed item has an `issueId`, a positive `estimate`, and an `ownerRole` that is one of `architect`, `developer`, `devops`, `product_owner`, `project_manager`, `scrum_master`, `security`, `senior_developer`, `tech_writer`, `tester`, `ux_designer`.
- Every `carryOver` entry has an `issueId` and a non-empty `reason`. Use `[]` when nothing carries over.
