/**
 * Wave 14C against the demo daemon: the Tamma AI panel switches between "On this computer"
 * (free) and Tamma AI, shows device identity, registers / revokes the device, and
 * surfaces ENTITLEMENT.TAMMA_AI_REQUIRED / WORKFLOW.VERSION_RETIRED guidance. No credential
 * and no workflow definition ever crosses the WebView, which the op spy asserts.
 */
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tammaAi } from "../../brain/brain.svelte";
import { guidanceFor, normalizeBrainStatus, shortThumb } from "../../brain/tamma-ai";
import { i18n } from "../../i18n/i18n.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { daemon } from "../../stores/daemon.svelte";
import TammaAiPanel from "../prefs/TammaAiPanel.svelte";
import StatusBar from "../status/StatusBar.svelte";

function opsSent(spy: ReturnType<typeof vi.spyOn>): Record<string, unknown>[] {
  return spy.mock.calls.filter((c: unknown[]) => c[0] === "daemon_call").map((c: unknown[]) => (c[1] as { op: Record<string, unknown> }).op);
}

describe("Wave 14C Tamma AI normalizers", () => {
  it("reads status defensively and never invents paid mode", () => {
    const st = normalizeBrainStatus({ mode: "paid_tamma_ai", tamma_ai_enabled: "yes", seat_tier: "<b>", active_runs: -3 });
    expect(st.enabled).toBe(false);
    expect(st.mode).toBe("free_basic_local");
    expect(st.seatTier).toBe("free");
    expect(st.activeRuns).toBe(0);
    expect(normalizeBrainStatus(null).deviceId).toBe("");
  });

  it("reads the engine defensively: full by default, choosable only for a signed-in paid seat", () => {
    const odd = normalizeBrainStatus({ engine: "fast", engine_choice: 3, engine_choosable: true, signed_in: false });
    expect(odd.engine).toBe("full");
    expect(odd.engineChoice).toBe("full");
    expect(odd.engineChoosable).toBe(false);
    const lite = normalizeBrainStatus({ engine: "lite", engine_choice: "lite", engine_choosable: true, signed_in: true });
    expect(lite.engine).toBe("lite");
    expect(lite.engineChoice).toBe("lite");
    expect(lite.engineChoosable).toBe(true);
  });

  it("maps guidance codes", () => {
    expect(guidanceFor("ENTITLEMENT.TAMMA_AI_REQUIRED")).toBe("entitlement");
    expect(guidanceFor("WORKFLOW.VERSION_RETIRED")).toBe("retired");
    expect(guidanceFor("WORKFLOW.NOT_AVAILABLE")).toBe("notAvailable");
    expect(guidanceFor("BRAIN.CLIENT_UPDATE_REQUIRED")).toBe("updateRequired");
    expect(guidanceFor("TAMMA_AI.CLIENT_UPDATE_REQUIRED")).toBe("updateRequired");
    expect(guidanceFor("PROTOCOL.UPDATE_REQUIRED")).toBe("updateRequired");
    i18n.setLocale("en");
    expect(i18n.t("tammaAi.guide.notAvailable")).toBe("This flow is not available yet.");
    expect(i18n.t("tammaAi.guide.updateRequired")).toBe("Tamma needs an update to run this workflow. Update Tamma and try again.");
    expect(guidanceFor("CELL.UNAVAILABLE")).toBe("cell");
    expect(guidanceFor("DAEMON.RPC_ERROR")).toBeNull();
    expect(shortThumb("abcdefghijklmnop")).toBe("abcdef…mnop");
  });
});

