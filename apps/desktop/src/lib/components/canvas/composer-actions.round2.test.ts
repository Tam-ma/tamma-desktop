import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { normalizeBrainStatus } from "../../brain/tamma-ai";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import { ui } from "../../stores/ui.svelte";
import Composer from "./Composer.svelte";

beforeEach(() => {
  Object.assign(daemon.state, initialDaemonState());
  daemon.state.activeProjectId = "repo";
  daemon.chatSessions = {};
  ui.setDraft("repo", "");
  ui.usageCard = false;
  tammaAi.status = null;
  vi.spyOn(tammaAi, "refresh").mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  tammaAi.status = null;
  ui.closeView();
});

it("opens, dismisses and picks the local usage command from the keyboard without sending a chat message", async () => {
  const send = vi.spyOn(daemon, "enqueueChat");
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.click(screen.getByTestId("composer-commands"));
  expect(box).toHaveFocus();
  expect(box).toHaveValue("/");
  for (const key of ["ArrowDown", "ArrowUp", "Escape"]) await fireEvent.keyDown(box, { key });
  expect(screen.queryByRole("listbox")).toBeNull();
  await fireEvent.input(box, { target: { value: "/usage" } });
  await fireEvent.keyDown(box, { key: "Tab" });
  expect(screen.getByTestId("usage-limits-card")).toBeVisible();
  expect(box).toHaveValue("");
  await fireEvent.click(screen.getByTestId("usage-card-open"));
  expect(ui.usageTab).toBe("limits");
  expect(ui.view).toBe("providers");
  expect(send).not.toHaveBeenCalled();
});

it("keeps the unsent draft and stops only the active reply for this project", async () => {
  daemon.chatSessions = { repo: "turn", other: "elsewhere" };
  const request = vi.spyOn(daemon, "request").mockRejectedValue(new Error("temporarily unavailable"));
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "Next question" } });
  await fireEvent.keyDown(box, { key: "Enter", ctrlKey: true });
  await fireEvent.click(screen.getByTestId("composer-stop"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "provider_turn_cancel", turn_id: "turn" } });
  expect(screen.getByRole("alert")).toHaveTextContent("Could not confirm that the reply stopped");
  expect(ui.draftFor("repo")).toBe("Next question");
});

it("registers an unlinked computer after consent and sends the person's current text", async () => {
  tammaAi.status = normalizeBrainStatus({
    tamma_ai_enabled: true,
    signed_in: true,
    workflow_consent: false,
    device_registered: false,
  });
  const call = vi.spyOn(daemon, "call").mockResolvedValue({});
  const send = vi.spyOn(daemon, "enqueueChat").mockResolvedValue(undefined);
  render(Composer);
  const box = screen.getByTestId("composer-input");
  await fireEvent.input(box, { target: { value: "  Prepare a release note  " } });
  await fireEvent.keyDown(box, { key: "Enter", metaKey: true });
  expect(send).not.toHaveBeenCalled();
  await fireEvent.click(await screen.findByTestId("composer-accept-send"));
  expect(call).toHaveBeenCalledWith({ op: "brain_workflow_consent" });
  expect(call).toHaveBeenCalledWith({ op: "brain_device_register", label: "Tamma Desktop" });
  await waitFor(() => expect(send).toHaveBeenCalledWith("Prepare a release note", expect.any(String), null, [], "repo"));
  expect(box).toHaveValue("");
});

it("picks the usage command by mouse and dismisses the inline snapshot without losing the thread", async () => {
  render(Composer);
  await fireEvent.click(screen.getByTestId("composer-commands"));
  await fireEvent.click(screen.getByRole("option", { name: /usage-limits/ }));
  expect(screen.getByTestId("usage-limits-card")).toBeVisible();
  await fireEvent.click(screen.getByTestId("usage-card-dismiss"));
  expect(screen.queryByTestId("usage-limits-card")).toBeNull();
  expect(screen.getByTestId("composer-input")).toHaveValue("");
  expect(daemon.chatProjectId).toBe("repo");
});

it("refits the draft after the text column gets narrower and caps the input height", () => {
  let notify!: (entries: { contentRect: { width: number } }[]) => void;
  let textHeight = 60;
  vi.spyOn(Element.prototype, "scrollHeight", "get").mockImplementation(() => textHeight);
  const original = globalThis.ResizeObserver;
  class ColumnObserver {
    constructor(private callback: typeof notify) {}
    observe(node: Element) {
      if (node.tagName === "TEXTAREA") notify = this.callback;
    }
    disconnect() {}
    unobserve() {}
  }
  vi.stubGlobal("ResizeObserver", ColumnObserver);
  try {
    render(Composer);
    const input = screen.getByTestId("composer-input");
    notify([{ contentRect: { width: 800 } }]);
    expect(input.style.height).toBe("60px");
    textHeight = 500;
    notify([{ contentRect: { width: 300 } }]);
    expect(input.style.height).toBe("240px");
  } finally {
    vi.stubGlobal("ResizeObserver", original);
    vi.unstubAllGlobals();
  }
});
