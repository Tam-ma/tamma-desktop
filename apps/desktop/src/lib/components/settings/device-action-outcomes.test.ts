import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { StartTransport } from "../../../test/fixtures/start-transport";
import * as transportSelection from "../../ipc/select";
import { daemon } from "../../stores/daemon.svelte";
import { initialDaemonState } from "../../stores/reducer";
import DevicesSettingsPanel from "./DevicesSettingsPanel.svelte";

beforeEach(() => {
  daemon.state = initialDaemonState();
  daemon.connection.phase = "connected";
  daemon.connection.source = "tammad";
});
afterEach(() => { cleanup(); daemon.stop(); vi.restoreAllMocks(); });

it("reconnects through the offline banner and refreshes device settings on the new connection", async () => {
  daemon.state.live = { state: "disconnected", reason: null, daemon: null };
  const transport = new StartTransport([{ ok: true }]);
  transport.hold();
  vi.spyOn(transportSelection, "selectTransport").mockReturnValue(transport);
  vi.spyOn(transport, "request").mockImplementation(async (command, args) => {
    if (command === "daemon_call" && "op" in args && args.op.op === "device_list") {
      return { devices: [{ deviceId: "laptop", deviceKind: "desktop", label: "Local laptop", repairRequired: true }] };
    }
    return {};
  });
  render(DevicesSettingsPanel);
  expect(screen.getByTestId("devices-daemon-offline")).toHaveTextContent("Reconnect");
  const reconnect = screen.getByTestId("devices-reconnect");
  await fireEvent.click(reconnect);
  expect(reconnect).toBeDisabled();
  transport.release();
  const row = await screen.findByTestId("paired-device-row");
  expect(row).toHaveTextContent("Local laptop");
  expect(row).toHaveTextContent("Re-pair required");
  expect(screen.queryByTestId("devices-daemon-offline")).toBeNull();
});

it.each([["approve", new Error("Approval refused")], ["reject", "Rejection refused"]] as const)(
  "keeps the pending computer visible after a refused %s", async (action, failure) => {
    const pending = { deviceId: "desktop", requestId: "pair", label: "Work computer", device_kind: "desktop", sas: "ABCD" };
    vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
      if (!("op" in args)) throw new Error("Unexpected request");
      if (args.op.op === "device_pair_pending") return { pending: [pending] };
      if (args.op.op === "device_pair_approve" || args.op.op === "device_pair_reject") {
        if (args.op.request_id !== "pair") throw new Error("Wrong request");
        throw failure;
      }
      return {};
    });
    render(DevicesSettingsPanel);
    const row = await screen.findByTestId("pending-pairing-row");
    expect(within(row).getByText("Computer")).toBeVisible();
    const button = within(row).getByTestId(action + "-pairing-btn");
    await fireEvent.click(button);
    expect(await screen.findByTestId("devices-error")).toHaveTextContent(failure instanceof Error ? failure.message : failure);
    expect(button).toBeEnabled();
    expect(daemon.state.pendingPairings.map(p => p.requestId)).toEqual(["pair"]);
  },
);

it.each([new Error("Revocation unavailable"), "Revocation unavailable"])("keeps the revocation dialog open and the device active after a refusal", async failure => {
  vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args)) throw new Error("Unexpected request");
    if (args.op.op === "device_list") return [{ deviceId: "device", label: "My device", status: "active" }];
    if (args.op.op === "device_revoke" && args.op.device_id === "device") throw failure;
    return {};
  });
  render(DevicesSettingsPanel);
  await fireEvent.click(await screen.findByTestId("revoke-device-btn"));
  const dialog = await screen.findByTestId("revoke-device-dialog");
  await fireEvent.click(within(dialog).getByTestId("revoke-device-confirm"));
  await waitFor(() => expect(dialog).toHaveTextContent("Revocation unavailable"));
  expect(within(dialog).getByTestId("revoke-device-confirm")).toBeEnabled();
  expect(daemon.activeDevices.map(d => d.deviceId)).toEqual(["device"]);
});
