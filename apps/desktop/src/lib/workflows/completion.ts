/**
 * Pure completion-check, dock-lead, plain-error and status-capitalisation
 * helpers shared across conversation cards, dock rows, and Tamma AI runs.
 */
import { runStatusKey } from "../brain/tamma-ai";
import { i18n } from "../i18n/i18n.svelte";
import type {
  CompletionAskedItem,
  CompletionCannotCheckHereItem,
  CompletionNextStep,
  OrcItem,
  ReadyToMerge,
  RunCompletionItem,
  SubThreadMeta,
  SubThreadStatus,
} from "../ipc/types";

/**
 * True ONLY when an unfinished asked item is explicitly marked `cannotCheckHere`
 * with a non-empty trimmed reason (matching Rust's `Item::is_cannot_check_here`).
 */
export function isAskedItemCannotCheckHere(item: CompletionAskedItem): boolean {
  return (
    !item.done &&
    item.cannotCheckHere === true &&
    typeof item.reason === "string" &&
    item.reason.trim().length > 0
  );
}

/**
 * Structured list of asked items that could not be checked locally, preferring
 * the explicit `cannotCheckHere` payload and falling back to eligible `askedItems`.
 */
export function completionCannotCheckHereItems(
  completion: Pick<RunCompletionItem, "askedItems" | "cannotCheckHere">,
): CompletionCannotCheckHereItem[] {
  const explicit = (completion.cannotCheckHere ?? [])
    .map((entry) => ({
      text: entry.text.trim(),
      ...(entry.dependency?.trim() ? { dependency: entry.dependency.trim() } : {}),
      ...(entry.limitation?.trim() ? { limitation: entry.limitation.trim() } : {}),
      reason: entry.reason.trim(),
    }))
    .filter((entry) => entry.text.length > 0 && entry.reason.length > 0);
  if (explicit.length > 0) return explicit;
  return completion.askedItems
    .filter((item) => isAskedItemCannotCheckHere(item))
    .map((item) => ({
      text: item.text.trim(),
      ...(item.dependency?.trim() ? { dependency: item.dependency.trim() } : {}),
      ...(item.limitation?.trim() ? { limitation: item.limitation.trim() } : {}),
      reason: (item.reason ?? "").trim(),
    }))
    .filter((entry) => entry.text.length > 0 && entry.reason.length > 0);
}

/**
 * Strips the inline English "Outside checks not run here:" suffix appended for plain-text
 * summaries so the card renders the structured, localized list once without duplication.
 */
export function baseCompletionSummary(summary: string): string {
  const trimmed = summary.trim();
  const marker = " — Outside checks not run here:";
  const idx = trimmed.indexOf(marker);
  if (idx >= 0) return trimmed.slice(0, idx).trim();
  if (trimmed.startsWith("Outside checks not run here:")) return "";
  return trimmed;
}

function isAskCompletedOverridden(completion: Pick<RunCompletionItem, "overriddenChecks">): boolean {
  return completion.overriddenChecks?.includes("ask_completed") === true;
}

/**
 * True ONLY when a confirmed `WORKFLOW.COMPLETION.CHECKED` event reported
 * `verdict === "all_done"` with no failing checks, no unverified outside checks remaining,
 * and (unless the user explicitly overrode `ask_completed` via "Accept as is") no missing items.
 */
export function isCompletionAllDone(completion: RunCompletionItem | null | undefined): boolean {
  if (!completion) return false;
  if (completion.verdict !== "all_done") return false;
  if (completion.checks.some((c) => !c.ok)) return false;
  if (completionCannotCheckHereItems(completion).length > 0) return false;
  if (!isAskCompletedOverridden(completion)) {
    if (completion.askedItems.some((item) => !item.done)) return false;
    if ((completion.missingItems?.length ?? 0) > 0) return false;
  }
  return true;
}

/**
 * True when all local checks passed and (unless `ask_completed` was explicitly overridden via
 * "Accept as is") no local items are missing, while one or more asked items were recorded as
 * outside-only checks — either under `done_with_outside_checks` or in legacy `all_done` records.
 */
export function isCompletionDoneWithOutsideChecks(
  completion: RunCompletionItem | null | undefined,
): boolean {
  if (!completion) return false;
  if (completion.verdict !== "done_with_outside_checks" && completion.verdict !== "all_done") return false;
  if (completion.checks.some((c) => !c.ok)) return false;
  if (!isAskCompletedOverridden(completion)) {
    if (completion.askedItems.some((item) => !item.done && !isAskedItemCannotCheckHere(item))) return false;
    if ((completion.missingItems?.length ?? 0) > 0) return false;
  }
  return completionCannotCheckHereItems(completion).length > 0;
}

/** The branch to merge when the work is finished and waits on its `tamma/` branch. */
export function completionReadyToMerge(completion: RunCompletionItem): ReadyToMerge | null {
  if (completion.verdict !== "ready_to_merge") return null;
  return completion.readyToMerge ?? null;
}

/**
 * True while a run's last check left it unfinished with a step the person has to take, and the
 * run has not moved on since. Work that is ready to merge is finished, so its card stays where
 * it arrived and keeps its merge step.
 */
export function completionAwaitsPerson(completion: RunCompletionItem): boolean {
  return (
    !completion.closed &&
    completion.nextStep !== null &&
    completionReadyToMerge(completion) === null
  );
}

/**
 * A card in the thread that waits on the person: a run's completion card with a next step,
 * or a start proposal still waiting for "Approve and start".
 */
