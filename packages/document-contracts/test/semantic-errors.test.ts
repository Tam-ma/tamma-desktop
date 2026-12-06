import { expect, it } from "vitest";
import { getContractSchema, validateWith } from "../src/index.js";
import { loadFixtures } from "./helpers.js";

function validInput(name: string) {
  return structuredClone(loadFixtures(name, "valid")[0]!.input) as Record<string, unknown>;
}

// Each path identifies an array in a valid contract and the field that the editor
// must highlight on its second occurrence. Use two rows so the index is unambiguous.
const duplicateCases = [
  ["findings", "evidence", "id", "FINDINGS.DUPLICATE_EVIDENCE_ID"],
  ["findings", "findings", "id", "FINDINGS.DUPLICATE_FINDING_ID"],
  ["ambiguity-assessment", "ambiguities", "id", "AMBIGUITY.DUPLICATE_ID"],
  ["clarification", "questions", "id", "CLARIFICATION.DUPLICATE_QUESTION_ID"],
  ["clarification", "resolution/answers", "questionId", "CLARIFICATION.DUPLICATE_ANSWER"],
  ["design", "alternatives", "id", "DESIGN.DUPLICATE_ALTERNATIVE_ID"],
  ["review", "issues", "id", "REVIEW.DUPLICATE_ISSUE_ID"],
  ["diagnosis", "hypotheses", "id", "DIAGNOSIS.DUPLICATE_HYPOTHESIS_ID"],
  ["backlog-ordering", "items", "id", "BACKLOG.DUPLICATE_ITEM_ID"],
  ["test-plan", "risks", "id", "TEST_PLAN.DUPLICATE_RISK_ID"],
  ["test-plan", "cases", "id", "TEST_PLAN.DUPLICATE_CASE_ID"],
  ["threat-model", "assets", "id", "THREAT_MODEL.DUPLICATE_ASSET_ID"],
  ["threat-model", "boundaries", "id", "THREAT_MODEL.DUPLICATE_BOUNDARY_ID"],
  ["threat-model", "threats", "id", "THREAT_MODEL.DUPLICATE_THREAT_ID"],
  ["ux-spec", "screens", "id", "UX_SPEC.DUPLICATE_SCREEN_ID"],
  ["ux-spec", "flows", "id", "UX_SPEC.DUPLICATE_FLOW_ID"],
  ["ux-spec", "checkableItems", "id", "UX_SPEC.DUPLICATE_CHECK_ID"],
  ["autonomy-policy", "groupAssignments", "group", "POLICY.DUPLICATE_GROUP_ASSIGNMENT"],
  ["autonomy-policy", "actionAssignments", "actionKey", "POLICY.DUPLICATE_ACTION_ASSIGNMENT"],
  ["autonomy-policy", "alwaysEscalate", "actionKey", "POLICY.DUPLICATE_FLOOR"],
  ["compatible-model-tiers", "tiers", "id", "TIERS.DUPLICATE_TIER_ID"],
  ["compatible-model-tiers", "tiers/0/models", "modelId", "TIERS.DUPLICATE_MODEL_IN_TIER"],
  ["compatible-model-tiers", "routes", "taskType", "TIERS.DUPLICATE_ROUTE"],
  ["event-envelope", "tags", "", "EVENT.DUPLICATE_TAG"],
] as const;

it.each(duplicateCases)("%s reports the duplicate in %s at its wire pointer", (name, path, field, code) => {
  const input = validInput(name);
  if (path === "checkableItems") input[path] = [{ id: "layout", section: "layout", expectation: "Fits viewport" }];
  const rows = path.split("/").reduce<unknown>((value, key) => (value as Record<string, unknown>)[key], input) as unknown[];
  rows.splice(1, rows.length - 1, structuredClone(rows[0]));
  const result = validateWith(getContractSchema(name)!.schema, input);
  expect(result.ok ? [] : result.violations).toContainEqual(expect.objectContaining({
    code, pointer: "/" + path + "/1" + (field ? "/" + field : ""),
  }));
});

function checkPatch(name: string, patch: Record<string, unknown>, expected: readonly [string, string][]) {
  const result = validateWith(getContractSchema(name)!.schema, { ...validInput(name), ...patch });
  expect(result.ok ? [] : result.violations).toEqual(expect.arrayContaining(
    expected.map(([code, pointer]) => expect.objectContaining({ code, pointer })),
  ));
}

it("reports missing backlog, threat boundary and UX checklist references at the editable field", () => {
  const items = validInput("backlog-ordering")["items"] as object[];
  checkPatch("backlog-ordering", { items: [{ ...items[0], prerequisites: ["missing"] }] }, [
    ["BACKLOG.UNRESOLVED_PREREQUISITE", "/items/0/prerequisites/0"],
  ]);
  const threats = validInput("threat-model")["threats"] as object[];
  checkPatch("threat-model", { threats: [
    { ...threats[0], boundaryRefs: ["missing"] }, { ...threats[1], assetRefs: [], boundaryRefs: [] },
  ] }, [["THREAT_MODEL.UNRESOLVED_BOUNDARY", "/threats/0/boundaryRefs/0"], ["THREAT_MODEL.THREAT_UNANCHORED", "/threats/1"]]);
  checkPatch("ux-spec", { checkableItems: [
    { id: "layout", section: "layout", expectation: "Fits", screenId: "missing" },
    { id: "copy", section: "copy", expectation: "Readable" },
  ] }, [["UX_SPEC.UNKNOWN_SCREEN", "/checkableItems/0/screenId"]]);
});

