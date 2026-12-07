/**
 * Benchmark defects on decision cards.
 *
 * - v0.1.39 gridcalc n=42: after "Reply and continue" on "Plan needs your answer", the locked
 *   card highlighted "Request revision" (a choice the person never saw) and dropped the reply;
 *   the card in the thread still said "Review and decide" once it was decided.
 * - v0.1.39 gridcalc n=149: the app froze with a decision card's More actions menu open. #408
 *   (in v0.1.40) stopped every dropdown from locking page scroll; this keeps it that way.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { parse } from "svelte/compiler";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { StoredEvent } from "../../ipc/types";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { applyStoredEvents } from "../../stores/projection";
import { initialDaemonState } from "../../stores/reducer";
import OrcRow from "../canvas/OrcRow.svelte";
import DecisionCard from "../lawh/DecisionCard.svelte";

afterEach(() => {
  cleanup();
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  i18n.setLocale("en");
  i18n.setExperimental([]);
  vi.restoreAllMocks();
});

let seq = 0;
function ev(type: string, payload: Record<string, unknown>): StoredEvent {
  seq += 1;
  return { seq: String(seq), event_id: `ev-${seq}`, type, schema_version: 1, recorded_at: "2026-12-05T03:30:00Z", correlation_id: "wf-plan", payload, tags: [] };
}

const QUESTION = "Which data-testid names should the sort controls use?";
const REPLY = "Use sort-asc and sort-desc.";

function publishPlanQuestion(): void {
  applyStoredEvents(daemon.state, [ev("LAWH.DECISION.PUBLISHED", {
    decisionId: "task-answer",
    projectId: "p1",
    workflowId: "wf-plan",
    source: "task",
    taskKind: "escalation",
    revision: 2,
    title: "Plan needs your answer",
    summary: `Stage plan asks: ${QUESTION} Answer it to run the stage again, or reject.`,
    subject: { kind: "lifecycle", evidence: { question: QUESTION } },
    options: [{ id: "request_revision", label: "Request revision" }, { id: "reject", label: "Reject" }],
  })], false, []);
}

/** The daemon's answer to `task.respond`: the task, resolved, with the person's response. */
const resolvedTask = {
  task: {
    task_id: "task-answer",
    kind: "escalation",
    state: "resolved",
    revision: 3,
    title: "Plan needs your answer",
    summary: `Stage plan asks: ${QUESTION} Answer it to run the stage again, or reject.`,
    workflow_id: "wf-plan",
    project_id: "p1",
    subject: { kind: "lifecycle", evidence: { question: QUESTION } },
    response: { decision: "request_revision", feedback: REPLY, by: "local-uid:501" },
  },
};

async function replyAndLock(): Promise<void> {
  vi.spyOn(daemon, "request").mockResolvedValue(resolvedTask);
  const { unmount } = render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
  await fireEvent.click(screen.getByRole("button", { name: i18n.t("decision.escalation.reply") }));
  await fireEvent.input(screen.getByRole("textbox", { name: i18n.t("decision.escalation.answer") }), { target: { value: REPLY } });
  await fireEvent.click(screen.getByRole("button", { name: i18n.t("decision.escalation.send") }));
  await waitFor(() => expect(daemon.state.decisions[0]?.status).toBe("decided"));
  unmount();
}

