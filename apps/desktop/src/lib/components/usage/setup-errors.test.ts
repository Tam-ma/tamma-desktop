import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../stores/daemon.svelte";
import ProviderSetup from "./ProviderSetup.svelte";

const check = () => fireEvent.click(screen.getByRole("button", { name: /check setup/i }));
const pending = { login_id: "login", instance_id: "account", status: "pending" };
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

it("retains the sign-in window if cancelling fails and closes it after retry", async () => {
  let fail = true;
  let closed = false;
  vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "provider_login_start") return { login: pending };
    if (args.op.op === "provider_login_cancel" && args.op.login_id === "login") {
      if (fail) throw "Cancellation unavailable";
      return {};
    }
    throw new Error("Unexpected request");
  });
  render(ProviderSetup, { props: { instanceId: "account", initialLogin: true, pollMs: 60000, onClose: () => { closed = true; } } });
  const cancel = await screen.findByRole("button", { name: "Cancel" });
  await fireEvent.click(cancel);
  expect(await screen.findByRole("alert")).toHaveTextContent("Cancellation unavailable");
  expect(closed).toBe(false);
  fail = false;
  await fireEvent.click(cancel);
  expect(closed).toBe(true);
});

it("shows separate check, model-discovery and sign-in failures", async () => {
  const request = vi.spyOn(daemon, "request").mockRejectedValueOnce("Check unavailable")
    .mockResolvedValueOnce({ ready: false, auth: { state: "required" }, steps: [] });
  render(ProviderSetup, { props: { instanceId: "account" } });
  await check();
  expect(await screen.findByRole("alert")).toHaveTextContent("Check unavailable");
  await check();
  request.mockRejectedValueOnce(new Error("Models unavailable"));
  await fireEvent.click(await screen.findByRole("button", { name: /refresh models/i }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Models unavailable");
  request.mockResolvedValueOnce({ models: null });
  await fireEvent.click(screen.getByRole("button", { name: /refresh models/i }));
  expect(await screen.findByTestId("models-count")).toHaveTextContent("0");
  request.mockRejectedValueOnce("Sign-in offline");
  await fireEvent.click(screen.getByRole("button", { name: /sign in/i }));
  expect(await screen.findByRole("alert")).toHaveTextContent("Sign-in offline");
});

it("stops polling after the pending sign-in status read fails", async () => {
  vi.useFakeTimers();
  const request = vi.spyOn(daemon, "request").mockResolvedValueOnce({ login: pending }).mockRejectedValue(new Error("Status unavailable"));
  render(ProviderSetup, { props: { instanceId: "account", initialLogin: true, pollMs: 100 } });
  await vi.advanceTimersByTimeAsync(100);
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Status unavailable"));
  await vi.advanceTimersByTimeAsync(1000);
  expect(request).toHaveBeenCalledTimes(2);
});
