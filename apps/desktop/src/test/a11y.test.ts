import { afterEach, expect, it } from "vitest";
import { auditControls } from "./a11y";

afterEach(() => { document.body.innerHTML = ""; });

it("describes an unnamed control without styling, test ids or generated widget ids", () => {
  document.body.innerHTML = `
    <button type="button" class="btn" style="color: red" data-state="open" id="bits-42" aria-expanded="false">   </button>
    <a href="/docs" data-testid="docs-link">Read the setup guide for every supported operating system and shell environment</a>`;
  const { inspected, problems } = auditControls();
  expect(inspected).toBe(2);
  expect(problems).toEqual([{ html: '<button type="button" aria-expanded="false">', missing: ["name", "testid"] }]);
});

it("shortens long control text in a missing-test-id report", () => {
  document.body.innerHTML = `<a href="/docs">Read   the setup guide for every supported operating system and shell environment</a>`;
  expect(auditControls().problems).toEqual([
    { html: '<a href="/docs">Read the setup guide for every supported operating system an', missing: ["testid"] },
  ]);
});
