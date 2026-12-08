// Tamma's built-in Pi MCP bridge.
//
// Tamma writes this file into the account's private profile (`<profile>/run/`) and starts Pi
// with `--extension <this file>` and `TAMMA_MCP_CONFIG=<owner-only session config>`. The config
// lists only the servers Tamma injects into the session (its own `tamma` server); the person's
// added MCP servers are never here: the agent reaches them through `tamma`'s
// `tamma_mcp_list_servers`, `tamma_mcp_list_tools` and `tamma_mcp_call` tools, and Tamma runs
// them itself.
//
// Each server's tools are registered as `mcp__<server>__<tool>`, so Pi asks Tamma before each
// call exactly as it does for its own tools. Plain ECMAScript, no dependencies.
import { spawn, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";

const PROTOCOL = "2025-06-18";
const MAX_LINE = 4 * 1024 * 1024;
const START_TIMEOUT_MS = 30_000;
// Tamma's `tamma_mcp_call` may wait up to 16 minutes (the person's approval, starting the
// added server and the tool itself: `MCP_CALL_TIMEOUT_MS` in Tamma); wait a little longer so
// its own answer, a timeout included, arrives.
const CALL_TIMEOUT_MS = 16 * 60_000 + 15_000;
const MAX_TOOLS = 512;
const NAME = /^[A-Za-z0-9_.-]{1,128}$/;

function loadServers() {
  const path = process.env.TAMMA_MCP_CONFIG;
  if (!path) return {};
  try {
    const doc = JSON.parse(readFileSync(path, "utf8"));
    const servers = doc && typeof doc.mcpServers === "object" ? doc.mcpServers : {};
    return servers ?? {};
  } catch {
    return {};
  }
}

function childEnv(spec) {
  return { ...process.env, ...(spec.env && typeof spec.env === "object" ? spec.env : {}) };
}

function frame(id, method, params) {
  return JSON.stringify(id === undefined ? { jsonrpc: "2.0", method, params } : { jsonrpc: "2.0", id, method, params });
}

const hello = { protocolVersion: PROTOCOL, capabilities: {}, clientInfo: { name: "tamma-pi-bridge", version: "1" } };

// Lists a server's tools once, at load: the server reads its input to EOF and exits.
function discover(spec) {
  const input = [frame(1, "initialize", hello), frame(undefined, "notifications/initialized", {}), frame(2, "tools/list", {})].join("\n") + "\n";
  const run = spawnSync(spec.command, Array.isArray(spec.args) ? spec.args : [], {
    input,
    env: childEnv(spec),
    timeout: START_TIMEOUT_MS,
    maxBuffer: MAX_LINE * 4,
    encoding: "utf8",
    windowsHide: true,
  });
  const tools = [];
  for (const line of String(run.stdout ?? "").split("\n")) {
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }
    if (msg && msg.id === 2 && msg.result && Array.isArray(msg.result.tools)) {
      for (const t of msg.result.tools) {
        if (tools.length >= MAX_TOOLS) break;
        if (t && typeof t.name === "string" && NAME.test(t.name)) tools.push(t);
      }
    }
  }
  return tools;
}

// One long-lived session per server, started on the first call.
class Session {
  constructor(spec) {
    this.spec = spec;
    this.next = 10;
    this.waiting = new Map();
    this.buffer = "";
    this.ready = null;
  }

