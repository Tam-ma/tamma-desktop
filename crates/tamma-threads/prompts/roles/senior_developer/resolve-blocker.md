---
variables: blockerContext
enableTools: false
maxTokens: 2048
version: 2
---
Diagnose why a developer is blocked on their work, from the signals below.

[blocker_context]
{{blockerContext}}
[/blocker_context]

`[blocker_context]` holds the signals collected about the developer's recent activity (commits, build results, inactivity, messages), their skill level, and any description of the blocker. Choose the one category that best explains the signals, and say what kind of help would unblock the developer.

Categories:
- `ConceptualMisunderstanding`: the developer misunderstands the requirement or the concept behind it.
- `TechnicalKnowledgeGap`: the developer lacks knowledge of a language, framework or tool the work needs.
- `EnvironmentIssue`: the local setup, build or tooling is broken.
- `DesignDecisionParalysis`: the developer cannot choose between design options.
- `DebuggingStuck`: the developer is stuck on a failing test or a bug.
- `IntegrationIssue`: the work fails where it meets another component or a dependency.
- `ExternalDependency`: the developer is waiting on another person, team or service.
- `PersonalBlocker`: the signals point to motivation or availability, not to the work.

Reply with one JSON object of this shape (the values are illustrative):
```json
{
  "blocker_type": "DebuggingStuck",
  "confidence": 0.7,
  "root_cause": "what is blocking the developer, in one or two sentences",
  "evidence": ["a signal from the context that supports this"],
  "recommended_approach": "the kind of help that would unblock them"
}
```
Field rules:
- `blocker_type` is one of the eight category names above, spelled as shown.
- `confidence` is a decimal from 0 to 1. Use a value below 0.5 when the signals are thin or point in different directions.
- `evidence` lists only signals that appear in `[blocker_context]`.
- The reply is parsed as JSON as it stands, so any text or code fence around the object makes the diagnosis fall back to a default.
