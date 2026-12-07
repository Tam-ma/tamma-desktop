import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { daemon } from "../../stores/daemon.svelte";
import TammaAiPanel from "./TammaAiPanel.svelte";

afterEach(() => { cleanup(); tammaAi.reset(); vi.restoreAllMocks(); });

function account({ expired, entitled }: { expired: boolean; entitled: boolean }) {
  let signedIn = true;
  let enabled = true;
  vi.spyOn(daemon, "request").mockImplementation(async (cmd, args) => {
    if (cmd !== "daemon_call" || !("op" in args)) throw new Error("Unexpected host command");
    const op = args.op;
    if (op.op === "brain_logout") signedIn = false;
    if (op.op === "brain_configure") enabled = op.tamma_ai_enabled ?? enabled;
    if (op.op === "brain_login_start") return { login_id: "renew", status: "pending", user_code: "RENEW" };
    return { signed_in: signedIn, seat_tier: signedIn ? "pro" : "free", tamma_ai_enabled: enabled,
      tamma_ai_entitled: entitled, seat_refreshable: !expired, seat_expires_at_ms: expired ? 1 : null };
  });
  render(TammaAiPanel);
}

it("starts a fresh sign-in after a nonrenewable seat expires", async () => {
  account({ expired: true, entitled: true });
  expect(await screen.findByTestId("tamma-ai-expired")).toBeVisible();
  await fireEvent.click(screen.getByTestId("tamma-ai-sign-in"));
  expect(await screen.findByTestId("tamma-ai-user-code")).toHaveTextContent("RENEW");
  expect(screen.queryByTestId("tamma-ai-expired")).toBeNull();
});

it("forgets an expired seat and returns to the signed-out controls", async () => {
  account({ expired: true, entitled: true });
  await fireEvent.click(await screen.findByTestId("tamma-ai-sign-out"));
  await waitFor(() => expect(screen.queryByTestId("tamma-ai-expired")).toBeNull());
  expect(screen.getByTestId("tamma-ai-sign-in")).toBeEnabled();
  expect(screen.queryByTestId("tamma-ai-sign-out")).toBeNull();
});

it("explains the missing entitlement and switches the account to free mode", async () => {
  account({ expired: false, entitled: false });
  expect(await screen.findByTestId("tamma-ai-not-entitled")).toBeVisible();
  await fireEvent.click(screen.getByTestId("tamma-ai-free"));
  await waitFor(() => expect(screen.getByTestId("tamma-ai-free")).toHaveAttribute("aria-checked", "true"));
  expect(screen.getByTestId("tamma-ai-paid")).toHaveAttribute("aria-checked", "false");
});
