import { expect, it } from "vitest";
import { formatReviewerLabel } from "./format";

it.each([
  [undefined, null, "Reviewer"],
  [" ", " local ", "local"],
  [" gemini ", "", "Gemini"],
  ["other", " OTHER ", "other"],
  ["other", "Team", "other (Team)"],
] as const)("renders the reviewer identity for %s and %s", (provider, account, expected) => {
  expect(formatReviewerLabel(provider, account)).toBe(expected);
});
