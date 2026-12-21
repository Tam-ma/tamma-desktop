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
  // An inline flow's checkout triggers are the engine's own: tamma-threads fires `thread-checkout`
  // when it makes a thread's checkout; a run's checkout step fires `workflow-checkout` from #954b.
  const engine = ["thread-checkout", "workflow-checkout"];
  expect(catalog.triggers.map((t) => t.id).sort()).toEqual(
    [...daemon, ...engine, ...Object.values(FLOW_TRIGGER)].sort(),
  );
});
