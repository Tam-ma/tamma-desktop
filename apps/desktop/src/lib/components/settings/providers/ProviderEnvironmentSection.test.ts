import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { agentEnvFields, normalizeEnvironment, otherRows } from "./accountEnvironment";
import ProviderEnvironmentSection from "./ProviderEnvironmentSection.svelte";
import { normalizeProviderInstance, type ProviderInstance } from "./providerStatus";
import { PROVIDERS_STORAGE_KEY, providerSettingsStore } from "./providerStore.svelte";

const KEY = "zai-ui-canary-41f";

type Row = { name: string; secret: boolean; value?: string };

/** What tammad answers: secret rows carry only `set`, never a value. */
function view(rows: Row[], generation = 5): Record<string, unknown> {
  return {
    instance_id: "glm",
    driver: "acpRegistry:glm-acp-agent",
    display_name: "GLM",
    enabled: true,
    state: "active",
    models: [],
    config: {},
    config_generation: generation,
    environment: rows.map((r) => (r.secret ? { name: r.name, secret: true, set: true } : { name: r.name, secret: false, value: r.value ?? "" })),
  };
}

function instance(rows: Row[]): ProviderInstance {
  const inst = normalizeProviderInstance(view(rows));
  if (!inst) throw new Error("fixture must normalize");
  return inst;
}

