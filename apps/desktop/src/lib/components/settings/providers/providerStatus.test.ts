import { describe, expect, it } from "vitest";
import {
  cannotRunReason,
  formatRelativeChecked,
  getProviderStatusKey,
  getProviderSummary,
  getProviderVersionLabel,
  normalizeAccentColor,
  normalizeDetection,
  normalizeProviderInstance,
  type ProviderDetection,
} from "./providerStatus";
import { ALL_CLI_DRIVERS, installDocsFor } from "./providerDriverMeta";

function makeDetection(patch: Partial<ProviderDetection> = {}): ProviderDetection {
  return {
    driver: "claudeAgent",
    binaryName: "claude",
    binaryPath: "/usr/local/bin/claude",
    installed: true,
    version: "2.1.14",
    authState: "authenticated",
    authMethod: "claude-subscription",
    authEmail: "dev@example.com",
    authDetail: "Signed in",
    loginCommand: ["claude", "auth", "login"],
    checkedAtMs: 1_700_000_000_000,
    ...patch,
  };
}

describe("providerStatus", () => {
  it("shows an account that can't run as needing attention, with its reason and no sign-in", () => {
    const detection = normalizeDetection({
      driver: "antigravity", installed: true, binary_name: "agy", auth_state: "cannot_run",
      auth_reason: "agy_sign_in_unconfirmed", auth_detail: "raw English", login_command: ["agy", "acp", "--login"],
    })!;
    expect(detection.authState).toBe("cannot_run");
    expect(detection.authReason).toBe("agy_sign_in_unconfirmed");
    expect(detection.loginCommand).toBeNull();
    const instance = { enabled: true, driver: "antigravity" };
    expect(getProviderStatusKey(instance, detection)).toBe("warning");
    const summary = getProviderSummary(instance, detection);
    expect(summary.headline).toBe("Needs attention");
    expect(summary.detail).toMatch(/^Tamma couldn't confirm that this separate Antigravity account is using its own sign-in/);
    // An unknown code still says something true.
    expect(getProviderSummary(instance, { ...detection, authReason: "other" }).detail)
      .toBe("This account can't run with the installed version of its tool.");
  });

  it("marks a separate Antigravity account on agy 1.5.22+ as signing in with a code", () => {
    const signedOut = normalizeDetection({
      driver: "antigravity", installed: true, binary_name: "agy", auth_state: "required", login_flow: "code",
    })!;
    expect(signedOut.loginFlow).toBe("code");
    expect(signedOut.loginCommand).toBeNull();
    expect(normalizeDetection({ driver: "antigravity", auth_state: "required", login_flow: "terminal" })!.loginFlow).toBeNull();
    expect(normalizeDetection({ driver: "antigravity", auth_state: "cannot_run", login_flow: "code" })!.loginFlow).toBeNull();
  });

  it("normalizes accent colors and rejects invalid strings", () => {
    expect(normalizeAccentColor("#2563EB")).toBe("#2563eb");
    expect(normalizeAccentColor("  #d97757  ")).toBe("#d97757");
    expect(normalizeAccentColor("#fff")).toBeNull();
    expect(normalizeAccentColor("blue")).toBeNull();
    expect(normalizeAccentColor("")).toBeNull();
  });

  it("normalizes CLI provider instances and drops non-CLI API/HTTP drivers", () => {
    const cli = normalizeProviderInstance({
      instance_id: "claude-work",
      driver: "claude",
      display_name: "Claude Work",
      profile_env: "CLAUDE_CONFIG_DIR",
      enabled: true,
      accent_color: "#D97757",
      config: { binary: "/usr/local/bin/claude" },
      models: ["claude-sonnet-4-6", ""],
      config_generation: 3,
    });
    expect(cli).toEqual({
      instanceId: "claude-work",
      driver: "claudeAgent",
      displayName: "Claude Work",
      accountHome: "system",
      profileEnvVar: "CLAUDE_CONFIG_DIR",
      account: "",
      plan: "",
      enabled: true,
      accentColor: "#d97757",
      binaryPath: "/usr/local/bin/claude",
      models: ["claude-sonnet-4-6"],
      state: "active",
      generation: 3,
    });

    // Non-CLI API key drivers must not appear in Settings -> Providers.
    expect(
      normalizeProviderInstance({
        instance_id: "anthropic-api",
        driver: "anthropicApi",
        display_name: "Anthropic API",
      }),
    ).toBeNull();
    expect(
      normalizeProviderInstance({
        instance_id: "openai-api",
        driver: "openaiApi",
        display_name: "OpenAI API",
      }),
    ).toBeNull();
  });

  it("normalizes detection payloads from tammad and Tauri", () => {
    const det = normalizeDetection({
      driver: "codex",
      binary_name: "codex",
      binary_path: "/opt/homebrew/bin/codex",
      installed: true,
      version: "0.42.0",
      auth_state: "required",
      auth_method: null,
      auth_email: null,
      auth_detail: "Not logged in",
      login_command: ["codex", "login"],
      checked_at_ms: 123456,
    });
    expect(det).toMatchObject({
      driver: "codex",
      installed: true,
      version: "0.42.0",
      authState: "required",
      loginCommand: ["codex", "login"],
      checkedAtMs: 123456,
    });
  });

  it("derives status key and summary for disabled, missing, unauthenticated, and ready instances", () => {
    expect(getProviderStatusKey({ enabled: false, driver: "codex" }, makeDetection())).toBe("disabled");
    expect(getProviderSummary({ enabled: false, driver: "codex" }, makeDetection()).headline).toBe("Disabled");

    const missing = makeDetection({ installed: false, binaryPath: null, version: null, authState: "unknown" });
    expect(getProviderStatusKey({ enabled: true, driver: "claudeAgent" }, missing)).toBe("error");
    expect(getProviderSummary({ enabled: true, driver: "claudeAgent" }, missing).headline).toBe("Not found");

    const unauth = makeDetection({ authState: "required", authEmail: null });
    expect(getProviderStatusKey({ enabled: true, driver: "claudeAgent" }, unauth)).toBe("warning");
    expect(getProviderSummary({ enabled: true, driver: "claudeAgent" }, unauth).headline).toBe("Not signed in");

    const ready = makeDetection();
    expect(getProviderStatusKey({ enabled: true, driver: "claudeAgent" }, ready)).toBe("ready");
    expect(getProviderSummary({ enabled: true, driver: "claudeAgent" }, ready).headline).toBe(
      "Signed in as dev@example.com",
    );
  });

  it("says an account not signed in uses its saved API key, and only when it isn't signed in", () => {
    const raw = { driver: "claudeAgent", installed: true, auth_state: "required", uses_api_key: true, checked_at_ms: 1 };
    const det = normalizeDetection(raw)!;
    expect(det.usesApiKey).toBe(true);
    expect(getProviderStatusKey({ enabled: true, driver: "claudeAgent" }, det)).toBe("ready");
    expect(getProviderSummary({ enabled: true, driver: "claudeAgent" }, det)).toEqual({
      headline: "Uses an API key",
      detail: "Not signed in. Turns use the API key saved in Environment.",
    });
    // Signed in wins; a missing or non-true flag means nothing.
    expect(normalizeDetection({ ...raw, auth_state: "authenticated" })!.usesApiKey).toBe(false);
    expect(normalizeDetection({ ...raw, uses_api_key: "yes" })!.usesApiKey).toBe(false);
    expect(getProviderSummary({ enabled: true, driver: "claudeAgent" }, normalizeDetection({ ...raw, uses_api_key: undefined })!).headline)
      .toBe("Not signed in");
  });

  it("formats version labels and relative check timestamps", () => {
    expect(getProviderVersionLabel("2.1.14")).toBe("v2.1.14");
    expect(getProviderVersionLabel("v0.42.0")).toBe("v0.42.0");
    expect(getProviderVersionLabel("")).toBeNull();
    expect(formatRelativeChecked(100_000, 105_000)).toBe("Checked just now");
    expect(formatRelativeChecked(100_000, 145_000)).toBe("Checked 45s ago");
    expect(formatRelativeChecked(100_000, 100_000 + 3 * 60_000)).toBe("Checked 3m ago");
    expect(formatRelativeChecked(null, 100_000)).toBeNull();
  });
});

describe("a tool Tamma can't find", () => {
  it("reads whether only the desktop app is installed, and another app's copy", () => {
    const det = normalizeDetection({
      driver: "antigravity",
      binary_name: "agy",
      installed: false,
      auth_state: "unknown",
      auth_detail: "The desktop app is installed, but not its command-line tool `agy`.",
      // An older service still sends the folders it looked in: they are not kept for display.
      searched: ["D:\\Profiles\\dev\\AppData\\Local\\agy\\bin"],
      app_installed: true,
      checked_at_ms: 1,
    });
    expect(det?.appInstalled).toBe(true);
    expect(det?.otherAppCopy).toBe(false);
    expect(det && "searched" in det).toBe(false);
    const summary = getProviderSummary({ enabled: true, driver: "antigravity" }, det!);
    expect(summary.headline).toContain("agy");
    expect(summary.headline).not.toContain("PATH");
    const copy = normalizeDetection({ driver: "antigravity", binary_name: "agy", installed: true, other_app_copy: true });
    expect(copy?.otherAppCopy).toBe(true);
  });

  it("never says only 'not on PATH'", () => {
    const summary = getProviderSummary(
      { enabled: true, driver: "claudeAgent" },
      makeDetection({ installed: false, authDetail: "", binaryPath: null }),
    );
    expect(summary.headline).toBe("Not found");
    expect(summary.detail).not.toContain("PATH");
  });

  it("links official install steps only for built-in tools", () => {
    expect(installDocsFor("claudeAgent")).toBe("https://code.claude.com/docs/en/setup");
    expect(installDocsFor("antigravity")).toBe("https://antigravity.google/docs/getting-started");
    for (const d of ALL_CLI_DRIVERS) expect(installDocsFor(d.driverKind)).toMatch(/^https:\/\//);
    // ACP agents' links come from the registry: never shown as install steps.
    expect(installDocsFor("acpRegistry:goose")).toBeNull();
    expect(installDocsFor("unknown")).toBeNull();
  });
});

describe("cannotRunReason", () => {
  it("says why a multi-line message couldn't go through a .cmd file", () => {
    expect(cannotRunReason("multiline_through_batch_shim")).toContain(".cmd");
    expect(cannotRunReason("something_newer")).toBe(cannotRunReason(null));
  });
});
