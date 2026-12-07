/**
 * Wave 10B pure-model tests: policy dial, redaction, Lawh frame planning,
 * connectors / publishing flow, document lineage, handoff summaries and
 * first-run discovery. Credential-shaped fixtures are assembled at runtime
 * so this file never contains a literal token prefix.
 */
import { describe, expect, it } from "vitest";
import { DOCUMENT_TYPES } from "@tamma/document-contracts";
import { CONNECTOR_KINDS, containsSecrets, destinationCapability, flowReduce, healthOf, INITIAL_FLOW, normalizeAccounts, normalizeDocuments, normalizeMerge, normalizeStacks, renderPreview, stackResumable } from "./connectors/model";
import { DemoConnectors } from "../test/fixtures/demo-connectors";
import { demoSnapshot } from "../test/fixtures/demo-data";
import { contentOrigin, lawhLang, lawhMode, mediaUrl, planFrame } from "./lawh/frame";
import { exportMarkdown, generations, normalizeLineage, typeCoverage } from "./lineage/model";
import { affectedWorkflows, effectSummary, nextUnlock, stepDial, ticksFor } from "./policy/dial";
import { REDACTED, redactSecrets, redactValue } from "./redact";
import { normalizeHandoff, switchKind, timeline } from "./usage/handoff";
import { cliItems, daemonItem, toolDetections, loadProgress, repoItems, resumeStep, saveProgress, WELCOME_STORAGE_KEY } from "./welcome/discovery";

const fakeToken = (prefix: string[]) => `${prefix.join("-")}-${"A1b2C3d4E5".repeat(3)}`;

describe("policy dial (D6-2)", () => {
  const catalog = [
    { actionClass: "review.accept", label: "Accept review", at: 75 },
    { actionClass: "deps.bump", label: "Bump deps", at: 85 },
    { actionClass: "pr.merge", label: "Merge PR", at: 95 },
    { actionClass: "deploy.prod", label: "Deploy prod", at: null },
  ];

  it("ticks and the effect summary come from one read model and agree", () => {
    for (const v of [0, 70, 75, 84, 85, 100]) {
      const s = effectSummary(catalog, v);
      const reached = ticksFor(catalog, v).filter((t) => t.reached).flatMap((t) => t.labels);
      expect(s.auto).toEqual(reached);
      expect(s.floor).toEqual(["Deploy prod"]);
      expect(s.auto).not.toContain("Deploy prod");
    }
    expect(effectSummary(catalog, 0).auto).toEqual([]);
    expect(ticksFor(catalog, 0).map((t) => t.pos)).toEqual([75, 85, 95]);
    expect(nextUnlock(catalog, 80)).toEqual({ at: 85, labels: ["Bump deps"] });
    expect(nextUnlock(catalog, 100)).toBeNull();
  });

  it("is honest when the catalog is unavailable", () => {
    expect(effectSummary([], 80).unavailable).toBe(true);
  });

  it("clamps keyboard steps to 0–100 with Shift ±5", () => {
    expect(stepDial(98, "ArrowUp", true)).toBe(100);
    expect(stepDial(2, "ArrowDown", true)).toBe(0);
    expect(stepDial(0, "ArrowDown", false)).toBe(0);
    expect(stepDial(80, "Home", false)).toBe(0);
    expect(stepDial(80, "ArrowRight", false)).toBe(81);
    expect(stepDial(80, "x", false)).toBeNull();
  });

  it("names exactly the running workflows that re-read policy at their next gate", () => {
    const names = affectedWorkflows(demoSnapshot().projects);
    expect(names.length).toBeGreaterThan(0);
    for (const p of demoSnapshot().projects.filter((x) => names.includes(x.name))) expect(["running", "waiting_decision"]).toContain(p.status);
  });
});