describe("an answered plan question (v0.1.39 gridcalc n=42)", () => {
  it("keeps the person's reply on the decision", async () => {
    publishPlanQuestion();
    await replyAndLock();
    expect(daemon.state.decisions[0]?.answerNote).toBe(REPLY);
  });

  it("the locked card names the choice the person made and shows their reply", async () => {
    publishPlanQuestion();
    await replyAndLock();
    render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    const final = screen.getByTestId("decision-locked-option");
    expect(final).toHaveTextContent(i18n.t("decision.escalation.reply"));
    expect(final).not.toHaveTextContent("Request revision");
    expect(screen.getByTestId("decision-answer-note")).toHaveTextContent(REPLY);
  });

  it("the card in the thread stops asking for a decision once it is decided", async () => {
    publishPlanQuestion();
    const item = daemon.state.threads["p1"]?.find((row) => row.kind === "decision");
    expect(item).toBeDefined();
    render(OrcRow, { props: { item: item! } });
    expect(screen.getByTestId("orc-row-review")).toHaveTextContent(i18n.t("decision.reviewAndDecide"));
    cleanup();

    await replyAndLock();
    render(OrcRow, { props: { item: item! } });
    expect(screen.getByTestId("orc-row-review")).toHaveTextContent(i18n.t("decision.openDecided"));
    expect(screen.getByTestId("orc-row-decided")).toHaveTextContent(i18n.t("decision.escalation.reply"));
  });


  it("shows nothing as the person's reply when the daemon holds none", async () => {
    publishPlanQuestion();
    await replyAndLock();
    // The task as the daemon holds it now: answered, with no note (a plain accept).
    vi.spyOn(daemon, "request").mockResolvedValue({ tasks: [{ ...resolvedTask.task, response: { decision: "accept", by: "local-uid:501" } }] });
    await daemon.refreshTasks();
    expect(daemon.state.decisions[0]?.answerNote).toBeUndefined();
  });
});

/** The task as `task.inbox` returns it once answered, with `response` as the daemon stored it. */
function answeredTask(task: Record<string, unknown>, response: Record<string, unknown>): Record<string, unknown> {
  return {
    task_id: "task-1",
    kind: "acceptance",
    state: "resolved",
    revision: 2,
    title: "Accept the plan",
    summary: "The plan is ready.",
    workflow_id: "wf-plan",
    project_id: "p1",
    subject: { kind: "document", id: "doc-plan" },
    ...task,
    response: { by: "local-uid:501", ...response },
  };
}

async function readBack(task: Record<string, unknown>): Promise<void> {
  vi.spyOn(daemon, "request").mockResolvedValue({ tasks: [task] });
  await daemon.refreshTasks();
  vi.restoreAllMocks();
  expect(daemon.state.decisions[0]?.status).toBe("decided");
}

function lockedCard(): void {
  render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
}

