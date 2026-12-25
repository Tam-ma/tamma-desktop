import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { usage } from "../../../stores/usage.svelte";
import { normalizeDetection, normalizeProviderInstance } from "./providerStatus";
import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";

const instance = {
  ...normalizeProviderInstance({ instance_id: "work", driver: "codex", display_name: "Work" })!,
  accountHome: "isolated", generation: 8,
} as const;
const signedIn = normalizeDetection({ driver: "codex", installed: true, auth_state: "authenticated", auth_method: "subscription" })!;
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it("signs out only the selected account revision and refreshes its setup row", async () => {
  let accountSignedIn = true;
  vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if (!("op" in args) || args.op.op !== "provider_account_signout" ||
      args.op.instance_id !== "work" || args.op.expected_generation !== 8) throw new Error("Wrong account or generation");
    accountSignedIn = false;
    return {};
  });
  const props = { instance, detection: signedIn, onRefreshDetection: async () => {
    await view.rerender({ ...props, detection: { ...signedIn, authState: accountSignedIn ? "authenticated" : "required" } });
  } };
  const view = render(ProviderAuthenticationSection, { props });
  await fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
  expect(await screen.findByText(/Not signed in/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
  await waitFor(() => expect(screen.getByRole("button", { name: "Sign in" })).toBeEnabled());
});

it("keeps the signed-in account and permits retry when the daemon refuses sign-out", async () => {
  vi.spyOn(daemon, "request").mockRejectedValue("Account changed");
  render(ProviderAuthenticationSection, { instance, detection: signedIn, onRefreshDetection: async () => {} });
  const button = screen.getByRole("button", { name: "Sign out" });
  await fireEvent.click(button);
  expect(await screen.findByRole("alert")).toHaveTextContent("Account changed");
  expect(screen.getByTestId("provider-auth-section")).toHaveTextContent("Signed in via");
  expect(button).toBeEnabled();
});

it("refreshes limits for the verified registry account, then reports a refused verification", async () => {
  const verified: string[] = [];
  const refresh = vi.spyOn(usage, "checkAccount").mockResolvedValue(undefined);
  const request = vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
    if ("op" in args && args.op.op === "provider_acp_verify") verified.push(args.op.instance_id);
    return {};
  });
  render(ProviderAuthenticationSection, {
    instance: { ...instance, driver: "acpRegistry:example" }, detection: signedIn,
    onRefreshDetection: async () => { if (verified.at(-1) !== "work") throw new Error("Account verification missing"); },
  });
  const button = screen.getByTestId("provider-recheck-btn");
  await fireEvent.click(button);
  expect(refresh).toHaveBeenCalledExactlyOnceWith("work", true);
  request.mockRejectedValueOnce(new Error("Verification refused"));
  await fireEvent.click(button);
  expect(await screen.findByRole("alert")).toHaveTextContent("Verification refused");
  expect(refresh).toHaveBeenCalledTimes(1);
  expect(button).toBeEnabled();
});
