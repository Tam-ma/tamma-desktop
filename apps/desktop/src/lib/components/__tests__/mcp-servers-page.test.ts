/**
 * Settings → Connectors → MCP servers: add, edit, turn on and off, remove, test, import, and
 * browser sign-in, against the demo daemon. A secret typed on the page goes out once and is
 * never shown again; the page only says where each one is kept.
 */
import { cleanup, render, screen, waitFor, within } from "@testing-library/svelte";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import App from "../../../App.svelte";
import { DemoTransport } from "../../../test/fixtures/demo-transport";
import { ar } from "../../i18n/catalog.ar";
import { en } from "../../i18n/catalog.en";
import { i18n } from "../../i18n/i18n.svelte";
import { TransportError } from "../../ipc/transport";
import { ui } from "../../stores/ui.svelte";

/** Not a real key: a fixed test value. */
const TYPED_SECRET = "typed-fixture-secret-0123456789";
/** A made-up token in a token's shape, built at run time so no token-shaped literal is in the repo. */
const FAKE_PAT = ["ghp", "fixtureFixtureFixture0123456789"].join("_");

class McpTransport extends DemoTransport {
  sent: Record<string, unknown>[] = [];
  opened: string[] = [];
  importReply: unknown = { added: [{ name: "github" }], skipped: [{ name: "broken", reason: "LD_PRELOAD can't be set" }] };
  oauthUrl = "https://auth.example.com/authorize?state=fixture";

  constructor() {
    super({ replyDelayMs: 0 });
  }

  sentOps(name: string): Record<string, unknown>[] {
    return this.sent.filter((o) => o["op"] === name);
  }

  override async request(command: string, args: Record<string, unknown>): Promise<any> {
    if (command === "open_external") {
      this.opened.push(String(args["url"]));
      return null;
    }
    const op = command === "daemon_call" ? (args["op"] as Record<string, unknown>) : null;
    if (op && String(op["op"]).startsWith("mcp_")) {
      this.sent.push(structuredClone(op));
      if (op["op"] === "mcp_servers_import") return this.importReply;
      if (op["op"] === "mcp_server_oauth_start") return { server: op["name"], url: this.oauthUrl };
      if (op["op"] === "mcp_server_test" && op["name"] === "issues") {
        throw new TransportError("DAEMON.INTERNAL", "the server needs a sign-in: connect it in Tamma's Settings");
      }
    }
    return super.request(command as never, args as never);
  }
}

async function openPage(transport: McpTransport): Promise<HTMLElement> {
  render(App, { props: { transport } });
  await waitFor(() => expect(screen.getByTestId("orc-stream")).toBeInTheDocument());
  ui.showSettings("connectors", "mcp-servers");
  const page = await screen.findByTestId("mcp-servers");
  await within(page).findByTestId("mcp-server-notes");
  return page;
}