describe("redaction (D6-1 AC4 / D6-4 AC7)", () => {
  it("masks credential-shaped runs and Bearer tokens in linear time", () => {
    const tok = fakeToken(["sk", "ant"]);
    expect(redactSecrets(`key=${tok} ok`)).toBe(`key=${REDACTED} ok`);
    expect(redactSecrets(`Authorization: Bearer ${"x".repeat(20)}`)).toBe(`Authorization: Bearer ${REDACTED}`);
    const big = " ".repeat(200_000) + "end";
    const t0 = performance.now();
    expect(redactSecrets(big)).toBe(big);
    expect(performance.now() - t0).toBeLessThan(1000);
  });

  it("never renders native session ids or secret fields", () => {
    const out = JSON.stringify(redactValue({ target_native_thread_id: "native-thread-123", token: "abc", nested: [{ session_id: "s-1", note: fakeToken(["sk", "proj"]) }] }));
    expect(out).not.toContain("native-thread-123");
    expect(out).not.toContain("s-1");
    expect(out).not.toContain("abc");
    expect(out).toContain("[session kept private]");
  });
});

const DEMO_CONTENT_ORIGIN = "https://content.lawh.example.invalid";

describe("Lawh frame integration (@tamma/lawh-viewer)", () => {
  it("builds allow-scripts-only frames pinned to the exact content origin", () => {
    const plan = planFrame(`${DEMO_CONTENT_ORIGIN}/v/tamma/x/index.html`, DEMO_CONTENT_ORIGIN, "Decision");
    expect(plan.ok).toBe(true);
    if (plan.ok) {
      expect(plan.attrs.sandbox).toBe("allow-scripts");
      expect(plan.attrs.referrerpolicy).toBe("no-referrer");
    }
    expect(planFrame("https://evil.example.invalid/x", DEMO_CONTENT_ORIGIN, "t")).toEqual({ ok: false, reason: "origin_mismatch" });
    expect(planFrame(`http://content.lawh.example.invalid/x`, DEMO_CONTENT_ORIGIN, "t")).toEqual({ ok: false, reason: "origin_mismatch" });
    expect(planFrame(null, DEMO_CONTENT_ORIGIN, "t")).toEqual({ ok: false, reason: "no_content" });
    expect(planFrame("https://a.invalid/x", null, "t")).toEqual({ ok: false, reason: "no_origin" });
  });

  it("requires an explicitly configured HTTPS origin", () => {
    expect(contentOrigin(undefined)).toBeNull();
    expect(contentOrigin("https://content.example.invalid/path")).toBe("https://content.example.invalid");
    expect(contentOrigin("javascript:alert(1)")).toBeNull();
  });

  it("maps theme and locale onto data-lawh-mode / data-lawh-lang and media URLs stay on origin", () => {
    expect(lawhMode("light")).toBe("light");
    expect(lawhMode("high-contrast")).toBe("dark");
    expect(lawhLang("ar")).toBe("ar");
    expect(mediaUrl(`${DEMO_CONTENT_ORIGIN}/v/tamma/x/index.html`, 2)).toBe(`${DEMO_CONTENT_ORIGIN}/v/tamma/x/media/2`);
    expect(mediaUrl("http://insecure.invalid/x", 0)).toBeNull();
  });
});

