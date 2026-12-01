/**
 * In-app connector setup, gh CLI consent, reconnect/disconnect, bad-token redaction,
 * and Settings command-line tool installer tests.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { TransportError } from "../../ipc/transport";
import { daemon } from "../../stores/daemon.svelte";
import { ui } from "../../stores/ui.svelte";

const FAKE_GH = "fake-ui-github-token-1001";
const FAKE_GHE = "fake-ui-ghe-token-1002";
const FAKE_GITLAB = "fake-ui-gitlab-token-1003";
const FAKE_GITEA = "fake-ui-gitea-token-1004";
const FAKE_LINEAR = "fake-ui-linear-token-1005";
const FAKE_JIRA = "fake-ui-jira-token-1006";
const FAKE_BAD = "fake-ui-rejected-token-9999";

interface MockAccount {
  account_id: string;
  kind: string;
  host: string;
  principal: { id: string; login: string };
  auth_status: string;
  status: string;
  generation: number;
  updated_at: string;
  capabilities: { observed_at: string; operations: { write: { readable: boolean; writable: boolean; reason: string | null } } };
}

class ConnectorFlowTransport extends DemoTransport {
  accounts: MockAccount[] = [];
  syncedAt = new Map<string, string>();
  ghStatus: { available: boolean; loggedIn: boolean; login: string | null; host: string } = {
    available: true,
    loggedIn: true,
    login: "octo-cli",
    host: "github.com",
  };
  ghConnectCalls: unknown[] = [];
  openedUrls: string[] = [];
  openedExternalCommands: string[] = [];
  bindGate?: Promise<void>;
  failRemove = false;
  failResourcesFor = new Set<string>();
  partialSyncFor = new Set<string>();
  cliStatus = {
    platform: "macos",
    bundledAvailable: true,
    bundledPath: "/Applications/TammaDesktop.app/Contents/MacOS/tamma",
    installed: false,
    installedPath: null as string | null,
    onPath: false,
    targetOptions: [
      { id: "local_bin", label: "~/.local/bin/tamma", description: "User directory (no administrator prompt needed)" },
      { id: "usr_local_bin", label: "/usr/local/bin/tamma", description: "System-wide (may ask for your password)" },
    ],
  };
  cliInstallCalls: unknown[] = [];

  constructor() {
    super({ replyDelayMs: 0 });
  }

  override async request(command: string, args: Record<string, unknown>): Promise<any> {
    if (command === "open_externally") {
      this.openedExternalCommands.push(command);
      const target = args["target"] as { kind?: string; url?: string } | undefined;
      if (target?.url) this.openedUrls.push(target.url);
      return null;
    }
    if (command === "open_external") {
      this.openedExternalCommands.push(command);
      if (typeof args["url"] === "string") this.openedUrls.push(args["url"]);
      return null;
    }
    if (command === "gh_cli_status") {
      return this.ghStatus;
    }
    if (command === "connector_connect_gh_cli") {
      this.ghConnectCalls.push(args);
      if (args["confirmed"] !== true) {
        throw new TransportError("CONNECTOR.CONSENT_REQUIRED", "Confirmation is required before reading your GitHub CLI token");
      }
      const acct = this.bindAccount("github", "github.com", this.ghStatus.login ?? "octo-cli");
      return { account: acct, status: "bound" };
    }
    if (command === "cli_install_status") {
      return this.cliStatus;
    }
    if (command === "cli_install") {
      this.cliInstallCalls.push(args);
      if (args["confirmed"] !== true) {
        throw new TransportError("CLI.CONSENT_REQUIRED", "Confirmation is required");
      }
      this.cliStatus = {
        ...this.cliStatus,
        installed: true,
        installedPath: args["target"] === "usr_local_bin" ? "/usr/local/bin/tamma" : "~/.local/bin/tamma",
        onPath: true,
      };
      return {
        installed: true,
        installedPath: this.cliStatus.installedPath,
        onPath: true,
        pathHint: null,
        message: `Installed tamma to ${this.cliStatus.installedPath}`,
      };
    }
    if (command === "daemon_call") {
      const op = args["op"] as Record<string, unknown>;
      switch (op["op"]) {
        case "connector_account_list":
          return { accounts: this.accounts, bindings: [] };
        case "connector_account_status": {
          const id = String(op["account_id"] ?? "");
          const acct = this.accounts.find((a) => a.account_id === id);
          if (!acct) throw new TransportError("CONNECTOR.ACCOUNT.NOT_FOUND", "not found");
          const synced = [...this.syncedAt.entries()]
            .filter(([k]) => k.startsWith(`${id}|`))
            .map(([k, ts]) => ({ resource: k.slice(id.length + 1), last_success_at: ts, stale: false }));
          return { account: acct, probe: op["probe"] ? { ok: true } : null, sync: synced, budget: { remaining: 4999, limit: 5000 }, mutations: {} };
        }
        case "connector_account_bind": {
          await this.bindGate;
          const secret = String(op["secret"] ?? "");
          if (secret === FAKE_BAD) {
            throw new TransportError("CONNECTOR.AUTH.EXPIRED", `provider rejected the credential (${FAKE_BAD})`);
          }
          const kind = String(op["kind"]);
          const host = String(op["host"] ?? (kind === "github" ? "github.com" : kind === "gitlab" ? "gitlab.com" : "linear.app"));
          const login =
            kind === "github" && host !== "github.com"
              ? "corp-bob"
              : kind === "github"
                ? "octo-alice"
                : kind === "gitlab"
                  ? "gl-carol"
                  : kind === "gitea"
                    ? "gt-dave"
                    : kind === "linear"
                      ? "Ada Linear"
                      : "Grace Jira";
          const acct = this.bindAccount(kind, host, login, op["account_id"] ? String(op["account_id"]) : undefined);
          return { account: acct, status: op["account_id"] ? "rotated" : "bound" };
        }
        case "connector_account_remove": {
          const id = String(op["account_id"] ?? "");
          if (this.failRemove) {
            throw new TransportError("CONNECTOR.CLEANUP_FAILED", "Could not remove the saved credential; account stayed connected.");
          }
          this.accounts = this.accounts.filter((a) => a.account_id !== id);
          return { removed: true, account_id: id, quarantined_mutations: 0 };
        }
        case "connector_account_resources": {
          const id = String(op["account_id"] ?? "");
          const acct = this.accounts.find((a) => a.account_id === id);
          if (!acct) return { resources: [] };
          if (this.failResourcesFor.has(acct.kind)) {
            throw new TransportError("CONNECTOR.OFFLINE", "Provider is temporarily unreachable");
          }
          if (acct.kind === "linear") {
            return { resources: [{ id: "linear", label: "All Linear teams & projects", kind: "linear" }] };
          }
          if (acct.kind === "jira") {
            return { resources: [{ id: "jira_project:TAM", label: "TAM · Tamma Core", kind: "jira_project" }] };
          }
          return { resources: [{ id: `repo:acme/${acct.kind}-app`, label: `acme/${acct.kind}-app`, kind: "repo" }] };
        }
        case "connector_sync_run": {
          const id = String(op["account_id"] ?? "");
          const resource = String(op["resource"] ?? "");
          if (this.partialSyncFor.has(resource)) {
            return {
              resource,
              changed: 0,
              partial: true,
              errors: [{ code: "CONNECTOR.AUTH.EXPIRED", message: "Linear rejected token" }],
            };
          }
          this.syncedAt.set(`${id}|${resource}`, new Date().toISOString());
          return { resource, changed: 3, partial: false };
        }
      }
    }
    return super.request(command as never, args as never);
  }

  bindAccount(kind: string, host: string, login: string, existingId?: string): MockAccount {
    const id = existingId ?? `${kind}.${login.toLowerCase().replace(/[^a-z0-9]+/g, "-")}`;
    const next: MockAccount = {
      account_id: id,
      kind,
      host,
      principal: { id: `p-${id}`, login },
      auth_status: "ok",
      status: "active",
      generation: 1,
      updated_at: new Date().toISOString(),
      capabilities: { observed_at: new Date().toISOString(), operations: { write: { readable: true, writable: true, reason: null } } },
    };
    const idx = this.accounts.findIndex((a) => a.account_id === id);
    if (idx >= 0) this.accounts[idx] = { ...next, generation: this.accounts[idx]!.generation + 1 };
    else this.accounts.push(next);
    return next;
  }
}

async function openConnectors(transport: ConnectorFlowTransport) {
  render(App, { props: { transport } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  ui.showSettings("connectors");
  return await screen.findByTestId("connectors-view");
}

describe("In-app connectors setup & CLI installer", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.closeView();
    ui.notice = null;
  });

  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it("shows all 6 connector cards and the plain empty state with no CLI instructions", async () => {
    const transport = new ConnectorFlowTransport();
    const view = await openConnectors(transport);

    expect(await within(view).findByTestId("connectors-empty")).toHaveTextContent(
      "Connect GitHub, Linear or Jira to bring your issues into Tamma",
    );
    expect(view.textContent).not.toMatch(/tamma connector add|command line/i);

    for (const id of ["github", "github-enterprise", "gitlab", "gitea", "linear", "jira"]) {
      const card = within(view).getByTestId(`connector-catalog-${id}`);
      expect(within(card).getByRole("button", { name: /^Connect$/i })).toBeInTheDocument();
    }
  });

  it("GitHub gh CLI path asks before reading the token, then connects and syncs", async () => {
    const transport = new ConnectorFlowTransport();
    const view = await openConnectors(transport);

    await userEvent.click(within(within(view).getByTestId("connector-catalog-github")).getByRole("button", { name: /^Connect$/i }));
    const sheet = await screen.findByTestId("connector-connect-dialog");

    // Opening the dialog must NOT read the gh token.
    expect(transport.ghConnectCalls).toHaveLength(0);
    const ghBtn = await within(sheet).findByRole("button", { name: /Use your GitHub CLI sign-in/i });
    await userEvent.click(ghBtn);

    // Clicking must ask first, still without reading the token!
    expect(transport.ghConnectCalls).toHaveLength(0);
    const confirmPrompt = await within(sheet).findByTestId("gh-cli-confirm");
    await userEvent.click(within(confirmPrompt).getByRole("button", { name: /Cancel/i }));
    expect(transport.ghConnectCalls).toHaveLength(0);

    // Re-open and explicitly confirm reading the gh token.
    await userEvent.click(within(sheet).getByRole("button", { name: /Use your GitHub CLI sign-in/i }));
    const confirmPrompt2 = await within(sheet).findByTestId("gh-cli-confirm");
    await userEvent.click(within(confirmPrompt2).getByRole("button", { name: /Allow & connect/i }));

    await waitFor(() => expect(transport.ghConnectCalls).toHaveLength(1));
    expect(transport.ghConnectCalls[0]).toMatchObject({ confirmed: true });
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as octo-cli");

    // Choose a repo and sync immediately.
    const repoCheckbox = await within(sheet).findByRole("checkbox", { name: /acme\/github-app/i });
    if (!(repoCheckbox as HTMLInputElement).checked) await userEvent.click(repoCheckbox);
    await userEvent.click(within(sheet).getByRole("button", { name: /Sync now/i }));
    await waitFor(() => expect(transport.syncedAt.has("github.octo-cli|repo:acme/github-app")).toBe(true));
  });

  it("GitHub token path opens GitHub token page via external link helper and handles bad tokens without leaking them", async () => {
    const transport = new ConnectorFlowTransport();
    transport.ghStatus = { available: false, loggedIn: false, login: null, host: "github.com" };
    const view = await openConnectors(transport);

    await userEvent.click(within(within(view).getByTestId("connector-catalog-github")).getByRole("button", { name: /^Connect$/i }));
    const sheet = await screen.findByTestId("connector-connect-dialog");

    // External link helper opens GitHub fine-grained token page via open_external (PR #92).
    await userEvent.click(within(sheet).getByRole("button", { name: /Create a token on GitHub/i }));
    expect(transport.openedUrls).toContain("https://github.com/settings/personal-access-tokens/new");
    expect(transport.openedExternalCommands).toContain("open_external");

    // Bad token shows a plain error without echoing the token.
    const tokenInput = within(sheet).getByLabelText(/Personal access token/i);
    await userEvent.type(tokenInput, FAKE_BAD);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));

    const err = await within(sheet).findByRole("alert");
    expect(err.textContent).not.toContain(FAKE_BAD);
    expect(err.textContent?.length ?? 0).toBeGreaterThan(5);

    // Valid token succeeds.
    await userEvent.clear(tokenInput);
    await userEvent.type(tokenInput, FAKE_GH);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as octo-alice");
  });

  it("connects GitHub Enterprise, GitLab, Gitea, Linear and Jira, and supports Reconnect and Disconnect", async () => {
    const transport = new ConnectorFlowTransport();
    const view = await openConnectors(transport);

    // GitHub Enterprise
    await userEvent.click(within(within(view).getByTestId("connector-catalog-github-enterprise")).getByRole("button", { name: /^Connect$/i }));
    let sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/Server URL/i), "ghe.corp.example");
    await userEvent.type(within(sheet).getByLabelText(/Access token/i), FAKE_GHE);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as corp-bob");
    await userEvent.click(within(sheet).getByRole("button", { name: /^Done$/i }));
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());

    // GitLab
    await userEvent.click(within(within(view).getByTestId("connector-catalog-gitlab")).getByRole("button", { name: /^Connect$/i }));
    sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/Access token/i), FAKE_GITLAB);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as gl-carol");
    await userEvent.click(within(sheet).getByRole("button", { name: /^Done$/i }));
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());

    // Gitea
    await userEvent.click(within(within(view).getByTestId("connector-catalog-gitea")).getByRole("button", { name: /^Connect$/i }));
    sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/Server URL/i), "git.example.org");
    await userEvent.type(within(sheet).getByLabelText(/Access token/i), FAKE_GITEA);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as gt-dave");
    await userEvent.click(within(sheet).getByRole("button", { name: /^Done$/i }));
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());

    // Linear
    await userEvent.click(within(within(view).getByTestId("connector-catalog-linear")).getByRole("button", { name: /^Connect$/i }));
    sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/API key/i), FAKE_LINEAR);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as Ada Linear");
    await userEvent.click(within(sheet).getByRole("button", { name: /^Done$/i }));
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());

    // Jira
    await userEvent.click(within(within(view).getByTestId("connector-catalog-jira")).getByRole("button", { name: /^Connect$/i }));
    sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/Site URL/i), "acme.atlassian.net");
    await userEvent.type(within(sheet).getByLabelText(/Email/i), "grace@example.invalid");
    await userEvent.type(within(sheet).getByLabelText(/API token/i), FAKE_JIRA);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as Grace Jira");
    await userEvent.click(within(sheet).getByRole("button", { name: /Sync now/i }));
    await waitFor(() => expect(within(sheet).getByRole("button", { name: /^Done$/i })).not.toBeDisabled());
    await userEvent.click(within(sheet).getByRole("button", { name: /^Done$/i }));
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());

    // Account card shows Reconnect, Disconnect and Last synced.
    const card = await within(view).findByTestId("connector-github.corp-bob");
    expect(within(card).getByRole("button", { name: /Reconnect/i })).toBeInTheDocument();
    await userEvent.click(within(card).getByRole("button", { name: /Disconnect/i }));
    const confirmDisconnect = await within(card).findByRole("button", { name: /Confirm disconnect/i });
    await userEvent.click(confirmDisconnect);
    await waitFor(() => expect(within(view).queryByTestId("connector-github.corp-bob")).toBeNull());
  });

  it("Settings includes Install command-line tool and installs tamma after confirmation", async () => {
    const transport = new ConnectorFlowTransport();
    render(App, { props: { transport } });
    await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
    ui.showSettings("advanced", "cli");

    const panel = await screen.findByTestId("cli-install-panel");
    const installBtn = await within(panel).findByRole("button", { name: /Install command-line tool/i });
    await userEvent.click(installBtn);

    // Confirms before modifying PATH / creating symlink.
    expect(transport.cliInstallCalls).toHaveLength(0);
    await userEvent.click(await within(panel).findByRole("button", { name: /Confirm install/i }));
    await waitFor(() => expect(transport.cliInstallCalls).toHaveLength(1));
    expect(transport.cliInstallCalls[0]).toMatchObject({ confirmed: true });
    expect(panel).toHaveTextContent(/Installed/i);
  });

  it("GitHub CLI consent discloses local file storage honestly without claiming encryption", async () => {
    const transport = new ConnectorFlowTransport();
    const view = await openConnectors(transport);

    await userEvent.click(within(within(view).getByTestId("connector-catalog-github")).getByRole("button", { name: /^Connect$/i }));
    const sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.click(await within(sheet).findByRole("button", { name: /Use your GitHub CLI sign-in/i }));

    const confirmPrompt = await within(sheet).findByTestId("gh-cli-confirm");
    expect(confirmPrompt.textContent).not.toMatch(/owner-only|\bencrypted\b/i);
    expect(confirmPrompt).toHaveTextContent(/On Windows, the file inherits the folder.s access permissions/i);
  });

  it("keeps the dialog open while binding even when Escape is pressed", async () => {
    const transport = new ConnectorFlowTransport();
    let finish!: () => void;
    transport.bindGate = new Promise<void>((resolve) => { finish = resolve; });
    const view = await openConnectors(transport);
    await userEvent.click(within(within(view).getByTestId("connector-catalog-linear")).getByRole("button", { name: /^Connect$/i }));
    const sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/API key/i), FAKE_LINEAR);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    try {
      await userEvent.keyboard("{Escape}");
      expect(screen.getByTestId("connector-connect-dialog")).toHaveAttribute("data-state", "open");
    } finally {
      finish();
    }
    await within(sheet).findByTestId("connect-signed-in");
  });

  it("Connect dialog traps/moves focus inside the modal and closes on Escape", async () => {
    const transport = new ConnectorFlowTransport();
    const view = await openConnectors(transport);

    const connectBtn = within(within(view).getByTestId("connector-catalog-linear")).getByRole("button", { name: /^Connect$/i });
    await userEvent.click(connectBtn);
    const sheet = await screen.findByTestId("connector-connect-dialog");

    // Focus must move inside the modal (not remain on the underlying Connect button).
    await waitFor(() => expect(sheet.contains(document.activeElement)).toBe(true));

    // Escape closes the modal via bits-ui Dialog.
    await userEvent.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByTestId("connector-connect-dialog")).toBeNull());
  });

  it("surfaces partial Linear sync failures and resource discovery warnings instead of false success", async () => {
    const transport = new ConnectorFlowTransport();
    transport.failResourcesFor.add("linear");
    transport.partialSyncFor.add("linear");
    const view = await openConnectors(transport);

    await userEvent.click(within(within(view).getByTestId("connector-catalog-linear")).getByRole("button", { name: /^Connect$/i }));
    const sheet = await screen.findByTestId("connector-connect-dialog");
    await userEvent.type(within(sheet).getByLabelText(/API key/i), FAKE_LINEAR);
    await userEvent.click(within(sheet).getByRole("button", { name: /Connect account/i }));
    expect(await within(sheet).findByTestId("connect-signed-in")).toHaveTextContent("Signed in as Ada Linear");

    // Discovery failure must be surfaced AND Linear must remain selectable for sync.
    const alertsAfterDiscover = await within(sheet).findAllByRole("alert");
    expect(alertsAfterDiscover.some((el) => /couldn't reach|unreachable/i.test(el.textContent ?? ""))).toBe(true);
    const linearCheck = await within(sheet).findByRole("checkbox", { name: /All Linear teams/i });
    expect((linearCheck as HTMLInputElement).checked).toBe(true);

    // Partial sync must surface an error and MUST NOT claim clean "Synced linear.".
    await userEvent.click(within(sheet).getByRole("button", { name: /Sync now/i }));
    await waitFor(() => {
      const alerts = within(sheet).getAllByRole("alert");
      expect(alerts.some((el) => /reconnect|expired|partial|could not/i.test(el.textContent ?? ""))).toBe(true);
    });
    expect(sheet.textContent).not.toContain("Synced linear.");
    expect(ui.notice?.level).toBe("error");
  });

  it("keeps account visible for retry when Disconnect cleanup fails", async () => {
    const transport = new ConnectorFlowTransport();
    transport.bindAccount("linear", "linear.app", "Ada Linear");
    const view = await openConnectors(transport);
    transport.failRemove = true;
    const card = await within(view).findByTestId("connector-linear.ada-linear");
    await userEvent.click(within(card).getByRole("button", { name: /Disconnect/i }));
    await userEvent.click(await within(card).findByRole("button", { name: /Confirm disconnect/i }));

    await waitFor(() => expect(ui.notice?.level).toBe("error"));
    expect(within(view).getByTestId("connector-linear.ada-linear")).toBeInTheDocument();

    // Retrying once cleanup succeeds removes the account.
    transport.failRemove = false;
    await userEvent.click(within(card).getByRole("button", { name: /Confirm disconnect/i }));
    await waitFor(() => expect(within(view).queryByTestId("connector-linear.ada-linear")).toBeNull());
  });
});