describe("Settings → MCP servers", () => {
  beforeEach(() => {
    localStorage.clear();
    ui.load();
    ui.zen = false;
    ui.closeView();
  });
  afterEach(() => {
    cleanup();
    i18n.setLocale("en");
    i18n.setExperimental([]);
  });

  it("is one page of the Connectors section and lists each server's state and where its keys are", async () => {
    const t = new McpTransport();
    const page = await openPage(t);
    expect(screen.getByTestId("settings-tab-connectors-mcp-servers")).toHaveAttribute("aria-selected", "true");
    expect(screen.getByTestId("settings-page-title")).toHaveTextContent(en["mcp.page.label"]);
    expect(within(page).getByTestId("mcp-count")).toHaveTextContent("3 of 32");

    const notes = within(page).getByTestId("mcp-server-notes");
    expect(within(notes).getByTestId("mcp-badge-notes")).toHaveTextContent(en["mcp.badge.on"]);
    expect(within(notes).getByTestId("mcp-status-notes")).toHaveTextContent("Connected · 4 tools");
    expect(within(notes).getByTestId("mcp-secret-notes-NOTES_TOKEN")).toHaveTextContent(en["mcp.where.saved"]);
    expect(notes).toHaveTextContent("npx -y @acme/notes-mcp");

    const issues = within(page).getByTestId("mcp-server-issues");
    expect(within(issues).getByTestId("mcp-secret-issues-X-Api-Key")).toHaveTextContent("1Password: op://Dev/issues/api-key");
    expect(within(issues).getByTestId("mcp-oauth-issues")).toHaveTextContent(en["mcp.oauth.signedIn"]);

    const off = within(page).getByTestId("mcp-server-legacy-docs");
    expect(off.dataset["enabled"]).toBe("false");
    expect(within(off).getByTestId("mcp-badge-legacy-docs")).toHaveTextContent(en["mcp.badge.off"]);
    expect(within(off).getByTestId("mcp-test-btn-legacy-docs")).toBeDisabled();
  });

  it("adds a server with a secret variable that is sent once and never shown again", async () => {
    const user = userEvent.setup();
    const t = new McpTransport();
    const page = await openPage(t);
    await user.click(within(page).getByTestId("mcp-add"));
    const form = within(page).getByTestId("mcp-editor");
    await user.type(within(form).getByTestId("mcp-name"), "files");
    await user.type(within(form).getByTestId("mcp-command"), "files-mcp");
    await user.type(within(form).getByTestId("mcp-args"), "--root{enter}/tmp/work");
    await user.click(within(form).getByTestId("mcp-row-add"));
    await user.type(within(form).getByTestId("mcp-row-name-0"), "FILES_TOKEN");
    // A key's name turns the row into a secret, typed into a password field.
    expect(within(form).getByTestId("mcp-row-mode-0")).toHaveValue("secret");
    const value = within(form).getByTestId("mcp-row-value-0");
    expect(value).toHaveAttribute("type", "password");
    expect(within(form).getByTestId("mcp-save")).toBeDisabled();
    expect(within(form).getByTestId("mcp-problem")).toHaveTextContent("Enter the secret value for FILES_TOKEN");
    await user.type(value, TYPED_SECRET);
    await user.click(within(form).getByTestId("mcp-row-add"));
    await user.type(within(form).getByTestId("mcp-row-name-1"), "ROOT_LABEL");
    await user.type(within(form).getByTestId("mcp-row-value-1"), "work");
    await user.click(within(form).getByTestId("mcp-save"));

    const row = await within(page).findByTestId("mcp-server-files");
    expect(within(page).queryByTestId("mcp-editor")).toBeNull();
    expect(t.sentOps("mcp_server_add")).toEqual([
      {
        op: "mcp_server_add",
        server: {
          name: "files",
          kind: "stdio",
          enabled: true,
          command: "files-mcp",
          args: ["--root", "/tmp/work"],
          env: [
            { name: "FILES_TOKEN", value: TYPED_SECRET, secret: true },
            { name: "ROOT_LABEL", value: "work" },
          ],
        },
      },
    ]);
    expect(within(row).getByTestId("mcp-secret-files-FILES_TOKEN")).toHaveTextContent(en["mcp.where.saved"]);
    expect(document.body.textContent).not.toContain(TYPED_SECRET);
    for (const input of document.querySelectorAll("input, textarea")) {
      expect((input as HTMLInputElement).value).not.toContain(TYPED_SECRET);
    }
  });

  it("adds a remote server whose key is a 1Password reference, with a browser sign-in", async () => {
    const user = userEvent.setup();
    const t = new McpTransport();
    const page = await openPage(t);
    await user.click(within(page).getByTestId("mcp-add"));
    const form = within(page).getByTestId("mcp-editor");
    await user.type(within(form).getByTestId("mcp-name"), "wiki");
    await user.click(within(form).getByTestId("mcp-kind-http"));
    await user.type(within(form).getByTestId("mcp-url"), "https://wiki.example.com/mcp");
    await user.click(within(form).getByTestId("mcp-oauth"));
    await user.click(within(form).getByTestId("mcp-row-add"));
    await user.type(within(form).getByTestId("mcp-row-name-0"), "X-Api-Key");
    await user.selectOptions(within(form).getByTestId("mcp-row-mode-0"), "one_password");
    await user.type(within(form).getByTestId("mcp-row-reference-0"), "vault/item");
    expect(within(form).getByTestId("mcp-problem")).toHaveTextContent("1Password reference");
    await user.clear(within(form).getByTestId("mcp-row-reference-0"));
    await user.type(within(form).getByTestId("mcp-row-reference-0"), "op://Dev/wiki/key");
    await user.click(within(form).getByTestId("mcp-save"));
    await within(page).findByTestId("mcp-server-wiki");
    expect(t.sentOps("mcp_server_add")[0]!["server"]).toEqual({
      name: "wiki",
      kind: "http",
      enabled: true,
      url: "https://wiki.example.com/mcp",
      headers: [{ name: "X-Api-Key", provider: "one_password", reference: "op://Dev/wiki/key" }],
      oauth: true,
    });
    const wiki = within(page).getByTestId("mcp-server-wiki");
    expect(within(wiki).getByTestId("mcp-secret-wiki-X-Api-Key")).toHaveTextContent("1Password: op://Dev/wiki/key");
    await user.click(within(wiki).getByTestId("mcp-oauth-in-wiki"));
    await waitFor(() => expect(t.opened).toEqual(["https://auth.example.com/authorize?state=fixture"]));
  });

  it("an edit keeps each saved secret unless it is replaced", async () => {
    const user = userEvent.setup();
    const t = new McpTransport();
    const page = await openPage(t);
    await user.click(within(page).getByTestId("mcp-edit-notes"));
    const form = within(page).getByTestId("mcp-editor");
    expect(within(form).getByTestId("mcp-name")).toBeDisabled();
    expect(within(form).getByTestId("mcp-row-saved-1")).toHaveTextContent(en["mcp.where.saved"]);
    await user.clear(within(form).getByTestId("mcp-row-value-0"));
    await user.type(within(form).getByTestId("mcp-row-value-0"), "~/Work");
    await user.click(within(form).getByTestId("mcp-save"));
    await waitFor(() => expect(t.sentOps("mcp_server_update")).toHaveLength(1));
    expect(t.sentOps("mcp_server_update")[0]!["server"]).toMatchObject({
      name: "notes",
      env: [
        { name: "NOTES_DIR", value: "~/Work" },
        { name: "NOTES_TOKEN", secret: true, keep: true },
      ],
    });

    // Replacing it sends a new value.
    await user.click(within(page).getByTestId("mcp-edit-notes"));
    await user.click(within(page).getByTestId("mcp-row-replace-1"));
    await user.type(within(page).getByTestId("mcp-row-value-1"), TYPED_SECRET);
    await user.click(within(page).getByTestId("mcp-save"));
    await waitFor(() => expect(t.sentOps("mcp_server_update")).toHaveLength(2));
    expect((t.sentOps("mcp_server_update")[1]!["server"] as { env: unknown[] }).env[1]).toEqual({ name: "NOTES_TOKEN", value: TYPED_SECRET, secret: true });
  });

  it("turns a server off and on, tests it, and removes it only after a confirmation", async () => {
    const user = userEvent.setup();
    const t = new McpTransport();
    const page = await openPage(t);
    await user.click(within(page).getByTestId("mcp-toggle-notes"));
    await waitFor(() => expect(within(page).getByTestId("mcp-server-notes").dataset["enabled"]).toBe("false"));
    expect(t.sentOps("mcp_server_set_enabled")).toEqual([{ op: "mcp_server_set_enabled", name: "notes", enabled: false }]);
    expect(within(page).getByTestId("mcp-status-notes")).toHaveTextContent(en["mcp.status.off"]);
    await user.click(within(page).getByTestId("mcp-toggle-notes"));
    await waitFor(() => expect(within(page).getByTestId("mcp-server-notes").dataset["enabled"]).toBe("true"));

    await user.click(within(page).getByTestId("mcp-test-btn-notes"));
    expect(await within(page).findByTestId("mcp-test-notes")).toHaveTextContent("Connected. 4 tools: search_notes, read_note, add_note, list_tags");
    await user.click(within(page).getByTestId("mcp-test-btn-issues"));
    expect(await within(page).findByTestId("mcp-test-issues")).toHaveTextContent("Couldn't connect: the server needs a sign-in");

    await user.click(within(page).getByTestId("mcp-remove-notes"));
    expect(t.sentOps("mcp_server_remove")).toEqual([]);
    await user.click(within(page).getByTestId("mcp-remove-confirm-notes"));
    await waitFor(() => expect(within(page).queryByTestId("mcp-server-notes")).toBeNull());
    expect(t.sentOps("mcp_server_remove")).toEqual([{ op: "mcp_server_remove", name: "notes" }]);
  });

  it("imports a pasted mcpServers JSON with its keys converted to secrets and references", async () => {
    const user = userEvent.setup();
    const t = new McpTransport();
    const page = await openPage(t);
    await user.click(within(page).getByTestId("mcp-import-open"));
    const box = within(page).getByTestId("mcp-import");
    const text = within(box).getByTestId("mcp-import-text");
    await user.click(text);
    await user.paste("{not json");
    expect(within(box).getByTestId("mcp-import-problem")).toHaveTextContent(en["mcp.import.invalidJson"]);
    expect(within(box).getByTestId("mcp-import-submit")).toBeDisabled();
    await user.clear(text);
    await user.paste(
      JSON.stringify({
        mcpServers: {
          github: { command: "npx", env: { GITHUB_PERSONAL_ACCESS_TOKEN: FAKE_PAT, SERVICE_KEY: "op://Dev/gh/key", LOG_LEVEL: "info" } },
          broken: { command: "srv", env: { LD_PRELOAD: "/evil.so" } },
        },
      }),
    );
    expect(within(box).getByTestId("mcp-import-secrets-github")).toHaveTextContent("GITHUB_PERSONAL_ACCESS_TOKEN");
    expect(within(box).getByTestId("mcp-import-refs-github")).toHaveTextContent("SERVICE_KEY");
    await user.click(within(box).getByTestId("mcp-import-submit"));
    expect(await within(box).findByTestId("mcp-import-result")).toHaveTextContent("Added 1 servers.");
    expect(within(box).getByTestId("mcp-import-skipped-broken")).toHaveTextContent("LD_PRELOAD can't be set");
    const sent = JSON.parse(String(t.sentOps("mcp_servers_import")[0]!["json"])) as { mcpServers: { github: { env: Record<string, unknown> } } };
    expect(sent.mcpServers.github.env).toEqual({
      GITHUB_PERSONAL_ACCESS_TOKEN: { value: FAKE_PAT, secret: true },
      SERVICE_KEY: { reference: { provider: "one_password", reference: "op://Dev/gh/key" } },
      LOG_LEVEL: "info",
    });
    // The pasted text leaves the page once sent.
    expect(within(box).getByTestId("mcp-import-text")).toHaveValue("");
    expect(document.body.textContent).not.toContain(FAKE_PAT);
  });

  it("reads in Arabic, right to left", async () => {
    i18n.setExperimental(["arabic"]);
    i18n.setLocale("ar");
    const t = new McpTransport();
    const page = await openPage(t);
    expect(document.documentElement.dir).toBe("rtl");
    expect(within(page).getByTestId("mcp-intro")).toHaveTextContent(ar["mcp.intro"]);
    expect(within(page).getByTestId("mcp-add")).toHaveTextContent(ar["mcp.add"]);
  });
});
