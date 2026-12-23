import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, it } from "vitest";
import { FLOW_TRIGGER } from "./flow-triggers";

// What fires each one is tested where it happens: `project-repos.test.ts` (opening a project and
// "Scan again") and tammad's `adding_a_project_fires_the_project_added_trigger`.
it("every trigger in the engine's catalog is accounted for by Desktop, the daemon, or the engine", () => {
  const path = resolve(
    process.cwd(),
    "../../crates/tamma-workflows/flows/flow-catalog.v1.json",
  );
  const catalog = JSON.parse(readFileSync(path, "utf8")) as {
    triggers: { id: string }[];
  };
  const daemon = ["project-added"];
  // Engine triggers (`thread-checkout`, `run-ended`, `load-leftovers`; `coding-task` is named by
  // the store-owned coding flows, which the declarative driver starts by flow id), `stop_on` values
  // (`heavy-hold`), or triggers reserved for follow-up wiring (`workflow-checkout` waits for
  // #954b; `chat-request` and `overview-request` wait for #967b; `status-request` waits for
  // #966b).
  const engine = [
    "chat-request",
    "coding-task",
    "heavy-hold",
    "load-leftovers",
    "overview-request",
    "run-ended",
    "status-request",
    "thread-checkout",
    "workflow-checkout",
  ];
  expect(catalog.triggers.map((t) => t.id).sort()).toEqual(
    [...daemon, ...engine, ...Object.values(FLOW_TRIGGER)].sort(),
  );
});
