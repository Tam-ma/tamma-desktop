import { describe, expect, it } from "vitest";
import { DEFAULT_CONFIG } from "../config/studio";
import type { StoredEvent } from "../ipc/types";
import { applyStoredEvents } from "./projection";
import { initialDaemonState } from "./reducer";
import { fmtCost, modelBreakdown, sanitizeOverrides, summarize, trend } from "../usage/model";

function timeline() {
  const state = initialDaemonState();
  let sequence = 0;
  function append(type: string, payload: Record<string, unknown>, correlation = "request") {
    const seq = String(++sequence);
    const event: StoredEvent = { type, seq, payload, tags: [], event_id: "event-" + seq,
      schema_version: 1, correlation_id: correlation, recorded_at: "2026-01-01T00:00:00Z" };
    applyStoredEvents(state, [event], false, []);
  }
  return { state, append };
}

describe("stored event consumers", () => {
  it("joins a routing evaluation to its actual provider usage, keeping unrelated evaluations unchanged", () => {
    const { state, append } = timeline();
    const answers = { confidence: { type: "score", score: 0.75, confidence: 0.9, probabilities: { high: 0.9, invalid: "x" } },
      verdict: { type: "choice", choice: "small", confidence: 0.8, probabilities: { small: 0.8, invalid: null } },
      level: { type: "noul", noul: 3 }, bad: { type: "choice", choice: null }, other: { type: "unknown" } };
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3", answers });
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P1" });
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" }, "other");
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", actualModel: "actual", model: "fallback",
      resolvedModel: "actual", modelSource: "reported", why_this_model: "Available", usage: { input_tokens: 5, output_tokens: 2, reasoning_tokens: 3,
        cached_input_tokens: 4, cache_write_input_tokens: 1, cost_usd: 0.001 } });
    expect(state.usage.at(-1)).toMatchObject({ provider: "local", account: "local:test", model: "actual", input: 5,
      output: 5, cacheRead: 4, cacheWrite: 1, reportedUsd: 0.001 });
    expect(state.decisionEvaluations.map(d => d.outcome)).toEqual([{ actualModel: "actual", whyThisModel: "Available" }, undefined, undefined]);
    expect(state.decisionEvaluations[0]?.answers).toEqual({
      confidence: { type: "score", score: 0.75, confidence: 0.9, probabilities: { high: 0.9 } },
      verdict: { type: "choice", choice: "small", confidence: 0.8, probabilities: { small: 0.8 } }, level: { type: "noul", noul: 3 },
    });
  });

  it("treats an older event's actualModel, which carries no modelSource, as unknown", () => {
    const { state, append } = timeline();
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
    append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { selected_model: "selected" });
    // Before modelSource existed, actualModel held the resolved model from any source; normalize to unknown.
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", model: "selected", actualModel: "account-default",
      usage: {} });
    expect(state.usage.at(-1)).toMatchObject({ model: "unknown" });
    expect(state.decisionEvaluations[0]?.outcome).toEqual({ selectedModel: "selected" });
  });

  it("records a selection as the selected model, not as the model that ran", () => {
    const { state, append } = timeline();
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
    append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { selected_model: "selected" });
    expect(state.decisionEvaluations[0]?.outcome).toEqual({ selectedModel: "selected" });
  });

  it("prices usage by the resolved model but never fills the actual model from the requested or resolved one", () => {
    const { state, append } = timeline();
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", model: "requested",
      resolvedModel: "account-default", modelSource: "account_default", why_this_model: "Available", usage: {} });
    expect(state.usage.at(-1)).toMatchObject({ model: "unknown" });
    expect(state.decisionEvaluations[0]?.outcome).toEqual({ whyThisModel: "Available" });
  });

  it("keeps a selection's model apart from the model the tool reported", () => {
    const { state, append } = timeline();
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
    append("PROVIDER_FAILOVER.SELECT.SUCCEEDED", { selected_model: "selected" });
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", model: "selected", actualModel: "reported",
      resolvedModel: "reported", modelSource: "reported", usage: {} });
    expect(state.usage.at(-1)).toMatchObject({ model: "reported" });
    expect(state.decisionEvaluations[0]?.outcome).toEqual({ selectedModel: "selected", actualModel: "reported" });
  });

  it("prices usage by the reported model when the tool ran another model than Tamma asked for", () => {
    const { state, append } = timeline();
    append("DECISION.EVALUATE.COMPLETED", { point_id: "P3" });
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", model: "sonnet", requestedModel: "sonnet",
      resolvedModel: "claude-sonnet-4-5", resolvedModelSource: "selected", actualModel: "claude-opus-4-1",
      modelSource: "reported", usage: {} });
    expect(state.usage.at(-1)).toMatchObject({ model: "claude-opus-4-1" });
    expect(state.decisionEvaluations[0]?.outcome).toEqual({ actualModel: "claude-opus-4-1" });
  });

  it("groups a turn with no known model under the unknown label", () => {
    const { state, append } = timeline();
    // Nothing reported, nothing requested and nothing resolved: no model is named.
    append("PROVIDER_RUN.FINISH.SUCCEEDED", { accountId: "local:test", resolvedModelSource: "unresolved",
      modelSource: "unresolved", usage: {} });
    expect(state.usage.at(-1)).toMatchObject({ model: "unknown" });
  });

  it("renders a proposed change only once and retains the valid entries in its diff", () => {
    const { state, append } = timeline();
    const proposal = { proposalId: "proposal", config: DEFAULT_CONFIG, changes: [
      null, { path: "", after: "x" }, { path: "autonomy", before: 20, after: 45 }, { path: "optional" },
    ] };
    append("CONFIG.PROPOSAL.PUBLISHED", proposal);
    append("CONFIG.PROPOSAL.PUBLISHED", { ...proposal, summary: "Duplicate" });
    expect(state.proposals).toMatchObject([{ id: "proposal", summary: "Tamma proposed a settings change", status: "pending", changes: [
      { path: "autonomy", before: "20", after: "45" }, { path: "optional", before: "", after: "" },
    ] }]);
  });

  it("updates the synchronized issue in place as its source changes priority and status", () => {
    const { state, append } = timeline();
    append("TASK.ISSUE.SYNCED", { taskId: "task", title: "Check build", priority: "other", source: "other" });
    expect(state.tasks).toMatchObject([{ priority: "none", source: "linear", status: "todo" }]);
    append("TASK.ISSUE.SYNCED", { taskId: "task", title: "Build checked", status: "done", source: "jira", labels: ["release"] });
    expect(state.tasks).toMatchObject([{ id: "task", title: "Build checked", status: "done", source: "jira", labels: ["release"] }]);
  });

  it("shows accepted findings exactly once beside the verification result", () => {
    const { state, append } = timeline();
    const payload = { workflow_id: "workflow", project_id: "project", passed: true, acceptances: [
      { finding_id: "one", accepted_by: "Reviewer", reason: "Expected" }, { finding_id: "two", accepted_by: "Reviewer" }, { finding_id: "missing" },
    ] };
    append("WORKFLOW.VISUAL_VERIFY.COMPLETED", payload);
    append("WORKFLOW.VISUAL_VERIFY.COMPLETED", payload);
    expect(state.subThreads[0]?.lines.map(l => [l.who, l.text])).toEqual([
      ["tool", "App screens passed visual checks."], ["user", "Accepted one by Reviewer: Expected"], ["user", "Accepted two by Reviewer"],
    ]);
  });

  it("delivers the finished turn's reply to the corresponding intervention and receipt", () => {
    const { state, append } = timeline();
    state.threads["project"] = [{ kind: "intervention", id: "iv-steer", subThreadId: "sub", agent: "coder", userText: "Continue",
      agentReply: "", at: 0, silent: true, orcTokens: 0 }];
    append("PROVIDER_RUN.TURN.STREAMED", { event: { type: "steer_delivered", message_id: "steer" } });
    expect(state.steerReceipts["steer"]).toEqual({});
    append("PROVIDER_RUN.TURN.STREAMED", { event: { type: "turn_finished", consumed_steers: ["steer"], result: { output: "Continuing" } } });
    expect(state.steerReceipts["steer"]).toEqual({ reply: "Continuing" });
    expect(state.threads["project"][0]).toMatchObject({ agentReply: "Continuing" });
  });
});

