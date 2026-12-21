import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, it } from "vitest";
import { FLOW_TRIGGER } from "./flow-triggers";

// What fires each one is tested where it happens: `project-repos.test.ts` (opening a project and
// "Scan again") and tammad's `adding_a_project_fires_the_project_added_trigger`.
it("every trigger in the engine's catalog is fired by Desktop or the daemon, and no other is", () => {
  const path = resolve(process.cwd(), "../../crates/tamma-workflows/flows/flow-catalog.v1.json");
  const catalog = JSON.parse(readFileSync(path, "utf8")) as { triggers: { id: string }[] };
  const daemon = ["project-added"];
  // Triggers fired by the engine directly (checkouts, run-ended leftovers, and machine load checks).
  const engine = [
    "heavy-hold",
    "load-leftovers",
    "run-ended",
    "status-request",
    "thread-checkout",
    "workflow-checkout",
  ];
  expect(catalog.triggers.map((t) => t.id).sort()).toEqual(
    [...daemon, ...engine, ...Object.values(FLOW_TRIGGER)].sort(),
  );
});
