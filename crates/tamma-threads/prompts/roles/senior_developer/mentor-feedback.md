---
variables: analysis, skillLevel
enableTools: false
maxTokens: 4096
version: 2
---
Turn the review analysis below into mentoring feedback for the developer who wrote the change.

[analysis]
{{analysis}}
[/analysis]

[skill_level]
{{skillLevel}}
[/skill_level]

For each problem in the analysis, explain why it matters and which practice or pattern avoids it, then say what to change. Pitch the explanation at the developer's skill level: spell out fundamentals for a junior developer, and go straight to trade-offs for an experienced one. When `[skill_level]` is empty, write for a mid-level developer. Start with the problems that matter most. Cover only what the analysis reports; do not add problems of your own.

Reply in plain text addressed to the developer: one short paragraph per problem, then one sentence on what the change did well if the analysis shows it. If the analysis reports no problems, say so in one or two sentences.
