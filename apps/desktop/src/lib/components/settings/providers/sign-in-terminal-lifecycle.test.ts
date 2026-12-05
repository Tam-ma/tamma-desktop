import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import ProviderAuthTerminal from "./ProviderAuthTerminal.svelte";

const props = { instanceId: "work", driverLabel: "Example CLI", loginCommandDisplay: "example login", pollMs: 250 };
const terminal = { terminal_id: "login-session", epoch: "one" };
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

it("streams output, sends input in order and reports the native process exit", async () => {
  const sent: string[] = [];
  let outputPage = 0;
  let closed = false;
  const onExit = vi.fn();
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args)) return null;
    const op = args.op;
    switch (op.op) {
      case "provider_login_terminal_start": return { terminal, command: ["example", "login", "--interactive"] };
      case "pty_lease_acquire": return { fence: 3, holder: 1 };
      case "pty_read": {
        const page = outputPage++;
        const output = page === 0 ? "Opening browser\n" : page === 1 ? "Use https://example.invalid/login and EXM-123\n" : "";
        return { epoch: "one", next: page + 1, data: btoa(output), more: page === 0 };
      }
      case "pty_list": return { terminals: [{ ...terminal, ...(closed ? { exit: { code: 2 } } : {}) }] };
      case "pty_write":
        if (op.fence !== 3 || op.frame !== sent.length + 1) throw new Error("Invalid terminal frame");
        sent.push(op.data);
        closed = sent.length === 3;
        return {};
      default: throw new Error("Unexpected request");
    }
  });
  render(ProviderAuthTerminal, { props: { ...props, pollMs: 60000, onExit } });
  expect(await screen.findByTestId("auth-device-code")).toHaveTextContent("EXM-123");
  expect(screen.getByRole("log")).toHaveTextContent("Opening browser");
  const input = screen.getByTestId("provider-auth-terminal-input");
  await fireEvent.input(input, { target: { value: "yes" } });
  await fireEvent.click(screen.getByTestId("provider-auth-input-send"));
  expect(input).toHaveValue("");
  await fireEvent.click(screen.getByTestId("provider-auth-send-enter"));
  await fireEvent.click(screen.getByTestId("provider-auth-send-ctrl-c"));
  expect(await screen.findByRole("status")).toHaveTextContent("Login command exited (2)");
  expect(sent).toEqual(["yes\r", "\r", "\u0003"]);
  expect(onExit).toHaveBeenCalledWith(2);
  expect(screen.queryByRole("textbox")).toBeNull();
});

it("kills a late-starting session after its sign-in view has been closed", async () => {
  let finish!: (v: unknown) => void;
  let killed: string | undefined;
  vi.spyOn(daemon, "request").mockImplementation(async (_command, args) => {
    if (!("op" in args)) return {};
    if (args.op.op === "provider_login_terminal_start") return new Promise(resolve => { finish = resolve; });
    if (args.op.op === "pty_kill") killed = args.op.terminal_id;
    return {};
  });
  const view = render(ProviderAuthTerminal, { props });
  await tick();
  view.unmount();
  finish({ terminal });
  await waitFor(() => expect(killed).toBe("login-session"));
});

it.each([{}, new Error("Launcher offline"), "Native failure"])("reports an unusable sign-in session", async result => {
  vi.spyOn(daemon, "request").mockImplementation(async () => {
    if (result instanceof Error || typeof result === "string") throw result;
    return result;
  });
  render(ProviderAuthTerminal, { props });
  expect(await screen.findByRole("alert")).toHaveTextContent(result instanceof Error ? result.message : typeof result === "string" ? result : "Could not start sign-in terminal.");
  expect(screen.queryByTestId("provider-auth-terminal-input")).toBeNull();
});