describe("connectors, stacks and publishing (D8-6)", () => {
  const demo = new DemoConnectors(() => Date.UTC(2026, 10, 28));

  it("normalizes every supported connector kind with honest health", () => {
    const accounts = normalizeAccounts(demo.handle({ op: "connector_account_list" }));
    expect(new Set(accounts.map((a) => a.kind))).toEqual(new Set(CONNECTOR_KINDS));
    const expired = accounts.find((a) => a.authStatus !== "ok");
    expect(expired).toBeDefined();
    if (expired) expect(healthOf(expired, null)).not.toBe("healthy");
  });

  it("resumes an interrupted stack merge only after explicit confirmation", () => {
    const [stack] = normalizeStacks(demo.handle({ op: "stack_list" }));
    expect(stack && stackResumable(stack)).toBe(true);
    expect(() => demo.handle({ op: "stack_merge", stack_id: stack!.id, confirmed: false })).toThrow(/confirmation/i);
    const out = normalizeMerge(demo.handle({ op: "stack_merge", stack_id: stack!.id, confirmed: true }));
    expect(out.status).toBe("merged");
    expect(out.reconciled.length).toBeGreaterThan(0);
  });

  it("refuses to publish without a preview and explicit confirmation", () => {
    let f = flowReduce(INITIAL_FLOW, { type: "select", documentId: "doc-1" });
    f = flowReduce(f, { type: "publish" });
    expect(f.step).toBe("destination");
    f = flowReduce(f, { type: "destination", destination: "reading_room" });
    expect(flowReduce(f, { type: "publish" }).step).toBe("preview");
    f = flowReduce(f, { type: "confirm", confirmed: true });
    expect(flowReduce(f, { type: "publish" }).step).toBe("publishing");
    expect(flowReduce(f, { type: "fail", error: `boom ${fakeToken(["sk", "ant"])}` }).error).toBe(`boom ${REDACTED}`);
  });

  it("marks Forge unavailable with a reason (no forge publisher in tammad yet)", () => {
    const accounts = normalizeAccounts(demo.handle({ op: "connector_account_list" }));
    expect(destinationCapability("forge", accounts)).toEqual({ available: false, reasonKey: "connectors.publish.forgeUnavailable" });
    expect(destinationCapability("reading_room", accounts).available).toBe(true);
    expect(destinationCapability("linear", []).reasonKey).toBe("connectors.publish.noLinear");
  });

  it("fails closed: a document with credential-shaped content is never publishable", () => {
    const docs = normalizeDocuments(demo.handle({ op: "document_list", issue_id: "TAM-32" }));
    expect(containsSecrets(docs[0]!)).toBe(false);
    expect(containsSecrets({ ...docs[0]!, title: `x ${fakeToken(["sk", "ant"])}` })).toBe(true);
    expect(containsSecrets({ ...docs[0]!, body: { notes: [{ token: "abc" }] } })).toBe(true);
  });

  it("redacts the publication preview", () => {
    const docs = normalizeDocuments(demo.handle({ op: "document_list", issue_id: "TAM-32" }));
    const doc = { ...docs[0]!, title: `Leaked ${fakeToken(["sk", "ant"])}` };
    const text = renderPreview(doc, "linear").map((l) => l.text).join("\n");
    expect(text).toContain(REDACTED);
    expect(text).not.toContain("A1b2C3d4E5");
  });
});

describe("document lineage (D6-3)", () => {
  const demo = new DemoConnectors(() => Date.UTC(2026, 10, 28));

  it("accounts for all 17 typed document kinds in parent → child generations", () => {
    const docs = normalizeDocuments(demo.handle({ op: "document_lineage", issue_id: "TAM-32" }));
    const coverage = typeCoverage(docs);
    expect(coverage).toHaveLength(DOCUMENT_TYPES.length);
    expect(DOCUMENT_TYPES.length).toBe(17);
    const gens = generations(docs);
    expect(gens.length).toBeGreaterThan(1);
    // One node per lineage (latest revision); every type still appears.
    expect(new Set(gens.flat().map((d) => d.type)).size).toBe(17);
    expect(exportMarkdown("TAM-32", docs)).toContain("TAM-32");
  });

  it("loads revision lineage with schema version and digest", () => {
    const docs = normalizeDocuments(demo.handle({ op: "document_lineage", issue_id: "TAM-32" }));
    const plan = docs.find((d) => d.type === "plan");
    const detail = normalizeLineage(demo.handle({ op: "document_lineage", document_id: plan!.id }));
    expect(detail).not.toBeNull();
    expect(detail!.revisions.length).toBeGreaterThan(1);
    expect(detail!.document.digest).toMatch(/^sha256:/);
    expect(detail!.document.schemaVersion).toBeGreaterThan(0);
  });
});

