/**
 * The MCP servers page's model: what the daemon lists, what the editor sends, and how a pasted
 * `mcpServers` JSON is prepared so every credential becomes a secret or a reference.
 */
import { describe, expect, it } from "vitest";
import { en } from "../i18n/catalog.en";
import { ar } from "../i18n/catalog.ar";
import {
  draftFromServer,
  draftProblem,
  draftToWire,
  emptyDraft,
  emptySlot,
  looksLikeCredentialName,
  looksLikeCredentialValue,
  mcpAuthorizeUrl,
  modeForName,
  normalizeImportResult,
  normalizeMcpServers,
  prepareImport,
  typedValues,
  validServerName,
  type ImportPreview,
} from "./mcp-servers";

/** Not real keys: fixed test values in the shapes the detectors look for. */
/** A made-up token in a token's shape, built at run time so no token-shaped literal is in the repo. */
const FAKE_PAT = ["ghp", "fixtureFixtureFixture0123456789"].join("_");
const FAKE_BEARER = "Bearer fixture-bearer-0123456789";

const LISTED = {
  max_servers: 32,
  servers: [
    {
      name: "notes",
      kind: "stdio",
      enabled: true,
      connected: true,
      tool_count: 4,
      last_error: null,
      command: "npx",
      args: ["-y", "@acme/notes-mcp"],
      env: [
        { name: "NOTES_DIR", secret: false, value: "~/Notes" },
        { name: "NOTES_TOKEN", secret: true, provider: "os_keychain", saved_by_tamma: true },
      ],
    },
    {
      name: "issues",
      kind: "http",
      enabled: false,
      url: "https://mcp.example.com/mcp",
      headers: [{ name: "X-Api-Key", secret: true, provider: "one_password", reference: "op://Dev/issues/key", saved_by_tamma: false }],
      oauth: true,
      signed_in: false,
      sign_in: { state: "failed", error: "denied" },
    },
    { name: "bad kind", kind: "carrier-pigeon" },
    { kind: "stdio" },
  ],
};

