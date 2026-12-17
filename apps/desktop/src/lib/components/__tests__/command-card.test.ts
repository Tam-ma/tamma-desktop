import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import { i18n } from "../../i18n/i18n.svelte";
import type { LawhDecision } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";

afterEach(() => {
  cleanup();
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
  i18n.setExperimental([]);
  i18n.setLocale("en");
});

function commandDecision(overrides: Partial<LawhDecision> = {}): LawhDecision {
  return {
    id: "task-cmd-1",
    projectId: "default",
    title: "Run this project command?",
    summary: "Tamma AI wants to run this command in the project worktree:\n\nnode scripts/check.js --fast",
    command: "node scripts/check.js --fast",
    url: "",
    status: "pending",
    at: Date.now(),
    severity: "normal",
    source: "task",
    taskKind: "action",
    options: [
      { id: "accept", label: "Accept", votes: 0, recommended: true },
      { id: "reject", label: "Reject", votes: 0 },
    ],
    myVote: null,
    lockedOption: null,
    ...overrides,
  };
}

describe("command approval card", () => {
  it("renders the redacted command directly on the card", () => {
    render(DecisionCard, { props: { decision: commandDecision() } });
    const cmd = screen.getByTestId("decision-command");
    expect(cmd.textContent).toBe("node scripts/check.js --fast");
    expect(screen.queryByTestId("decision-command-truncated")).toBeNull();
  });

  it("localises the command truncation note in English and Arabic", () => {
    const decision = commandDecision({
      command: `${"a".repeat(499)}…`,
      commandTruncated: 42,
    });
    const { unmount } = render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("decision-command-truncated").textContent).toBe(
      "42 trailing characters not shown.",
    );
    unmount();

    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    render(DecisionCard, { props: { decision } });
    expect(screen.getByTestId("decision-command-truncated").textContent).toBe(
      "لم يُعرض آخر 42 حرفًا.",
    );
  });
});