describe("account switcher & handoff (D6-4)", () => {
  it("summarizes a ContextHandoff without exposing the native thread id", () => {
    const h = normalizeHandoff({ handoff_id: "h1", workflow_id: "w", target_instance_id: "claude-max", strategy: "summary", covered_runs: [1, 2], through_ordinal: 9, summary: `context ${fakeToken(["sk", "ant"])}`, target_native_thread_id: "native-thread-7f3a" });
    expect(h.nativeThreadRetained).toBe(true);
    expect(JSON.stringify(h)).not.toContain("native-thread-7f3a");
    expect(h.summary).toContain(REDACTED);
  });

  it("labels manual, automatic and recovered switches differently, newest first", () => {
    expect(switchKind("manual")).toBe("manual");
    expect(switchKind("exhausted")).toBe("automatic");
    expect(switchKind("recovered")).toBe("recovered");
    const t = timeline([{ id: "a", at: 1, from: "x", to: "y", reason: "exhausted", task: "" }, { id: "b", at: 2, from: "y", to: "x", reason: "recovered", task: "" }]);
    expect(t.map((x) => x.id)).toEqual(["b", "a"]);
  });
});

describe("first-run discovery (D6-1)", () => {
  it("renders explicit checking / unavailable / missing states, never fake progress", () => {
    expect(daemonItem({ phase: "connecting" } as never, null).state).toBe("checking");
    expect(repoItems([], null, null)[0]?.state).toBe("checking");
    expect(repoItems([], [], null)[0]?.state).toBe("missing");
    expect(repoItems([], null, "denied")[0]?.state).toBe("unavailable");
    expect(cliItems([], null, true).every((c) => c.state === "checking")).toBe(true);
    // Tamma unreachable: nothing was checked, so nothing is "not found".
    expect(cliItems([], null, false).every((c) => c.state === "unavailable")).toBe(true);
    expect(cliItems([], {}, false).every((c) => c.state === "unavailable")).toBe(true);
    // Checked: found with no account yet is ready; only a tool the check didn't find is missing.
    const det = (driver: string, installed: boolean) => ({
      driver, binaryName: driver, binaryPath: null, installed, version: installed ? "2.1.337" : null,
      authState: "required" as const, authMethod: null, authEmail: null, authDetail: "", loginCommand: null, checkedAtMs: 1,
    });
    const items = cliItems([], { claudeAgent: det("claudeAgent", true), codex: det("codex", false) }, false);
    expect(items.find((c) => c.id === "cli:claude")).toMatchObject({ state: "ready", detail: "v2.1.337" });
    expect(items.find((c) => c.id === "cli:codex")).toMatchObject({ state: "missing", detail: "" });
    // A program chosen by its file for an account counts where the check by name found nothing.
    const chosen = { ...det("codex", true), binaryPath: "D:\\Tools\\codex.exe" };
    const merged = toolDetections([det("claudeAgent", true), det("codex", false)], [{ driver: "codex", detection: chosen }]);
    expect(merged?.["codex"]).toBe(chosen);
    expect(toolDetections([det("codex", true)], [{ driver: "codex", detection: det("codex", false) }])?.["codex"]?.installed).toBe(true);
    expect(toolDetections([], [{ driver: "codex", detection: null }])).toBeNull();
  });

  it("resumes at the first unfinished step and remembers completion", () => {
    localStorage.clear();
    expect(resumeStep(loadProgress(localStorage))).toBe("daemon");
    saveProgress(localStorage, { done: ["daemon"], skipped: ["repos"], finished: false });
    expect(resumeStep(loadProgress(localStorage))).toBe("providers");
    saveProgress(localStorage, { done: [], skipped: [], finished: true });
    expect(loadProgress(localStorage).finished).toBe(true);
    localStorage.setItem(WELCOME_STORAGE_KEY, "{not json");
    expect(loadProgress(localStorage).finished).toBe(false);
  });
});
