# Skill: UX Accessibility (`ux-accessibility`)

Audit and remediate user interface flows and components for accessibility conformance (WCAG 2.1 AA, keyboard navigation, focus management, contrast, semantics, and screen-reader announcements).

## Scope & Expectations
- Check concrete interactive flows, landmarks, ARIA attributes, focus order, keyboard traps, color contrast (light and dark themes), RTL/localization layout, and reduced-motion behavior.
- Cite exact component paths, selectors, or rendered states for every finding and distinguish blocking conformance failures from advisory improvements.
- Verify fixes with concrete keyboard, contrast, and automated accessibility checks rather than general advice.

## Output Schema (`skill.ux-accessibility.v1`)
Return a JSON object containing:
- `summary` (string): scope audited and overall accessibility posture.
- `standard` (string): target conformance standard (e.g., `WCAG 2.1 AA`).
- `findings` (array of objects): severity, criterion, affected component/flow, and remediation.
- `verification` (array of strings): concrete checks or automated tests proving conformance.
