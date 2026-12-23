import { en } from "../i18n/catalog.en";
import { commandText } from "../lawh/test-command";
import { expect, it } from "vitest";
import {
  codingStatusLines, codingWaitText, formatStartProposalDetails, limitsWaitNow, limitsWaitText,
  parseQuotaOffer, plainDecisionTitle, runApprovalCount, runNoticeLines, startProposalCommands,
} from "./projection";

it("presents the executable arguments in a start proposal without losing argument boundaries", () => {
  const raw = {
    flow_kind: "unknown", flow_title: "Issue to merged PR", title: "Ship",
    test_command: ["test", "two words", 7], lint_command: [null, ""],
  };
  expect(formatStartProposalDetails(raw)).toEqual(["Fix and merge", "Ship"]);
  expect(startProposalCommands(raw)).toEqual({ test: null, lint: null });
  expect(startProposalCommands({ test_command: ["test", "two words"] })).toEqual({ test: "test 'two words'", lint: null });
  expect(formatStartProposalDetails(null)).toEqual([]);
  expect(startProposalCommands(null)).toEqual({ test: null, lint: null });
});

it.each([["bugfix-fast", "Quick bug fix"], ["parallel-feature", "Parallel feature"]])("names the %s playbook in a start proposal", (kind, name) => {
  expect(formatStartProposalDetails({ flow_kind: "tamma-ai." + kind })).toEqual(["Plan: Tamma AI · " + name]);
});

it.each([
  ["Accept the round 3 review (revision 2)", { documentType: "Plan", documentBody: { subject: { kind: "document" } } }, "Review 4 of the plan"],
  ["Accept the first review", { documentBody: { subject: {} } }, "Review 1 of the change"],
  ["Accept the first review", { documentBody: { subject: { kind: "document" } } }, "Review 1 of the change"],
  ["Accept the deployment memo (revision 2)", {}, "Accept the updated deployment memo (version 2)"],
  [" ", {}, " "],
] as const)("normalizes historical decision title %s", (title, context, expected) => {
  expect(plainDecisionTitle(title, context)).toBe(expected);
});

it.each([["debug", "debugging", "Debugging"], ["coding", "coding", "Coding"]])("shows plain %s activity for a missing or unknown step", (kind, plain, label) => {
  expect(codingWaitText({ kind, step: null })).toBe(plain);
  expect(codingStatusLines({ waiting_on: "coding", coding: { kind, step: "future step" } })).toEqual([label + " — " + plain]);
});
it("shows the default coding activity for a sparse older status reply", () => {
  expect(codingStatusLines({ waiting_on: "coding", coding: {} })).toEqual(["Coding — coding"]);
});

it("only counts approvals attached to the run in its own project", () => {
  expect(runApprovalCount({ projectId: "home", workflowId: "abc" }, [
    { projectId: "home", subThreadId: null }, { projectId: "home", subThreadId: "abcd:tests" },
    { projectId: "elsewhere", subThreadId: "abc:tests" }, { projectId: "home", subThreadId: "abc:tests" },
  ])).toBe(1);
});

it("retains an older event's limits wait when it carries no account IDs to refresh", () => {
  const old = { accounts: [], resumesAt: null, canAutoCheck: false };
  const wait = limitsWaitNow(old, [{ id: "other", status: "active", limit: { resetsAt: 3000 } }]);
  expect(wait).toEqual(old);
  expect(limitsWaitText(wait)).toMatch(/account/i);
});

it("keeps a usable account switch when the quota offer predates model selection", () => {
  const offer = parseQuotaOffer({ workflow_id: "flow", account_id: "primary", switch_to: { instance_id: "backup", offer_id: "offer" } });
  expect(offer?.switchTo).toEqual({ instanceId: "backup", offerId: "offer", model: "" });
  expect(parseQuotaOffer([])).toBeNull();
});

// The daemon parses the typed text as POSIX shell words (`parse_command`), and its test
// `a_start_cards_command_text_reads_back_as_its_arguments` parses this exact string back to
// these arguments: retyping a command unchanged never changes what it runs.
it("writes a command so the daemon reads back exactly its arguments", () => {
  expect(commandText(["npm", "run", "test", "--", "--grep=a.b"])).toBe("npm run test -- --grep=a.b");
  expect(commandText(["sh", "-c", "a b", "x\\y", "l1\nl2", "it's", "$HOME"])).toBe(
    "sh -c 'a b' 'x\\y' 'l1\nl2' 'it'\\''s' '$HOME'",
  );
  expect(startProposalCommands({ test_command: [], lint_command: ["npm", 7] })).toEqual({ test: null, lint: null });
});

it("shows a run's notice from its status, and nothing without one", () => {
  expect(runNoticeLines({ notice_code: "checkout_made_again", notice: "daemon text" })).toEqual([en["runs.notice.checkout_made_again"]]);
  expect(runNoticeLines({ notice_code: "change_lost" })).toEqual([en["runs.notice.change_lost"]]);
  expect(runNoticeLines({ notice_code: "checkout_changed" })).toEqual([en["runs.notice.checkout_changed"]]);
  // A code this app does not know yet: the daemon's own words.
  expect(runNoticeLines({ notice_code: "later_reason", notice: " nothing was delivered " })).toEqual(["nothing was delivered"]);
  expect(runNoticeLines({ notice_code: "toString" })).toEqual([]);
  expect(runNoticeLines({ notice: " nothing was delivered " })).toEqual(["nothing was delivered"]);
  expect(runNoticeLines({ notice: " " })).toEqual([]);
  expect(runNoticeLines({ notice: null })).toEqual([]);
  expect(runNoticeLines({})).toEqual([]);
});