describe("ProviderEnvironmentSection", () => {
  let calls: Array<Record<string, unknown>>;
  let rows: Row[];

  beforeEach(() => {
    localStorage.clear();
    providerSettingsStore.load();
    calls = [];
    rows = [];
    vi.spyOn(daemon, "request").mockImplementation(async (_method: string, params?: unknown) => {
      const op = (params as { op: Record<string, unknown> }).op;
      calls.push(op);
      const name = String(op["name"]);
      rows = rows.filter((r) => r.name !== name);
      if (op["op"] === "provider_account_env_set") {
        rows.push(op["secret"] ? { name, secret: true } : { name, secret: false, value: String(op["value"]) });
      }
      return view(rows, 6);
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    cleanup();
  });

  it("shows GLM's API key and base URL fields, and a saved key only as Set", async () => {
    const { container } = render(ProviderEnvironmentSection, { instance: instance([{ name: "Z_AI_API_KEY", secret: true }]) });
    expect(screen.getByText("Environment")).toBeInTheDocument();
    const key = screen.getByTestId("account-env-field-Z_AI_API_KEY");
    expect(within(key).getByText("API key")).toBeInTheDocument();
    expect(within(key).getByTestId("account-env-set-Z_AI_API_KEY")).toHaveTextContent("Set");
    expect(within(key).getByRole("button", { name: "Replace" })).toBeInTheDocument();
    expect(within(key).getByRole("button", { name: "Remove" })).toBeInTheDocument();
    // No field holds (or could show) the saved value.
    expect(within(key).queryByRole("textbox")).toBeNull();
    expect(key.querySelector("input")).toBeNull();
    const base = screen.getByTestId("account-env-field-ACP_GLM_BASE_URL");
    expect(within(base).getByText("Base URL (optional)")).toBeInTheDocument();
    expect(container.innerHTML).not.toContain(KEY);
  });

  it("sets a new key through a masked field, sends it once, and never keeps it on screen", async () => {
    const user = userEvent.setup();
    const { container } = render(ProviderEnvironmentSection, { instance: instance([]) });
    const input = screen.getByTestId("account-env-input-Z_AI_API_KEY") as HTMLInputElement;
    expect(input.type).toBe("password");
    await user.type(input, KEY);
    await user.click(screen.getByTestId("account-env-save-Z_AI_API_KEY"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toEqual({
      op: "provider_account_env_set",
      instance_id: "glm",
      expected_generation: 5,
      name: "Z_AI_API_KEY",
      value: KEY,
      secret: true,
    });
    // The stored account now says "Set"; the value is gone from the page and from local storage.
    const saved = providerSettingsStore.instances.find((i) => i.instanceId === "glm");
    expect(saved?.environment).toEqual([{ name: "Z_AI_API_KEY", secret: true }]);
    expect(container.innerHTML).not.toContain(KEY);
    expect(localStorage.getItem(PROVIDERS_STORAGE_KEY) ?? "").not.toContain(KEY);
    expect(localStorage.getItem(PROVIDERS_STORAGE_KEY) ?? "").not.toContain("Z_AI_API_KEY");
  });

  it("replaces a saved key, and Cancel goes back without sending anything", async () => {
    const user = userEvent.setup();
    render(ProviderEnvironmentSection, { instance: instance([{ name: "Z_AI_API_KEY", secret: true }]) });
    await user.click(screen.getByTestId("account-env-replace-Z_AI_API_KEY"));
    const input = screen.getByTestId("account-env-input-Z_AI_API_KEY") as HTMLInputElement;
    expect(input.type).toBe("password");
    expect(input.value).toBe("");
    expect(input).toHaveAccessibleName("New value for API key");
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByTestId("account-env-set-Z_AI_API_KEY")).toBeInTheDocument();
    expect(calls).toHaveLength(0);

    await user.click(screen.getByTestId("account-env-replace-Z_AI_API_KEY"));
    await user.type(screen.getByTestId("account-env-input-Z_AI_API_KEY"), `${KEY}-2`);
    await user.click(screen.getByTestId("account-env-save-Z_AI_API_KEY"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toMatchObject({ op: "provider_account_env_set", name: "Z_AI_API_KEY", value: `${KEY}-2`, secret: true });
  });

  it("removes a saved key", async () => {
    const user = userEvent.setup();
    render(ProviderEnvironmentSection, { instance: instance([{ name: "Z_AI_API_KEY", secret: true }]) });
    await user.click(screen.getByTestId("account-env-remove-Z_AI_API_KEY"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toEqual({ op: "provider_account_env_remove", instance_id: "glm", expected_generation: 5, name: "Z_AI_API_KEY" });
  });

  it("saves the base URL as a plain value", async () => {
    const user = userEvent.setup();
    render(ProviderEnvironmentSection, { instance: instance([]) });
    const input = screen.getByTestId("account-env-input-ACP_GLM_BASE_URL") as HTMLInputElement;
    expect(input.type).toBe("text");
    await user.type(input, "https://open.bigmodel.cn/api/coding/paas/v4");
    await user.click(screen.getByTestId("account-env-save-ACP_GLM_BASE_URL"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toMatchObject({ name: "ACP_GLM_BASE_URL", value: "https://open.bigmodel.cn/api/coding/paas/v4", secret: false });
  });

  it("adds any other variable, secret by default, and lists it masked", async () => {
    const user = userEvent.setup();
    const { container } = render(ProviderEnvironmentSection, {
      instance: instance([{ name: "MY_TOKEN", secret: true }, { name: "MY_FLAG", secret: false, value: "on" }]),
    });
    const list = screen.getByTestId("account-env-list");
    expect(within(screen.getByTestId("account-env-row-MY_TOKEN")).getByText("Set")).toBeInTheDocument();
    expect((within(screen.getByTestId("account-env-row-MY_FLAG")).getByRole("textbox") as HTMLInputElement).value).toBe("on");
    expect(within(list).getAllByRole("button", { name: "Remove" })).toHaveLength(2);

    expect((screen.getByTestId("account-env-new-value") as HTMLInputElement).type).toBe("password");
    await user.type(screen.getByTestId("account-env-new-name"), "OTHER_KEY");
    await user.type(screen.getByTestId("account-env-new-value"), KEY);
    await user.click(screen.getByTestId("account-env-new-add"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toMatchObject({ name: "OTHER_KEY", value: KEY, secret: true });
    expect((screen.getByTestId("account-env-new-value") as HTMLInputElement).value).toBe("");
    expect(container.innerHTML).not.toContain(KEY);

    // Turning "Secret" off shows what is typed.
    await user.click(screen.getByTestId("account-env-new-secret"));
    expect((screen.getByTestId("account-env-new-value") as HTMLInputElement).type).toBe("text");
  });

  it("says plainly when a name can't be used, without asking Tamma", async () => {
    const user = userEvent.setup();
    render(ProviderEnvironmentSection, { instance: instance([]) });
    await user.type(screen.getByTestId("account-env-new-name"), "1-bad");
    await user.type(screen.getByTestId("account-env-new-value"), "x");
    await user.click(screen.getByTestId("account-env-new-add"));
    expect(screen.getByRole("alert")).toHaveTextContent(/letters, digits and underscores/);
    expect(calls).toHaveLength(0);
  });

  it("shows a usually plain field saved as secret as Set, not as an empty box", () => {
    render(ProviderEnvironmentSection, { instance: instance([{ name: "ACP_GLM_BASE_URL", secret: true }]) });
    const base = screen.getByTestId("account-env-field-ACP_GLM_BASE_URL");
    expect(within(base).getByTestId("account-env-set-ACP_GLM_BASE_URL")).toHaveTextContent("Set");
    expect(within(base).queryByRole("textbox")).toBeNull();
  });

  it("forgets a half-typed variable when another account is shown", async () => {
    const user = userEvent.setup();
    const { rerender } = render(ProviderEnvironmentSection, { instance: instance([]) });
    await user.type(screen.getByTestId("account-env-new-name"), "MY_TOKEN");
    await user.type(screen.getByTestId("account-env-new-value"), KEY);
    await user.click(screen.getByTestId("account-env-new-secret"));
    const other = normalizeProviderInstance({ ...view([]), instance_id: "glm-2", display_name: "GLM 2" });
    if (!other) throw new Error("fixture must normalize");
    await rerender({ instance: other });
    expect(screen.getByTestId("account-env-new-name")).toHaveValue("");
    const value = screen.getByTestId("account-env-new-value") as HTMLInputElement;
    expect(value.value).toBe("");
    expect(value.type).toBe("password");
    expect(screen.getByTestId("account-env-new-secret")).toBeChecked();
  });

  it("saves Qwen Code's base URL as a plain value", async () => {
    const user = userEvent.setup();
    const qwen = normalizeProviderInstance({ ...view([]), instance_id: "qwen", driver: "acpRegistry:qwen-code", display_name: "Qwen" });
    if (!qwen) throw new Error("fixture must normalize");
    render(ProviderEnvironmentSection, { instance: qwen });
    const input = screen.getByTestId("account-env-input-OPENAI_BASE_URL") as HTMLInputElement;
    expect(input.type).toBe("text");
    await user.type(input, "https://dashscope.example/v1");
    await user.click(screen.getByTestId("account-env-save-OPENAI_BASE_URL"));
    await waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]).toMatchObject({ instance_id: "qwen", name: "OPENAI_BASE_URL", value: "https://dashscope.example/v1", secret: false });
  });

  it("shows Tamma's refusal without the value", async () => {
    vi.mocked(daemon.request).mockRejectedValueOnce(new Error("Tamma sets PATH itself, or it can change which code the agent runs, so it can't be set here."));
    const user = userEvent.setup();
    render(ProviderEnvironmentSection, { instance: instance([]) });
    await user.type(screen.getByTestId("account-env-new-name"), "PATH");
    await user.type(screen.getByTestId("account-env-new-value"), KEY);
    await user.click(screen.getByTestId("account-env-new-add"));
    expect(await screen.findByRole("alert")).toHaveTextContent("can't be set here");
    expect(screen.getByRole("alert").textContent).not.toContain(KEY);
  });
});

describe("account environment rows", () => {
  it("never keeps a value sent for a secret row, and drops malformed names", () => {
    expect(
      normalizeEnvironment([
        { name: "Z_AI_API_KEY", secret: true, set: true, value: "leaked" },
        { name: "ACP_GLM_BASE_URL", secret: false, value: "https://api.z.ai" },
        { name: "BAD NAME", secret: false, value: "x" },
        "junk",
      ]),
    ).toEqual([
      { name: "Z_AI_API_KEY", secret: true },
      { name: "ACP_GLM_BASE_URL", secret: false, value: "https://api.z.ai" },
    ]);
  });

  it("gives GLM its fields and keeps the rest in the generic list", () => {
    expect(agentEnvFields("acpRegistry:glm-acp-agent").map((f) => [f.name, f.secret])).toEqual([
      ["Z_AI_API_KEY", true],
      ["ACP_GLM_BASE_URL", false],
    ]);
    expect(agentEnvFields("claudeAgent")).toEqual([]);
    const rows = normalizeEnvironment([
      { name: "Z_AI_API_KEY", secret: true, set: true },
      { name: "MY_FLAG", secret: false, value: "1" },
    ]);
    expect(otherRows(rows, "acpRegistry:glm-acp-agent").map((r) => r.name)).toEqual(["MY_FLAG"]);
  });

  it("never marks a credential-shaped friendly field as plain", () => {
    const credential = /API_KEY|APIKEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|PRIVATE_KEY|SESSION_KEY|AUTH/i;
    const providerPrefix = /^(OPENAI_|ANTHROPIC_|CLAUDE_|CODEX_|GEMINI_|GOOGLE_|OPENROUTER_|AWS_|AZURE_)/i;
    // Tamma takes these two as plain values from Settings (Qwen Code's base URL and model).
    const plainSettings = new Set(["OPENAI_BASE_URL", "OPENAI_MODEL"]);
    for (const driver of ["acpRegistry:glm-acp-agent", "acpRegistry:qwen-code", "acpRegistry:poolside", "acpRegistry:kimi-code", "acpRegistry:auggie"]) {
      for (const f of agentEnvFields(driver)) {
        if (credential.test(f.name) || (providerPrefix.test(f.name) && !plainSettings.has(f.name))) expect(f.secret, f.name).toBe(true);
      }
    }
    expect(agentEnvFields("acpRegistry:qwen-code").map((f) => [f.name, f.secret])).toEqual([
      ["OPENAI_API_KEY", true],
      ["OPENAI_BASE_URL", false],
      ["OPENAI_MODEL", false],
    ]);
  });
});