describe("MCP servers model", () => {
  it("reads the daemon's list, dropping rows it can't use, and never expects a secret value", () => {
    const list = normalizeMcpServers(LISTED);
    expect(list.maxServers).toBe(32);
    expect(list.servers.map((s) => s.name)).toEqual(["notes", "issues"]);
    const [notes, issues] = list.servers;
    expect(notes!.toolCount).toBe(4);
    expect(notes!.env[1]).toEqual({ name: "NOTES_TOKEN", secret: true, value: null, provider: "os_keychain", reference: null, savedByTamma: true });
    expect(issues!.enabled).toBe(false);
    expect(issues!.headers[0]!.reference).toBe("op://Dev/issues/key");
    expect(issues!.signIn).toBe("failed");
    expect(issues!.signInError).toBe("denied");
    expect(normalizeMcpServers(null).servers).toEqual([]);
  });

  it("sends a plain value, a typed secret, a 1Password or keychain reference, and keeps a saved secret", () => {
    const d = emptyDraft("stdio");
    d.name = "notes";
    d.command = " npx ";
    d.args = "-y\n\n @acme/notes-mcp \n";
    d.env = [
      { ...emptySlot(), name: "MODE", value: "fast" },
      { ...emptySlot(), name: "NOTES_TOKEN", mode: "secret", value: "typed-secret-value" },
      { ...emptySlot(), name: "OP_TOKEN", mode: "one_password", reference: " op://Dev/notes/token " },
      { ...emptySlot(), name: "KC_TOKEN", mode: "keychain", reference: "dev.example/notes" },
      { ...emptySlot(), name: "OLD_TOKEN", mode: "saved", savedWhere: "os_keychain" },
    ];
    expect(draftProblem(d)).toBeNull();
    expect(draftToWire(d)).toEqual({
      name: "notes",
      kind: "stdio",
      enabled: true,
      command: "npx",
      args: ["-y", "@acme/notes-mcp"],
      env: [
        { name: "MODE", value: "fast" },
        { name: "NOTES_TOKEN", value: "typed-secret-value", secret: true },
        { name: "OP_TOKEN", provider: "one_password", reference: "op://Dev/notes/token" },
        { name: "KC_TOKEN", provider: "os_keychain", reference: "dev.example/notes" },
        { name: "OLD_TOKEN", secret: true, keep: true },
      ],
    });
    expect(typedValues(d)).toEqual(["fast", "typed-secret-value"]);
  });

  it("an edited server keeps each saved secret unless it is replaced", () => {
    const [notes, issues] = normalizeMcpServers(LISTED).servers;
    const d = draftFromServer(notes!);
    expect(d.editing).toBe("notes");
    expect(d.env.map((r) => r.mode)).toEqual(["plain", "saved"]);
    expect(draftToWire(d).env).toEqual([
      { name: "NOTES_DIR", value: "~/Notes" },
      { name: "NOTES_TOKEN", secret: true, keep: true },
    ]);
    const remote = draftFromServer(issues!);
    expect(remote.headers[0]!.savedWhere).toBe("one_password");
    expect(draftToWire(remote)).toMatchObject({ kind: "http", url: "https://mcp.example.com/mcp", oauth: true, enabled: false });
  });

  it("refuses a key left as a plain value, a bad reference, a bad name or address, and a repeated row", () => {
    const d = emptyDraft("http");
    d.name = "docs";
    d.url = "http://mcp.example.com/mcp";
    expect(draftProblem(d)?.key).toBe("mcp.error.url");
    d.url = "http://127.0.0.1:9000/mcp";
    expect(draftProblem(d)).toBeNull();
    d.headers = [{ ...emptySlot(), name: "Authorization", value: FAKE_BEARER }];
    expect(draftProblem(d)).toEqual({ key: "mcp.error.plainCredential", values: { name: "Authorization" } });
    d.headers = [{ ...emptySlot(), name: "X-Team", value: FAKE_PAT }];
    expect(draftProblem(d)?.key).toBe("mcp.error.plainCredential");
    d.headers = [{ ...emptySlot(), name: "X-Key", mode: "one_password", reference: "vault/item" }];
    expect(draftProblem(d)?.key).toBe("mcp.error.opReference");
    d.headers = [{ ...emptySlot(), name: "X-Key", mode: "keychain", reference: "app.tamma.desktop.secrets/x" }];
    expect(draftProblem(d)?.key).toBe("mcp.error.keychainReference");
    d.headers = [
      { ...emptySlot(), name: "X-Team", value: "eng" },
      { ...emptySlot(), name: "x-team", value: "ops" },
    ];
    expect(draftProblem(d)?.key).toBe("mcp.error.duplicate");
    d.headers = [{ ...emptySlot(), name: "X-Key", mode: "secret", value: " " }];
    expect(draftProblem(d)?.key).toBe("mcp.error.rowValue");
    for (const bad of ["", "tamma", "TAMMA", "a__b", "has space", "_x", "x".repeat(65)]) {
      expect(validServerName(bad), bad).toBe(false);
    }
    expect(validServerName("notes_v2-beta")).toBe(true);
  });

  it("recognises credential names and values", () => {
    for (const name of ["GITHUB_TOKEN", "API_KEY", "apiKey", "OPENAI_API_KEY", "DB_PASSWORD", "x-api-key", "client_secret"]) {
      expect(looksLikeCredentialName(name), name).toBe(true);
    }
    expect(looksLikeCredentialName("Authorization", true)).toBe(true);
    expect(looksLikeCredentialName("Cookie", true)).toBe(true);
    for (const name of ["LOG_LEVEL", "NOTES_DIR", "KEYBOARD_LAYOUT", "X-Team", "PATH"]) {
      expect(looksLikeCredentialName(name, true), name).toBe(false);
    }
    expect(looksLikeCredentialValue(FAKE_PAT)).toBe(true);
    expect(looksLikeCredentialValue(FAKE_BEARER)).toBe(true);
    expect(looksLikeCredentialValue(["sk", "fixture0123456789abcdef"].join("-"))).toBe(true);
    for (const plain of ["info", "~/Notes", "https://example.com/a/b", "production-eu-west-1", "/usr/local/bin/node"]) {
      expect(looksLikeCredentialValue(plain), plain).toBe(false);
    }
    expect(modeForName("GITHUB_TOKEN", false, "plain")).toBe("secret");
    expect(modeForName("GITHUB_TOKEN", false, "one_password")).toBe("one_password");
    expect(modeForName("LOG_LEVEL", false, "plain")).toBe("plain");
  });

  it("prepares a pasted mcpServers JSON: keys become secrets and op:// values become 1Password references", () => {
    const pasted = JSON.stringify({
      mcpServers: {
        github: { command: "npx", args: ["-y", "@modelcontextprotocol/server-github"], env: { GITHUB_PERSONAL_ACCESS_TOKEN: FAKE_PAT, LOG_LEVEL: "info" } },
        linear: { type: "http", url: "https://mcp.linear.app/mcp", headers: { Authorization: FAKE_BEARER, "X-Team": "eng" } },
        vault: { command: "vault-mcp", env: { SERVICE_KEY: "op://Dev/vault/key", HIDDEN: FAKE_PAT } },
        legacy: { url: "https://legacy.example.com/sse" },
        empty: {},
        odd: "not a server",
      },
    });
    const p = prepareImport(pasted) as ImportPreview;
    expect(typeof p).toBe("object");
    const by = Object.fromEntries(p.servers.map((s) => [s.name, s]));
    expect(by["github"]).toMatchObject({ kind: "stdio", secrets: ["GITHUB_PERSONAL_ACCESS_TOKEN"], references: [], problem: null });
    expect(by["linear"]).toMatchObject({ kind: "http", secrets: ["Authorization"] });
    expect(by["vault"]).toMatchObject({ secrets: ["HIDDEN"], references: ["SERVICE_KEY"] });
    expect(by["legacy"]!.kind).toBe("sse");
    expect(by["empty"]!.problem).toBe("noCommandOrUrl");
    expect(by["odd"]!.problem).toBe("notObject");
    const sent = JSON.parse(p.json) as { mcpServers: Record<string, { env?: Record<string, unknown>; headers?: Record<string, unknown> }> };
    expect(sent.mcpServers["github"]!.env).toEqual({ GITHUB_PERSONAL_ACCESS_TOKEN: { value: FAKE_PAT, secret: true }, LOG_LEVEL: "info" });
    expect(sent.mcpServers["linear"]!.headers).toEqual({ Authorization: { value: FAKE_BEARER, secret: true }, "X-Team": "eng" });
    expect(sent.mcpServers["vault"]!.env!["SERVICE_KEY"]).toEqual({ reference: { provider: "one_password", reference: "op://Dev/vault/key" } });
    expect(sent.mcpServers["vault"]!.env!["HIDDEN"]).toEqual({ value: FAKE_PAT, secret: true });
    // The bare map and `servers` work too; broken text and an empty list are reported.
    expect((prepareImport(JSON.stringify({ a: { command: "x" } })) as ImportPreview).servers[0]!.kind).toBe("stdio");
    expect((prepareImport(JSON.stringify({ servers: { a: { url: "https://a.example.com/mcp" } } })) as ImportPreview).servers[0]!.kind).toBe("http");
    expect(prepareImport("{not json")).toBe("invalidJson");
    expect(prepareImport('{"mcpServers": {}}')).toBe("noServers");
  });

  it("reads import results and accepts only a secure sign-in page", () => {
    expect(normalizeImportResult({ added: [{ name: "a" }, {}], skipped: [{ name: "b", reason: "already added" }] })).toEqual({
      added: ["a"],
      skipped: [{ name: "b", reason: "already added" }],
    });
    expect(mcpAuthorizeUrl({ url: "https://auth.example.com/authorize?x=1" })).toBe("https://auth.example.com/authorize?x=1");
    expect(mcpAuthorizeUrl({ url: "http://auth.example.com/authorize" })).toBeNull();
    expect(mcpAuthorizeUrl({ url: "javascript:alert(1)" })).toBeNull();
    expect(mcpAuthorizeUrl({})).toBeNull();
  });

  it("every MCP servers string is in English and Arabic with the same placeholders", () => {
    const keys = Object.keys(en).filter((k) => k.startsWith("mcp."));
    expect(keys.length).toBeGreaterThan(80);
    const holes = (t: string) => [...t.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();
    for (const k of keys) {
      const key = k as keyof typeof en;
      expect(ar[key], k).toBeTruthy();
      expect(holes(ar[key]), k).toEqual(holes(en[key]));
    }
    expect(Object.keys(ar).filter((k) => k.startsWith("mcp.")).sort()).toEqual(keys.sort());
  });
});
