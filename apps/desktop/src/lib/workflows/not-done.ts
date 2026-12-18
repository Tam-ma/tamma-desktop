/**
 * A run that is not done, in the person's words. Tamma names the completion checks a run
 * failed by id ("Not done: tasks, ask_completed"); the card names them plainly, and lists the
 * work each one found still open (the not-done question's `subject.open`, read from the task
 * inbox) instead of ids.
 */
import type { MessageKey } from "../i18n/catalog.en";
import { i18n } from "../i18n/i18n.svelte";

/** Each completion check (`DoneGate` in `crates/tamma-workflows/src/done_gates.rs`). */
const CHECK_LABELS: Record<string, MessageKey> = {
  end_state: "notDone.check.endState",
  tasks: "notDone.check.tasks",
  review: "notDone.check.review",
  tests_on_base: "notDone.check.testsOnBase",
  tests_on_head: "notDone.check.testsOnHead",
  landed: "notDone.check.landed",
  nothing_waiting: "notDone.check.nothingWaiting",
  ask_completed: "notDone.check.askCompleted",
  visual_verify: "notDone.check.visualVerify",
  tests_kept: "notDone.check.testsKept",
  test_count: "notDone.check.testCount",
  acceptance: "notDone.check.acceptance",
  exact_strings: "notDone.check.exactStrings",
  run_command: "notDone.check.runCommand",
  decision_gate: "notDone.check.decisionGate",
  base_current: "notDone.check.baseCurrent",
  premerge: "notDone.check.premerge",
  branch_pushed: "notDone.check.branchPushed",
};

/** One failing check and the work it found still open, as the person reads it. */
export interface NotDoneOpenWork {
  check: string;
  items: string[];
}

/** A check's plain name; one this version does not know reads "Another check", never its id. */
export function notDoneCheckLabel(id: string): string {
  return i18n.t(Object.hasOwn(CHECK_LABELS, id) ? CHECK_LABELS[id]! : "notDone.check.other");
}

const CHECK_ID = /^[a-z][a-z0-9]*(?:_[a-z0-9]+)*$/;
const STALLED = " (the same work is still open after the last repair round)";
const NOT_DONE = /^Not done: ([a-z][a-z0-9_]*(?:, [a-z][a-z0-9_]*)*)(?=$|\.| \()/;

function checkNames(ids: string): string {
  return ids.split(", ").map(notDoneCheckLabel).join(" · ");
}

// These notices are stored as prose, including on replay. Only parse the generated
// check lists, never arbitrary occurrences of a check name in a message or task.
const FIXING = /^Checks failed before merge: ([a-z][a-z0-9_]*(?:, [a-z][a-z0-9_]*)*)\. Nothing was merged; Tamma is fixing them once by itself, then checks again\.$/;
const ACCEPTED = /\(accepted as is despite ([a-z][a-z0-9_]*(?:, [a-z][a-z0-9_]*)*)(?:; unverified skipped checks: ([a-z][a-z0-9_]*(?:, [a-z][a-z0-9_]*)*))?\)(?=$| — Outside checks not run here:)/;

export function plainRepairNotice(text: string): string {
  const ids = FIXING.exec(text)?.[1];
  return ids ? i18n.t("notDone.fixing", { checks: checkNames(ids) }) : text;
}

export function plainCompletionSummary(summary: string, checks: readonly { id: string; ok: boolean }[]): string {
  // A sole missing request can also be named literally after "Not done: ".
  const failed = checks.filter((check) => !check.ok).map((check) => check.id);
  if (failed.length && summary === `Not done: ${failed.join(", ")}`) return plainNotDoneTitle(summary);
  return summary.replace(ACCEPTED, (_, ids: string, skipped?: string) => {
    const accepted = i18n.t("notDone.accepted", { checks: checkNames(ids) });
    return skipped ? `(${accepted}. ${i18n.t("notDone.skipped", { checks: checkNames(skipped) })})` : `(${accepted})`;
  });
}

function checksTitle(ids: string, stalled: boolean): string {
  const checks = checkNames(ids);
  return i18n.t(stalled ? "notDone.titleStalled" : "notDone.title", { checks });
}

/**
 * "Not done: tasks, ask_completed" → "Not done: Plan tasks · Your requests". A title that names
 * no checks ("Not done: completion was not verified") stays as it is.
 */
export function plainNotDoneTitle(title: string, checks?: readonly string[]): string {
  const trimmed = title.trim();
  const stalled = trimmed.endsWith(STALLED);
  const ids = stalled ? trimmed.slice(0, -STALLED.length) : trimmed;
  const match = NOT_DONE.exec(ids);
  // With the subject's failed_checks known, the heading must name exactly those checks (a
  // missing request can look like a check id). Without them, label the generated heading.
  if (!match || match[0] !== ids || (checks?.length && match[1] !== checks.join(", "))) return title;
  return checksTitle(match[1]!, stalled);
}

/**
 * The not-done question's text with each check named plainly: its opening "Not done: <ids>"
 * and the "<id>: <reason>" line of each failing check.
 */
export function plainNotDoneSummary(summary: string, checks: readonly string[]): string {
  // A missing request may itself be named like a check. Only the subject's
  // failed_checks can distinguish that name from a generated list of IDs.
  const lines = summary.split("\n");
  const failed = new Set(checks);
  return lines
    .map((line, i) => {
      if (i === 0) return line.replace(NOT_DONE, (heading, ids: string) =>
        ids === checks.join(", ") ? checksTitle(ids, false) : heading,
      );
      const prefix = /^([a-z][a-z0-9_]*): /.exec(line);
      return prefix && failed.has(prefix[1]!)
        ? `${notDoneCheckLabel(prefix[1]!)}: ${line.slice(prefix[0].length)}`
        : line;
    })
    .join("\n");
}

export function readFailedChecks(subject: Record<string, unknown>): string[] {
  return Array.isArray(subject["failed_checks"])
    ? subject["failed_checks"].filter((id): id is string => typeof id === "string" && CHECK_ID.test(id))
    : [];
}

/**
 * The not-done question's open work, in the order of its failing checks: `subject.open` maps a
 * check id to the tasks, requests or criteria it found open. A check with nothing named keeps
 * an empty list; an unnamed item keeps its place and reads "An item with no description".
 */
export function readNotDoneOpenWork(subject: Record<string, unknown>): NotDoneOpenWork[] {
  const open = subject["open"] && typeof subject["open"] === "object" && !Array.isArray(subject["open"])
    ? (subject["open"] as Record<string, unknown>)
    : {};
  const failed = readFailedChecks(subject);
  const checks = [...new Set([...failed, ...Object.keys(open).filter((id) => CHECK_ID.test(id))])];
  return checks.map((check) => ({
    check,
    items: Array.isArray(open[check])
      ? (open[check] as unknown[]).filter((item): item is string => typeof item === "string").map((item) => item.trim())
      : [],
  }));
}

/** An open item as shown: its text, or a plain label when it has none. */
export function openItemText(item: string): string {
  return item || i18n.t("notDone.unnamedItem");
}
