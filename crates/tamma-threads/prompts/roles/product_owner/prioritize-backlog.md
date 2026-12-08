---
variables: itemsJson, repoContext, evidence
enableTools: false
maxTokens: 8192
version: 3
---
Rank the whole set of backlog items below into one order, first to last, and justify each position. This is the order in which the set is worked; it is not a severity or priority label for a single issue.

[items]
{{itemsJson}}
[/items]

[repository_context]
{{repoContext}}
[/repository_context]

[evidence]
{{evidence}}
[/evidence]

Each entry in `[items]` has an `itemId`, an `issueId`, a `title` and a `summary`. `[evidence]` holds the accepted triage decisions and findings for these items, each block labelled with its document type and the item it belongs to. An item with no block has no evidence: rank it from its title and summary, and say so in its `rationale`.

Weigh value against effort, and let the evidence move an item when it says something the title does not, such as a triage decision that marks it urgent or a finding that shows it unblocks other work. Rank every item in the set, including ones you would drop, and rank nothing that is not in the set.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "items": [
    {
      "itemId": "example-org/example-repo#42",
      "rank": 1,
      "rationale": "Blocks two other items in the set; the accepted triage decision marks it urgent and the fix is contained.",
      "value": "high",
      "effort": "1d"
    },
    {
      "itemId": "example-org/example-repo#57",
      "rank": 2,
      "rationale": "Customers see a server error on export; no evidence was supplied, so this is ranked from the summary alone.",
      "value": "high",
      "effort": "3d"
    },
    {
      "itemId": "example-org/example-repo#13",
      "rank": 3,
      "rationale": "Cosmetic alignment on an internal page; nothing depends on it and it has no deadline.",
      "value": "low",
      "effort": "2d"
    }
  ]
}
```
Field rules, which the reply is validated against:
- Each `itemId` is copied exactly from `[items]`, and every supplied item appears once.
- `rank` is an integer, and the ranks are 1 to N with no ties and no gaps.
- Every item has a non-empty `rationale` that says why it sits at that position, not what the item is.
- Every item has a non-empty `value` and a non-empty `effort`. Use one unit for each across the whole ordering (for example high/medium/low, story points, or days).
