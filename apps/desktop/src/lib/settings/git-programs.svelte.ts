/**
 * The programs a project's own Git settings name, and what the person said about them
 * (`project.git_programs.get` / `.answer`). Read by the project page, the chat and a stopped
 * run's card, which all show the same answer.
 */
import { arr, b, obj, s, sOrNull } from "../ipc/daemon-ops";
import { daemon } from "../stores/daemon.svelte";

/** The stable code of a step that stopped for them. */
export const GIT_PROGRAMS_CODE = "PROJECT.GIT_PROGRAMS";

const WHEN = ["files", "merge", "sign", "connect", "unknown"] as const;
const STATES = ["none", "asked", "stopped", "used"] as const;

export interface GitProgram {
  setting: string;
  value: string;
  when: (typeof WHEN)[number];
  /** Git LFS, which isn't installed here. */
  missing: boolean;
}

export interface GitProgramsStanding {
  state: (typeof STATES)[number];
  /** A step stopped at it. */
  waiting: boolean;
  fingerprint: string | null;
  answerable: boolean;
  changed: string[];
  programs: GitProgram[];
  namedIn: string[];
  files: string[];
}

export function normalizeGitPrograms(raw: unknown): GitProgramsStanding {
  const o = obj(raw);
  const strings = (v: unknown) => arr(v).map((x) => s(x)).filter(Boolean);
  return {
    // Anything this app doesn't know is a question, never a yes.
    state: STATES.find((x) => x === o["state"]) ?? (sOrNull(o["fingerprint"]) ? "asked" : "none"),
    waiting: b(o["waiting"]),
    fingerprint: sOrNull(o["fingerprint"]),
    answerable: b(o["answerable"]),
    changed: strings(o["changed"]),
    programs: arr(o["programs"]).map((x) => {
      const p = obj(x);
      return {
        setting: s(p["setting"]),
        value: s(p["value"]),
        when: WHEN.find((w) => w === p["when"]) ?? "unknown",
        missing: b(p["missing"]),
      };
    }),
    namedIn: strings(o["named_in"]),
    files: strings(o["files"]),
  };
}

/** The tool a setting starts, when it is one people know by name. */
export function knownTool(program: GitProgram): "gitCrypt" | "gitLfs" | null {
  if (program.missing) return "gitLfs";
  return /^"?(?:[^\s"]*[\\/])?git-crypt(?:\.exe)?"?(?:\s|$)/.test(program.value.trim()) ? "gitCrypt" : null;
}

class GitPrograms {
  standings = $state<Record<string, GitProgramsStanding>>({});
  errors = $state<Record<string, string>>({});
  /** An answer that comes back after a newer request started is dropped. */
  #latest: Record<string, number> = {};

  async #run(projectId: string, call: () => Promise<unknown>): Promise<void> {
    const mine = (this.#latest[projectId] = (this.#latest[projectId] ?? 0) + 1);
    try {
      const standing = normalizeGitPrograms(await call());
      if (this.#latest[projectId] !== mine) return;
      this.standings[projectId] = standing;
      delete this.errors[projectId];
    } catch (e) {
      if (this.#latest[projectId] === mine) this.errors[projectId] = e instanceof Error ? e.message : String(e);
    }
  }

  /** A step stopped, and the person hasn't said yes. */
  waits(projectId: string): boolean {
    const standing = this.standings[projectId];
    return standing?.waiting === true && (standing.state === "asked" || standing.state === "stopped");
  }

  load(projectId: string): Promise<void> {
    return this.#run(projectId, () => daemon.call({ op: "project_git_programs_get", project_id: projectId }));
  }

  /** The person's answer to what is shown. When it changed meanwhile, the new question shows. */
  async answer(projectId: string, use: boolean): Promise<void> {
    const fingerprint = this.standings[projectId]?.fingerprint;
    if (!fingerprint) return;
    await this.#run(projectId, () => daemon.call({ op: "project_git_programs_answer", project_id: projectId, fingerprint, use }));
    const refused = this.errors[projectId];
    if (refused === undefined) return;
    await this.load(projectId);
    this.errors[projectId] ??= refused;
  }
}

export const gitPrograms = new GitPrograms();
