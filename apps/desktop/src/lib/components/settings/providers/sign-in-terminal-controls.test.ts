import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import * as links from "../../../shell/open-external";
import { daemon } from "../../../stores/daemon.svelte";
import { i18n } from "../../../i18n/i18n.svelte";
import ProviderAuthTerminal from "./ProviderAuthTerminal.svelte";

const props = { instanceId: "docs", driverLabel: "Docs", loginCommandDisplay: "docs login", pollMs: 60_000 };

function session(output: string, options: { rejectKill?: boolean; rejectWrite?: boolean; exit?: boolean } = {}) {
  let live = true;
  const signal = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    switch (args.op.op) {
      case "provider_login_terminal_start": return { terminal: { terminal_id: "docs-session" } };
      case "pty_lease_acquire": return { fence: 3, holder: 1 };
      case "pty_read": return { epoch: "docs", data: btoa(output), next: output.length };
      case "pty_list": return { terminals: [{ terminal_id: "docs-session", ...(options.exit ? { exit: {} } : {}) }] };
      case "pty_kill":
        if (args.op.terminal_id !== "docs-session" || options.rejectKill) throw new Error("Stop refused");
        live = false;
        return {};
      case "pty_write":
        if (options.rejectWrite) throw new Error("Session is read-only");
        return {};
      default: throw new Error("Unexpected session request");
    }
  });
  return { signal, live: () => live };
}

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("opens the verification address printed by the CLI and reports a refused browser handoff", async () => {
  session("Visit https://example.invalid/confirm). Then enter XYZ-987.\n");
  const open = vi.spyOn(links, "openExternal").mockResolvedValueOnce(null).mockRejectedValueOnce(new Error("Unavailable"));
  render(ProviderAuthTerminal, props);
  expect(await screen.findByTestId("auth-device-code")).toHaveTextContent("XYZ-987");
  const button = screen.getByTestId("auth-open-browser");
  await fireEvent.click(button);
  expect(open).toHaveBeenCalledWith("https://example.invalid/confirm");
  expect(screen.queryByRole("alert")).toBeNull();
  await fireEvent.click(button);
  expect(await screen.findByRole("alert")).toHaveTextContent(i18n.t("external.failed"));
});

it.each([
  "http://example.invalid/login", "https://example.invalid/login?code=example",
  "https://example.invalid/login?KEY=example",
])("leaves a non-verification address in the transcript without a browser action (%s)", async url => {
  session(url + "\n");
  render(ProviderAuthTerminal, props);
  expect(await screen.findByTestId("provider-auth-terminal-input")).toBeEnabled();
  expect(screen.getByRole("log")).toHaveTextContent(url);
  expect(screen.queryByTestId("auth-open-browser")).toBeNull();
});

it.each([true, false])("closes the sign-in panel when cleanup is refused (%s)", async rejectKill => {
  const terminal = session("", { rejectKill });
  let closed = false;
  render(ProviderAuthTerminal, { ...props, onCancel: () => { closed = true; } });
  await screen.findByTestId("provider-auth-terminal-input");
  await fireEvent.click(screen.getByTestId("provider-auth-cancel"));
  expect(closed).toBe(true);
  expect(terminal.live()).toBe(rejectKill);
});

it("keeps the terminal visible and displays a refused write", async () => {
  session("", { rejectWrite: true });
  render(ProviderAuthTerminal, props);
  await fireEvent.click(await screen.findByTestId("provider-auth-send-enter"));
  expect(await screen.findByRole("alert")).toHaveTextContent("Session is read-only");
  expect(screen.getByTestId("provider-auth-terminal")).toHaveAttribute("data-phase", "running");
});

it("closes an already exited terminal without sending a kill request", async () => {
  const terminal = session("", { exit: true });
  let closed = false;
  render(ProviderAuthTerminal, { ...props, onCancel: () => { closed = true; } });
  expect(await screen.findByRole("status")).toHaveTextContent("Login command exited (unknown)");
  await fireEvent.click(screen.getByRole("button", { name: "Close" }));
  expect(closed).toBe(true);
  expect(terminal.signal.mock.calls.some(([, args]) => "op" in args && args.op.op === "pty_kill")).toBe(false);
});