  start() {
    if (this.ready) return this.ready;
    const child = spawn(this.spec.command, Array.isArray(this.spec.args) ? this.spec.args : [], {
      env: childEnv(this.spec),
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    });
    this.child = child;
    this.buffer = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      if (this.child === child) this.read(chunk);
    });
    // Writing to a server that has gone must not throw out of the extension.
    child.stdin.on("error", () => {});
    // Only the current child's end fails the session: a server stopped after a failed start
    // must not reset the one a later call started.
    const fail = () => {
      if (this.child !== child) return;
      for (const { reject } of this.waiting.values()) reject(new Error("the MCP server closed the connection"));
      this.waiting.clear();
      this.ready = null;
    };
    child.on("exit", fail);
    child.on("error", fail);
    const ready = this.request("initialize", hello, START_TIMEOUT_MS)
      .then(() => {
        child.stdin.write(frame(undefined, "notifications/initialized", {}) + "\n");
      })
      .catch((err) => {
        // A server that never finished starting is stopped, and the next call starts again.
        if (this.ready === ready) this.ready = null;
        if (this.child === child) this.stop();
        throw err;
      });
    this.ready = ready;
    return ready;
  }

  read(chunk) {
    this.buffer += chunk;
    if (this.buffer.length > MAX_LINE && !this.buffer.includes("\n")) {
      this.buffer = "";
      return;
    }
    let nl;
    while ((nl = this.buffer.indexOf("\n")) >= 0) {
      const line = this.buffer.slice(0, nl);
      this.buffer = this.buffer.slice(nl + 1);
      let msg;
      try {
        msg = JSON.parse(line);
      } catch {
        continue;
      }
      if (msg && typeof msg.method === "string" && msg.id !== undefined) {
        const reply = msg.method === "ping"
          ? { jsonrpc: "2.0", id: msg.id, result: {} }
          : { jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "method not found" } };
        this.child.stdin.write(JSON.stringify(reply) + "\n");
        continue;
      }
      const waiter = msg && this.waiting.get(msg.id);
      if (!waiter) continue;
      this.waiting.delete(msg.id);
      if (msg.error) waiter.reject(new Error(String(msg.error.message ?? "the MCP server refused the call")));
      else waiter.resolve(msg.result ?? {});
    }
  }

  request(method, params, timeoutMs, signal) {
    const id = this.next++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.waiting.delete(id);
        reject(new Error("the MCP server did not answer in time"));
      }, timeoutMs);
      const done = (fn) => (v) => {
        clearTimeout(timer);
        fn(v);
      };
      this.waiting.set(id, { resolve: done(resolve), reject: done(reject) });
      if (signal) {
        signal.addEventListener("abort", () => {
          this.waiting.delete(id);
          clearTimeout(timer);
          reject(new Error("cancelled"));
        }, { once: true });
      }
      this.child.stdin.write(frame(id, method, params) + "\n");
    });
  }

  async call(tool, args, signal) {
    await this.start();
    return this.request("tools/call", { name: tool, arguments: args ?? {} }, CALL_TIMEOUT_MS, signal);
  }

  stop() {
    const child = this.child;
    this.child = null;
    for (const { reject } of this.waiting.values()) reject(new Error("the MCP server was stopped"));
    this.waiting.clear();
    try {
      child?.kill();
    } catch {
      // Already gone.
    }
  }
}

function text(result) {
  const parts = [];
  for (const item of Array.isArray(result?.content) ? result.content : []) {
    if (item && item.type === "text" && typeof item.text === "string") parts.push(item.text);
    else if (item && typeof item.type === "string") parts.push(`[${item.type} content omitted]`);
  }
  if (parts.length === 0 && result?.structuredContent !== undefined) parts.push(JSON.stringify(result.structuredContent));
  return parts.join("\n");
}

export default function tammaMcpBridge(pi) {
  const sessions = [];
  for (const [server, spec] of Object.entries(loadServers())) {
    if (!NAME.test(server) || !spec || typeof spec.command !== "string") continue;
    let tools = [];
    try {
      tools = discover(spec);
    } catch {
      tools = [];
    }
    const session = new Session(spec);
    sessions.push(session);
    for (const tool of tools) {
      pi.registerTool({
        name: `mcp__${server}__${tool.name}`,
        label: `${server}: ${tool.name}`,
        description: typeof tool.description === "string" && tool.description ? tool.description : tool.name,
        parameters: tool.inputSchema && typeof tool.inputSchema === "object" ? tool.inputSchema : { type: "object", properties: {} },
        async execute(_toolCallId, params, signal) {
          const result = await session.call(tool.name, params, signal);
          return {
            content: [{ type: "text", text: text(result) }],
            details: { server, tool: tool.name, isError: result?.isError === true },
            isError: result?.isError === true,
          };
        },
      });
    }
  }
  if (typeof pi.on === "function") {
    pi.on("session_shutdown", () => sessions.forEach((s) => s.stop()));
  }
  process.once("exit", () => sessions.forEach((s) => s.stop()));
}