describe("other answers on a locked card (v0.1.39 gridcalc n=42)", () => {
  it("an approval with no reply names Accept and shows no reply", async () => {
    vi.spyOn(daemon, "request").mockResolvedValue({ tasks: [answeredTask({ state: "pending", revision: 1 }, {})] });
    await daemon.refreshTasks();
    vi.spyOn(daemon, "request").mockResolvedValue({ task: answeredTask({}, { decision: "accept" }) });
    const { unmount } = render(DecisionCard, { props: { decision: daemon.state.decisions[0]! } });
    await fireEvent.click(screen.getByTestId("decision-option-accept"));
    await waitFor(() => expect(daemon.state.decisions[0]?.status).toBe("decided"));
    unmount();

    lockedCard();
    expect(screen.getByTestId("decision-locked-option")).toHaveTextContent("Accept");
    expect(screen.queryByTestId("decision-answer-note")).toBeNull();
  });

  it("a rejection names Reject and shows the reason the person gave", async () => {
    await readBack(answeredTask({}, { decision: "reject", reason: "Out of scope for now." }));
    lockedCard();
    expect(screen.getByTestId("decision-locked-option")).toHaveTextContent("Reject");
    expect(screen.getByTestId("decision-answer-note")).toHaveTextContent("Out of scope for now.");
  });

  it.each([
    ["request_revision", { feedback: "Revision requested in Lawh" }, "Request revision"],
    ["reject", { reason: "Rejected in Lawh" }, "Reject"],
  ] as const)("an answer given in Lawh (%s) shows Tamma's note as no one's reply", async (decision, note, label) => {
    await readBack(answeredTask({}, { decision, ...note, system_note: true, by: "tammad.lawh" }));
    expect(daemon.state.decisions[0]?.answerNote).toBeUndefined();
    lockedCard();
    expect(screen.getByTestId("decision-locked-option")).toHaveTextContent(label);
    expect(screen.queryByTestId("decision-answer-note")).toBeNull();
  });

  it("an answered clarification names the choice as the card offered it", async () => {
    await readBack(answeredTask(
      { kind: "clarification", title: "A few questions", subject: { kind: "clarity", questions: [{ questionId: "q1", question: "Which columns sort?" }] } },
      { decision: "request_revision", feedback: "Only the name column." },
    ));
    lockedCard();
    const final = screen.getByTestId("decision-locked-option");
    expect(final).toHaveTextContent(i18n.t("decision.clarifyReply"));
    expect(final).not.toHaveTextContent("Request revision");
    expect(screen.getByTestId("decision-answer-note")).toHaveTextContent("Only the name column.");
  });

  it("a decision that closed with no choice reads Closed in the thread, not Review and decide", () => {
    publishPlanQuestion();
    applyStoredEvents(daemon.state, [ev("TASK.GATE.CANCELLED", { task_id: "task-answer", workflow_id: "wf-plan" })], false, []);
    expect(daemon.state.decisions[0]).toMatchObject({ status: "decided", lockedOption: null });
    const item = daemon.state.threads["p1"]?.find((row) => row.kind === "decision");
    render(OrcRow, { props: { item: item! } });
    expect(screen.getByTestId("orc-row-decided")).toHaveTextContent(i18n.t("decision.closed"));
    expect(screen.getByTestId("orc-row-review")).toHaveTextContent(i18n.t("decision.openDecided"));
    expect(screen.getByTestId("orc-row-review")).not.toHaveTextContent(i18n.t("decision.reviewAndDecide"));
  });
});

describe("decision card wording", () => {
  const keys = ["decision.reviewAndDecide", "decision.openDecided", "decision.yourReply", "decision.decidedChoice", "decision.closed"] as const;

  it.each(keys)("%s is written in Arabic, not left in English", (key) => {
    expect(en[key]).toBeTruthy();
    expect(ar[key]).not.toBe(en[key]);
    // Placeholders aside, it is Arabic letters and marks only: no Latin letters left over.
    expect(ar[key].replace(/\{\w+\}/g, "")).toMatch(/^[\s:\p{Script=Arabic}\p{M}]+$/u);
  });

  it("the Arabic locale shows the Arabic text", () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    expect(i18n.locale).toBe("ar");
    for (const key of keys) expect(i18n.t(key, { choice: "x" })).toBe(ar[key].replace("{choice}", "x"));
  });
});

