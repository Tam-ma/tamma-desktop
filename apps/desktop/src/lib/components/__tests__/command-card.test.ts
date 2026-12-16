import { cleanup, render, screen } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";
import type { LawhDecision } from "../../ipc/types";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import DecisionCard from "../lawh/DecisionCard.svelte";

afterEach(() => {
  cleanup();
  daemon.stop();
  Object.assign(daemon.state, initialDaemonState());
});

describe("command approval card", () => {
  it("renders the redacted command directly on the card", () => {
    const decision: LawhDecision = {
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
    };

    render(DecisionCard, { props: { decision } });
    const cmd = screen.getByTestId("decision-command");
    expect(cmd.textContent).toBe("node scripts/check.js --fast");
  });
});
