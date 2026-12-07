import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { daemon } from "../../../stores/daemon.svelte";
import { normalizeDetection, normalizeProviderInstance } from "./providerStatus";
import ProviderAuthenticationSection from "./ProviderAuthenticationSection.svelte";
import ProviderAuthTerminal from "./ProviderAuthTerminal.svelte";
import ProvidersSettingsPanel from "../ProvidersSettingsPanel.svelte";
import { PROVIDERS_STORAGE_KEY, providerSettingsStore } from "./providerStore.svelte";
import { loadInheritedFolders, markInheritedFolderSeen } from "./inheritedFolders";
import { existingSignIns } from "./existingSignIns.svelte";

const tauri = vi.hoisted(() => ({
  isTauri: vi.fn(() => false),
  invoke: vi.fn(async (_cmd: string): Promise<string | null> => null),
}));
vi.mock("@tauri-apps/api/core", () => tauri);

vi.mock("./inheritedFolders", () => ({
  loadInheritedFolders: vi.fn(async () => []),
  markInheritedFolderSeen: vi.fn(),
}));

interface FakeDaemonInstance {
  instance_id: string;
  account_home?: unknown;
  account_folder?: string;
  driver: string;
  display_name: string;
  enabled: boolean;
  accent_color: string | null;
  config: { binary?: string };
  models: string[];
  default_model?: string;
  state: string;
  config_generation: number;
}

