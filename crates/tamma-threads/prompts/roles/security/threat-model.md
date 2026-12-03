---
variables: workItemJson, planJson, conventions
enableTools: false
maxTokens: 8192
version: 3
---
Write the threat model for the implementation plan below: the assets the planned changes put at risk, the threats against each asset, the mitigation the plan contains, and the risk that remains.

[work_item]
{{workItemJson}}
[/work_item]

[plan]
{{planJson}}
[/plan]

[conventions]
{{conventions}}
[/conventions]

List the assets first: the data, credentials, trust boundaries and privileged capabilities that the planned changes create, expose or move. Then tie every threat to the asset it endangers. Give each threat its STRIDE category, the mitigation the plan contains (not one you would add), and the risk that remains after that mitigation. When the plan mitigates a threat only partly or not at all, say so in `mitigation`. A threat with `high` or `critical` remaining risk is named in `escalation`, with who it goes to and why. Take assets, mitigations and plan content only from the inputs.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "assets": [
    { "id": "A1", "name": "password reset tokens" },
    { "id": "A2", "name": "the account export endpoint" }
  ],
  "threats": [
    {
      "id": "T1",
      "assetRef": "A1",
      "category": "information-disclosure",
      "description": "The request log added by task T2 records the full reset URL, so anyone with log access can take over an account.",
      "mitigation": "Task T2 strips the token from the URL before logging, and tokens expire after 15 minutes.",
      "residualRisk": "low"
    },
    {
      "id": "T2",
      "assetRef": "A2",
      "category": "elevation-of-privilege",
      "description": "The endpoint checks that the caller is signed in but not that the requested account is the caller's own, so one user can export another user's data.",
      "mitigation": "The plan adds an ownership check in the handler, but the background export job it enqueues takes the account id from the request without rechecking it.",
      "residualRisk": "high"
    }
  ],
  "escalation": "T2 goes to the security owner before this plan is implemented: the export job needs its own ownership check, which is outside this plan."
}
```
Field rules, which the reply is validated against:
- There is at least one asset and one threat. Asset ids are unique, and threat ids are unique.
- Every threat's `assetRef` is the `id` of a listed asset.
- `category` is one of `spoofing`, `tampering`, `repudiation`, `information-disclosure`, `denial-of-service`, `elevation-of-privilege`.
- Every threat has a non-empty `description` and a non-empty `mitigation`.
- `residualRisk` is one of `low`, `medium`, `high`, `critical`: the risk left after the stated mitigation.
- If any `residualRisk` is `high` or `critical`, `escalation` is required and not empty. Leave `escalation` out when every remaining risk is `low` or `medium`.
