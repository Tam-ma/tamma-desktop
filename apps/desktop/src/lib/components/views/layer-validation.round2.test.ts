import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { presetConfig, toToml } from "../../config/studio";
import { daemon } from "../../stores/daemon.svelte";
import FailoverChain from "../usage/FailoverChain.svelte";
import ConfigLayersPanel from "./ConfigLayersPanel.svelte";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});
it("validates the current editor value, gives line diagnostics and recovers after a daemon error", async () => {
  const request = vi.spyOn(daemon, "request").mockResolvedValue({});
  const response = vi
    .spyOn(daemon, "call")
    .mockRejectedValueOnce(new Error("unavailable"))
    .mockResolvedValueOnce({
      diagnostics: [
        { severity: "warning", path: "review", message: "Missing reviewer", line: 6 },
        { severity: "error", message: "Check scope" },
      ],
    })
    .mockResolvedValue({ valid: true, diagnostics: [] });
  const { rerender } = render(ConfigLayersPanel, { toml: "unclosed [" });
  const validate = screen.getByTestId("layers-validate");
  await fireEvent.click(validate);
  expect(screen.getByTestId("daemon-validation").textContent?.length).toBeGreaterThan(0);
  expect(response).not.toHaveBeenCalled();
  const config = presetConfig("balanced-75");
  await rerender({ toml: toToml(config) });
  await fireEvent.click(validate);
  expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
  await fireEvent.click(screen.getByTestId("layers-reload"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "config_resolve" } });
  await fireEvent.click(validate);
  expect(response).toHaveBeenCalledWith({
    op: "config_validate",
    json: true,
    content: JSON.stringify({ config: { autonomy: config.autonomy, studio: config } }),
  });
  expect(screen.getByTestId("daemon-validation")).toHaveTextContent("L6review: Missing reviewer");
  expect(screen.getByTestId("daemon-validation")).toHaveTextContent("Check scope");
  await fireEvent.click(validate);
  expect(screen.getByTestId("daemon-validation")).toHaveTextContent("This configuration is valid");
});
it("shows the chosen role's exclusion, eligible fallback and winner for every step", async () => {
  // The dry run lives in Usage → account order (the Fallback order page shows the role's next pick).
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string; role: string } };
    if (op.op !== "routing_simulate") return {};
    return op.role !== "reviewer" ? { decisions: [] } : {
      selected: { instance_id: "last", model: "M" },
      decisions: [
        { position: 1, instance_id: "first", exclusions: ["out of quota"] },
        { position: 2, instance_id: "next", eligible: true },
        { position: 3, instance_id: "last", model: "M" },
      ],
    };
  });
  render(FailoverChain, { now: 0 });
  await fireEvent.click(await screen.findByRole("radio", { name: "reviewer" }));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "routing_simulate", role: "reviewer" } });
  await waitFor(() => expect(screen.getAllByTestId("chain-step")).toHaveLength(3));
  const [first, next, last] = screen.getAllByTestId("chain-step");
  expect(first).toHaveTextContent("out of quota");
  expect(next).toHaveTextContent("eligible");
  expect(last).toHaveTextContent("selected");
  expect(last).toHaveAttribute("data-chosen", "true");
});
