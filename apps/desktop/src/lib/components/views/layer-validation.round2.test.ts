import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { presetConfig, toToml } from "../../config/studio";
import { daemon } from "../../stores/daemon.svelte";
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
it("walks the selected role's exclusion, eligible fallback and winner in both directions", async () => {
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    const { op } = args as { op: { op: string } };
    if (op.op !== "routing_simulate") return {};
    return {
      selected: { instance_id: "last", model: "M" },
      decisions: [
        { position: 1, instance_id: "first", exclusions: ["out of quota"] },
        { position: 2, instance_id: "next", eligible: true },
        { position: 3, instance_id: "last", model: "M" },
      ],
    };
  });
  render(ConfigLayersPanel, { toml: "" });
  await fireEvent.change(screen.getByLabelText("Role to simulate"), { target: { value: "reviewer" } });
  await fireEvent.click(screen.getByTestId("layers-simulate"));
  expect(request).toHaveBeenCalledWith("daemon_call", { op: { op: "routing_simulate", role: "reviewer" } });
  const step = screen.getByTestId("dry-run-step");
  expect(step).toHaveTextContent("Skipped: out of quota");
  const next = screen.getByTestId("layers-sim-next");
  await fireEvent.click(next);
  expect(step).toHaveTextContent("Eligible");
  await fireEvent.click(next);
  expect(step).toHaveTextContent("Selected — routing stops here");
  expect(next).toBeDisabled();
  await fireEvent.click(screen.getByTestId("layers-sim-back"));
  expect(step).toHaveTextContent("Step 2 of 3");
});
