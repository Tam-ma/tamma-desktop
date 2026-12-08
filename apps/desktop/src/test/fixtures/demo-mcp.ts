/**
 * The demo daemon's MCP servers (`mcp.servers.*`), in tammad's wire shapes: a secret is a
 * reference (where it is kept), never a value. Only used while tammad is not attached.
 */
import type { DaemonOp } from "../../lib/ipc/daemon-ops";
import type { McpServerWire, McpSlotWire } from "../../lib/connectors/mcp-servers";
import { TransportError } from "../../lib/ipc/transport";

type McpOp = Extract<DaemonOp, { op: `mcp_${string}` }>;

interface DemoSlot {
  name: string;
  secret: boolean;
  value?: string;
  provider?: string;
  reference?: string;
  saved_by_tamma?: boolean;
}

interface DemoServer {
  name: string;
  kind: "stdio" | "http" | "sse";
  enabled: boolean;
  connected: boolean;
  tool_count: number | null;
  last_error: string | null;
  command?: string;
  args?: string[];
  env?: DemoSlot[];
  url?: string;
  headers?: DemoSlot[];
  oauth?: boolean;
  signed_in?: boolean;
  tools: string[];
}

const NAME = /^[A-Za-z0-9-]+(_[A-Za-z0-9-]+)*$/;

function seed(): DemoServer[] {
  return [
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
      tools: ["search_notes", "read_note", "add_note", "list_tags"],
    },
    {
      name: "issues",
      kind: "http",
      enabled: true,
      connected: false,
      tool_count: null,
      last_error: null,
      url: "https://mcp.example.com/mcp",
      headers: [{ name: "X-Api-Key", secret: true, provider: "one_password", reference: "op://Dev/issues/api-key", saved_by_tamma: false }],
      oauth: true,
      signed_in: true,
      tools: ["list_issues", "get_issue"],
    },
    {
      name: "legacy-docs",
      kind: "sse",
      enabled: false,
      connected: false,
      tool_count: null,
      last_error: null,
      url: "https://docs.example.com/sse",
      headers: [],
      oauth: false,
      tools: [],
    },
  ];
}

function slot(w: McpSlotWire, previous: DemoSlot | undefined): DemoSlot {
  if (w.provider && w.reference) return { name: w.name, secret: true, provider: w.provider, reference: w.reference, saved_by_tamma: false };
  if (w.keep && previous?.secret) return previous;
  if (w.secret) return { name: w.name, secret: true, provider: "os_keychain", saved_by_tamma: true };
  return { name: w.name, secret: false, value: w.value ?? "" };
}

export class DemoMcp {
  private servers: DemoServer[] = seed();

  private view(s: DemoServer): Record<string, unknown> {
    const { tools: _tools, ...rest } = s;
    return rest;
  }

  private find(name: string): DemoServer {
    const s = this.servers.find((x) => x.name === name);
    if (!s) throw new TransportError("NOT_FOUND", `there is no MCP server named “${name}”`);
    return s;
  }

  private fromWire(w: McpServerWire, previous?: DemoServer): DemoServer {
    if (!NAME.test(w.name) || w.name.toLowerCase() === "tamma") throw new TransportError("INVALID_PARAMS", "that name can't be used");
    const prev = (n: string) => [...(previous?.env ?? []), ...(previous?.headers ?? [])].find((x) => x.name === n);
    const base = { name: w.name, kind: w.kind, enabled: w.enabled ?? true, connected: false, tool_count: null, last_error: null, tools: previous?.tools ?? ["echo"] };
    return w.kind === "stdio"
      ? { ...base, command: w.command ?? "", args: w.args ?? [], env: (w.env ?? []).map((x) => slot(x, prev(x.name))) }
      : { ...base, url: w.url ?? "", headers: (w.headers ?? []).map((x) => slot(x, prev(x.name))), oauth: w.oauth ?? false, signed_in: false };
  }

  handle(op: McpOp): unknown {
    switch (op.op) {
      case "mcp_servers_list":
        return { servers: this.servers.map((s) => this.view(s)), max_servers: 32 };
      case "mcp_server_add": {
        if (this.servers.some((s) => s.name.toLowerCase() === op.server.name.toLowerCase())) {
          throw new TransportError("INVALID_PARAMS", `there is already a server named “${op.server.name}”`);
        }
        const s = this.fromWire(op.server);
        this.servers.push(s);
        return this.view(s);
      }
      case "mcp_server_update": {
        const previous = this.find(op.server.name);
        const s = this.fromWire(op.server, previous);
        this.servers = this.servers.map((x) => (x.name === s.name ? s : x));
        return this.view(s);
      }
      case "mcp_server_remove":
        this.find(op.name);
        this.servers = this.servers.filter((x) => x.name !== op.name);
        return { removed: op.name };
      case "mcp_server_set_enabled": {
        const s = this.find(op.name);
        s.enabled = op.enabled;
        if (!op.enabled) s.connected = false;
        return this.view(s);
      }
      case "mcp_servers_import":
        throw new TransportError("DEMO.NATIVE_UNAVAILABLE", "Importing MCP servers needs a live tammad.");
      case "mcp_server_test": {
        const s = this.find(op.name);
        s.connected = true;
        s.tool_count = s.tools.length;
        return { server: s.name, tools: s.tools.map((name) => ({ name, description: "", input_schema: {}, annotations: null })) };
      }
      case "mcp_server_oauth_start":
        throw new TransportError("DEMO.NATIVE_UNAVAILABLE", "Signing in needs a live tammad.");
      case "mcp_server_oauth_cancel":
        return { server: op.name, cancelled: true };
      case "mcp_server_oauth_disconnect": {
        const s = this.find(op.name);
        s.signed_in = false;
        return { server: op.name, signed_in: false };
      }
    }
  }
}
