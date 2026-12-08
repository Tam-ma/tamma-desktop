import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import { openExternal } from "../../shell/open-external";
import ProviderSetup from "./ProviderSetup.svelte";

vi.mock("../../shell/open-external", () => ({ openExternal: vi.fn() }));

const pending = { instance_id: "docs", login_id: "existing", status: "pending", awaiting_code: true };
afterEach(() => { cleanup(); vi.useRealTimers(); vi.restoreAllMocks(); });

it.each(["completed", "cancelled", "failed"] as const)("resumes the existing sign-in from setup and shows its %s outcome", async status => {
  vi.useFakeTimers();
  let checks = 0;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    const op = args.op;
    if (op.op === "provider_setup_check" && op.instance_id === "docs") {
      checks++;
      return checks === 1 ? { pending_login: pending } : { ready: status === "completed" };
    }
    if (op.op === "provider_login_status" && op.login_id === "existing") return { login: { ...pending, status } };
    throw new Error("Wrong sign-in session");
  });
  render(ProviderSetup, { instanceId: "docs", pollMs: 100 });
  await fireEvent.click(screen.getByRole("button", { name: /check setup/i }));
  expect(screen.getByTestId("login-code-input")).toBeVisible();
  expect(screen.queryByTestId("login-open-google")).toBeNull();
  expect(screen.getByTestId("login-code-submit")).toBeDisabled();
  await vi.advanceTimersByTimeAsync(100);
  await tick();
  const result = screen.getByTestId("login-status");
  expect(result).toHaveAttribute("data-status", status);
  expect(result).toHaveTextContent(status === "failed" ? i18n.t("providerSetup.login.failed", { detail: "—" }) : i18n.t(`providerSetup.login.${status}`));
  expect(screen.getByTestId("setup-ready").hasAttribute("data-ready")).toBe(status === "completed");
  await vi.advanceTimersByTimeAsync(1000);
  expect(checks).toBe(2);
});

it("stops reading sign-in status when setup closes during an outstanding poll", async () => {
  vi.useFakeTimers();
  let polls = 0;
  let finish!: (value: unknown) => void;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    if (args.op.op === "provider_login_start") return { login: pending };
    if (args.op.op === "provider_login_status") {
      polls++;
      return new Promise(resolve => { finish = resolve; });
    }
    throw new Error("Unexpected setup request");
  });
  const view = render(ProviderSetup, { instanceId: "docs", initialLogin: true, pollMs: 100 });
  await vi.advanceTimersByTimeAsync(100);
  expect(polls).toBe(1);
  view.unmount();
  finish({ login: pending });
  await vi.advanceTimersByTimeAsync(100);
  expect(polls).toBe(1);
});

it("does not open the sign-in page for a sign-in reply that arrives after setup closed", async () => {
  vi.mocked(openExternal).mockClear();
  let finish!: (value: unknown) => void;
  vi.spyOn(daemon, "request").mockImplementation(async (_, args) => {
    if (!("op" in args)) throw new Error("Unexpected host request");
    if (args.op.op === "provider_login_start") return new Promise(resolve => { finish = resolve; });
    throw new Error("Unexpected setup request");
  });
  const view = render(ProviderSetup, { instanceId: "docs", initialLogin: true, pollMs: 100 });
  await vi.waitFor(() => expect(finish).toBeTypeOf("function"));
  view.unmount();
  finish({ login: { ...pending, verification_uri: "https://accounts.google.com/device" } });
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(openExternal).not.toHaveBeenCalled();
});
