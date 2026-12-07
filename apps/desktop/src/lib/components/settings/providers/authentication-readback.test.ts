import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { usage } from "../../../stores/usage.svelte";
import { normalizeDetection, normalizeProviderInstance } from "./providerStatus";
import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";

const instance = normalizeProviderInstance({ instance_id: "docs", driver: "codex", account_home: "isolated" })!;
const detection = (state: string) => normalizeDetection({ driver: "codex", binary_name: "codex", auth_state: state,
  installed: true, uses_api_key: state === "required", auth_email: state === "authenticated" ? "fixture@example.test" : null })!;
function terminal() {
  let active = true;
  let exit: number | null = null;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host command");
    switch (args.op.op) {
      case "provider_login_terminal_start": return { terminal: { terminal_id: "sign-in" } };
      case "pty_lease_acquire": return { fence: 2, holder: 1 };
      case "pty_read": return { epoch: "first", next: 0, data: "", more: false };
      case "pty_list": return { terminals: [{ terminal_id: "sign-in", ...(exit === null ? {} : { exit: { code: exit } }) }] };
      case "pty_kill": active = false; return {};
      default: return {};
    }
  });
  return { end: (code: number) => { exit = code; }, active: () => active };
}
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

it("keeps a single poll in flight, then closes the terminal and checks quota after detecting sign-in", async () => {
  vi.useFakeTimers();
  terminal();
  let release!: () => void;
  let refreshes = 0;
  const check = vi.spyOn(usage, "checkAccount").mockResolvedValue(undefined);
  const view = render(ProviderAuthenticationSection, { instance, detection: detection("required"), onRefreshDetection: async () => {
    refreshes++;
    await new Promise<void>(done => { release = done; });
  } });
  expect(screen.getByTestId("provider-uses-api-key")).toBeVisible();
  await fireEvent.click(screen.getByTestId("provider-signin-btn"));
  await vi.advanceTimersByTimeAsync(8000);
  expect(refreshes).toBe(1);
  await view.rerender({ detection: detection("authenticated") });
  release();
  await vi.advanceTimersByTimeAsync(0);
  expect(screen.queryByTestId("provider-auth-cancel")).toBeNull();
  expect(screen.getByText("fixture@example.test")).toBeVisible();
  expect(check).toHaveBeenCalledWith("docs");
});

it("cancels the terminal from the sign-in row and restores its sign-in button", async () => {
  const session = terminal();
  render(ProviderAuthenticationSection, { instance, detection: detection("required"), onRefreshDetection: async () => {} });
  await fireEvent.click(screen.getByTestId("provider-signin-btn"));
  await fireEvent.click(await screen.findByTestId("provider-auth-cancel"));
  expect(session.active()).toBe(false);
  expect(screen.queryByTestId("provider-auth-cancel")).toBeNull();
  expect(screen.getByTestId("provider-signin-btn")).toBeEnabled();
});

it.each([0, 1])("rereads the account status when the login terminal exits with code %s", async code => {
  vi.useFakeTimers();
  const session = terminal();
  const recheck = vi.fn(async () => {});
  render(ProviderAuthenticationSection, { instance, detection: detection("required"), onRefreshDetection: recheck });
  await fireEvent.click(screen.getByTestId("provider-signin-btn"));
  session.end(code);
  await vi.advanceTimersByTimeAsync(500);
  expect(recheck).toHaveBeenCalledOnce();
  expect(screen.getByTestId("provider-auth-terminal-output")).toBeVisible();
});