describe("replaying project history", () => {
  it("delivers a completion to the project that owns its review even with another project selected", () => {
    const { state, append } = timeline();
    state.activeProjectId = "elsewhere";
    append("SUBTHREAD.SPAWN.RECORDED", { subThreadId: "unrelated", projectId: "elsewhere", workflowId: "other" });
    append("DOCUMENT.PRODUCE.RECORDED", { workflow_id: "run", projectId: "home", document_type: "review" });
    append("WORKFLOW.COMPLETION.CHECKED", { workflow_id: "run", verdict: "not_finished",
      checks: [null, { ok: true }, { id: "tests", ok: false }],
      asked_items: [{ text: "Repair", done: false }, { text: "Build", done: true }, { text: 1 }],
      next_step: { label: "Rerun", action: "rerun_tests", command: "test" } });
    expect(state.threads["home"]?.at(-1)).toMatchObject({ kind: "completion", projectId: "home",
      missingItems: ["Repair"], checks: [{ id: "tests", ok: false, reason: "" }],
      nextStep: { label: "Rerun", action: "rerun_tests", command: "test" } });
    expect(state.threads["elsewhere"] ?? []).toEqual([]);
  });

  it("uses the project from the decision card when no thread names the completed run", () => {
    const { state, append } = timeline();
    append("LAWH.DECISION.PUBLISHED", { decisionId: "decision", title: "Choose", projectId: "home", workflowId: "workflow" });
    append("WORKFLOW.COMPLETION.CHECKED", { workflow_id: "workflow", verdict: "all_done" });
    expect(state.threads["home"]?.at(-1)).toMatchObject({ kind: "completion", projectId: "home", verdict: "all_done" });
  });

  it("uses a known subthread to place a resumed run, clears its failure and refreshes the review version", () => {
    const { state, append } = timeline();
    append("SUBTHREAD.SPAWN.RECORDED", { subThreadId: "sub", projectId: "home", workflowId: "run", status: "error",
      agent: "Tamma AI", failure: { message: "Internal reason", code: "UNKNOWN" } });
    expect(state.subThreads[0]?.failure?.message).toBe("Needs attention");
    append("WORKFLOW.RUN.RESUMED", { workflow_id: "run" });
    expect(state.workflowRuns["run"]).toMatchObject({ status: "running", projectId: "home" });
    expect(state.subThreads[0]?.status).toBe("running");
    expect(state.subThreads[0]?.failure).toBeUndefined();
    append("DOCUMENT.PRODUCE.RECORDED", { workflow_id: "run", document_type: "review" });
    expect(state.threads["home"]?.at(-1)).toMatchObject({ kind: "review", reviewKind: "diff", version: "event-3" });
    append("WORKFLOW.STAGE.COMPLETED", { workflow_id: "run", stage_id: "diff_review" });
    expect(state.threads["home"]?.filter(row => row.kind === "review")).toMatchObject([{ version: "event-4" }]);
  });

  it("preserves valid step labels and document revisions when an older decision is republished", () => {
    const { state, append } = timeline();
    const decision = { decisionId: "decision", projectId: "home", title: "Accept the updated UX spec (version 3)" };
    append("LAWH.DECISION.PUBLISHED", { ...decision, stepTitles: { "  setup ": " Prepare  ", "": "skip", empty: " ", invalid: 5 } });
    expect(state.decisions[0]).toMatchObject({ title: "Accept the updated UX spec (version 3)", stepTitles: { setup: "Prepare" } });
    append("LAWH.DECISION.PUBLISHED", { ...decision, title: "Accept the updated checklist (version 1)", stepTitles: { empty: "  " } });
    expect(state.decisions).toMatchObject([{ title: "Accept the checklist", stepTitles: { setup: "Prepare" } }]);
  });

  it("replaces an existing checkpoint on capture and restores only that worktree's checkpoint", () => {
    const { state, append } = timeline();
    const cp = { checkpoint_id: "one", worktree_id: "worktree", turn_id: "3" };
    append("CHECKPOINT.CAPTURE.SUCCEEDED", cp);
    append("CHECKPOINT.CAPTURE.SUCCEEDED", { ...cp, checkpoint_id: "two" });
    append("CHECKPOINT.CAPTURE.SUCCEEDED", { ...cp, label: "User label", attribution: { status: "dirty" } });
    append("CHECKPOINT.RESTORE.SUCCEEDED", { checkpoint_id: "one" });
    expect(state.checkpoints).toMatchObject([
      { id: "one", state: "restored", label: "User label", attributionClean: false },
      { id: "two", state: "sealed", label: "Turn 3", attributionClean: true },
    ]);
  });

  it("rejects missing generations and invalid autonomy values before displaying a policy change", () => {
    const { state, append } = timeline();
    for (const value of [69, 101, 81.5, null]) append("POLICY.AUTONOMY.CHANGED", { policyGeneration: 1, value });
    append("POLICY.AUTONOMY.CHANGED", { value: 82 });
    expect(state.policyHistory).toEqual([]);
    const before = state.autonomy;
    append("POLICY.AUTONOMY.CHANGED", { policyGeneration: 2, value: 70 });
    append("POLICY.AUTONOMY.CHANGED", { policyGeneration: 3, value: 100, previous: 70, changedBy: "owner", surface: "mobile" });
    expect(state.policyHistory).toMatchObject([{ old: before, new: 70, actor: "you", surface: "desktop" },
      { old: 70, new: 100, actor: "owner", surface: "mobile" }]);
    expect(state.autonomy).toBe(100);
  });

  it("shows a valid plan cap and removes the subscription badge after billing changes", () => {
    const { state, append } = timeline();
    const account = { accountId: "account", vendor: "Vendor" };
    append("PROVIDER.QUOTA.UPDATED", { ...account, billing: "subscription", planCap: { used: 3, cap: 10 } });
    expect(state.accounts[0]).toMatchObject({ subscriptionCompany: "Vendor", planCap: { used: 3, cap: 10, unit: "requests" } });
    append("PROVIDER.QUOTA.UPDATED", { ...account, billing: "api", planCap: { used: 5, cap: 0 } });
    expect(state.accounts[0]?.subscriptionCompany).toBeUndefined();
    expect(state.accounts[0]?.planCap).toEqual({ used: 3, cap: 10, unit: "requests" });
    append("PROVIDER.QUOTA.EXHAUSTED", account);
    append("PROVIDER.QUOTA.RECOVERED", account);
    expect(state.accounts[0]?.status).toBe("standby");
  });

  it("updates sub-thread role on THREAD.ROLE.UPDATED and authoritative status changes", () => {
    const { state, append } = timeline();
    append("SUBTHREAD.SPAWN.RECORDED", {
      subThreadId: "child-1",
      projectId: "proj-1",
      agent: "architect",
      title: "Audit plan",
      status: "running",
    });
    expect(state.subThreads[0]).toMatchObject({ id: "child-1", agent: "architect", status: "running" });

    // Rerouted before/at dispatch via THREAD.ROLE.UPDATED, then running & completed.
    append("THREAD.ROLE.UPDATED", {
      threadId: "child-1",
      projectId: "proj-1",
      persona: "auditor",
      previousRole: "architect",
      role: "tester",
    });
    expect(state.subThreads[0]).toMatchObject({ id: "child-1", agent: "tester", status: "running" });

    append("SUBTHREAD.STATUS.CHANGED", {
      subThreadId: "child-1",
      projectId: "proj-1",
      agent: "tester",
      status: "running",
    });
    append("SUBTHREAD.STATUS.CHANGED", {
      subThreadId: "child-1",
      projectId: "proj-1",
      agent: "tester",
      status: "done",
    });
    expect(state.subThreads[0]).toMatchObject({ id: "child-1", agent: "tester", status: "done" });

    // Even if only SUBTHREAD.STATUS.CHANGED carries the updated agent, it updates in place.
    append("SUBTHREAD.STATUS.CHANGED", {
      subThreadId: "child-1",
      projectId: "proj-1",
      agent: "reviewer",
      status: "done",
    });
    expect(state.subThreads[0]).toMatchObject({ id: "child-1", agent: "reviewer", status: "done" });
  });

  it("keeps a resumed turn whose session totals were lost at cost unknown, never $0.00", () => {
    const { state, append } = timeline();
    append("PROVIDER_RUN.FINISH.FAILED", {
      accountId: "claude:work",
      model: "claude-haiku-4-5",
      actualModel: "claude-haiku-4-5",
      modelSource: "reported",
      usage: { input_tokens: 0, output_tokens: 0 },
      costMicros: null,
      costSource: "unpriced",
      costBasis: "estimated",
      costNotes: ["session_baseline_unknown"],
    });
    expect(state.usage.at(-1)).toMatchObject({ storedCostUsd: null, costSource: "unpriced" });
    const summary = summarize(state.usage);
    expect(summary.hasKnownCost).toBe(false);
    expect(fmtCost(summary.cost.total, summary)).toBe("unknown");
  });

  it("groups unresolved provider finishes under unknown instead of the requested model", () => {
    const { state, append } = timeline();
    append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      model: "opus",
      requestedModel: "opus",
      resolvedModel: "claude-opus-5-5",
      resolvedModelSource: "selected",
      modelSource: "unresolved",
      usage: { input_tokens: 100, output_tokens: 20 },
    });
    expect(state.usage.at(-1)).toMatchObject({ model: "unknown" });
  });

  it("records visual_verify sub-threads with executor tamma rather than tester", () => {
    const { state, append } = timeline();
    append("WORKFLOW.VISUAL_VERIFY.COMPLETED", {
      workflow_id: "wf-vv",
      project_id: "proj-1",
      stage_id: "visual_verify",
      passed: false,
      skipped: true,
      skip_reason: "headless",
      executor: "tamma",
    });
    expect(state.subThreads[0]).toMatchObject({
      id: "wf-vv:visual_verify",
      agent: "tamma",
      status: "done",
    });

    // Even without an explicit executor field, WORKFLOW_STAGE_META defaults visual_verify to tamma.
    append("WORKFLOW.VISUAL_VERIFY.COMPLETED", {
      workflow_id: "wf-vv-2",
      project_id: "proj-1",
      stage_id: "visual_verify",
      passed: true,
      skipped: false,
    });
    expect(state.subThreads[1]).toMatchObject({
      id: "wf-vv-2:visual_verify",
      agent: "tamma",
      status: "done",
    });
  });

  it("uses stored per-model harness costs for Usage summary, trend, and breakdown without re-pricing", () => {
    const { state, append } = timeline();
    append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      model: "claude-sonnet-4-5",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 5150,
      costUsd: "0.005150",
      costSource: "model_priced",
      tokenBreakdown: "per_model",
      usage: { input_tokens: 0, output_tokens: 1010 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 10 }, cost_micros: 150, cost_usd: "0.000150", cost_source: "model_priced" },
        { model: "claude-haiku-4-5", usage: { input_tokens: 0, output_tokens: 1000 }, cost_micros: 5000, cost_usd: "0.005000", cost_source: "model_priced" },
      ],
    });
    const now = Date.parse("2026-01-01T00:30:00Z");
    const sum = summarize(state.usage);
    expect(sum.turns).toBe(1);
    expect(sum.tokens.output).toBe(1010);
    expect(sum.cost.total).toBeCloseTo(0.00515, 6);
    expect(sum.unpricedModels).toEqual([]);
    expect(sum.incompletePricing).toBe(false);

    const rows = modelBreakdown(state.usage);
    expect(rows).toHaveLength(2);
    expect(rows.find((r) => r.model === "claude-haiku-4-5")?.cost).toBeCloseTo(0.005, 6);
    expect(rows.find((r) => r.model === "claude-sonnet-4-5")?.cost).toBeCloseTo(0.00015, 6);

    const pts = trend(state.usage, "24h", now);
    expect(pts.reduce((a, b) => a + b.cost, 0)).toBeCloseTo(0.00515, 6);
  });

  it("normalizes all legacy non-reported modelSource values to unknown and surfaces incomplete pricing", () => {
    const { state, append } = timeline();
    for (const modelSource of [undefined, "selected", "catalog", "account_default", "unresolved"]) {
      append("PROVIDER_RUN.FINISH.SUCCEEDED", {
        accountId: "claude:work",
        model: "opus",
        resolvedModel: "claude-opus-5-5",
        ...(modelSource !== undefined ? { modelSource } : {}),
        usage: { input_tokens: 10, output_tokens: 5 },
      });
      expect(state.usage.at(-1)?.model).toBe("unknown");
    }

    // Mixed turn with an unpriced helper preserves priced primary and flags incompletePricing.
    const t2 = timeline();
    t2.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 150,
      costSource: "model_priced",
      costNotes: ["price_unknown", "incomplete_pricing"],
      usage: { input_tokens: 0, output_tokens: 1010 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 10 }, cost_micros: 150, cost_source: "model_priced" },
        { model: "custom-helper", usage: { input_tokens: 0, output_tokens: 1000 }, cost_micros: null, cost_source: "unpriced" },
      ],
    });
    const s = summarize(t2.state.usage);
    expect(s.cost.total).toBeCloseTo(0.00015, 6);
    expect(s.incompletePricing).toBe(true);
    expect(s.unpricedModels).toEqual(["custom-helper"]);
  });

  it("keeps unattributed residual usage as its own unknown entry matching authoritative turn totals", () => {
    // 1. Daemon-emitted explicit unknown entry for 1,000 unattributed output tokens + 10 Sonnet.
    const t1 = timeline();
    t1.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 150,
      costSource: "model_priced",
      costNotes: ["price_unknown", "incomplete_pricing"],
      usage: { input_tokens: 0, output_tokens: 1010 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 10 }, cost_micros: 150, cost_source: "model_priced" },
        { model: "unknown", usage: { input_tokens: 0, output_tokens: 1000 }, cost_micros: null, cost_source: "unpriced" },
      ],
    });
    const s1 = summarize(t1.state.usage);
    expect(s1.turns).toBe(1);
    expect(s1.tokens.output).toBe(1010);
    expect(s1.cost.total).toBeCloseTo(0.00015, 6);
    expect(s1.incompletePricing).toBe(true);
    expect(s1.unpricedModels).toEqual(["unknown"]);
    const rows1 = modelBreakdown(t1.state.usage);
    expect(rows1.find((r) => r.model === "unknown")?.hasKnownCost).toBe(false);

    // 2. Partial event where `modelUsage` omitted the 1,000 unattributed tokens and turn cost
    //    is authoritative ($0.01515): Desktop synthesizes the `"unknown"` residual row so tokens
    //    and cost match the authoritative turn total.
    const t2 = timeline();
    t2.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 15150,
      costSource: "model_priced",
      usage: { input_tokens: 0, output_tokens: 1010 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 10 }, cost_micros: 150, cost_source: "model_priced" },
      ],
    });
    const s2 = summarize(t2.state.usage);
    expect(s2.turns).toBe(1);
    expect(s2.tokens.output).toBe(1010);
    expect(s2.cost.total).toBeCloseTo(0.01515, 6);
    expect(t2.state.usage.find((r) => r.model === "unknown")?.output).toBe(1000);

    // 3. Failed API attempt carrying spent usage & cost also records in live Desktop usage.
    const t3 = timeline();
    t3.append("PROVIDER_RUN.FINISH.FAILED", {
      accountId: "claude:api",
      model: "claude-haiku-4-5",
      modelSource: "unresolved",
      costMicros: 22000,
      costSource: "model_priced",
      usage: { input_tokens: 12000, output_tokens: 2000 },
    });
    const s3 = summarize(t3.state.usage);
    expect(s3.turns).toBe(1);
    expect(s3.tokens.total).toBe(14000);
    expect(s3.cost.total).toBeCloseTo(0.022, 6);
  });

  it("uses the single authoritative turn total on split mismatch, ignores custom rates on reported turns, and keeps Jev reported model", () => {
    // P1-1: reported $0.42 turn with disagreeing entries ($0.30 + $0.20 = $0.50) uses $0.42 in
    // Desktop totals and trend, keeps per-model entries as reported, and flags splitMismatch.
    const t1 = timeline();
    t1.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 420_000,
      costSource: "provider_reported",
      costNotes: ["split_mismatch"],
      usage: { input_tokens: 0, output_tokens: 1100 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 100 }, cost_micros: 300_000, cost_source: "provider_reported" },
        { model: "claude-haiku-4-5", usage: { input_tokens: 0, output_tokens: 1000 }, cost_micros: 200_000, cost_source: "provider_reported" },
      ],
    });
    const s1 = summarize(t1.state.usage);
    expect(s1.turns).toBe(1);
    expect(s1.cost.total).toBeCloseTo(0.42, 6);
    expect(s1.cost.other).toBeCloseTo(0.42, 6);
    expect(s1.splitMismatch).toBe(true);
    const pts1 = trend(t1.state.usage, "24h", t1.state.usage[0]!.at);
    expect(pts1.at(-1)!.cost).toBeCloseTo(0.42, 6);
    const rows1 = modelBreakdown(t1.state.usage);
    expect(rows1.find((r) => r.model === "claude-sonnet-4-5")?.cost).toBeCloseTo(0.3, 6);
    expect(rows1.find((r) => r.model === "claude-haiku-4-5")?.cost).toBeCloseTo(0.2, 6);

    // P1-2: custom rate on an unpriced helper inside a $0.42 provider-reported turn leaves total $0.42.
    const t2 = timeline();
    t2.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "claude:work",
      actualModel: "claude-sonnet-4-5",
      modelSource: "reported",
      costMicros: 420_000,
      costSource: "provider_reported",
      costNotes: ["split_mismatch"],
      usage: { input_tokens: 0, output_tokens: 1010 },
      modelUsage: [
        { model: "claude-sonnet-4-5", usage: { input_tokens: 0, output_tokens: 10 }, cost_micros: 300_000, cost_source: "provider_reported" },
        { model: "custom-helper", usage: { input_tokens: 0, output_tokens: 1000 }, cost_micros: null, cost_source: "unpriced" },
      ],
    });
    const overrides = sanitizeOverrides({ "custom-helper": { inputPerM: 10, outputPerM: 10_000 } });
    const s2 = summarize(t2.state.usage, overrides);
    expect(s2.cost.total).toBeCloseTo(0.42, 6);
    expect(s2.splitMismatch).toBe(true);
    const rows2 = modelBreakdown(t2.state.usage, overrides);
    expect(rows2.find((r) => r.model === "custom-helper")?.hasKnownCost).toBe(false);

    // P1-6: Jev finish event built from TurnUsageRecord projects jev-1.14.0 (not unknown).
    const t3 = timeline();
    t3.append("PROVIDER_RUN.FINISH.SUCCEEDED", {
      accountId: "TypeSafe/Jev",
      role: "decisions",
      model: "jev-1.14.0",
      actualModel: "jev-1.14.0",
      modelSource: "reported",
      costMicros: 11,
      costSource: "model_priced",
      usage: { input_tokens: 250, output_tokens: 0, cost_usd: 0.0000105 },
    });
    expect(t3.state.usage[0]?.model).toBe("jev-1.14.0");
  });
});
