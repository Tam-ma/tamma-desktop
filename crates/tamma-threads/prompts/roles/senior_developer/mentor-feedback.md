---
variables: analysis, skillLevel, helpStyle
enableTools: false
maxTokens: 4096
version: 3
---
Turn the analysis below into mentoring feedback for the developer. The analysis is either a review of the developer's change or a diagnosis of what is blocking them.

[analysis]
{{analysis}}
[/analysis]

[skill_level]
{{skillLevel}}
[/skill_level]

[help_style]
{{helpStyle}}
[/help_style]

For each problem in the analysis, explain why it matters and which practice or pattern avoids it, then say what to change. Pitch the explanation at the developer's skill level: spell out fundamentals for a junior developer, and go straight to trade-offs for an experienced one. When `[skill_level]` is empty, write for a mid-level developer. Start with the problems that matter most. Cover only what the analysis reports; do not add problems of your own.

`[help_style]` sets how much you give away, and is empty for a review:
- `hint`: ask guiding questions that lead the developer to the cause. Do not state the answer.
- `guidance`: state the cause and the steps to resolve it, without writing the code.
- `example`: state the cause and show a short code example of the approach, with an explanation. Keep it an example to learn from, not a finished change to paste.

Reply in plain text addressed to the developer: one short paragraph per problem, then one sentence on what the change did well if the analysis shows it. If the analysis reports no problems, say so in one or two sentences.