export function itemAwaitsPerson(item: OrcItem): boolean {
  return (
    item.kind === "blocks_v1_card" ||
    (item.kind === "completion" && completionAwaitsPerson(item)) ||
    (item.kind === "activity" && Boolean(item.proposalId))
  );
}

/** Plain reason shown for `not_finished` runs. */
export function notFinishedReason(completion: RunCompletionItem): string {
  const failed = completion.checks.find((c) => !c.ok && c.reason.trim().length > 0);
  if (failed) return failed.reason.trim();
  const missing =
    completion.missingItems && completion.missingItems.length > 0
      ? completion.missingItems
      : completion.askedItems
          .filter((item) => !item.done && !isAskedItemCannotCheckHere(item))
          .map((item) => item.text.trim())
          .filter(Boolean);
  if (missing.length > 0) return missing.join(", ");
  const summary = completion.summary.trim();
  if (summary.length > 0) return summary;
  const anyReason = completion.checks.find((c) => c.reason.trim().length > 0);
  if (anyReason) return anyReason.reason.trim();
  return i18n.t("completion.defaultReason");
}

/** Localizes a completion `next_step` button label by action while preserving review counts. */
export function localizedNextStepLabel(step: CompletionNextStep): string {
  switch (step.action) {
    case "rerun_tests":
      return i18n.t("completion.nextStep.rerunTests");
    case "continue":
      return i18n.t("completion.nextStep.continue");
    case "merge_branch":
      return i18n.t("completion.nextStep.checkAgain");
    case "answer_decision":
      return step.label.toLowerCase().includes("confirm")
        ? i18n.t("completion.nextStep.confirmCompletion")
        : i18n.t("completion.nextStep.answerDecision");
    case "address_review": {
      const match = /\b(\d+)\b/.exec(step.label);
      if (match) {
        const count = Number(match[1]);
        if (count === 1) return i18n.t("completion.nextStep.addressReviewOne");
        if (count > 1) return i18n.t("completion.nextStep.addressReviewMany", { count: String(count) });
      }
      return i18n.t("completion.nextStep.addressReview");
    }
    default:
      return step.label;
  }
}

/** Identifies the run's lead agent in the dock vs delegated sub-agents. */
export function isLeadSubThread(sub: SubThreadMeta, allSubs: readonly SubThreadMeta[] = []): boolean {
  if (sub.isLead === true) return true;
  if (sub.isLead === false) return false;
  if (sub.parentThreadId) return false;
  const agent = sub.agent.trim().toLowerCase();
  if (agent === "lead" || agent === "orc" || agent === "tamma" || agent === "tamma ai") return true;
  if (sub.workflowStage && sub.workflowId) {
    const siblings = allSubs.filter((s) => s.workflowId === sub.workflowId && !s.parentThreadId);
    if (siblings.some((s) => s.isLead === true)) return false;
    return siblings.length > 0 && siblings[siblings.length - 1]?.id === sub.id;
  }
  return false;
}

/** True when a dock entry is the run's lead agent AND its run passed `all_done`. */
export function isLeadAllDone(
  sub: SubThreadMeta,
  allSubs: readonly SubThreadMeta[],
  completions: Readonly<Record<string, RunCompletionItem>>,
): boolean {
  if (sub.status !== "done" || !sub.workflowId) return false;
  if (!isCompletionAllDone(completions[sub.workflowId])) return false;
  return isLeadSubThread(sub, allSubs);
}

/** One-line plain reason for an errored dock row (never shows raw error codes or stack lines). */
export function plainDockErrorReason(sub: Pick<SubThreadMeta, "failure"> | string | null | undefined): string {
  // Only a much weaker model was left: said in the person's language, not the hub's prose.
  if (typeof sub !== "string" && sub?.failure?.code === "weaker_model_only") return i18n.t("dock.error.weakerModelOnly");
  if (typeof sub !== "string" && sub?.failure?.code === "context_too_small") return i18n.t("dock.error.contextTooSmall");
  const raw = typeof sub === "string" ? sub : sub?.failure?.message;
  if (raw) {
    const firstLine = raw
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.length > 0);
    if (firstLine) return firstLine;
  }
  return i18n.t("dock.error.fallback");
}

/** Sentence-case status label for dock tabs and headers. */
export function dockStatusLabel(status: SubThreadStatus): string {
  switch (status) {
    case "running":
      return i18n.t("dock.status.working");
    case "waiting":
      return i18n.t("dock.status.waiting");
    case "error":
      return i18n.t("dock.status.error");
    case "done":
      return i18n.t("dock.status.done");
  }
}

/** Localized labels for known work states, including legacy labels from Activity replay. */
export function formatStatusLabel(raw: string): string {
  const status = raw.trim().toLowerCase().replace(/\s+/g, "_");
  switch (status) {
    case "dry_run_completed":
    case "preview_completed":
      return i18n.t("activity.request.previewDone");
    case "state_recorded":
      return i18n.t("activity.request.stateRecorded");
    case "needs_you":
      return i18n.t("tammaAi.run.status.escalated");
    case "waiting_for_children":
      return i18n.t("tammaAi.run.status.awaiting_children");
    case "error":
      return i18n.t("dock.status.error");
  }
  const key = runStatusKey(status);
  if (key !== "tammaAi.run.status.unknown" || status === "unknown") return i18n.t(key);
  const readable = raw.trim().replace(/_/g, " ");
  return readable.charAt(0).toUpperCase() + readable.slice(1);
}