describe("ProvidersSettingsPanel", () => {
  let daemonInstances: FakeDaemonInstance[];
  let daemonCalls: Array<Record<string, unknown>>;
  let registerFailure: unknown;
  let signIns: unknown[];

  beforeEach(() => {
    localStorage.clear();
    providerSettingsStore.load();
    providerSettingsStore.detectionsByInstance = {};
    providerSettingsStore.detectionsByDriver = {};

    daemonInstances = [];
    daemonCalls = [];
    registerFailure = null;
    signIns = [];

    daemon.connection = { ...daemon.connection, source: "tammad", phase: "connected" };
    daemon.state = {
      ...daemon.state,
      live: {
        state: "connected",
        daemon: daemon.state.live?.daemon ?? null,
        reason: null,
      },
    };

    vi.spyOn(daemon, "request").mockImplementation(async (method: string, params?: unknown) => {
      if (method !== "daemon_call") return {};
      const op = (params as { op?: Record<string, unknown> } | undefined)?.op ?? {};
      daemonCalls.push(op);

      switch (op["op"]) {
        case "provider_acp_agents":
          return ["Kimi Code", "GLM Agent", "Qwen Code", "Goose"].map((name) => ({
            id: name.toLowerCase().replaceAll(" ", "-"), name, binary: "fixture", install: "fixture",
            profile_env: name === "Kimi Code" ? "KIMI_CODE_HOME" : null,
          }));
        case "provider_signins_detect":
          return { sign_ins: signIns };

        case "provider_account_list":
          return {
            accounts: daemonInstances,
            normal_folders: {
              claudeAgent: { folder: "~/.claude", source: null },
              codex: { folder: "~/.codex", source: null },
              opencode: { folder: "~/data/opencode", source: "XDG_DATA_HOME" },
            },
          };

        case "provider_detect": {
          const driver =
            (op["driver"] as string | undefined) ??
            daemonInstances.find((i) => i.instance_id === op["instance_id"])?.driver ??
            "claudeAgent";
          const installed = driver === "claudeAgent" || driver === "codex";
          return {
            driver,
            binary_name: driver === "claudeAgent" ? "claude" : driver,
            binary_path: installed ? `/opt/homebrew/bin/${driver === "claudeAgent" ? "claude" : driver}` : null,
            installed,
            version: installed ? (driver === "claudeAgent" ? "2.1.14" : "0.42.0") : null,
            auth_state: driver === "claudeAgent" ? "authenticated" : installed ? "required" : "unknown",
            auth_method: driver === "claudeAgent" ? "claude-subscription" : null,
            auth_email: driver === "claudeAgent" ? "dev@example.com" : null,
            auth_detail: installed ? "Detected" : "CLI not found on PATH",
            ...(installed ? {} : { searched: ["/usr/bin", "/opt/homebrew/bin", "/home/dev/.local/bin"] }),
            login_command: driver === "claudeAgent" ? ["claude", "auth", "login"] : [driver, "login"],
            checked_at_ms: Date.now(),
          };
        }

        case "provider_account_register": {
          if (registerFailure) throw registerFailure;
          const created: FakeDaemonInstance = {
            instance_id: String(op["instance_id"]),
            account_home: op["account_home"],
            driver: String(op["driver"]),
            display_name: String(op["display_name"] ?? op["instance_id"]),
            enabled: op["enabled"] !== false,
            accent_color: (op["accent_color"] as string | undefined) ?? null,
            config: op["binary"] ? { binary: String(op["binary"]) } : {},
            models: String(op["driver"]) === "claudeAgent" ? ["claude-sonnet-4-6", "claude-opus-4-6"] : ["gpt-5.4"],
            state: "active",
            config_generation: 1,
          };
          daemonInstances = [...daemonInstances, created];
          return created;
        }

        case "provider_account_update": {
          const id = String(op["instance_id"]);
          const idx = daemonInstances.findIndex((i) => i.instance_id === id);
          if (idx < 0) throw new Error("not found");
          const cur = daemonInstances[idx]!;
          const next: FakeDaemonInstance = {
            ...cur,
            account_home: op["account_home"] ?? cur.account_home,
            ...(typeof op["default_model"] === "string" && {default_model: op["default_model"]}),
            models: Array.isArray(op["models"]) ? op["models"] as string[] : [...new Set([...cur.models, ...(op["default_model"] ? [String(op["default_model"])] : [])])],
            display_name: typeof op["display_name"] === "string" ? op["display_name"] : cur.display_name,
            enabled: typeof op["enabled"] === "boolean" ? op["enabled"] : cur.enabled,
            accent_color:
              typeof op["accent_color"] === "string"
                ? op["accent_color"] || null
                : cur.accent_color,
            config:
              typeof op["binary"] === "string"
                ? op["binary"]
                  ? { binary: op["binary"] }
                  : {}
                : cur.config,
            config_generation: cur.config_generation + 1,
          };
          daemonInstances = daemonInstances.map((i, k) => (k === idx ? next : i));
          return next;
        }

        case "provider_account_remove": {
          const id = String(op["instance_id"]);
          daemonInstances = daemonInstances.filter((i) => i.instance_id !== id);
          return { removed: id };
        }

        case "provider_models_refresh":
          return { models: ["claude-sonnet-4-6", "claude-opus-4-6", "claude-haiku-4-5"] };

        case "provider_login_terminal_start":
          return {
            terminal: {
              terminal_id: "term-login-1",
              epoch: "e1",
              program: "codex",
              cwd: "/tmp",
              size: { cols: 88, rows: 22 },
              head: 0,
              retained_from: 0,
              exit: null,
            },
            command: ["codex", "login"],
          };

        case "pty_lease_acquire":
          return { fence: 1, holder: 7, ttl_ms: 30_000, took_over: false };

        case "pty_read":
          return {
            epoch: "e1",
            from: 0,
            next: 64,
            head: 64,
            retained_from: 0,
            data: btoa("Open https://auth.example.com/device and enter code ABCD-EFGH\n"),
            more: false,
            reset: null,
          };

        case "pty_list":
          return {
            terminals: [
              {
                terminal_id: "term-login-1",
                epoch: "e1",
                program: "codex",
                cwd: "/tmp",
                size: { cols: 88, rows: 22 },
                head: 64,
                retained_from: 0,
                exit: null,
              },
            ],
          };

        case "pty_kill":
          return { ok: true };

        default:
          return {};
      }
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    cleanup();
  });

  it("shows honest empty state with detected CLIs and zero API-key inputs", async () => {
    render(ProvidersSettingsPanel);

    const empty = await screen.findByTestId("providers-empty");
    expect(empty).toBeInTheDocument();
    expect(screen.getByText(/No Tamma account is needed/i)).toBeInTheDocument();

    // Real detected CLIs appear on the empty state.
    const detected = await screen.findByTestId("detected-clis-summary");
    expect(within(detected).getByText("Claude Code")).toBeInTheDocument();
    expect(within(detected).getByText("v2.1.14")).toBeInTheDocument();
    expect(within(detected).getByText("Codex")).toBeInTheDocument();

    // No key prompts before an account exists: keys are set per account, in its Environment section.
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(screen.queryByText(/Paste API key/i)).toBeNull();
    expect(screen.queryByText(/API key \(BYOK\)/i)).toBeNull();
  });

  it("keeps a verification error visible across the four-second status poll", async () => {
    vi.useFakeTimers();
    try {
      const instance = normalizeProviderInstance({instance_id:"kimi", driver:"acpRegistry:kimi-code", display_name:"Kimi Code"})!;
      const detection = normalizeDetection({driver:instance.driver, installed:true, binary_name:"kimi"})!;
      vi.mocked(daemon.request).mockImplementation(async (_method, params) => {
        const op = (params as {op:{op:string}}).op.op;
        if (op === "provider_acp_verify") throw new Error("Verification failed");
        return {};
      });
      render(ProviderAuthenticationSection, {instance, detection, autoOpenTerminal:true, onRefreshDetection:vi.fn()});
      await fireEvent.click(screen.getByTestId("provider-recheck-btn"));
      expect(screen.getByText("Verification failed")).toBeInTheDocument();
      await vi.advanceTimersByTimeAsync(4100);
      expect(screen.getByText("Verification failed")).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("never offers sign-in for an account that can't run, even in the add wizard", async () => {
    vi.useFakeTimers();
    try {
      const instance = normalizeProviderInstance({instance_id:"agy-work", driver:"antigravity", display_name:"Antigravity", account_home:"isolated"})!;
      const detection = normalizeDetection({
        driver:instance.driver, installed:true, binary_name:"agy", auth_state:"cannot_run",
        // Another stop than `agy_sign_in_unconfirmed`, which signs in again (agy-code-sign-in.test.ts).
        auth_reason:"some_new_reason", login_command:["agy","acp","--login"],
      })!;
      const refresh = vi.fn();
      render(ProviderAuthenticationSection, {instance, detection, autoOpenTerminal:true, onRefreshDetection:refresh});
      expect(screen.getByTestId("provider-cannot-run")).toHaveTextContent("Needs attention");
      expect(screen.getByTestId("provider-auth-section")).toHaveTextContent("This account can't run with the installed version of its tool.");
      expect(screen.queryByTestId("provider-signin-btn")).toBeNull();
      expect(screen.queryByText(/acp --login/)).toBeNull();
      expect(screen.queryByText(/Not signed in/)).toBeNull();
      await vi.advanceTimersByTimeAsync(4100);
      expect(refresh).not.toHaveBeenCalled();
      expect(vi.mocked(daemon.request)).not.toHaveBeenCalledWith(expect.anything(), expect.objectContaining({op: expect.objectContaining({op: "provider_login_terminal"})}));
      expect(screen.getByTestId("provider-recheck-btn")).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets the operator close failed ACP authentication", async () => {
    const close = vi.fn();
    vi.mocked(daemon.request).mockResolvedValueOnce({acp_authenticate:true}).mockRejectedValueOnce(new Error("Handshake failed"));
    render(ProviderAuthTerminal, {instanceId:"agent", driverLabel:"Agent", loginCommandDisplay:"Agent", onCancel:close});
    expect(await screen.findByRole("alert")).toHaveTextContent("Handshake failed");
    await userEvent.click(screen.getByRole("button",{name:"Close"}));
    expect(close).toHaveBeenCalled();
  });

  it("opens Add provider for the tool Welcome asked to choose by its file", async () => {
    const { ui } = await import("../../../stores/ui.svelte");
    ui.pendingProviderAdd = "codex";
    render(ProvidersSettingsPanel);
    expect(await screen.findByTestId("add-provider-dialog")).toBeInTheDocument();
    expect(await screen.findByTestId("wizard-driver-codex")).toHaveAttribute("aria-checked", "true");
    expect(ui.pendingProviderAdd).toBeNull();
  });

  it("lists registry agents by plain name in Add provider", async () => {
    render(ProvidersSettingsPanel);
    await userEvent.click(await screen.findByTestId("add-provider-btn"));
    const picker = await screen.findByRole("combobox", { name: "ACP agents" });
    for (const name of ["Kimi Code", "GLM Agent", "Qwen Code", "Goose"]) {
      expect(within(picker).getByRole("option", { name })).toBeInTheDocument();
    }
    expect(picker).not.toHaveTextContent("acpRegistry:");
  });

  describe("existing sign-ins", () => {
    const work = {
      instance_id: "claude", driver: "claudeAgent", display_name: "Work", account_home: "system",
      account_folder: "~/.claude", enabled: true, accent_color: null, config: {}, models: [],
      state: "active", config_generation: 1,
    };

    it("starts a new account on the first unused sign-in, and shows a used one as unavailable", async () => {
      const log = vi.spyOn(console, "log");
      const warn = vi.spyOn(console, "warn");
      daemonInstances = [work];
      signIns = [
        { variable: "CLAUDE_CONFIG_DIR", driver: null, account_home: "system", folder: "~/.claude", email: "me@example.com", saved_key: false, used_by: { instance_id: "claude", display_name: "Work" } },
        { variable: "CLAUDE_CONFIG_DIR", driver: null, account_home: { custom: "/home/dev/.claude-msd" }, folder: "~/.claude-msd", email: "msd@example.com", saved_key: false, used_by: null },
        { variable: "CODEX_HOME", driver: null, account_home: "system", folder: "~/.codex", email: null, saved_key: false, used_by: null },
      ];
      render(ProvidersSettingsPanel);
      await screen.findByTestId("provider-list-item-claude");
      await userEvent.click(screen.getByTestId("add-provider-btn"));
      const wizard = within(await screen.findByTestId("add-provider-dialog"));
      await userEvent.click(wizard.getByTestId("wizard-next-btn"));

      const choice = within(await wizard.findByTestId("sign-in-choice"));
      const used = choice.getByRole("radio", { name: /me@example\.com/ });
      expect(used).toBeDisabled();
      expect(used).toHaveAccessibleDescription("Already used by your Work account");
      const msd = choice.getByRole("radio", { name: "Use my existing Claude sign-in (msd@example.com, ~/.claude-msd)" });
      await waitFor(() => expect(msd).toBeChecked());
      // Codex's sign-in isn't offered for Claude.
      expect(choice.getAllByRole("radio")).toHaveLength(4);
      expect(wizard.getByTestId("sign-in-hint")).toHaveTextContent("doesn’t copy it");
      expect(wizard.queryByRole("combobox", { name: "Account folder" })).toBeNull();

      await userEvent.click(wizard.getByTestId("wizard-create-btn"));
      await wizard.findByTestId("wizard-panel-signin");
      expect(daemonCalls).toContainEqual(expect.objectContaining({
        op: "provider_account_register", driver: "claudeAgent", account_home: { custom: "/home/dev/.claude-msd" },
      }));
      // Emails stay on screen only: never saved in the browser or logged.
      expect(JSON.stringify({ ...localStorage })).not.toMatch(/example\.com/);
      for (const spy of [log, warn]) {
        expect(JSON.stringify(spy.mock.calls)).not.toMatch(/example\.com/);
      }
    });

    it("never keeps a sign-in another account took, after adding one or when the list changes", async () => {
      const msdHome = { custom: "/home/dev/.claude-msd" };
      const msd = (usedBy: unknown) => ({
        variable: "CLAUDE_CONFIG_DIR", driver: null, account_home: msdHome, folder: "~/.claude-msd",
        email: "msd@example.com", saved_key: false, used_by: usedBy,
      });
      signIns = [msd(null)];
      render(ProvidersSettingsPanel);
      await userEvent.click(await screen.findByTestId("add-provider-btn"));
      let wizard = within(await screen.findByTestId("add-provider-dialog"));
      await userEvent.click(wizard.getByTestId("wizard-next-btn"));
      await waitFor(() => expect(wizard.getByRole("radio", { name: /msd@example\.com/ })).toBeChecked());

      // Another window takes it while this dialog is open: the choice moves off it.
      signIns = [msd({ instance_id: "other", display_name: "Other" })];
      await existingSignIns.refresh();
      await waitFor(() => expect(wizard.getByRole("radio", { name: "Separate Tamma sign-in" })).toBeChecked());
      expect(wizard.getByRole("radio", { name: /msd@example\.com/ })).toBeDisabled();
      expect(wizard.getByTestId("wizard-create-btn")).toBeEnabled();

      // Free again; this dialog adds the account on it.
      signIns = [msd(null)];
      await existingSignIns.refresh();
      await userEvent.click(wizard.getByRole("radio", { name: /msd@example\.com/ }));
      const before = daemonCalls.filter((c) => c["op"] === "provider_signins_detect").length;
      signIns = [msd({ instance_id: "claude", display_name: "Claude" })];
      await userEvent.click(wizard.getByTestId("wizard-create-btn"));
      await wizard.findByTestId("wizard-panel-signin");
      expect(daemonCalls).toContainEqual(expect.objectContaining({ op: "provider_account_register", account_home: msdHome }));
      // Adding an account reloads the list, so the next account doesn't start on it.
      await waitFor(() => expect(daemonCalls.filter((c) => c["op"] === "provider_signins_detect").length).toBeGreaterThan(before));
      await userEvent.click(wizard.getByTestId("wizard-done-btn"));
      await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());

      await userEvent.click(screen.getByTestId("add-provider-btn"));
      wizard = within(await screen.findByTestId("add-provider-dialog"));
      await userEvent.click(wizard.getByTestId("wizard-next-btn"));
      const taken = await wizard.findByRole("radio", { name: /msd@example\.com/ });
      expect(taken).toBeDisabled();
      expect(taken).toHaveAccessibleDescription("Already used by your Claude account");
      expect(taken).not.toBeChecked();
      expect(wizard.getByRole("radio", { name: "Separate Tamma sign-in" })).toBeChecked();
    });

    it("can choose a separate Tamma sign-in or another folder instead", async () => {
      signIns = [
        { variable: "CLAUDE_CONFIG_DIR", driver: null, account_home: "system", folder: "~/.claude", email: "me@example.com", saved_key: false, used_by: null },
      ];
      render(ProvidersSettingsPanel);
      await userEvent.click(await screen.findByTestId("add-provider-btn"));
      const wizard = within(await screen.findByTestId("add-provider-dialog"));
      await userEvent.click(wizard.getByTestId("wizard-next-btn"));
      await waitFor(() => expect(wizard.getByRole("radio", { name: "Use my existing Claude sign-in (me@example.com)" })).toBeChecked());

      await userEvent.click(wizard.getByRole("radio", { name: "Another folder…" }));
      await userEvent.type(wizard.getByRole("textbox", { name: "Folder path" }), "~/.claude/");
      await userEvent.click(wizard.getByRole("radio", { name: "Separate Tamma sign-in" }));
      expect(wizard.getByTestId("sign-in-hint")).toHaveTextContent("You sign in once");
      await userEvent.click(wizard.getByTestId("wizard-create-btn"));
      await wizard.findByTestId("wizard-panel-signin");
      expect(daemonCalls).toContainEqual(expect.objectContaining({ op: "provider_account_register", account_home: "isolated" }));
    });

    it("switches an account to an existing sign-in from its card", async () => {
      daemonInstances = [{ ...work, account_home: "isolated", account_folder: "Tamma's own folder" }];
      signIns = [
        { variable: "CLAUDE_CONFIG_DIR", driver: null, account_home: { custom: "/home/dev/.claude-msd" }, folder: "~/.claude-msd", email: "msd@example.com", saved_key: false, used_by: null },
      ];
      render(ProvidersSettingsPanel);
      const editor = within(await screen.findByTestId("provider-editor-claude"));
      const separate = await editor.findByRole("radio", { name: "Separate Tamma sign-in" });
      expect(separate).toBeChecked();
      expect(editor.queryByTestId("save-sign-in")).toBeNull();
      await userEvent.click(editor.getByRole("radio", { name: /msd@example\.com/ }));
      expect(editor.getByTestId("sign-in-switch-hint")).toHaveTextContent("keeps the separate sign-in");
      await userEvent.click(editor.getByRole("button", { name: "Use this sign-in" }));
      await waitFor(() => expect(daemonCalls).toContainEqual(expect.objectContaining({
        op: "provider_account_update", instance_id: "claude", account_home: { custom: "/home/dev/.claude-msd" },
      })));
    });

    it("saves the tool's normal folder typed as a path as the normal sign-in", async () => {
      daemonInstances = [{ ...work, account_home: "isolated", account_folder: "Tamma's own folder" }];
      render(ProvidersSettingsPanel);
      const editor = within(await screen.findByTestId("provider-editor-claude"));
      await userEvent.selectOptions(await editor.findByRole("combobox", { name: "Account folder" }), "custom");
      await userEvent.type(editor.getByRole("textbox", { name: "Folder path" }), "~/.claude/");
      await userEvent.click(editor.getByRole("button", { name: "Save folder" }));
      await waitFor(() => expect(daemonCalls).toContainEqual(expect.objectContaining({
        op: "provider_account_update", instance_id: "claude", account_home: "system",
      })));
    });
  });

  it("adds a Kimi Code account with a custom folder", async () => {
    render(ProvidersSettingsPanel);
    await userEvent.click(await screen.findByTestId("add-provider-btn"));
    const wizard = within(await screen.findByTestId("add-provider-dialog"));
    const picker = await wizard.findByRole("combobox", { name: "ACP agents" });
    await within(picker).findByRole("option", { name: "Kimi Code" });
    await userEvent.selectOptions(picker, "acpRegistry:kimi-code");
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    await userEvent.selectOptions(wizard.getByRole("combobox", {name: "Account folder"}), "custom");
    await userEvent.type(wizard.getByRole("textbox", {name: "Folder path"}), "~/.kimi-work");
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    await wizard.findByTestId("wizard-panel-signin");
    expect(daemonCalls).toContainEqual(expect.objectContaining({
      op: "provider_account_register", driver: "acpRegistry:kimi-code", account_home: {custom: "~/.kimi-work"},
    }));
  });

  it("steers a second Claude account away from the normal folder and explains folder conflicts plainly", async () => {
    daemonInstances = [{
      instance_id: "claude", driver: "claudeAgent", display_name: "Claude Code", account_home: "system",
      account_folder: "~/.claude", enabled: true, accent_color: null, config: {}, models: [],
      state: "active", config_generation: 1,
    }];
    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-list-item-claude");
    await userEvent.click(screen.getByTestId("add-provider-btn"));
    const wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));

    const folder = wizard.getByRole("combobox", {name: "Account folder"});
    expect(folder).toHaveValue("isolated");
    expect(within(folder).getByRole("option", {name: "Normal sign-in (used by Claude Code)"})).toBeDisabled();
    expect(within(folder).getByRole("option", {name: "Use an existing folder…"})).toBeEnabled();
    const hint = wizard.getByTestId("normal-folder-in-use");
    expect(hint).toHaveTextContent(
      "Your other Claude account (Claude Code) already uses the normal Claude folder (~/.claude).");
    expect(folder).toHaveAttribute("aria-describedby", hint.id);

    // Picking a folder another account already uses: the backend refuses, the wizard explains.
    registerFailure = {code: "DAEMON.CONFLICT", message: "Tamma reported an error -32010: Account folder already used by claude"};
    await userEvent.selectOptions(folder, "custom");
    await userEvent.type(wizard.getByRole("textbox", {name: "Folder path"}), "~/.claude");
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    const alert = await wizard.findByText(/is already used by/, {selector: "[role=alert] span"});
    expect(alert).toHaveTextContent(
      "~/.claude is already used by your Claude account 'Claude Code'. Choose 'Separate account' to sign in fresh, or pick a different folder.");
    expect(wizard.queryByText(/-32010|Tamma reported/)).toBeNull();

    // Any other raw failure falls back to plain English.
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    registerFailure = {code: "DAEMON.RPC_ERROR", message: "Tamma reported an error -32603: internal: registry poisoned"};
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    expect(await wizard.findByText("Something went wrong adding this account. Try again, or choose a different folder.")).toBeInTheDocument();
    expect(wizard.queryByText(/-32603|registry poisoned/)).toBeNull();
    expect(warn).toHaveBeenCalled();
  });

  it("flips a not-yet-chosen folder when accounts load late, but keeps the user's own choice", async () => {
    render(ProvidersSettingsPanel);
    await screen.findByTestId("providers-empty");
    await userEvent.click(screen.getByTestId("empty-add-provider-btn"));
    let wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    let folder = wizard.getByRole("combobox", {name: "Account folder"});
    expect(folder).toHaveValue("system");
    const claude = normalizeProviderInstance({
      instance_id: "claude", driver: "claudeAgent", display_name: "Claude Code", account_home: "system",
      account_folder: "~/.claude", enabled: true, models: [], state: "active", config_generation: 1,
    })!;
    providerSettingsStore.upsertInstance(claude);
    await waitFor(() => expect(folder).toHaveValue("isolated"));

    // A folder the user picked before the accounts arrived stays picked.
    providerSettingsStore.removeInstanceLocal("claude");
    await userEvent.click(wizard.getByTestId("wizard-step-0"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    wizard = within(screen.getByTestId("add-provider-dialog"));
    folder = wizard.getByRole("combobox", {name: "Account folder"});
    await userEvent.selectOptions(folder, "custom");
    providerSettingsStore.upsertInstance(claude);
    await waitFor(() => expect(wizard.getByTestId("normal-folder-in-use")).toBeInTheDocument());
    expect(folder).toHaveValue("custom");
  });

  it("can't add a second account for a tool whose only folder is taken, even from the step header", async () => {
    daemonInstances = [{
      instance_id: "goose", driver: "acpRegistry:goose", display_name: "Goose", account_home: "system",
      enabled: true, accent_color: null, config: {}, models: [], state: "active", config_generation: 1,
    }];
    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-list-item-goose");
    await userEvent.click(screen.getByTestId("add-provider-btn"));
    const wizard = within(await screen.findByTestId("add-provider-dialog"));
    const picker = await wizard.findByRole("combobox", { name: "ACP agents" });
    await within(picker).findByRole("option", { name: "Goose" });
    await userEvent.selectOptions(picker, "acpRegistry:goose");
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    expect(wizard.getByTestId("normal-folder-in-use")).toHaveTextContent("Only one Goose account can be added.");
    expect(wizard.getByTestId("wizard-create-btn")).toBeDisabled();
    await userEvent.click(wizard.getByTestId("wizard-step-2"));
    expect(daemonCalls.some((op) => op["op"] === "provider_account_register")).toBe(false);
    expect(wizard.queryByTestId("wizard-panel-signin")).toBeNull();
  });

  it("tells the user once about a tool folder Tamma was opened with, and offers to add it", async () => {
    vi.mocked(loadInheritedFolders).mockResolvedValueOnce([
      { variable: "CLAUDE_CONFIG_DIR", folder: "~/.claude_other", defaultFolder: "~/.claude" },
    ]);
    render(ProvidersSettingsPanel);
    const notice = await screen.findByTestId("inherited-folder-notice");
    expect(notice).toHaveTextContent(
      "Tamma was opened with CLAUDE_CONFIG_DIR set to ~/.claude_other. Normal sign-in uses ~/.claude. To use ~/.claude_other, add an account with 'Use an existing folder'.");
    const add = within(notice).getByRole("button", { name: "Add ~/.claude_other as an account" });

    // Cancelling the wizard keeps the notice.
    await userEvent.click(add);
    let wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());
    expect(markInheritedFolderSeen).not.toHaveBeenCalled();
    expect(screen.getByTestId("inherited-folder-notice")).toBeInTheDocument();

    await userEvent.click(within(screen.getByTestId("inherited-folder-notice")).getByRole("button", { name: "Add ~/.claude_other as an account" }));
    wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    expect(wizard.getByRole("combobox", {name: "Account folder"})).toHaveValue("custom");
    expect(wizard.getByRole("textbox", {name: "Folder path"})).toHaveValue("~/.claude_other");
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    await wizard.findByTestId("wizard-panel-signin");
    expect(markInheritedFolderSeen).toHaveBeenCalledWith(expect.objectContaining({ folder: "~/.claude_other" }));
    expect(screen.queryByTestId("inherited-folder-notice")).toBeNull();
  });

  it("pre-fills an inherited folder for agents whose folder isn't known yet and for tools further down the list", async () => {
    vi.mocked(loadInheritedFolders).mockResolvedValueOnce([
      { variable: "QWEN_HOME", folder: "~/.qwen_other", defaultFolder: "~/.qwen" },
      { variable: "PI_CODING_AGENT_DIR", folder: "~/pi_other", defaultFolder: "~/.pi/agent" },
    ]);
    render(ProvidersSettingsPanel);
    const [qwen, pi] = await screen.findAllByTestId("inherited-folder-notice");
    await userEvent.click(within(qwen!).getByRole("button", { name: "Add ~/.qwen_other as an account" }));
    let wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    expect(wizard.getByRole("combobox", {name: "Account folder"})).toHaveValue("custom");
    expect(wizard.getByRole("textbox", {name: "Folder path"})).toHaveValue("~/.qwen_other");
    await userEvent.click(wizard.getByRole("button", { name: "Back" }));
    await userEvent.click(wizard.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());

    await userEvent.click(within(pi!).getByRole("button", { name: "Add ~/pi_other as an account" }));
    wizard = within(await screen.findByTestId("add-provider-dialog"));
    expect(wizard.getByTestId("wizard-driver-pi")).toHaveAttribute("aria-checked", "true");
  });

  it("names the folder a session setting redirects Normal sign-in to", async () => {
    render(ProvidersSettingsPanel);
    await screen.findByTestId("providers-empty");
    await userEvent.click(screen.getByTestId("empty-add-provider-btn"));
    const wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-driver-opencode"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    expect(wizard.getByRole("option", { name: "Normal sign-in (~/data/opencode, from XDG_DATA_HOME)" })).toBeInTheDocument();
  });

  it("re-adds a tool under the same name after its account was removed", async () => {
    render(ProvidersSettingsPanel);
    await screen.findByTestId("providers-empty");
    await userEvent.click(screen.getByTestId("empty-add-provider-btn"));
    let wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    await wizard.findByTestId("wizard-panel-signin");
    await userEvent.click(wizard.getByTestId("wizard-done-btn"));
    await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());
    await waitFor(() => expect(document.body.style.pointerEvents).not.toBe("none"));

    await userEvent.click(await screen.findByTestId("provider-remove-btn"));
    await userEvent.click(screen.getByTestId("provider-confirm-remove"));
    await screen.findByTestId("providers-empty");

    await userEvent.click(screen.getByTestId("empty-add-provider-btn"));
    wizard = within(await screen.findByTestId("add-provider-dialog"));
    await userEvent.click(wizard.getByTestId("wizard-next-btn"));
    expect(wizard.getByTestId("wizard-instance-id")).toHaveValue("claude");
    await userEvent.click(wizard.getByTestId("wizard-create-btn"));
    await wizard.findByTestId("wizard-panel-signin");
    expect(daemonCalls.filter((op) => op["op"] === "provider_account_register").map((op) => op["instance_id"]))
      .toEqual(["claude", "claude"]);
  });

  it("adds multiple instances of the same CLI driver via the 3-step wizard and persists locally", async () => {
    render(ProvidersSettingsPanel);
    await screen.findByTestId("providers-empty");

    // Open wizard and add first Claude instance.
    await userEvent.click(screen.getByTestId("add-provider-btn"));
    const dialog = await screen.findByTestId("add-provider-dialog");
    expect(within(dialog).getByTestId("wizard-panel-provider")).toBeInTheDocument();

    await userEvent.click(within(dialog).getByTestId("wizard-next-btn"));
    expect(within(dialog).getByTestId("wizard-panel-setup")).toBeInTheDocument();
    // The normal folder is always named, never hidden.
    expect(within(dialog).getByRole("option", {name: "Normal sign-in (~/.claude)"})).toBeEnabled();

    const nameInput = within(dialog).getByTestId("wizard-display-name");
    await userEvent.clear(nameInput);
    await userEvent.type(nameInput, "Claude Work");
    expect(within(dialog).getByTestId("wizard-instance-id")).toHaveValue("claude-work");

    await userEvent.click(within(dialog).getByTestId("wizard-create-btn"));
    expect(await within(dialog).findByTestId("wizard-panel-signin")).toBeInTheDocument();

    await userEvent.click(within(dialog).getByTestId("wizard-done-btn"));
    await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());

    // Master/detail renders the newly created instance.
    expect(await screen.findByTestId("provider-list-item-claude-work")).toBeInTheDocument();
    expect(screen.getByTestId("provider-editor-claude-work")).toBeInTheDocument();
    expect(screen.getByTestId("provider-status-headline")).toHaveTextContent("Signed in as dev@example.com");

    expect(screen.getByText("Uses your normal Claude Code sign-in")).toBeInTheDocument();

    // Add a second Claude instance (multiple instances of the same driver).
    await userEvent.click(screen.getByRole("button", {name: "Add another Claude Code account"}));
    const dialog2 = await screen.findByTestId("add-provider-dialog");
    await userEvent.click(within(dialog2).getByTestId("wizard-next-btn"));
    const folder = within(dialog2).getByRole("combobox", {name: "Account folder"});
    expect(folder).toHaveValue("isolated");
    expect(within(folder).getByRole("option", {name: "Normal sign-in (used by Claude Work)"})).toBeDisabled();
    expect(within(folder).getAllByRole("option")).toHaveLength(3);
    await userEvent.selectOptions(folder, "custom");
    await userEvent.type(within(dialog2).getByRole("textbox", {name: "Folder path"}), "~/.claude-work");
    const nameInput2 = within(dialog2).getByTestId("wizard-display-name");
    await userEvent.clear(nameInput2);
    await userEvent.type(nameInput2, "Claude Personal");
    expect(within(dialog2).getByTestId("wizard-instance-id")).toHaveValue("claude-personal");
    await userEvent.click(within(dialog2).getByTestId("wizard-create-btn"));
    await within(dialog2).findByTestId("wizard-panel-signin");
    await userEvent.click(within(dialog2).getByTestId("wizard-done-btn"));
    await waitFor(() => expect(screen.queryByTestId("add-provider-dialog")).toBeNull());
    await waitFor(() => expect(document.body.style.pointerEvents).not.toBe("none"));

    expect(await screen.findByTestId("provider-list-item-claude-personal")).toBeInTheDocument();
    expect(screen.getByTestId("provider-list-item-claude-work")).toBeInTheDocument();

    expect(within(screen.getByTestId("provider-editor-claude-personal")).getByText("Account folder: ~/.claude-work")).toBeInTheDocument();

    const editor = within(screen.getByTestId("provider-editor-claude-personal"));
    const path = editor.getByRole("textbox", {name: "Folder path"});
    await userEvent.clear(path);
    await userEvent.type(path, "~/.claude-second");
    await userEvent.click(editor.getByRole("button", {name: "Save folder"}));
    expect(await editor.findByText("Account folder: ~/.claude-second")).toBeInTheDocument();
    expect(daemonCalls).toContainEqual(expect.objectContaining({
      op: "provider_account_update", instance_id: "claude-personal",
      account_home: {custom: "~/.claude-second"},
    }));

    // Persisted under localStorage without secrets.
    const saved = JSON.parse(localStorage.getItem(PROVIDERS_STORAGE_KEY) ?? "{}");
    expect(saved.instances.map((i: { instanceId: string }) => i.instanceId)).toEqual([
      "claude-work",
      "claude-personal",
    ]);
  });

  it("says where it looked for a tool it didn't find, and lets the person choose the file", async () => {
    tauri.invoke.mockImplementation(async (cmd: string) =>
      cmd === "pick_tool_binary" ? "/home/dev/.local/bin/gemini" : null,
    );
    daemonInstances = [
      {
        instance_id: "gemini-main",
        driver: "gemini",
        display_name: "Gemini",
        enabled: true,
        accent_color: null,
        config: {},
        models: [],
        state: "active",
        config_generation: 1,
      },
    ];
    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-editor-gemini-main");
    expect(await screen.findByTestId("provider-binary-not-found")).toHaveTextContent("Not found: gemini");
    // A short message and "Choose the file…"; the folders Tamma looked in go to the log only.
    const notFound = screen.getByTestId("provider-tool-not-found");
    expect(notFound).not.toHaveTextContent("Tamma looked in");
    for (const dir of ["/usr/bin", "/opt/homebrew/bin", "/home/dev/.local/bin"]) {
      expect(screen.queryByText(dir)).toBeNull();
    }
    await userEvent.click(within(notFound).getByRole("button", { name: "Choose the file…" }));
    expect(tauri.invoke).toHaveBeenCalledWith("pick_tool_binary");
    await waitFor(() =>
      expect(daemonCalls).toContainEqual(
        expect.objectContaining({
          op: "provider_account_update",
          instance_id: "gemini-main",
          binary: "/home/dev/.local/bin/gemini",
        }),
      ),
    );
  });

  it("after Install on an account card, a check that fails says so, and never says not found", async () => {
    daemonInstances = [
      {
        instance_id: "gemini-main",
        driver: "gemini",
        display_name: "Gemini Main",
        enabled: true,
        accent_color: null,
        config: {},
        models: ["gemini-2.5-pro"],
        state: "active",
        config_generation: 1,
      },
    ];
    const base = vi.mocked(daemon.request).getMockImplementation()!;
    let installed = false;
    vi.mocked(daemon.request).mockImplementation(async (method, params) => {
      const op = (params as { op?: Record<string, unknown> } | undefined)?.op ?? {};
      switch (op["op"]) {
        case "provider_cli_install_plan":
          return {
            driver: "gemini",
            command: "npm install -g @google/gemini-cli",
            argv: ["/usr/local/bin/npm", "install", "-g", "@google/gemini-cli"],
            npm: true,
            governance: { decision: "run" },
          };
        case "provider_cli_install":
          daemonCalls.push(op);
          installed = true;
          return { terminal: { terminal_id: "t-install", epoch: "e1" } };
        case "pty_list":
          return { terminals: [{ terminal_id: "t-install", epoch: "e1", exit: installed ? { code: 0 } : null }] };
        case "provider_detect":
          // The account's check after Install fails (the strict probe), and only then.
          if (installed && op["instance_id"] === "gemini-main") throw new Error("detection crashed");
          return base(method, params);
        default:
          return base(method, params);
      }
    });
    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-editor-gemini-main");
    await userEvent.click(await screen.findByTestId("provider-install-btn"));
    expect(await screen.findByTestId("provider-install-error")).toHaveTextContent("Tamma couldn't look for Gemini again: detection crashed");
    expect(screen.getByTestId("provider-install-after")).not.toHaveTextContent("can't find");
    expect(daemonCalls.filter((c) => c["op"] === "provider_cli_install")).toHaveLength(1);
  });

  it("reads the tool PATH again on Check again, before checking each tool", async () => {
    daemonInstances = [
      {
        instance_id: "codex-main",
        driver: "codex",
        display_name: "Codex Main",
        enabled: true,
        accent_color: null,
        config: {},
        models: ["gpt-5.4"],
        state: "active",
        config_generation: 1,
      },
    ];
    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-editor-codex-main");
    expect(screen.queryByTestId("provider-tool-not-found")).toBeNull();
    await waitFor(() => expect(screen.getByTestId("providers-refresh-btn")).toHaveTextContent("Check again"));
    daemonCalls.length = 0;
    await userEvent.click(screen.getByTestId("providers-refresh-btn"));
    await waitFor(() =>
      expect(daemonCalls.some((c) => c["op"] === "provider_detect")).toBe(true),
    );
    const refresh = daemonCalls.findIndex((c) => c["op"] === "provider_tools_refresh");
    expect(daemonCalls[refresh]).toEqual({ op: "provider_tools_refresh", force: true });
    expect(refresh).toBeLessThan(daemonCalls.findIndex((c) => c["op"] === "provider_detect"));
  });

  it("toggles enabled, updates binary path, launches sign-in terminal, and removes an instance", async () => {
    daemonInstances = [
      {
        instance_id: "codex-main",
        driver: "codex",
        display_name: "Codex Main",
        enabled: true,
        accent_color: "#10a37f",
        config: {},
        models: ["gpt-5.4"],
        state: "active",
        config_generation: 1,
      },
    ];

    render(ProvidersSettingsPanel);
    await screen.findByTestId("provider-editor-codex-main");
    await waitFor(() =>
      expect(screen.getByTestId("provider-status-headline")).toHaveTextContent("Not signed in"),
    );

    // Launch embedded CLI sign-in terminal.
    await userEvent.click(screen.getByTestId("provider-signin-btn"));
    const term = await screen.findByTestId("provider-auth-terminal");
    expect(await within(term).findByTestId("auth-device-code")).toHaveTextContent("ABCD-EFGH");
    expect(within(term).getByTestId("auth-open-browser")).toBeInTheDocument();

    // Update binary path override.
    const binInput = screen.getByTestId("provider-binary-input");
    await userEvent.type(binInput, "/opt/custom/bin/codex");
    await userEvent.click(screen.getByTestId("provider-binary-save"));
    await waitFor(() =>
      expect(daemonCalls).toContainEqual(
        expect.objectContaining({
          op: "provider_account_update",
          instance_id: "codex-main",
          binary: "/opt/custom/bin/codex",
        }),
      ),
    );

    await userEvent.click(screen.getByTestId("provider-tab-models"));
    await userEvent.click(screen.getByTestId("add-custom-model-toggle"));
    await userEvent.type(screen.getByTestId("custom-model-input"), "custom-model");
    await userEvent.click(screen.getByTestId("custom-model-submit"));
    await waitFor(() => expect(daemonCalls).toContainEqual(expect.objectContaining({
      op: "provider_account_update", instance_id: "codex-main", models: ["gpt-5.4", "custom-model"],
    })));

    await userEvent.click(screen.getByTestId("provider-tab-account"));
    const picker = screen.getByRole("combobox", {name: "Model"});
    await userEvent.selectOptions(picker, "gpt-5.4");
    await waitFor(() => expect(picker).toHaveValue("gpt-5.4"));
    await userEvent.selectOptions(picker, "#add");
    await userEvent.type(screen.getByRole("textbox", {name: "Model ID"}), "my-model");
    await userEvent.click(screen.getByTestId("providers-refresh-btn"));
    await waitFor(() => expect(screen.getByRole("textbox", {name: "Model ID"})).toHaveValue("my-model"));
    await userEvent.click(screen.getByRole("button", {name: /^Save$/}));
    await waitFor(() => expect(picker).toHaveValue("my-model"));
    expect(daemonInstances[0]?.models).toContain("my-model");
    // Disable instance.
    await userEvent.click(screen.getByTestId("provider-editor-enable-toggle"));
    await waitFor(() =>
      expect(daemonCalls).toContainEqual(
        expect.objectContaining({
          op: "provider_account_update",
          instance_id: "codex-main",
          enabled: false,
        }),
      ),
    );

    // Remove instance with confirmation.
    await userEvent.click(screen.getByTestId("provider-remove-btn"));
    await userEvent.click(screen.getByTestId("provider-confirm-remove"));
    expect(await screen.findByTestId("providers-empty")).toBeInTheDocument();
  });
});