it("rejects contradictory triage, sprint and clarification details", () => {
  checkPatch("triage-decision", { duplicateOf: "other" }, [["TRIAGE.DUPLICATE_REFERENCE_UNEXPECTED", "/duplicateOf"]]);
  const sprint = validInput("sprint-plan");
  const carryover = sprint["carryover"] as object[];
  checkPatch("sprint-plan", {
    dependencies: [{ taskId: "missing", dependsOn: "unknown" }], carryover: [{ ...carryover[0], fromSprintId: sprint["sprintId"] }],
  }, [["SPRINT.UNRESOLVED_DEPENDENCY", "/dependencies/0/taskId"], ["SPRINT.UNRESOLVED_DEPENDENCY", "/dependencies/0/dependsOn"],
    ["SPRINT.CARRYOVER_FROM_SELF", "/carryover/0/fromSprintId"]]);
  const questions = validInput("clarification")["questions"] as object[];
  checkPatch("clarification", { questions: [{ ...questions[0], options: ["a", "b"] }, { ...questions[1], options: undefined }] },
    [["CLARIFICATION.OPTIONS_NOT_ALLOWED", "/questions/0/options"], ["CLARIFICATION.CHOICE_NEEDS_OPTIONS", "/questions/1/options"]]);
});

it("rejects invalid native resume state, inverted intervals and mismatched recovery provenance", () => {
  checkPatch("context-handoff", { strategy: "native_resume", coveredRuns: [{ from: 2, to: 1 }], updatedAt: "2000-01-01T00:00:00Z" }, [
    ["HANDOFF.SUMMARY_UNEXPECTED", "/summary"], ["HANDOFF.NATIVE_THREAD_MISSING", "/target/providerThreadId"],
    ["HANDOFF.INTERVAL_INVERTED", "/coveredRuns/0"], ["HANDOFF.TIMESTAMPS_INVERTED", "/updatedAt"],
  ]);
  for (const [verification, provenance] of [["plan_window_rollover", "upstream_probe"], ["post_reset_probe", "local_plan_limit"]]) {
    checkPatch("provider-quota-recovered", { verification, provenance }, [["QUOTA_RECOVERED.VERIFICATION_PROVENANCE_MISMATCH", "/verification"]]);
  }
});

it("rejects unusable governance overrides, invalid floors and inconsistent reset credits", () => {
  checkPatch("autonomy-policy", { actionAssignments: [{ actionKey: "tool:read" }], documentOverrides: [{ documentType: "design" }] },
    [["POLICY.EMPTY_ASSIGNMENT", "/actionAssignments/0"], ["POLICY.EMPTY_ASSIGNMENT", "/documentOverrides/0"]]);
  const descriptors = validInput("action-catalog")["descriptors"] as object[];
  descriptors[0] = { ...descriptors[0], escalatable: false, shippedMinAutonomy: 101 };
  checkPatch("action-catalog", { descriptors }, [["CATALOG.ALWAYS_HUMAN_NOT_ESCALATABLE", "/descriptors/0/shippedMinAutonomy"]]);
  const credits = validInput("server-provider-usage-limits")["resetCredits"] as object;
  checkPatch("server-provider-usage-limits", { resetCredits: { ...credits, available: 3 } }, [["USAGE.RESET_CREDITS_MISMATCH", "/resetCredits/available"]]);
});

it("reports duplicate hello fields, self-causation and over-budget event payloads", () => {
  checkPatch("ipc-client-hello", { encodings: ["json", "json"], requiredCapabilities: ["rpc.read", "rpc.read"] },
    [["IPC.HELLO.DUPLICATE_ENCODING", "/encodings"], ["IPC.HELLO.DUPLICATE_CAPABILITY", "/requiredCapabilities"]]);
  checkPatch("event-envelope", { causationId: validInput("event-envelope")["eventId"], payload: { text: "a".repeat(262_144) } },
    [["EVENT.SELF_CAUSATION", "/causationId"], ["EVENT.PAYLOAD_TOO_LARGE", "/payload"]]);
  checkPatch("event-envelope", { payload: { value: Infinity } }, [["EVENT.PAYLOAD_NOT_JSON", "/payload"]]);
});

it("reports the missing parent revision through the public envelope validator", async () => {
  const { validateDocumentEnvelope } = await import("../src/documents/validate-document.js");
  const input = validInput("document-envelope");
  delete input["parentRevision"];
  input["revision"] = 2;
  const result = validateDocumentEnvelope(input);
  expect(result.ok ? [] : result.violations).toContainEqual(expect.objectContaining({
    code: "DOCUMENT.PARENT_REVISION_MISSING", pointer: "/parentRevision",
  }));
});

it("retains distinct same-pointer diagnostics in stable message order", async () => {
  const { z } = await import("zod");
  const schema = z.string().superRefine((_value, ctx) => {
    for (const message of ["later", "earlier"]) ctx.addIssue({ code: "custom", message });
  });
  expect(validateWith(schema, "input")).toEqual({ ok: false, violations: ["earlier", "later"].map(message => ({
    code: "SEMANTIC.CUSTOM", repairable: true, pointer: "", message,
  })) });
});

it("rejects non-JSON values before emitting a canonical digest", async () => {
  const { contentDigest } = await import("../src/index.js");
  expect(() => contentDigest({ value: 1n })).toThrow("unsupported value of type bigint");
});
