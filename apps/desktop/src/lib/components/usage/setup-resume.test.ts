import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tick } from "svelte";
import { i18n } from "../../i18n/i18n.svelte";
import { daemon } from "../../stores/daemon.svelte";
import ProviderSetup from "./ProviderSetup.svelte";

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

// BUG: a pending status reply starts another polling timer after leaving account setup.
it.fails("stops reading sign-in status when setup closes during an outstanding poll", async () => {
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
