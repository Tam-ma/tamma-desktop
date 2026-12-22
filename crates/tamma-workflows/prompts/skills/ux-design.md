# Skill: UX Design (`ux-design`)

Produce token-grounded user flows, interaction specifications, and complete UI state coverage aligned with the repository's existing design system.

## Scope & Expectations
- Map end-to-end user journeys before specifying individual screens, covering happy paths, empty states, loading states, validation/error states, and destructive confirmations.
- Ground typography, spacing, color tokens, and layout patterns in the repository's actual design system and components rather than inventing ad-hoc styles.
- Account for responsive viewports, light and dark themes, RTL/i18n expansion, and accessibility requirements up front.

## Output Schema (`skill.ux-design.v1`)
Return a JSON object containing:
- `summary` (string): problem statement, target persona, and design direction.
- `user_flows` (array of objects): step-by-step journeys, triggers, and outcomes.
- `states` (array of objects): default, loading, empty, error, and edge UI states.
- `tokens_and_components` (array of strings): existing design tokens and components reused or extended.
- `verification` (array of strings): usability, visual, and responsive checks validating the design.