describe("Wave 14C Tamma AI panel", () => {
  beforeEach(async () => {
    i18n.setLocale("en");
    tammaAi.reset();
    await daemon.start(new DemoTransport({ replyDelayMs: 0 }));
  });
  afterEach(() => {
    cleanup();
    daemon.stop();
    tammaAi.reset();
    vi.restoreAllMocks();
  });

  it("starts Free, switches to Tamma AI, links and unlinks the device", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-mode")).toHaveAttribute("data-mode", "free_basic_local"));
    expect(screen.getByRole("radio", { name: "On this computer" })).toHaveAttribute("aria-checked", "true");
    expect(screen.getByTestId("tamma-ai-mode")).toHaveTextContent("Your coding tools plan the steps themselves. Free.");
    // The demo account is signed in: the page says so, and that this computer isn't linked.
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Signed in. This computer isn't linked yet.");
    expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Not linked");
    expect(screen.getByTestId("tamma-ai-device")).toHaveTextContent("dev-demo0c0ffee");
    expect(screen.getByTestId("tamma-ai-link-why")).toHaveTextContent("Linking turns Tamma AI on.");

    await userEvent.click(screen.getByRole("radio", { name: "Tamma AI" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-mode")).toHaveAttribute("data-mode", "paid_tamma_ai"));
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Signed in. This computer isn't linked yet.");

    await userEvent.click(screen.getByRole("button", { name: "Accept and link this computer" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Linked"));
    expect(screen.getByTestId("tamma-ai-connection")).toHaveTextContent("Connected to Tamma AI");

    await userEvent.click(screen.getByRole("button", { name: "Unlink this computer" }));
    await waitFor(() => expect(screen.getByTestId("tamma-ai-registered")).toHaveTextContent("Not linked"));

    expect(opsSent(spy).map((op)=>op["op"]).indexOf("brain_workflow_consent")).toBeLessThan(opsSent(spy).map((op)=>op["op"]).indexOf("brain_device_register"));
    const allowed = new Set(["op", "tamma_ai_enabled", "label", "device_id"]);
    const sent = opsSent(spy);
    expect(sent.map((o) => o["op"])).toEqual(expect.arrayContaining(["brain_status", "brain_configure", "brain_workflow_consent", "brain_device_register", "brain_device_revoke"]));
    for (const op of sent) for (const k of Object.keys(op)) expect(allowed.has(k), `${String(op["op"])}.${k}`).toBe(true);
  });

  it("lets a paid seat choose the engine and shows why a signed-out one cannot", async () => {
    const spy = vi.spyOn(daemon, "request");
    render(TammaAiPanel);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-mode")).toBeInTheDocument());
    // Only shown with Tamma AI on.
    expect(screen.queryByTestId("tamma-ai-engine")).toBeNull();
    await tammaAi.setEnabled(true);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-engine")).toHaveAttribute("data-engine", "full"));
    const full = screen.getByTestId("tamma-ai-engine-full");
    const lite = screen.getByTestId("tamma-ai-engine-lite");
    expect(full).toHaveAttribute("aria-checked", "true");
    expect(lite).toBeEnabled();
    expect(screen.getByTestId("tamma-ai-engine-note")).toHaveTextContent("Lite runs a smaller set of workflows");

    // Signed in and connected, the account names the engine in use.
    expect(screen.queryByTestId("tamma-ai-engine-in-use")).toBeNull();
    await tammaAi.link(true);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-engine-in-use")).toHaveTextContent("Engine in use: Tamma AI (full)"));

    await userEvent.click(lite);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-engine")).toHaveAttribute("data-engine", "lite"));
    expect(screen.getByTestId("tamma-ai-engine-in-use")).toHaveTextContent("Engine in use: Tamma AI Lite");
    expect(screen.getByTestId("tamma-ai-engine-lite")).toHaveAttribute("aria-checked", "true");
    expect(opsSent(spy)).toContainEqual({ op: "brain_configure", engine: "lite" });

    // Signed out, the seat counts as free: Lite, and the choice is disabled with the reason.
    await tammaAi.signOut();
    await waitFor(() => expect(screen.getByTestId("tamma-ai-engine-full")).toBeDisabled());
    expect(screen.getByTestId("tamma-ai-engine-lite")).toBeDisabled();
    expect(screen.getByTestId("tamma-ai-engine-lite")).toHaveAttribute("aria-checked", "true");
    expect(screen.getByTestId("tamma-ai-engine-note")).toHaveTextContent("Sign in with a paid plan to choose the engine.");
    expect(screen.queryByTestId("tamma-ai-engine-in-use")).toBeNull();
  });

  it("renders in Arabic (RTL) with translated mode labels", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    try {
      render(TammaAiPanel);
      await waitFor(() => expect(screen.getByRole("radio", { name: "على هذا الحاسوب" })).toBeInTheDocument());
      expect(document.documentElement.dir).toBe("rtl");
    } finally {
      i18n.setExperimental([]);
      i18n.setLocale("en");
    }
  });

  it("shows the mode pill in the status bar and opens preferences", async () => {
    render(StatusBar);
    await waitFor(() => expect(screen.getByTestId("tamma-ai-pill")).toHaveAttribute("data-mode", "free_basic_local"));
    expect(screen.getByTestId("tamma-ai-pill")).toHaveTextContent("This computer");
    expect(screen.getByRole("button", { name: /Tamma plans on: This computer/ })).toBeInTheDocument();
  });

  it("shows update guidance with an Update Tamma button on capability/426 refusal", async () => {
    const { updates } = await import("../../stores/updates.svelte");
    const { ui } = await import("../../stores/ui.svelte");
    const checkSpy = vi.spyOn(updates, "check").mockResolvedValue();
    const settingsSpy = vi.spyOn(ui, "showSettings");
    render(TammaAiPanel);
    expect(guidanceFor("client_update_required")).toBe("updateRequired");
    expect(guidanceFor("PROTOCOL.UPDATE_REQUIRED")).toBe("updateRequired");
    expect(guidanceFor("TAMMA_AI.CLIENT_UPDATE_REQUIRED")).toBe("updateRequired");
    tammaAi.failure = {
      code: "client_update_required",
      message: "raw server message must not be shown",
      guidance: guidanceFor("client_update_required"),
    };
    const banner = await screen.findByTestId("tamma-ai-guidance");
    expect(banner).toHaveTextContent("Tamma needs an update to run this workflow. Update Tamma and try again.");
    expect(banner).not.toHaveTextContent("raw server message");
    const btn = screen.getByTestId("tamma-ai-update-button");
    expect(btn).toHaveTextContent("Update Tamma");
    await userEvent.click(btn);
    expect(settingsSpy).toHaveBeenCalledWith("updates");
    expect(checkSpy).toHaveBeenCalled();
  });
});