describe("menus never lock page scroll (v0.1.39 gridcalc n=149, fixed by #408)", () => {
  // bits-ui contents that lock page scroll unless told not to. Dialogs lock it on purpose (they
  // are modal); a menu or popover must not. Popover.Content and Select.Content default to
  // `preventScroll = false` in bits-ui 2, so they pass unless one turns it on.
  const LOCKS_BY_DEFAULT = new Set(["DropdownMenu.Content", "ContextMenu.Content"]);
  const CHECKED = new Set([...LOCKS_BY_DEFAULT, "DropdownMenu.SubContent", "ContextMenu.SubContent", "Popover.Content", "Select.Content"]);

  type Node = { type?: string; name?: string; attributes?: Node[]; value?: unknown; expression?: Node; imported?: Node; local?: Node; specifiers?: Node[]; source?: { value?: unknown } };
  type Ast = { fragment: unknown; instance?: { content?: { body?: Node[] } } | null };

  function svelteFiles(dir: string): string[] {
    return readdirSync(dir).flatMap((name) => {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) return svelteFiles(path);
      return name.endsWith(".svelte") ? [path] : [];
    });
  }

  /** Local names bound to bits-ui namespaces (`import { DropdownMenu as Menu } from "bits-ui"`). */
  function bitsNames(ast: Ast): Map<string, string> {
    const names = new Map<string, string>();
    for (const stmt of ast.instance?.content?.body ?? []) {
      if (stmt.type !== "ImportDeclaration" || stmt.source?.value !== "bits-ui") continue;
      for (const spec of stmt.specifiers ?? []) {
        if (spec.type === "ImportSpecifier" && spec.local?.name && spec.imported?.name) names.set(spec.local.name, spec.imported.name);
      }
    }
    return names;
  }

  function components(node: unknown, out: Node[] = []): Node[] {
    if (Array.isArray(node)) for (const child of node) components(child, out);
    else if (node && typeof node === "object") {
      if ((node as Node).type === "Component") out.push(node as Node);
      for (const [key, child] of Object.entries(node)) if (key !== "metadata") components(child, out);
    }
    return out;
  }

  /** `preventScroll` as the tag sets it: `false`, not at all, or something else (or unknowable). */
  function preventScroll(tag: Node): false | "unset" | "other" {
    let found: false | "unset" | "other" = "unset";
    for (const attr of tag.attributes ?? []) {
      if (attr.type === "SpreadAttribute" && found === "unset") found = "other";
      if (attr.type !== "Attribute" || attr.name !== "preventScroll") continue;
      const value = attr.value as Node | Node[];
      const expr = !Array.isArray(value) && value.type === "ExpressionTag" ? value.expression : undefined;
      found = expr?.type === "Literal" && expr.value === false ? false : "other";
    }
    return found;
  }

  function offendersIn(source: string, file: string): { checked: number; offenders: string[] } {
    const ast = parse(source, { modern: true }) as unknown as Ast;
    const names = bitsNames(ast);
    let checked = 0;
    const offenders: string[] = [];
    for (const tag of components(ast.fragment)) {
      const [ns, part] = (tag.name ?? "").split(".");
      const name = ns && part && names.has(ns) ? `${names.get(ns)}.${part}` : null;
      if (!name || !CHECKED.has(name)) continue;
      checked += 1;
      const set = preventScroll(tag);
      if (set === "other" || (set === "unset" && LOCKS_BY_DEFAULT.has(name))) offenders.push(`${file}: <${tag.name}>`);
    }
    return { checked, offenders };
  }

  it("finds a tag that locks scroll however it is written", () => {
    const script = `<script>import { DropdownMenu as Menu, Popover } from "bits-ui";</script>`;
    const escape = `onkeydown={(e) => e.key === "Escape" && close()}`;
    expect(offendersIn(`${script}<Menu.Content ${escape} preventScroll={false}></Menu.Content>`, "a").offenders).toEqual([]);
    expect(offendersIn(`${script}<Menu.Content ${escape}></Menu.Content>`, "b").offenders).toEqual(["b: <Menu.Content>"]);
    expect(offendersIn(`${script}<Popover.Content></Popover.Content>`, "c").offenders).toEqual([]);
    expect(offendersIn(`${script}<Popover.Content preventScroll={true}></Popover.Content>`, "d").offenders).toEqual(["d: <Popover.Content>"]);
    expect(offendersIn(`${script}<Menu.Content {...rest}></Menu.Content>`, "e").offenders).toEqual(["e: <Menu.Content>"]);
    expect(offendersIn(`${script}<Menu.Content {...rest} preventScroll={false}></Menu.Content>`, "f").offenders).toEqual([]);
  });

  it("every menu and popover in the app leaves page scroll alone", () => {
    const root = join(__dirname, "..", "..");
    const offenders: string[] = [];
    const checked = new Set<string>();
    for (const file of svelteFiles(root)) {
      const found = offendersIn(readFileSync(file, "utf8"), file.slice(root.length));
      if (found.checked) checked.add(file.slice(root.length));
      offenders.push(...found.offenders);
    }
    // The menus and popovers known today, so a parse that finds none can't pass silently.
    expect(checked.size).toBeGreaterThanOrEqual(8);
    expect(offenders).toEqual([]);
  });
});
