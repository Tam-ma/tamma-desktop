/**
 * Per-project repository Claude MCP servers and plugins, and the person's computer-only approval
 * state for each exact definition (`project.claude_extensions.get` / `.answer`). Shown on the
 * project page and as a notice card in the project's chat when a turn left entries off.
 */
import { arr, b, obj, s, sOrNull } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";

const KINDS = ["mcp_server", "plugin"] as const;
const PLUGIN_KINDS = ["marketplace", "skills_dir"] as const;
const ENTRY_STATES = ["asked", "approved", "off"] as const;
const STANDING_STATES = ["none", "asked", "approved", "off"] as const;
const REASONS = ["unreadable", "reserved_name", "too_many_files", "invalid_definition", "symlink"] as const;

export type ProjectClaudeEntryKind = (typeof KINDS)[number];
export type ProjectClaudePluginKind = (typeof PLUGIN_KINDS)[number];
export type ProjectClaudeEntryState = (typeof ENTRY_STATES)[number];
export type ProjectClaudeStandingState = (typeof STANDING_STATES)[number];
export type ProjectClaudeUnanswerableReason = (typeof REASONS)[number];

export interface ProjectClaudeEntry {
  id: string;
  kind: ProjectClaudeEntryKind;
  name: string;
  namedIn: string;
  digest: string;
  state: ProjectClaudeEntryState;
  answerable: boolean;
  unanswerableReason: ProjectClaudeUnanswerableReason | null;
  changed: boolean;
  changedFields: string[];
  transport: string | null;
  command: string | null;
  args: string[];
  env: Record<string, string>;
  url: string | null;
  headers: Record<string, string>;
  cwd: string | null;
  pluginKind: ProjectClaudePluginKind | null;
  source: string | null;
  files: string[];
}

export interface ProjectClaudeStanding {
  state: ProjectClaudeStandingState;
  waiting: boolean;
  fingerprint: string | null;
  entries: ProjectClaudeEntry[];
}

function stringMap(v: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  for (const [k, val] of Object.entries(obj(v))) {
    if (typeof val === "string") out[k] = val;
  }
  return out;
}

export function normalizeProjectClaude(raw: unknown): ProjectClaudeStanding {
  const o = obj(raw);
  const strings = (v: unknown) => arr(v).map((x) => s(x)).filter(Boolean);
  const entries: ProjectClaudeEntry[] = arr(o["entries"]).map((item) => {
    const e = obj(item);
    return {
      id: s(e["id"]),
      kind: KINDS.find((k) => k === e["kind"]) ?? "mcp_server",
      name: s(e["name"]),
      namedIn: s(e["named_in"]),
      digest: s(e["digest"]),
      // Fail closed: any unknown state is treated as awaiting review, never approved.
      state: ENTRY_STATES.find((st) => st === e["state"]) ?? "asked",
      answerable: b(e["answerable"]),
      unanswerableReason: REASONS.find((r) => r === e["unanswerable_reason"]) ?? null,
      changed: b(e["changed"]),
      changedFields: strings(e["changed_fields"]),
      transport: sOrNull(e["transport"]),
      command: sOrNull(e["command"]),
      args: strings(e["args"]),
      env: stringMap(e["env"]),
      url: sOrNull(e["url"]),
      headers: stringMap(e["headers"]),
      cwd: sOrNull(e["cwd"]),
      pluginKind: PLUGIN_KINDS.find((k) => k === e["plugin_kind"]) ?? null,
      source: sOrNull(e["source"]),
      files: strings(e["files"]),
    };
  });
  const state =
    STANDING_STATES.find((st) => st === o["state"]) ?? (entries.length > 0 ? "asked" : "none");
  return {
    state,
    waiting: b(o["waiting"]),
    fingerprint: sOrNull(o["fingerprint"]),
    entries,
  };
}

class ProjectClaudeExtensions {
  standings = $state<Record<string, ProjectClaudeStanding>>({});
  errors = $state<Record<string, string>>({});
  #latest: Record<string, number> = {};

  async #run(projectId: string, call: () => Promise<unknown>): Promise<void> {
    const mine = (this.#latest[projectId] = (this.#latest[projectId] ?? 0) + 1);
    try {
      const standing = normalizeProjectClaude(await call());
      if (this.#latest[projectId] !== mine) return;
      this.standings[projectId] = standing;
      delete this.errors[projectId];
    } catch (e) {
      if (this.#latest[projectId] === mine) this.errors[projectId] = e instanceof Error ? e.message : String(e);
    }
  }

  /** A Claude turn left unapproved project MCP servers or plugins off and at least one still awaits review. */
  waits(projectId: string): boolean {
    const standing = this.standings[projectId];
    return standing?.waiting === true && standing.entries.some((e) => e.state === "asked");
  }

  load(projectId: string): Promise<void> {
    return this.#run(projectId, () => daemon.call({ op: "project_claude_extensions_get", project_id: projectId }));
  }

  /** Approves or turns off one exact project MCP server or plugin definition. Reloads on conflict. */
  async answer(projectId: string, entryId: string, digest: string, allow: boolean): Promise<void> {
    await this.#run(projectId, () =>
      daemon.call({
        op: "project_claude_extensions_answer",
        project_id: projectId,
        entry_id: entryId,
        digest,
        allow,
      }),
    );
    const refused = this.errors[projectId];
    if (refused === undefined) return;
    await this.load(projectId);
    this.errors[projectId] ??= refused;
  }
}

export const projectClaude = new ProjectClaudeExtensions();
