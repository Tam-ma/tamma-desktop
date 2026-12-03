---
variables: storyContext, skillLevel, questionCount, previousGaps
enableTools: false
maxTokens: 2048
version: 2
---
Write assessment questions that show whether a developer understands the story below well enough to implement it.

[story]
{{storyContext}}
[/story]

[skill_level]
{{skillLevel}}
[/skill_level]

[previous_gaps]
{{previousGaps}}
[/previous_gaps]

Write exactly {{questionCount}} questions, pitched at a developer of the skill level given. Each question is open-ended (not answerable with yes or no) and specific to this story: its requirements, technical design, testing, edge cases and risks. `[previous_gaps]` lists gaps already identified for this developer; do not ask about those topics again.

Reply with a JSON array of question strings and no wrapper object:
```json
["First question?", "Second question?"]
```
Put no numbering or explanation in the strings.
