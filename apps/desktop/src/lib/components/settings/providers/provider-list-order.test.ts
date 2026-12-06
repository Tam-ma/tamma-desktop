// The Add provider list: every built-in provider is visible with nothing behind "Show more",
// ordered installed and signed in, then installed, then not installed.
import { cleanup, render, screen, waitFor } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import AddProviderInstanceDialog from "./AddProviderInstanceDialog.svelte";
import { orderDriversBySetup } from "./AddProviderInstanceDialog.logic";
import { ALL_CLI_DRIVERS } from "./providerDriverMeta";
import { providerSettingsStore } from "./providerStore.svelte";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

const SETUP: Record<string, { installed: boolean; auth_state: string }> = {
  antigravity: { installed: true, auth_state: "authenticated" },
  codex: { installed: true, auth_state: "required" },
  pi: { installed: true, auth_state: "authenticated" },
  gemini: { installed: true, auth_state: "unknown" },
};

beforeEach(() => {
  providerSettingsStore.instances = [];
  providerSettingsStore.detectionsByInstance = {};
  providerSettingsStore.detectionsByDriver = {};
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("orderDriversBySetup", () => {
  it("puts signed in first, then installed, then not installed, keeping the table's order in each group", () => {
    const det = (installed: boolean, authState: string) => ({ installed, authState });
    const order = orderDriversBySetup(ALL_CLI_DRIVERS, {
      antigravity: det(true, "authenticated"),
      codex: det(true, "required"),
      pi: det(true, "authenticated"),
      gemini: det(true, "unknown"),
      claudeAgent: det(false, "unknown"),
    }).map((d) => d.driverKind);
    expect(order).toEqual(["pi", "antigravity", "codex", "gemini", "claudeAgent", "cursor", "opencode"]);
  });

  it("keeps every provider and the table's order before anything is checked", () => {
    expect(orderDriversBySetup(ALL_CLI_DRIVERS, {})).toEqual([...ALL_CLI_DRIVERS]);
  });
});

describe("Add provider list", () => {
  it("shows every built-in provider, Antigravity included, with no Show more", async () => {
    vi.spyOn(daemon, "request").mockImplementation(async (_cmd, args) => {
      if (!("op" in args)) return [];
      if (args.op.op === "provider_detect") {
        const s = SETUP[args.op.driver as string] ?? { installed: false, auth_state: "unknown" };
        return { driver: args.op.driver, binary_name: args.op.driver, ...s };
      }
      if (args.op.op === "provider_signins_detect") return { sign_ins: [] };
      return [];
    });
    render(AddProviderInstanceDialog, { open: true, existingIds: new Set<string>(), onCreated: () => {} });
    expect(screen.queryByTestId("wizard-show-more")).toBeNull();
    expect(screen.queryByText(/Show more/)).toBeNull();
    for (const d of ALL_CLI_DRIVERS) expect(screen.getByTestId(`wizard-driver-${d.driverKind}`)).toBeVisible();

    const order = () => screen.getAllByRole("radio").map((el) => el.dataset["testid"]!.replace("wizard-driver-", ""));
    await waitFor(() => expect(order()).toEqual(["pi", "antigravity", "codex", "gemini", "claudeAgent", "cursor", "opencode"]));
    expect(screen.getAllByTestId("wizard-driver-signed-in")).toHaveLength(2);
  });
});
